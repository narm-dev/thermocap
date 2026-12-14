use crate::backend::{DarwinBackend, FanBackend};
use crate::curve::compute_emergency_safety_floor;
use crate::lease::{
    evaluate_temp_leases, reconcile_state, set_duty_lease, LeaseOptions, SetDutyLeaseParams,
};
use crate::state::{load_state, now_ms, save_state, with_state_lock};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

pub fn run_watchdog_loop(state_file: PathBuf) {
    let my_pid = std::process::id();
    let _ = with_state_lock(&state_file, 2000, || {
        let mut state = load_state(&state_file);
        state.watchdog_pid = Some(my_pid);
        save_state(&state, &state_file)?;
        Ok(())
    });

    let backend = DarwinBackend::default();
    let opts = LeaseOptions {
        state_file: state_file.clone(),
        now_ms: None,
        force_apply: false,
        disable_watchdog: true,
    };

    loop {
        let mut next_wake_ms: u64 = 2000;

        let tick_result: crate::error::Result<bool> = (|| {
            let hw_res = backend.read_status();
            if hw_res.ok {
                if let Some(ref data) = hw_res.data {
                    let _ = evaluate_temp_leases(&data.thermal, &data.fans, &opts, None);
                }
            }

            let res = reconcile_state(&backend, &opts)?;
            if res.active_leases.is_empty() {
                return Ok(true);
            }

            if hw_res.ok {
                if let Some(ref data) = hw_res.data {
                    let has_manual_hw = data
                        .fans
                        .iter()
                        .any(|f| f.mode == 1 || f.mode_name == "manual")
                        || res.target.percent > 0;
                    if has_manual_hw {
                        let floor = compute_emergency_safety_floor(&data.thermal);
                        if floor.min_percent > 0 && res.target.percent < floor.min_percent {
                            let _ =
                                set_duty_lease(
                                    SetDutyLeaseParams {
                                        percent: floor.min_percent,
                                        ttl_sec: Some(30),
                                        lease_id: Some("safety-watchdog".to_string()),
                                        reason: Some(floor.reason.unwrap_or_else(|| {
                                            "thermal safety override".to_string()
                                        })),
                                        owner_pid: None,
                                    },
                                    &backend,
                                    &opts,
                                );
                        }
                    }
                }
            }

            let current = load_state(&state_file);
            if let Some(pid) = current.watchdog_pid {
                if pid != my_pid {
                    return Ok(true);
                }
            }

            let now = now_ms();
            for lease in current.leases.values() {
                let remaining = lease.expires_at - now;
                if remaining > 0 && (remaining as u64) < next_wake_ms {
                    next_wake_ms = ((remaining as u64) + 100).max(250);
                }
            }

            Ok(false)
        })();

        match tick_result {
            Ok(true) => return,
            Ok(false) => {}
            Err(_) => {
                // Never let a transient error kill the safety watchdog; retry cleanly after 2s.
                next_wake_ms = 2000;
            }
        }

        thread::sleep(Duration::from_millis(next_wake_ms));
    }
}
