use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const MIN_CAP_C: i32 = 55;
pub const MAX_CAP_C: i32 = 95;
pub const DEFAULT_CAP_C: i32 = 80;
pub const DEFAULT_TTL_SEC: u64 = 600;
pub const MIN_TTL_SEC: u64 = 10;
pub const MAX_TTL_SEC: u64 = 3600;
pub const DEFAULT_COOLDOWN_SEC: u64 = 30;
pub const MAX_COOLDOWN_SEC: u64 = 300;
pub const DEFAULT_HELPER_BIN: &str = "/Library/PrivilegedHelperTools/thermocap-smc";
pub const DEFAULT_SUDOERS_FILE: &str = "/etc/sudoers.d/thermocap-smc";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TempUnit {
    #[default]
    #[serde(rename = "C", alias = "c")]
    C,
    #[serde(rename = "F", alias = "f")]
    F,
}

impl TempUnit {
    pub fn parse_loose(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("f") {
            Self::F
        } else {
            Self::C
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::C => "C",
            Self::F => "F",
        }
    }

    pub fn to_celsius(self, raw: f64) -> f64 {
        match self {
            Self::C => raw,
            Self::F => (raw - 32.0) * 5.0 / 9.0,
        }
    }

    pub fn from_celsius(self, c: f64) -> f64 {
        match self {
            Self::C => c,
            Self::F => (c * 9.0) / 5.0 + 32.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThermalStep {
    pub temp_c: f64,
    pub percent: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThermalAutoConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub smooth: bool,
    #[serde(default = "default_step_percent")]
    pub step_percent: u8,
    #[serde(default = "default_hysteresis_c")]
    pub hysteresis_c: f64,
    #[serde(default = "default_auto_revert")]
    pub auto_revert_below_c: f64,
    #[serde(default)]
    pub gpu_steps: Vec<ThermalStep>,
    #[serde(default)]
    pub cpu_steps: Vec<ThermalStep>,
}

fn default_true() -> bool {
    true
}

fn default_step_percent() -> u8 {
    5
}

fn default_hysteresis_c() -> f64 {
    5.0
}

fn default_auto_revert() -> f64 {
    48.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TempCapPolicy {
    pub auto_hook: bool,
    pub target_cap_c: i32,
    pub thermal_auto: ThermalAutoConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThermocapConfig {
    #[serde(default)]
    pub temp_unit: TempUnit,
    #[serde(default = "default_cap_c")]
    pub default_cap_c: i32,
    #[serde(default = "default_cooldown_sec")]
    pub default_cooldown_sec: u64,
    #[serde(default = "default_ttl_sec")]
    pub default_ttl_sec: u64,
    #[serde(default = "default_thermal_auto")]
    pub thermal_auto: ThermalAutoConfig,
}

fn default_cap_c() -> i32 {
    DEFAULT_CAP_C
}

fn default_cooldown_sec() -> u64 {
    DEFAULT_COOLDOWN_SEC
}

fn default_ttl_sec() -> u64 {
    DEFAULT_TTL_SEC
}

fn default_thermal_auto() -> ThermalAutoConfig {
    build_temp_cap_policy(DEFAULT_CAP_C as f64).thermal_auto
}

impl Default for ThermocapConfig {
    fn default() -> Self {
        Self {
            temp_unit: TempUnit::C,
            default_cap_c: DEFAULT_CAP_C,
            default_cooldown_sec: DEFAULT_COOLDOWN_SEC,
            default_ttl_sec: DEFAULT_TTL_SEC,
            thermal_auto: default_thermal_auto(),
        }
    }
}

pub fn clamp_i32(value: f64, min: i32, max: i32, fallback: i32) -> i32 {
    if !value.is_finite() {
        return fallback;
    }
    (value.round() as i32).clamp(min, max)
}

pub fn clamp_u64(value: f64, min: u64, max: u64, fallback: u64) -> u64 {
    if !value.is_finite() {
        return fallback;
    }
    let rounded = value.round();
    if rounded <= 0.0 {
        return min;
    }
    (rounded as u64).clamp(min, max)
}

/// Build a smooth, quiet fan curve to hold CPU & GPU below `raw_cap_c` (°C).
/// Stays completely silent (OS auto) until `cap - 6°C`, then smoothly glides
/// `15% -> 45% -> 100%` in 5% increments with 5°C hysteresis.
pub fn build_temp_cap_policy(raw_cap_c: f64) -> TempCapPolicy {
    let cap_c = clamp_i32(raw_cap_c, MIN_CAP_C, MAX_CAP_C, DEFAULT_CAP_C);
    let steps = vec![
        ThermalStep {
            temp_c: (cap_c - 6) as f64,
            percent: 15,
        },
        ThermalStep {
            temp_c: (cap_c - 3) as f64,
            percent: 45,
        },
        ThermalStep {
            temp_c: cap_c as f64,
            percent: 100,
        },
    ];
    let auto_revert = (cap_c - 10).min(48) as f64;
    TempCapPolicy {
        auto_hook: true,
        target_cap_c: cap_c,
        thermal_auto: ThermalAutoConfig {
            enabled: true,
            smooth: true,
            step_percent: 5,
            hysteresis_c: 5.0,
            auto_revert_below_c: auto_revert,
            gpu_steps: steps.clone(),
            cpu_steps: steps,
        },
    }
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn default_state_file() -> PathBuf {
    if let Ok(override_path) = env::var("THERMOCAP_STATE_FILE") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Caches")
            .join("thermocap")
            .join("state.json")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let base = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cache"));
        base.join("thermocap").join("state.json")
    }
}

pub fn primary_config_file() -> PathBuf {
    if let Ok(override_path) = env::var("THERMOCAP_CONFIG_FILE") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("thermocap").join("config.json")
}

pub fn legacy_pi_config_file() -> PathBuf {
    home_dir().join(".pi").join("agent").join("thermocap.json")
}

/// Resolve the active config path:
/// 1. `THERMOCAP_CONFIG_FILE` if set
/// 2. `~/.config/thermocap/config.json` if it exists
/// 3. `~/.pi/agent/thermocap.json` fallback if it exists
/// 4. Otherwise `~/.config/thermocap/config.json`
pub fn resolve_config_file() -> PathBuf {
    if let Ok(override_path) = env::var("THERMOCAP_CONFIG_FILE") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    let primary = primary_config_file();
    if primary.exists() {
        return primary;
    }
    let legacy = legacy_pi_config_file();
    if legacy.exists() {
        return legacy;
    }
    primary
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConfigFile {
    temp_unit: Option<String>,
    default_cap_c: Option<f64>,
    default_cooldown_sec: Option<f64>,
    default_ttl_sec: Option<f64>,
    thermal_auto: Option<ThermalAutoConfig>,
}

pub fn load_config_from(path: &Path) -> ThermocapConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return ThermocapConfig::default();
    };
    let Ok(parsed) = serde_json::from_str::<RawConfigFile>(&raw) else {
        return ThermocapConfig::default();
    };

    let mut cfg = ThermocapConfig::default();
    if let Some(u) = parsed.temp_unit {
        cfg.temp_unit = TempUnit::parse_loose(&u);
    }
    if let Some(cap) = parsed.default_cap_c {
        cfg.default_cap_c = clamp_i32(cap, MIN_CAP_C, MAX_CAP_C, DEFAULT_CAP_C);
        cfg.thermal_auto = build_temp_cap_policy(cfg.default_cap_c as f64).thermal_auto;
    }
    if let Some(cd) = parsed.default_cooldown_sec {
        cfg.default_cooldown_sec = clamp_u64(cd, 0, MAX_COOLDOWN_SEC, DEFAULT_COOLDOWN_SEC);
    }
    if let Some(ttl) = parsed.default_ttl_sec {
        cfg.default_ttl_sec = clamp_u64(ttl, MIN_TTL_SEC, MAX_TTL_SEC, DEFAULT_TTL_SEC);
    }
    if let Some(ta) = parsed.thermal_auto {
        cfg.thermal_auto = ta;
    }
    cfg
}

pub fn load_config() -> ThermocapConfig {
    let path = resolve_config_file();
    load_config_from(&path)
}

pub fn format_temp(celsius: Option<f64>, unit: TempUnit, decimals: usize) -> String {
    let Some(c) = celsius else {
        return "--".to_string();
    };
    if !c.is_finite() {
        return "--".to_string();
    }
    let val = unit.from_celsius(c);
    let suffix = match unit {
        TempUnit::C => "°C",
        TempUnit::F => "°F",
    };
    if decimals == 0 {
        format!("{}{}", val.round() as i64, suffix)
    } else {
        format!("{:.prec$}{}", val, suffix, prec = decimals)
    }
}
