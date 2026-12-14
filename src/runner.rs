use crate::backend::DarwinBackend;
use crate::config::{
    clamp_u64, load_config, TempUnit, DEFAULT_CAP_C, DEFAULT_COOLDOWN_SEC, MAX_COOLDOWN_SEC,
};
use crate::lease::{release_fan, set_temp_cap, LeaseOptions, ReleaseFanParams, SetTempCapParams};
use crate::state::now_ms;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

static ACTIVE_CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_signal_handler(sig: libc::c_int) {
    let pid = ACTIVE_CHILD_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

fn install_signal_forwarders() -> (libc::sigaction, libc::sigaction) {
    unsafe {
        let mut old_int: libc::sigaction = std::mem::zeroed();
        let mut old_term: libc::sigaction = std::mem::zeroed();
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = forward_signal_handler as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;

        libc::sigaction(libc::SIGINT, &sa, &mut old_int);
        libc::sigaction(libc::SIGTERM, &sa, &mut old_term);
        (old_int, old_term)
    }
}

fn restore_signal_handlers(old_int: &libc::sigaction, old_term: &libc::sigaction) {
    unsafe {
        libc::sigaction(libc::SIGINT, old_int, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, old_term, std::ptr::null_mut());
    }
}

#[derive(Debug, Clone)]
pub struct RunCommandArgs {
    pub cap_arg: Option<String>,
    pub cmd_args: Vec<String>,
    pub ttl_sec: Option<f64>,
    pub cooldown_sec: Option<f64>,
    pub lease_id: Option<String>,
    pub reason: Option<String>,
}

pub fn is_numeric_cap(s: &str) -> bool {
    let mut chars = s.chars().peekable();
    let mut int_digits = 0usize;
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            int_digits += 1;
            chars.next();
        } else {
            break;
        }
    }
    if !(2..=3).contains(&int_digits) {
        return false;
    }
    match chars.next() {
        None => true,
        Some('.') => {
            let mut frac = 0usize;
            for c in chars {
                if c.is_ascii_digit() {
                    frac += 1;
                } else {
                    return false;
                }
            }
            frac > 0
        }
        Some(_) => false,
    }
}

pub fn is_percent_spec(s: &str) -> bool {
    if let Some(prefix) = s.strip_suffix('%') {
        !prefix.is_empty() && prefix.len() <= 3 && prefix.chars().all(|c| c.is_ascii_digit())
    } else {
        false
    }
}

