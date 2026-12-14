use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use thermocap::backend::{BackendDoctorInfo, BackendResult, FanBackend};
use thermocap::config::TempUnit;
use thermocap::lease::{
    evaluate_temp_leases, force_auto, get_lease_snapshot, release_fan, set_duty_lease,
    set_temp_cap, LeaseOptions, ReleaseFanParams, SetDutyLeaseParams, SetTempCapParams,
};
use thermocap::smc::fan::{FanSnapshot, SmcStatusReport, HELPER_VERSION};
use thermocap::smc::sensors::ThermalSummary;
use thermocap::state::{load_state, with_state_lock};

struct MockBackend {
    thermal: RefCell<ThermalSummary>,
    fans: RefCell<Vec<FanSnapshot>>,
    fail_writes: RefCell<bool>,
    calls: RefCell<Vec<String>>,
}

impl MockBackend {
    fn new(cpu_c: f64, gpu_c: f64) -> Self {
        Self {
            thermal: RefCell::new(ThermalSummary {
                cpu_temp_c: Some(cpu_c),
                cpu_peak_c: Some(cpu_c + 2.0),
                gpu_temp_c: Some(gpu_c),
                gpu_peak_c: Some(gpu_c + 2.0),
                ..Default::default()
            }),
            fans: RefCell::new(vec![FanSnapshot {
                index: 0,
                current_rpm: 0,
                target_rpm: 0,
                min_rpm: 1200,
                max_rpm: 5800,
                percent: 0,
                mode: 3,
                mode_name: "system".into(),
            }]),
            fail_writes: RefCell::new(false),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn report(&self, action: &str) -> SmcStatusReport {
        SmcStatusReport {
            ok: true,
            helper_version: HELPER_VERSION.to_string(),
            action: action.to_string(),
            fan_count: 1,
            ftst: Some(0),
            fans: self.fans.borrow().clone(),
            thermal: self.thermal.borrow().clone(),
            safety_floor_percent: None,
            safety_note: None,
        }
    }
}

impl FanBackend for MockBackend {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn binary_path(&self) -> Option<String> {
        None
    }

    fn read_status(&self) -> BackendResult {
        BackendResult {
            ok: true,
            skipped: None,
            bin: None,
            args: vec!["status".into()],
            data: Some(self.report("status")),
            stderr: String::new(),
            hint: None,
        }
    }

    fn set_percent(&self, percent: u8) -> BackendResult {
        self.calls.borrow_mut().push(format!("pct:{percent}"));
        if *self.fail_writes.borrow() {
            return BackendResult {
                ok: false,
                skipped: None,
                bin: None,
                args: vec!["pct".into(), percent.to_string()],
                data: None,
                stderr: "simulated sudo failure".into(),
                hint: Some("Run: sudo thcap setup".into()),
            };
        }
        BackendResult {
            ok: true,
            skipped: None,
            bin: None,
            args: vec!["pct".into(), percent.to_string()],
            data: Some(self.report("pct")),
            stderr: String::new(),
            hint: None,
        }
    }

    fn set_auto(&self) -> BackendResult {
        self.calls.borrow_mut().push("auto".into());
        if *self.fail_writes.borrow() {
            return BackendResult {
                ok: false,
                skipped: None,
                bin: None,
                args: vec!["auto".into()],
                data: None,
                stderr: "simulated sudo failure".into(),
                hint: None,
            };
        }
        BackendResult {
            ok: true,
            skipped: None,
            bin: None,
            args: vec!["auto".into()],
            data: Some(self.report("auto")),
            stderr: String::new(),
            hint: None,
        }
    }

    fn doctor(&self) -> BackendDoctorInfo {
        BackendDoctorInfo {
            ok: true,
            backend_id: "mock".into(),
            backend_bin: None,
            helper_version: Some(HELPER_VERSION.into()),
            sensors_readable: true,
            write_ready: true,
            write_note: "mock".into(),
            fans: self.fans.borrow().clone(),
            thermal: Some(self.thermal.borrow().clone()),
            error: None,
            hint: "mock".into(),
        }
    }
}

fn temp_state_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("thermocap-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("state.json")
}

#[test]
fn multi_lease_arbitration_picks_highest_duty_and_handles_cooldown_and_off() {
    let state_file = temp_state_path("arbitration");
    let backend = MockBackend::new(77.0, 50.0);
    let opts = LeaseOptions {
        state_file: state_file.clone(),
        now_ms: Some(1_000_000),
        force_apply: false,
        disable_watchdog: true,
    };

    // Lease A: cap 80°C at 77°C -> 45%
    let res_a = set_temp_cap(
        SetTempCapParams {
            cap: 80.0,
            unit: Some(TempUnit::C),
            ttl_sec: Some(600),
            lease_id: Some("a".into()),
            reason: Some("build".into()),
            owner_pid: None,
        },
        &backend,
        &opts,
    )
    .unwrap();
    assert!(res_a.ok);
    assert_eq!(res_a.target.percent, 45);
    assert_eq!(backend.calls.borrow().as_slice(), &["pct:45"]);

    // Lease B: duty 70% wins over 45%
    let res_b = set_duty_lease(
        SetDutyLeaseParams {
            percent: 70,
            ttl_sec: Some(120),
            lease_id: Some("b".into()),
            reason: Some("boost".into()),
            owner_pid: None,
        },
        &backend,
        &opts,
    )
    .unwrap();
    assert!(res_b.ok);
    assert_eq!(res_b.target.percent, 70);
    assert_eq!(backend.calls.borrow().as_slice(), &["pct:45", "pct:70"]);

    // Release Lease B with cooldown=0 -> drops back to Lease A (45%)
    let rel_b = release_fan(
        ReleaseFanParams {
            lease_id: Some("b".into()),
            owner_pid: None,
            all: false,
            cooldown_sec: Some(0),
        },
        &backend,
        &opts,
    )
    .unwrap();
    assert_eq!(rel_b.target.percent, 45);
    assert_eq!(rel_b.active_leases.len(), 1);

    // Release Lease A with cooldown=30 -> stays in cooldown for 30s
    let rel_a = release_fan(
        ReleaseFanParams {
            lease_id: Some("a".into()),
            owner_pid: None,
            all: false,
            cooldown_sec: Some(30),
        },
        &backend,
        &opts,
    )
    .unwrap();
    assert_eq!(rel_a.active_leases.len(), 1);
    assert!(rel_a.active_leases[0].cooldown);

    // force_auto clears all leases and calls auto
    let off = force_auto(&backend, &opts).unwrap();
    assert!(off.ok);
    assert_eq!(off.cleared_count, 1);
    assert!(off.active_leases.is_empty());
    assert_eq!(
        backend.calls.borrow().last().map(String::as_str),
        Some("auto")
    );

    let _ = fs::remove_dir_all(state_file.parent().unwrap());
}

#[test]
fn write_failure_rolls_back_lease_atomically() {
    let state_file = temp_state_path("rollback");
    let backend = MockBackend::new(79.0, 50.0);
    *backend.fail_writes.borrow_mut() = true;

    let opts = LeaseOptions {
        state_file: state_file.clone(),
        now_ms: Some(2_000_000),
        force_apply: false,
        disable_watchdog: true,
    };

    let res = set_temp_cap(
        SetTempCapParams {
            cap: 80.0,
            unit: Some(TempUnit::C),
            ttl_sec: Some(600),
            lease_id: Some("failing".into()),
            reason: None,
            owner_pid: None,
        },
        &backend,
        &opts,
    )
    .unwrap();

    assert!(!res.ok);
    assert!(res.active_leases.is_empty());
    let state = load_state(&state_file);
    assert!(state.leases.is_empty());

    let _ = fs::remove_dir_all(state_file.parent().unwrap());
}

#[test]
fn evaluate_temp_leases_updates_duty_and_stale_lock_is_reclaimed() {
    let state_file = temp_state_path("eval-lock");
    let backend = MockBackend::new(60.0, 50.0);

    // Pre-create a stale lock held by a dead PID (999999)
    let lock_dir = PathBuf::from(format!("{}.lock", state_file.display()));
    fs::create_dir_all(&lock_dir).unwrap();
    fs::write(lock_dir.join("pid"), "999999").unwrap();

    let locked = with_state_lock(&state_file, 1000, || Ok(42)).unwrap();
    assert_eq!(locked, 42);
    assert!(!lock_dir.exists());

    // Create cool cap lease (starts at 0% idle)
    let opts0 = LeaseOptions {
        state_file: state_file.clone(),
        now_ms: Some(1_000_000),
        force_apply: false,
        disable_watchdog: true,
    };
    let res0 = set_temp_cap(
        SetTempCapParams {
            cap: 80.0,
            unit: Some(TempUnit::C),
            ttl_sec: Some(600),
            lease_id: Some("t1".into()),
            reason: None,
            owner_pid: None,
        },
        &backend,
        &opts0,
    )
    .unwrap();
    assert!(res0.ok);
    assert_eq!(res0.target.percent, 0);

    // Temperature hits 80°C (at cap -> bypasses 3s start debounce, ramps up immediately)
    let hot = ThermalSummary {
        cpu_temp_c: Some(80.0),
        cpu_peak_c: Some(82.0),
        gpu_temp_c: Some(50.0),
        ..Default::default()
    };
    let opts1 = LeaseOptions {
        now_ms: Some(1_002_000),
        ..opts0.clone()
    };
    let eval = evaluate_temp_leases(&hot, &[], &opts1, Some(1.0)).unwrap();
    assert!(eval.has_temp_leases);
    assert!(eval.changed);

    let snap = get_lease_snapshot(&opts1).unwrap();
    assert_ne!(snap.effective_target, "auto");

    let _ = fs::remove_dir_all(state_file.parent().unwrap());
}
