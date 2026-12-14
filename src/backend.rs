use crate::config::DEFAULT_HELPER_BIN;
use crate::smc::fan::{
    build_report, is_root, set_fans_auto, set_fans_target, FanSnapshot, SmcStatusReport,
    HELPER_VERSION,
};
use crate::smc::sensors::ThermalSummary;
use crate::smc::SmcClient;
use serde::{Deserialize, Serialize};
use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperVersionPayload {
    helper_version: Option<String>,
}

#[derive(Deserialize)]
struct HelperErrorPayload {
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<SmcStatusReport>,
    pub stderr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl BackendResult {
    pub fn skipped(args: Vec<String>) -> Self {
        Self {
            ok: true,
            skipped: Some(true),
            bin: None,
            args,
            data: None,
            stderr: String::new(),
            hint: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendDoctorInfo {
    pub ok: bool,
    pub backend_id: String,
    pub backend_bin: Option<String>,
    pub helper_version: Option<String>,
    pub sensors_readable: bool,
    pub write_ready: bool,
    pub write_note: String,
    pub fans: Vec<FanSnapshot>,
    pub thermal: Option<ThermalSummary>,
    pub error: Option<String>,
    pub hint: String,
}

pub trait FanBackend {
    fn id(&self) -> &'static str;
    fn binary_path(&self) -> Option<String>;
    fn read_status(&self) -> BackendResult;
    fn set_percent(&self, percent: u8) -> BackendResult;
    fn set_auto(&self) -> BackendResult;
    fn doctor(&self) -> BackendDoctorInfo;
}

pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

pub fn resolve_helper_binary() -> PathBuf {
    if let Ok(override_bin) = env::var("THERMOCAP_BACKEND_BIN") {
        if !override_bin.trim().is_empty() {
            return PathBuf::from(override_bin);
        }
    }
    let candidates = [
        DEFAULT_HELPER_BIN,
        "/usr/local/bin/thermocap-smc",
        "/opt/homebrew/bin/thermocap-smc",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if is_executable(&p) {
            return p;
        }
    }
    PathBuf::from(DEFAULT_HELPER_BIN)
}

pub struct DarwinBackend {
    pub helper_bin: PathBuf,
    pub no_sudo: bool,
}

impl Default for DarwinBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

impl DarwinBackend {
    pub fn new(helper_override: Option<PathBuf>) -> Self {
        let helper_bin = helper_override.unwrap_or_else(resolve_helper_binary);
        let no_sudo = env::var("THERMOCAP_NO_SUDO").ok().as_deref() == Some("1");
        Self {
            helper_bin,
            no_sudo,
        }
    }

    fn should_use_sudo(&self) -> bool {
        !self.no_sudo && !is_root()
    }

    fn read_status_direct(&self) -> BackendResult {
        match SmcClient::open().and_then(|smc| build_report(&smc, "status", None, None)) {
            Ok(report) => BackendResult {
                ok: true,
                skipped: None,
                bin: Some(self.helper_bin.display().to_string()),
                args: vec!["status".to_string()],
                data: Some(report),
                stderr: String::new(),
                hint: None,
            },
            Err(err) => {
                let msg = err.to_string();
                let hint = if msg.contains("AppleSMC") || msg.contains("-536870174") {
                    Some("AppleSMC access blocked (sandbox or missing IOKit access).".to_string())
                } else {
                    None
                };
                BackendResult {
                    ok: false,
                    skipped: None,
                    bin: Some(self.helper_bin.display().to_string()),
                    args: vec!["status".to_string()],
                    data: None,
                    stderr: msg,
                    hint,
                }
            }
        }
    }

    fn write_direct_percent(&self, percent: u8) -> BackendResult {
        let pct = percent.min(100);
        let action = if pct >= 100 { "max" } else { "pct" };
        let args = if pct >= 100 {
            vec!["max".to_string()]
        } else {
            vec!["pct".to_string(), pct.to_string()]
        };

        let res = SmcClient::open().and_then(|smc| {
            let (floor, note) = set_fans_target(&smc, |fan| {
                if pct >= 100 {
                    fan.max_rpm as f64
                } else {
                    let span = (fan.max_rpm - fan.min_rpm) as f64;
                    (fan.min_rpm as f64) + span * (pct as f64 / 100.0)
                }
            })?;
            build_report(&smc, action, floor, note)
        });

        match res {
            Ok(report) => BackendResult {
                ok: true,
                skipped: None,
                bin: None,
                args,
                data: Some(report),
                stderr: String::new(),
                hint: None,
            },
            Err(err) => BackendResult {
                ok: false,
                skipped: None,
                bin: None,
                args,
                data: None,
                stderr: err.to_string(),
                hint: Some("Run: sudo thcap setup".to_string()),
            },
        }
    }

    fn write_direct_auto(&self) -> BackendResult {
        let args = vec!["auto".to_string()];
        let res = SmcClient::open().and_then(|smc| {
            set_fans_auto(&smc)?;
            build_report(&smc, "auto", None, None)
        });

        match res {
            Ok(report) => BackendResult {
                ok: true,
                skipped: None,
                bin: None,
                args,
                data: Some(report),
                stderr: String::new(),
                hint: None,
            },
            Err(err) => BackendResult {
                ok: false,
                skipped: None,
                bin: None,
                args,
                data: None,
                stderr: err.to_string(),
                hint: Some("Run: sudo thcap setup".to_string()),
            },
        }
    }

    fn run_privileged_helper(&self, args: &[&str]) -> BackendResult {
        let bin_str = self.helper_bin.display().to_string();
        if !is_executable(&self.helper_bin) {
            return BackendResult {
                ok: false,
                skipped: None,
                bin: Some(bin_str.clone()),
                args: args.iter().map(|s| s.to_string()).collect(),
                data: None,
                stderr: format!("Privileged helper not found at {bin_str}"),
                hint: Some("Run: sudo thcap setup".to_string()),
            };
        }

        let mut cmd_args: Vec<String> = vec!["-n".to_string(), bin_str.clone()];
        cmd_args.extend(args.iter().map(|s| s.to_string()));
        cmd_args.push("--json".to_string());

        let output = Command::new("/usr/bin/sudo")
            .args(&cmd_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();

        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let parsed_report = serde_json::from_str::<SmcStatusReport>(&stdout).ok();
                if out.status.success() {
                    return BackendResult {
                        ok: true,
                        skipped: None,
                        bin: Some(bin_str),
                        args: cmd_args,
                        data: parsed_report,
                        stderr: String::new(),
                        hint: None,
                    };
                }

                let json_err = serde_json::from_str::<HelperErrorPayload>(&stdout)
                    .ok()
                    .and_then(|v| v.error);
                let err_msg = json_err
                    .or(if !stderr.is_empty() {
                        Some(stderr)
                    } else {
                        None
                    })
                    .unwrap_or_else(|| format!("helper exited with status {}", out.status));

                let lower = err_msg.to_ascii_lowercase();
                let hint = if lower.contains("password is required")
                    || lower.contains("root privileges required")
                    || lower.contains("sudo")
                {
                    Some(format!(
                        "Passwordless sudo for {bin_str} is not configured. Run: sudo thcap setup"
                    ))
                } else {
                    None
                };

                BackendResult {
                    ok: false,
                    skipped: None,
                    bin: Some(bin_str),
                    args: cmd_args,
                    data: parsed_report,
                    stderr: err_msg,
                    hint,
                }
            }
            Err(err) => BackendResult {
                ok: false,
                skipped: None,
                bin: Some(bin_str),
                args: cmd_args,
                data: None,
                stderr: err.to_string(),
                hint: Some("Run: sudo thcap setup".to_string()),
            },
        }
    }

    pub fn probe_helper_version(&self) -> Option<String> {
        if !is_executable(&self.helper_bin) {
            return None;
        }
        if let Ok(out) = Command::new(&self.helper_bin)
            .args(["version", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Some(ver) = serde_json::from_str::<HelperVersionPayload>(stdout.trim())
                    .ok()
                    .and_then(|v| v.helper_version)
                {
                    return Some(ver);
                }
            }
        }
        // Fallback for older installed helpers (e.g. Swift helper without `version` subcommand)
        if let Ok(out) = Command::new(&self.helper_bin)
            .args(["status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Some(ver) = serde_json::from_str::<HelperVersionPayload>(stdout.trim())
                    .ok()
                    .and_then(|v| v.helper_version)
                {
                    return Some(ver);
                }
            }
        }
        Some("legacy".to_string())
    }
}

impl FanBackend for DarwinBackend {
    fn id(&self) -> &'static str {
        "darwin-smc"
    }

    fn binary_path(&self) -> Option<String> {
        Some(self.helper_bin.display().to_string())
    }

    fn read_status(&self) -> BackendResult {
        self.read_status_direct()
    }

    fn set_percent(&self, percent: u8) -> BackendResult {
        let pct = percent.min(100);
        if !self.should_use_sudo() {
            return self.write_direct_percent(pct);
        }
        if pct >= 100 {
            self.run_privileged_helper(&["max"])
        } else {
            let s = pct.to_string();
            self.run_privileged_helper(&["pct", &s])
        }
    }

    fn set_auto(&self) -> BackendResult {
        if !self.should_use_sudo() {
            return self.write_direct_auto();
        }
        self.run_privileged_helper(&["auto"])
    }

    fn doctor(&self) -> BackendDoctorInfo {
        let read_res = self.read_status_direct();
        let bin_str = self.helper_bin.display().to_string();
        let helper_exists = is_executable(&self.helper_bin);
        let helper_version = if helper_exists {
            self.probe_helper_version()
        } else if is_root() {
            Some(HELPER_VERSION.to_string())
        } else {
            None
        };

        let (write_ready, write_note) = if self.no_sudo || is_root() {
            (true, "running as root or THERMOCAP_NO_SUDO=1".to_string())
        } else if !helper_exists {
            (
                false,
                format!("Helper not installed at {bin_str}. Run: sudo thcap setup"),
            )
        } else {
            let check = Command::new("/usr/bin/sudo")
                .args(["-n", "-l", &bin_str])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output();
            match check {
                Ok(out) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if stdout.contains(&bin_str) {
                        (true, "passwordless sudo configured".to_string())
                    } else {
                        (
                            false,
                            "not listed in sudoers. Run: sudo thcap setup".to_string(),
                        )
                    }
                }
                _ => (false, "Not configured. Run: sudo thcap setup".to_string()),
            }
        };

        let is_macos = cfg!(target_os = "macos");
        let ok = is_macos && read_res.ok && write_ready;
        let fans = read_res
            .data
            .as_ref()
            .map(|d| d.fans.clone())
            .unwrap_or_default();
        let thermal = read_res.data.as_ref().map(|d| d.thermal.clone());

        let hint = if read_res.ok && write_ready {
            "Ready! Keep Fan Control disabled inside Stats app (monitoring-only).".to_string()
        } else {
            read_res.hint.unwrap_or_else(|| write_note.clone())
        };

        BackendDoctorInfo {
            ok,
            backend_id: self.id().to_string(),
            backend_bin: Some(bin_str),
            helper_version,
            sensors_readable: read_res.ok,
            write_ready,
            write_note,
            fans,
            thermal,
            error: if read_res.ok {
                None
            } else {
                Some(read_res.stderr)
            },
            hint,
        }
    }
}