/// Executes `thcap run [<cap>] [options] -- <command...>` and returns the exit code.
pub fn run_wrapped_command(args: RunCommandArgs) -> i32 {
    if args.cmd_args.is_empty() {
        eprintln!("Usage: thcap run [<cap>] [options] -- <command...>");
        return 2;
    }

    let cfg = load_config();
    let display_unit = cfg.temp_unit;

    let (cap_temp, cap_unit): (f64, TempUnit) = if let Some(ref raw) = args.cap_arg {
        if is_percent_spec(raw) {
            eprintln!(
                "[thermocap] Error: Percentage fan speed ('{raw}') is not supported. Use a target temperature, e.g. 'thcap run 80 -- <command...>'."
            );
            return 2;
        }
        if !is_numeric_cap(raw) {
            eprintln!(
                "[thermocap] Error: Invalid temperature cap '{raw}'. Usage: thcap run [<cap>] [options] -- <command...>"
            );
            return 2;
        }
        match raw.parse::<f64>() {
            Ok(v) => (v, display_unit),
            Err(_) => {
                eprintln!("[thermocap] Error: Invalid temperature cap '{raw}'.");
                return 2;
            }
        }
    } else {
        let default_cap = if cfg.default_cap_c > 0 {
            cfg.default_cap_c
        } else {
            DEFAULT_CAP_C
        };
        (default_cap as f64, TempUnit::C)
    };

    let ttl_sec = clamp_u64(args.ttl_sec.unwrap_or(900.0), 30, 3600, 900);
    let cooldown_sec = clamp_u64(
        args.cooldown_sec.unwrap_or(DEFAULT_COOLDOWN_SEC as f64),
        0,
        MAX_COOLDOWN_SEC,
        DEFAULT_COOLDOWN_SEC,
    );
    let lease_id = args
        .lease_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("run-{}-{}", std::process::id(), now_ms()));
    let reason: String = args
        .reason
        .unwrap_or_else(|| args.cmd_args.join(" ").chars().take(80).collect());

    let backend = DarwinBackend::default();
    let lease_opts = LeaseOptions::default();

    let cap_params = SetTempCapParams {
        cap: cap_temp,
        unit: Some(cap_unit),
        ttl_sec: Some(ttl_sec),
        lease_id: Some(lease_id.clone()),
        reason: Some(reason.clone()),
        owner_pid: Some(std::process::id()),
    };

    match set_temp_cap(cap_params.clone(), &backend, &lease_opts) {
        Ok(res) if !res.ok => {
            eprintln!(
                "[thermocap] Warning: could not configure thermal cap ({}). Running command anyway.",
                res.backend.stderr
            );
        }
        Err(err) => {
            eprintln!(
                "[thermocap] Warning: could not configure thermal cap ({err}). Running command anyway."
            );
        }
        Ok(_) => {}
    }

    // Background heartbeat keeps the lease alive for long-running commands without extra sudo calls.
    let stop_flag = Arc::new(AtomicBool::new(false));
    let hb_stop = Arc::clone(&stop_flag);
    let hb_params = cap_params;
    let hb_opts = LeaseOptions {
        force_apply: false,
        ..lease_opts.clone()
    };
    let heartbeat_ms = ((ttl_sec * 1000) / 3).max(10_000);
    let hb_handle = thread::spawn(move || {
        let hb_backend = DarwinBackend::default();
        let slice = Duration::from_millis(250);
        let mut elapsed = 0u64;
        while !hb_stop.load(Ordering::Relaxed) {
            thread::sleep(slice);
            elapsed += 250;
            if elapsed >= heartbeat_ms {
                elapsed = 0;
                if hb_stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = set_temp_cap(hb_params.clone(), &hb_backend, &hb_opts);
            }
        }
    });

    let cleanup = |stop: &AtomicBool, handle: Option<thread::JoinHandle<()>>| {
        stop.store(true, Ordering::Relaxed);
        if let Some(h) = handle {
            let _ = h.join();
        }
        let _ = release_fan(
            ReleaseFanParams {
                lease_id: Some(lease_id.clone()),
                owner_pid: None,
                all: false,
                cooldown_sec: Some(cooldown_sec),
            },
            &backend,
            &lease_opts,
        );
    };

    let (old_int, old_term) = install_signal_forwarders();

    let spawn_res = Command::new(&args.cmd_args[0])
        .args(&args.cmd_args[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn();

    let mut child = match spawn_res {
        Ok(c) => c,
        Err(err) => {
            restore_signal_handlers(&old_int, &old_term);
            cleanup(&stop_flag, Some(hb_handle));
            let code = if err.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                1
            };
            eprintln!("[thermocap] Failed to run '{}': {err}", args.cmd_args[0]);
            return code;
        }
    };

    ACTIVE_CHILD_PID.store(child.id() as i32, Ordering::SeqCst);
    let status = child.wait();
    ACTIVE_CHILD_PID.store(0, Ordering::SeqCst);

    restore_signal_handlers(&old_int, &old_term);
    cleanup(&stop_flag, Some(hb_handle));

    match status {
        Ok(st) => {
            if let Some(code) = st.code() {
                code
            } else if let Some(sig) = st.signal() {
                128 + sig
            } else {
                1
            }
        }
        Err(err) => {
            eprintln!("[thermocap] Failed waiting for command: {err}");
            1
        }
    }
}
