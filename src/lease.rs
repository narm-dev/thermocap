use crate::backend::{BackendResult, FanBackend};
use crate::config::{
    build_temp_cap_policy, clamp_u64, default_state_file, load_config, resolve_config_file,
    TempCapPolicy, TempUnit, DEFAULT_COOLDOWN_SEC, DEFAULT_TTL_SEC, MAX_COOLDOWN_SEC, MAX_TTL_SEC,
    MIN_TTL_SEC,
};
use crate::curve::{
    advance_smooth_thermal_state, is_cooled_below_threshold, SmoothStepOptions, SmoothThermalState,
};
use crate::error::{Result, ThermocapError};
use crate::smc::fan::{FanSnapshot, SmcStatusReport, HELPER_VERSION};
use crate::smc::sensors::ThermalSummary;
use crate::state::{
    format_leases, is_process_alive, load_state, normalize_duty_target, now_ms, prune_leases,
    save_state, select_winning_target, with_state_lock, DutyTarget, FormattedLease, LastApplied,
    LeaseEntry, PrunedLease, StateFile,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct LeaseOptions {
    pub state_file: PathBuf,
    pub now_ms: Option<i64>,
    pub force_apply: bool,
    pub disable_watchdog: bool,
}

impl Default for LeaseOptions {
    fn default() -> Self {
        Self {
            state_file: default_state_file(),
            now_ms: None,
            force_apply: false,
            disable_watchdog: env::var("THERMOCAP_NO_WATCHDOG").ok().as_deref() == Some("1"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileResponse {
    pub ok: bool,
    pub target: DutyTarget,
    pub active_leases: Vec<FormattedLease>,
    pub pruned: Vec<PrunedLease>,
    pub hardware: Option<SmcStatusReport>,
    pub backend: BackendResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TempCapResponse {
    pub ok: bool,
    pub cap_c: i32,
    pub unit: TempUnit,
    pub policy: TempCapPolicy,
    pub thermal: Option<ThermalSummary>,
    pub target: DutyTarget,
    pub active_leases: Vec<FormattedLease>,
    pub pruned: Vec<PrunedLease>,
    pub hardware: Option<SmcStatusReport>,
    pub backend: BackendResult,
    pub lease_id: String,
    pub ttl_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DutyLeaseResponse {
    pub ok: bool,
    pub target: DutyTarget,
    pub active_leases: Vec<FormattedLease>,
    pub pruned: Vec<PrunedLease>,
    pub hardware: Option<SmcStatusReport>,
    pub backend: BackendResult,
    pub lease_id: String,
    pub ttl_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasedEntry {
    pub id: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseResponse {
    pub ok: bool,
    pub target: DutyTarget,
    pub active_leases: Vec<FormattedLease>,
    pub pruned: Vec<PrunedLease>,
    pub hardware: Option<SmcStatusReport>,
    pub backend: BackendResult,
    pub released: Vec<ReleasedEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForceAutoResponse {
    pub ok: bool,
    pub cleared_count: usize,
    pub target: DutyTarget,
    pub active_leases: Vec<FormattedLease>,
    pub hardware: Option<SmcStatusReport>,
    pub backend: BackendResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseSnapshot {
    pub effective_target: String,
    pub active_leases: Vec<FormattedLease>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub ok: bool,
    pub version: String,
    pub helper_version: Option<String>,
    pub expected_helper_version: Option<String>,
    pub helper_outdated: bool,
    pub backend_id: String,
    pub backend_bin: Option<String>,
    pub effective_target: String,
    pub active_leases: Vec<FormattedLease>,
    pub fans: Vec<FanSnapshot>,
    pub ftst: Option<i32>,
    pub thermal: Option<ThermalSummary>,
    pub error: Option<String>,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorResponse {
    pub ok: bool,
    pub version: String,
    pub helper_version: Option<String>,
    pub expected_helper_version: Option<String>,
    pub helper_outdated: bool,
    pub platform: String,
    pub arch: String,
    pub backend_id: String,
    pub backend_bin: Option<String>,
    pub sensors_readable: bool,
    pub write_ready: bool,
    pub write_note: String,
    pub fans: Vec<FanSnapshot>,
    pub thermal: Option<ThermalSummary>,
    pub config_file: String,
    pub state_file: String,
    pub error: Option<String>,
    pub hint: String,
}

#[derive(Debug, Clone)]
pub struct SetTempCapParams {
    pub cap: f64,
    pub unit: Option<TempUnit>,
    pub ttl_sec: Option<u64>,
    pub lease_id: Option<String>,
    pub reason: Option<String>,
    pub owner_pid: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct SetDutyLeaseParams {
    pub percent: u8,
    pub ttl_sec: Option<u64>,
    pub lease_id: Option<String>,
    pub reason: Option<String>,
    pub owner_pid: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ReleaseFanParams {
    pub lease_id: Option<String>,
    pub owner_pid: Option<u32>,
    pub all: bool,
    pub cooldown_sec: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalTempLeasesResult {
    pub changed: bool,
    pub has_temp_leases: bool,
}

fn apply_target_to_backend(target: &DutyTarget, backend: &dyn FanBackend) -> BackendResult {
    if target.kind == "auto" || target.percent == 0 {
        backend.set_auto()
    } else {
        backend.set_percent(target.percent)
    }
}

pub fn ensure_watchdog(state: &mut StateFile, options: &LeaseOptions) -> Option<u32> {
    if options.disable_watchdog || env::var("THERMOCAP_NO_WATCHDOG").ok().as_deref() == Some("1") {
        return None;
    }
    if state.leases.is_empty() {
        return None;
    }
    if let Some(pid) = state.watchdog_pid {
        if pid > 0 && is_process_alive(pid) {
            return Some(pid);
        }
    }

    let exe = env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("_watchdog")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("THERMOCAP_STATE_FILE", &options.state_file);

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    if let Ok(child) = cmd.spawn() {
        let pid = child.id();
        state.watchdog_pid = Some(pid);
        return Some(pid);
    }
    None
}

/// Three-phase lock-minimizing state reconciliation:
/// Phase 1 (<1ms under lock): prune expired leases, pick winner, ensure watchdog.
/// Phase 2 (outside lock): execute potentially slow AppleSMC write.
/// Phase 3 (<1ms under lock): record `lastApplied` if winner didn't change mid-flight.
pub fn reconcile_state(
    backend: &dyn FanBackend,
    options: &LeaseOptions,
) -> Result<ReconcileResponse> {
    let now = options.now_ms.unwrap_or_else(now_ms);

    let (pruned, winner, should_apply) = with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        let pruned = prune_leases(&mut state, now);
        let winner = select_winning_target(&state.leases);
        let already_idle_auto = state.last_applied.is_none() && winner.kind == "auto";
        let should_apply = options.force_apply
            || (!already_idle_auto
                && state
                    .last_applied
                    .as_ref()
                    .map(|la| la.label != winner.label)
                    .unwrap_or(true));

        if !state.leases.is_empty() {
            ensure_watchdog(&mut state, options);
        } else {
            state.watchdog_pid = None;
        }

        save_state(&state, &options.state_file)?;
        Ok((pruned, winner, should_apply))
    })?;

    let backend_result = if should_apply {
        apply_target_to_backend(&winner, backend)
    } else {
        BackendResult::skipped(winner.backend_args.clone())
    };

    let latest_leases = with_state_lock(&options.state_file, 2000, || {
        let mut fresh = load_state(&options.state_file);
        if should_apply && backend_result.ok {
            let current_winner = select_winning_target(&fresh.leases);
            if current_winner.label == winner.label {
                fresh.last_applied = Some(LastApplied {
                    label: winner.label.clone(),
                    args: winner.backend_args.clone(),
                    applied_at: now,
                });
                save_state(&fresh, &options.state_file)?;
            }
        }
        Ok(format_leases(&fresh.leases, now))
    })?;

    Ok(ReconcileResponse {
        ok: backend_result.ok,
        target: winner,
        active_leases: latest_leases,
        pruned,
        hardware: backend_result.data.clone(),
        backend: backend_result,
    })
}

pub fn set_duty_lease(
    params: SetDutyLeaseParams,
    backend: &dyn FanBackend,
    options: &LeaseOptions,
) -> Result<DutyLeaseResponse> {
    let now = options.now_ms.unwrap_or_else(now_ms);
    let ttl_sec = clamp_u64(
        params.ttl_sec.unwrap_or(DEFAULT_TTL_SEC) as f64,
        MIN_TTL_SEC,
        MAX_TTL_SEC,
        DEFAULT_TTL_SEC,
    );
    let lease_id = params
        .lease_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("lease-{}-{now}", std::process::id()));

    let target = normalize_duty_target(params.percent);
    let reason: String = params
        .reason
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect();

    let previous_lease = with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        prune_leases(&mut state, now);
        let prev = state.leases.get(&lease_id).cloned();

        let entry = LeaseEntry {
            id: lease_id.clone(),
            kind: "duty".to_string(),
            cap_c: None,
            thermal_auto: None,
            current_percent: None,
            smooth_state: None,
            target: target.clone(),
            reason,
            owner_pid: params.owner_pid,
            cooldown: false,
            created_at: prev.as_ref().map(|p| p.created_at).unwrap_or(now),
            updated_at: now,
            expires_at: now + (ttl_sec as i64) * 1000,
        };
        state.leases.insert(lease_id.clone(), entry);
        save_state(&state, &options.state_file)?;
        Ok(prev)
    })?;

    let mut reconcile_opts = options.clone();
    reconcile_opts.now_ms = Some(now);
    let reconciled = reconcile_state(backend, &reconcile_opts)?;

    if !reconciled.ok {
        let rolled_back = with_state_lock(&options.state_file, 2000, || {
            let mut rollback = load_state(&options.state_file);
            if let Some(prev) = previous_lease {
                rollback.leases.insert(lease_id.clone(), prev);
            } else {
                rollback.leases.remove(&lease_id);
            }
            save_state(&rollback, &options.state_file)?;
            Ok(format_leases(&rollback.leases, now))
        })?;
        return Ok(DutyLeaseResponse {
            ok: false,
            target: reconciled.target,
            active_leases: rolled_back,
            pruned: reconciled.pruned,
            hardware: reconciled.hardware,
            backend: reconciled.backend,
            lease_id,
            ttl_sec,
        });
    }

    Ok(DutyLeaseResponse {
        ok: true,
        target: reconciled.target,
        active_leases: reconciled.active_leases,
        pruned: reconciled.pruned,
        hardware: reconciled.hardware,
        backend: reconciled.backend,
        lease_id,
        ttl_sec,
    })
}

pub fn set_temp_cap(
    params: SetTempCapParams,
    backend: &dyn FanBackend,
    options: &LeaseOptions,
) -> Result<TempCapResponse> {
    if !params.cap.is_finite() || params.cap <= 0.0 || params.cap >= 300.0 {
        return Err(ThermocapError::InvalidInput(format!(
            "Invalid target temperature \"{}\". Provide a number (e.g. 80 for °C or 176 for °F).",
            params.cap
        )));
    }

    let now = options.now_ms.unwrap_or_else(now_ms);
    let ttl_sec = clamp_u64(
        params.ttl_sec.unwrap_or(DEFAULT_TTL_SEC) as f64,
        MIN_TTL_SEC,
        MAX_TTL_SEC,
        DEFAULT_TTL_SEC,
    );
    let lease_id = params
        .lease_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("cap-{}-{now}", std::process::id()));

    let unit = params.unit.unwrap_or_else(|| load_config().temp_unit);
    let raw_c = unit.to_celsius(params.cap);
    let policy = build_temp_cap_policy(raw_c);

    // Read live temperatures (read-only, no privilege escalation).
    let hw_res = backend.read_status();
    let thermal = hw_res.data.as_ref().map(|d| d.thermal.clone());
    let hw_fans: Vec<FanSnapshot> = hw_res
        .data
        .as_ref()
        .map(|d| d.fans.clone())
        .unwrap_or_default();

    let reason: String = params
        .reason
        .unwrap_or_else(|| format!("cap <= {}°C", policy.target_cap_c))
        .chars()
        .take(160)
        .collect();

    let previous_lease = with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        prune_leases(&mut state, now);
        let prev = state.leases.get(&lease_id).cloned();

        let is_same_cap_renewal = prev.as_ref().is_some_and(|p| {
            (p.kind == "cap" || p.kind == "temp") && p.cap_c == Some(policy.target_cap_c)
        });

        let (desired_pct, smooth_state) = if is_same_cap_renewal {
            let p = prev.as_ref().expect("checked");
            (p.current_percent.unwrap_or(0), p.smooth_state.clone())
        } else if let Some(ref th) = thermal {
            if !is_cooled_below_threshold(th, &policy.thermal_auto) {
                let eval_opts = SmoothStepOptions {
                    start_max_percent: 100,
                    fans: &hw_fans,
                    ..SmoothStepOptions::default()
                };
                let eval_res = advance_smooth_thermal_state(
                    None,
                    Some(th),
                    &policy.thermal_auto,
                    now,
                    &eval_opts,
                );
                (eval_res.next_percent, Some(eval_res.state))
            } else {
                (
                    0,
                    Some(SmoothThermalState {
                        ema_cpu_c: th.cpu_temp_c,
                        ema_gpu_c: th.gpu_temp_c,
                        current_percent: 0,
                        last_change_at: None,
                        up_candidate_since: None,
                        off_candidate_since: None,
                        saw_cool_sample: true,
                    }),
                )
            }
        } else {
            (0, None)
        };

        let target = normalize_duty_target(desired_pct);
        let entry = LeaseEntry {
            id: lease_id.clone(),
            kind: "cap".to_string(),
            cap_c: Some(policy.target_cap_c),
            thermal_auto: Some(policy.thermal_auto.clone()),
            current_percent: Some(desired_pct),
            smooth_state,
            target,
            reason,
            owner_pid: params.owner_pid,
            cooldown: false,
            created_at: prev.as_ref().map(|p| p.created_at).unwrap_or(now),
            updated_at: now,
            expires_at: now + (ttl_sec as i64) * 1000,
        };
        state.leases.insert(lease_id.clone(), entry);
        save_state(&state, &options.state_file)?;
        Ok(prev)
    })?;

    let mut reconcile_opts = options.clone();
    reconcile_opts.now_ms = Some(now);
    let reconciled = reconcile_state(backend, &reconcile_opts)?;

    if !reconciled.ok {
        let rolled_back = with_state_lock(&options.state_file, 2000, || {
            let mut rollback = load_state(&options.state_file);
            if let Some(prev) = previous_lease {
                rollback.leases.insert(lease_id.clone(), prev);
            } else {
                rollback.leases.remove(&lease_id);
            }
            save_state(&rollback, &options.state_file)?;
            Ok(format_leases(&rollback.leases, now))
        })?;
        return Ok(TempCapResponse {
            ok: false,
            cap_c: policy.target_cap_c,
            unit,
            policy,
            thermal,
            target: reconciled.target,
            active_leases: rolled_back,
            pruned: reconciled.pruned,
            hardware: reconciled.hardware,
            backend: reconciled.backend,
            lease_id,
            ttl_sec,
        });
    }

    Ok(TempCapResponse {
        ok: true,
        cap_c: policy.target_cap_c,
        unit,
        policy,
        thermal,
        target: reconciled.target,
        active_leases: reconciled.active_leases,
        pruned: reconciled.pruned,
        hardware: reconciled.hardware,
        backend: reconciled.backend,
        lease_id,
        ttl_sec,
    })
}

pub fn evaluate_temp_leases(
    thermal: &ThermalSummary,
    fans: &[FanSnapshot],
    options: &LeaseOptions,
    alpha: Option<f64>,
) -> Result<EvalTempLeasesResult> {
    let now = options.now_ms.unwrap_or_else(now_ms);
    let ema_alpha = alpha.unwrap_or(0.35);

    with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        prune_leases(&mut state, now);
        let mut changed = false;
        let mut state_mutated = false;
        let mut has_temp_leases = false;

        for lease in state.leases.values_mut() {
            if (lease.kind != "cap" && lease.kind != "temp") || lease.cooldown {
                continue;
            }
            let Some(ref thermal_auto) = lease.thermal_auto else {
                continue;
            };
            has_temp_leases = true;
            let prev_pct = lease.current_percent.unwrap_or(0);
            let desired: u8;

            if is_cooled_below_threshold(thermal, thermal_auto) {
                desired = 0;
                lease.smooth_state = Some(SmoothThermalState {
                    ema_cpu_c: thermal.cpu_temp_c,
                    ema_gpu_c: thermal.gpu_temp_c,
                    current_percent: 0,
                    last_change_at: Some(now),
                    up_candidate_since: None,
                    off_candidate_since: None,
                    saw_cool_sample: true,
                });
                state_mutated = true;
            } else {
                let fallback_prev = SmoothThermalState {
                    current_percent: prev_pct,
                    ..SmoothThermalState::default()
                };
                let prev_ref = lease.smooth_state.as_ref().unwrap_or(&fallback_prev);
                let step_opts = SmoothStepOptions {
                    alpha: ema_alpha,
                    fans,
                    ..SmoothStepOptions::default()
                };
                let res = advance_smooth_thermal_state(
                    Some(prev_ref),
                    Some(thermal),
                    thermal_auto,
                    now,
                    &step_opts,
                );
                desired = res.next_percent;
                lease.smooth_state = Some(res.state);
                state_mutated = true;
            }

            if desired != prev_pct {
                lease.current_percent = Some(desired);
                lease.target = normalize_duty_target(desired);
                lease.updated_at = now;
                changed = true;
            }
        }

        if changed || state_mutated {
            save_state(&state, &options.state_file)?;
        }
        Ok(EvalTempLeasesResult {
            changed,
            has_temp_leases,
        })
    })
}

pub fn release_fan(
    params: ReleaseFanParams,
    backend: &dyn FanBackend,
    options: &LeaseOptions,
) -> Result<ReleaseResponse> {
    let now = options.now_ms.unwrap_or_else(now_ms);
    let cooldown_sec = clamp_u64(
        params.cooldown_sec.unwrap_or(DEFAULT_COOLDOWN_SEC) as f64,
        0,
        MAX_COOLDOWN_SEC,
        DEFAULT_COOLDOWN_SEC,
    );

    let lease_id = params
        .lease_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_owner_pid = params.owner_pid.is_some_and(|p| p > 0);

    if lease_id.is_none() && !has_owner_pid && !params.all {
        return Err(ThermocapError::InvalidInput(
            "release_fan requires lease_id, owner_pid, or all=true".to_string(),
        ));
    }

    let released = with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        prune_leases(&mut state, now);

        let ids_to_release: Vec<String> = if let Some(ref id) = lease_id {
            if state.leases.contains_key(id) {
                vec![id.clone()]
            } else {
                Vec::new()
            }
        } else if has_owner_pid {
            let pid = params.owner_pid.unwrap();
            state
                .leases
                .iter()
                .filter(|(_, l)| l.owner_pid == Some(pid))
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            state.leases.keys().cloned().collect()
        };

        let mut list = Vec::new();
        for id in ids_to_release {
            if let Some(existing) = state.leases.get(&id).cloned() {
                if cooldown_sec > 0 && !existing.cooldown {
                    let mut updated = existing;
                    updated.cooldown = true;
                    updated.owner_pid = None;
                    updated.reason = if updated.reason.is_empty() {
                        "cooldown".to_string()
                    } else {
                        format!("{} (cooldown)", updated.reason)
                    };
                    updated.updated_at = now;
                    updated.expires_at = updated.expires_at.min(now + (cooldown_sec as i64) * 1000);
                    state.leases.insert(id.clone(), updated);
                    list.push(ReleasedEntry {
                        id,
                        action: "cooldown".to_string(),
                        cooldown_sec: Some(cooldown_sec),
                    });
                } else {
                    state.leases.remove(&id);
                    list.push(ReleasedEntry {
                        id,
                        action: "removed".to_string(),
                        cooldown_sec: None,
                    });
                }
            }
        }

        save_state(&state, &options.state_file)?;
        Ok(list)
    })?;

    let mut reconcile_opts = options.clone();
    reconcile_opts.now_ms = Some(now);
    let reconciled = reconcile_state(backend, &reconcile_opts)?;

    Ok(ReleaseResponse {
        ok: reconciled.ok,
        target: reconciled.target,
        active_leases: reconciled.active_leases,
        pruned: reconciled.pruned,
        hardware: reconciled.hardware,
        backend: reconciled.backend,
        released,
    })
}

pub fn force_auto(backend: &dyn FanBackend, options: &LeaseOptions) -> Result<ForceAutoResponse> {
    let now = options.now_ms.unwrap_or_else(now_ms);

    let cleared_count = with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        let count = state.leases.len();
        state.leases.clear();
        state.watchdog_pid = None;
        save_state(&state, &options.state_file)?;
        Ok(count)
    })?;

    let backend_res = backend.set_auto();

    with_state_lock(&options.state_file, 2000, || {
        if backend_res.ok {
            let mut fresh = load_state(&options.state_file);
            if fresh.leases.is_empty() {
                fresh.last_applied = Some(LastApplied {
                    label: "auto".to_string(),
                    args: vec!["auto".to_string()],
                    applied_at: now,
                });
                save_state(&fresh, &options.state_file)?;
            }
        }
        Ok(())
    })?;

    Ok(ForceAutoResponse {
        ok: backend_res.ok,
        cleared_count,
        target: normalize_duty_target(0),
        active_leases: Vec::new(),
        hardware: backend_res.data.clone(),
        backend: backend_res,
    })
}

pub fn get_lease_snapshot(options: &LeaseOptions) -> Result<LeaseSnapshot> {
    let now = options.now_ms.unwrap_or_else(now_ms);
    with_state_lock(&options.state_file, 2000, || {
        let mut state = load_state(&options.state_file);
        let pruned = prune_leases(&mut state, now);
        if !pruned.is_empty() {
            save_state(&state, &options.state_file)?;
        }
        let winner = select_winning_target(&state.leases);
        Ok(LeaseSnapshot {
            effective_target: winner.label,
            active_leases: format_leases(&state.leases, now),
        })
    })
}

fn is_helper_outdated(
    backend_id: &str,
    helper_version: Option<&str>,
    sensors_readable: bool,
) -> bool {
    backend_id == "darwin-smc" && sensors_readable && helper_version != Some(HELPER_VERSION)
}

pub fn get_status(
    backend: &dyn FanBackend,
    options: &LeaseOptions,
    installed_helper_version: Option<String>,
) -> Result<StatusResponse> {
    let snapshot = get_lease_snapshot(options)?;
    let res = backend.read_status();

    let reported_helper_ver = installed_helper_version.or_else(|| {
        if crate::smc::fan::is_root() || env::var("THERMOCAP_NO_SUDO").ok().as_deref() == Some("1")
        {
            res.data.as_ref().map(|d| d.helper_version.clone())
        } else {
            None
        }
    });
    let helper_outdated = is_helper_outdated(
        backend.id(),
        reported_helper_ver.as_deref(),
        res.ok && reported_helper_ver.is_some(),
    );

    Ok(StatusResponse {
        ok: res.ok,
        version: PACKAGE_VERSION.to_string(),
        helper_version: reported_helper_ver,
        expected_helper_version: if backend.id() == "darwin-smc" {
            Some(HELPER_VERSION.to_string())
        } else {
            None
        },
        helper_outdated,
        backend_id: backend.id().to_string(),
        backend_bin: res.bin.or_else(|| backend.binary_path()),
        effective_target: snapshot.effective_target,
        active_leases: snapshot.active_leases,
        fans: res
            .data
            .as_ref()
            .map(|d| d.fans.clone())
            .unwrap_or_default(),
        ftst: res.data.as_ref().and_then(|d| d.ftst),
        thermal: res.data.as_ref().map(|d| d.thermal.clone()),
        error: if res.ok { None } else { Some(res.stderr) },
        hint: if res.ok { None } else { res.hint },
    })
}

pub fn run_doctor(backend: &dyn FanBackend, options: &LeaseOptions) -> DoctorResponse {
    let diag = backend.doctor();
    let helper_outdated = is_helper_outdated(
        &diag.backend_id,
        diag.helper_version.as_deref(),
        diag.sensors_readable && diag.helper_version.is_some(),
    );

    let hint = if helper_outdated {
        format!(
            "Privileged helper thermocap-smc is outdated (found {}, expected {}). Run: sudo thcap setup",
            diag.helper_version.as_deref().unwrap_or("unknown"),
            HELPER_VERSION
        )
    } else {
        diag.hint
    };

    DoctorResponse {
        ok: diag.ok,
        version: PACKAGE_VERSION.to_string(),
        helper_version: diag.helper_version,
        expected_helper_version: if diag.backend_id == "darwin-smc" {
            Some(HELPER_VERSION.to_string())
        } else {
            None
        },
        helper_outdated,
        platform: env::consts::OS.to_string(),
        arch: env::consts::ARCH.to_string(),
        backend_id: diag.backend_id,
        backend_bin: diag.backend_bin.or_else(|| backend.binary_path()),
        sensors_readable: diag.sensors_readable,
        write_ready: diag.write_ready,
        write_note: diag.write_note,
        fans: diag.fans,
        thermal: diag.thermal,
        config_file: resolve_config_file().display().to_string(),
        state_file: options.state_file.display().to_string(),
        error: diag.error,
        hint,
    }
}
