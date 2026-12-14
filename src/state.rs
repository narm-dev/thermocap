use crate::config::ThermalAutoConfig;
use crate::curve::SmoothThermalState;
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DutyTarget {
    pub kind: String,
    pub percent: u8,
    pub score: u32,
    pub label: String,
    pub backend_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastApplied {
    pub label: String,
    pub args: Vec<String>,
    pub applied_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseEntry {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_c: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_auto: Option<ThermalAutoConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smooth_state: Option<SmoothThermalState>,
    pub target: DutyTarget,
    #[serde(default)]
    pub reason: String,
    pub owner_pid: Option<u32>,
    #[serde(default)]
    pub cooldown: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateFile {
    #[serde(default = "default_state_version")]
    pub version: u32,
    #[serde(default)]
    pub watchdog_pid: Option<u32>,
    #[serde(default)]
    pub last_applied: Option<LastApplied>,
    #[serde(default)]
    pub leases: BTreeMap<String, LeaseEntry>,
}

fn default_state_version() -> u32 {
    2
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: 2,
            watchdog_pid: None,
            last_applied: None,
            leases: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrunedLease {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormattedLease {
    pub id: String,
    pub kind: String,
    pub cap_c: Option<i32>,
    pub mode: String,
    pub percent: Option<u8>,
    pub reason: String,
    pub cooldown: bool,
    pub owner_pid: Option<u32>,
    pub remaining_sec: u64,
    pub expires_at: String,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    err.raw_os_error() == Some(libc::EPERM)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    Ok(())
}

pub fn load_state(state_file: &Path) -> StateFile {
    let Ok(raw) = fs::read_to_string(state_file) else {
        return StateFile::default();
    };
    serde_json::from_str::<StateFile>(&raw).unwrap_or_default()
}

pub fn save_state(state: &StateFile, state_file: &Path) -> Result<()> {
    if let Some(parent) = state_file.parent() {
        ensure_private_dir(parent)?;
    }
    let pid = std::process::id();
    let ts = now_ms();
    let tmp_name = format!(
        "{}.{}.{}.tmp",
        state_file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("state.json"),
        pid,
        ts
    );
    let tmp_path = state_file.with_file_name(tmp_name);
    let json = serde_json::to_string_pretty(state)?;

    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, state_file)?;
    Ok(())
}

fn lock_dir_for(state_file: &Path) -> PathBuf {
    let mut os = state_file.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Acquire an atomic mkdir-based lock beside `state_file`, reclaiming stale locks (>5s or dead PID).
pub fn with_state_lock<T, F>(state_file: &Path, timeout_ms: u64, f: F) -> Result<T>
where
    F: FnOnce() -> Result<T>,
{
    if let Some(parent) = state_file.parent() {
        ensure_private_dir(parent)?;
    }
    let lock_dir = lock_dir_for(state_file);
    let pid_file = lock_dir.join("pid");
    let deadline = now_ms() + timeout_ms as i64;
    let mut acquired = false;

    loop {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&lock_dir) {
            Ok(()) => {
                let _ = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&pid_file)
                    .and_then(|mut file| write!(file, "{}", std::process::id()));
                acquired = true;
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let mut stale = false;
                if let Ok(meta) = fs::metadata(&lock_dir) {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = SystemTime::now().duration_since(modified) {
                            if age > Duration::from_secs(5) {
                                stale = true;
                            }
                        }
                    }
                    if !stale {
                        if let Ok(pid_str) = fs::read_to_string(&pid_file) {
                            if let Ok(holder_pid) = pid_str.trim().parse::<u32>() {
                                if holder_pid > 0 && !is_process_alive(holder_pid) {
                                    stale = true;
                                }
                            }
                        }
                    }
                }

                if stale && fs::remove_dir_all(&lock_dir).is_ok() {
                    continue;
                }

                if now_ms() >= deadline {
                    // Best-effort proceed rather than hanging user/watchdog forever.
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(err) => return Err(err.into()),
        }
    }

    struct LockGuard {
        lock_dir: PathBuf,
        acquired: bool,
    }
    impl Drop for LockGuard {
        fn drop(&mut self) {
            if self.acquired {
                let _ = fs::remove_dir_all(&self.lock_dir);
            }
        }
    }

    let _guard = LockGuard { lock_dir, acquired };
    f()
}

pub fn normalize_duty_target(percent: u8) -> DutyTarget {
    let pct = percent.min(100);
    if pct == 0 {
        return DutyTarget {
            kind: "auto".to_string(),
            percent: 0,
            score: 0,
            label: "auto".to_string(),
            backend_args: vec!["auto".to_string()],
        };
    }
    if pct >= 100 {
        return DutyTarget {
            kind: "max".to_string(),
            percent: 100,
            score: 100_000,
            label: "max(100%)".to_string(),
            backend_args: vec!["max".to_string()],
        };
    }
    DutyTarget {
        kind: "pct".to_string(),
        percent: pct,
        score: (pct as u32) * 100,
        label: format!("{pct}%"),
        backend_args: vec!["pct".to_string(), pct.to_string()],
    }
}

pub fn prune_leases(state: &mut StateFile, now: i64) -> Vec<PrunedLease> {
    let mut removed = Vec::new();
    let ids: Vec<String> = state.leases.keys().cloned().collect();
    for id in ids {
        let should_remove = if let Some(lease) = state.leases.get(&id) {
            if lease.expires_at <= now {
                Some("expired")
            } else if !lease.cooldown {
                match lease.owner_pid {
                    Some(pid) if !is_process_alive(pid) => Some("owner_exited"),
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(reason) = should_remove {
            state.leases.remove(&id);
            removed.push(PrunedLease {
                id,
                reason: reason.to_string(),
            });
        }
    }
    removed
}

pub fn select_winning_target(leases: &BTreeMap<String, LeaseEntry>) -> DutyTarget {
    let mut winner: Option<&DutyTarget> = None;
    for lease in leases.values() {
        let candidate = &lease.target;
        match winner {
            None => winner = Some(candidate),
            Some(cur) if candidate.score > cur.score => winner = Some(candidate),
            _ => {}
        }
    }
    winner.cloned().unwrap_or_else(|| normalize_duty_target(0))
}

pub fn format_iso8601_utc(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let millis = epoch_ms.rem_euclid(1000);

    // Civil-from-days algorithm (Howard Hinnant) for zero-dependency UTC ISO-8601 timestamps.
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

pub fn format_leases(leases: &BTreeMap<String, LeaseEntry>, now: i64) -> Vec<FormattedLease> {
    leases
        .iter()
        .map(|(id, lease)| {
            let is_cap = lease.kind == "cap" || lease.kind == "temp";
            let pct = lease.target.percent;
            let mode = if is_cap {
                let cap_c = lease.cap_c.unwrap_or(80);
                if pct > 0 {
                    format!("<={cap_c}°C ({})", lease.target.label)
                } else {
                    format!("<={cap_c}°C (idle)")
                }
            } else {
                lease.target.label.clone()
            };
            let remaining_ms = (lease.expires_at - now).max(0) as u64;
            let remaining_sec = remaining_ms.div_ceil(1000);
            FormattedLease {
                id: id.clone(),
                kind: if is_cap {
                    "cap".to_string()
                } else {
                    "duty".to_string()
                },
                cap_c: if is_cap { lease.cap_c } else { None },
                mode,
                percent: Some(pct),
                reason: lease.reason.clone(),
                cooldown: lease.cooldown,
                owner_pid: lease.owner_pid,
                remaining_sec,
                expires_at: format_iso8601_utc(lease.expires_at),
            }
        })
        .collect()
}

pub fn ensure_permissions_owner_only(path: &Path, mode: u32) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}
