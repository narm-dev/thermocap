use crate::backend::DarwinBackend;
use crate::config::{default_state_file, load_config, DEFAULT_TTL_SEC};
use crate::format::{
    format_doctor_human, format_force_auto_human, format_sensors_human, format_smc_report_human,
    format_status_human, format_temp_cap_human,
};
use crate::lease::{
    force_auto, get_status, run_doctor, set_temp_cap, LeaseOptions, SetTempCapParams,
    PACKAGE_VERSION,
};
use crate::runner::{is_numeric_cap, is_percent_spec, run_wrapped_command, RunCommandArgs};
use crate::setup::{run_setup, run_uninstall};
use crate::smc::fan::{build_report, set_fans_auto, set_fans_target, HELPER_VERSION};
use crate::smc::sensors::{read_iohid_temperatures, read_thermal_summary};
use crate::smc::SmcClient;
use crate::watchdog::run_watchdog_loop;
use serde::Serialize;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
enum FlagValue {
    Bool(bool),
    Str(String),
}

#[derive(Debug, Default)]
struct ParsedFlags {
    flags: HashMap<String, FlagValue>,
    positionals: Vec<String>,
    passthrough: Option<Vec<String>>,
}

impl ParsedFlags {
    fn has(&self, key: &str) -> bool {
        self.flags.contains_key(key)
    }

    fn bool_flag(&self, key: &str) -> bool {
        match self.flags.get(key) {
            Some(FlagValue::Bool(b)) => *b,
            Some(FlagValue::Str(s)) => !s.is_empty() && s != "false" && s != "0",
            None => false,
        }
    }

    fn str_flag(&self, key: &str) -> Option<&str> {
        match self.flags.get(key) {
            Some(FlagValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn f64_flag(&self, key: &str) -> Option<f64> {
        self.str_flag(key).and_then(|s| s.parse::<f64>().ok())
    }

    fn u32_flag(&self, key: &str) -> Option<u32> {
        self.str_flag(key).and_then(|s| s.parse::<u32>().ok())
    }

    fn u64_flag(&self, key: &str) -> Option<u64> {
        self.str_flag(key).and_then(|s| s.parse::<u64>().ok())
    }
}

fn parse_flags(argv: &[String]) -> ParsedFlags {
    let mut parsed = ParsedFlags::default();
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--" {
            parsed.passthrough = Some(argv[i + 1..].to_vec());
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            if let Some(eq_idx) = rest.find('=') {
                let key = rest[..eq_idx].to_string();
                let val = rest[eq_idx + 1..].to_string();
                parsed.flags.insert(key, FlagValue::Str(val));
            } else {
                let key = rest.to_string();
                let next = argv.get(i + 1);
                if let Some(n) = next {
                    if !n.starts_with("--") {
                        parsed.flags.insert(key, FlagValue::Str(n.clone()));
                        i += 2;
                        continue;
                    }
                }
                parsed.flags.insert(key, FlagValue::Bool(true));
            }
        } else if arg == "-h" {
            parsed
                .flags
                .insert("help".to_string(), FlagValue::Bool(true));
        } else {
            parsed.positionals.push(arg.clone());
        }
        i += 1;
    }
    parsed
}

fn print_json_or_human<T, F>(val: &T, as_json: bool, human: F)
where
    T: Serialize,
    F: FnOnce(&T) -> String,
{
    if as_json {
        match serde_json::to_string_pretty(val) {
            Ok(s) => println!("{s}"),
            Err(_) => println!("{{\"ok\":false,\"error\":\"internal json encoding error\"}}"),
        }
    } else {
        println!("{}", human(val));
    }
}

/// Returns true if this process is invoked as the privileged `thermocap-smc` helper.
/// Uses kernel-verified `current_exe()` canonical path so `argv[0]` spoofing cannot bypass it.
pub fn is_smc_helper_invocation(argv0: Option<&str>) -> bool {
    if let Ok(exe) = env::current_exe().and_then(fs::canonicalize) {
        if exe.file_name().and_then(|n| n.to_str()) == Some("thermocap-smc") {
            return true;
        }
    }
    if let Some(a0) = argv0 {
        if Path::new(a0).file_name().and_then(|n| n.to_str()) == Some("thermocap-smc") {
            return true;
        }
    }
    false
}

fn print_smc_helper_usage() {
    println!(
        "thermocap-smc — Lightweight Apple Silicon SMC fan & thermal helper (thermocap)\n\
         \n\
         Usage:\n\
         \x20 thermocap-smc status [--json]\n\
         \x20 thermocap-smc version [--json]\n\
         \x20 thermocap-smc sensors [--json]\n\
         \x20 thermocap-smc scan                 (enumerate all IOHID & AppleSMC T* keys)\n\
         \x20 thermocap-smc max [--json]         (100% max RPM; requires root)\n\
         \x20 thermocap-smc high [--json]        (75% RPM; requires root)\n\
         \x20 thermocap-smc pct <0-100> [--json] (percentage of min..max RPM; requires root)\n\
         \x20 thermocap-smc set <rpm> [--json]   (fixed RPM clamped to min..max; requires root)\n\
         \x20 thermocap-smc auto [--json]        (return control to macOS; requires root)"
    );
}

#[derive(Serialize)]
struct SmcErrorReport {
    ok: bool,
    error: String,
}

/// Strict SMC-only entrypoint when running as `/Library/PrivilegedHelperTools/thermocap-smc`.
/// Never allows `run`, `setup`, `uninstall`, `_watchdog`, or arbitrary file/env operations.
pub fn run_smc_helper_mode(raw_args: &[String]) -> i32 {
    let as_json = raw_args.iter().any(|a| a == "--json");
    let positional: Vec<&str> = raw_args
        .iter()
        .filter(|a| a.as_str() != "--json")
        .map(|s| s.as_str())
        .collect();
    let cmd = positional.first().copied().unwrap_or("status");

    if matches!(cmd, "-h" | "--help" | "help") {
        print_smc_helper_usage();
        return 0;
    }

    if matches!(cmd, "version" | "--version" | "-v") {
        if as_json {
            println!("{{\"helperVersion\":\"{HELPER_VERSION}\"}}");
        } else {
            println!("{HELPER_VERSION}");
        }
        return 0;
    }

    let result: std::result::Result<i32, crate::error::SmcError> = (|| {
        let smc = SmcClient::open()?;
        match cmd {
            "status" | "probe" => {
                let report = build_report(&smc, "status", None, None)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            "sensors" => {
                let thermal = read_thermal_summary(&smc);
                print_json_or_human(&thermal, as_json, format_sensors_human);
                Ok(0)
            }
            "scan" => {
                println!("=== IOHID Thermal Sensors ===");
                for item in read_iohid_temperatures() {
                    println!("  {:<32} : {:.1}°C", item.name, item.celsius);
                }
                println!("\n=== AppleSMC T* Keys ===");
                for item in smc.enumerate_temperature_keys() {
                    println!(
                        "  {} ({}) : {:.1}°C",
                        item.key, item.data_type, item.celsius
                    );
                }
                Ok(0)
            }
            "max" => {
                let (floor, note) = set_fans_target(&smc, |f| f.max_rpm as f64)?;
                let report = build_report(&smc, "max", floor, note)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            "high" => {
                let (floor, note) = set_fans_target(&smc, |f| {
                    let span = (f.max_rpm - f.min_rpm) as f64;
                    (((f.min_rpm as f64) + span * 0.75) / 100.0).round() * 100.0
                })?;
                let report = build_report(&smc, "high", floor, note)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            "pct" => {
                let Some(raw) = positional.get(1) else {
                    eprintln!("Usage: thermocap-smc pct <0-100> [--json]");
                    return Ok(2);
                };
                let cleaned = raw.replace('%', "");
                let Ok(raw_pct) = cleaned.parse::<f64>() else {
                    eprintln!("Invalid percentage: {raw}");
                    return Ok(2);
                };
                let pct = raw_pct.clamp(0.0, 100.0);
                let (floor, note) = set_fans_target(&smc, |f| {
                    let span = (f.max_rpm - f.min_rpm) as f64;
                    (f.min_rpm as f64) + span * (pct / 100.0)
                })?;
                let report = build_report(&smc, "pct", floor, note)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            "set" => {
                let Some(raw) = positional.get(1) else {
                    eprintln!("Usage: thermocap-smc set <rpm> [--json]");
                    return Ok(2);
                };
                let Ok(rpm) = raw.parse::<f64>() else {
                    eprintln!("Usage: thermocap-smc set <rpm> [--json]");
                    return Ok(2);
                };
                let (floor, note) = set_fans_target(&smc, |_| rpm)?;
                let report = build_report(&smc, "set", floor, note)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            "auto" => {
                set_fans_auto(&smc)?;
                let report = build_report(&smc, "auto", None, None)?;
                print_json_or_human(&report, as_json, format_smc_report_human);
                Ok(0)
            }
            other => {
                eprintln!("Unknown command: {other}");
                print_smc_helper_usage();
                Ok(2)
            }
        }
    })();

    match result {
        Ok(code) => code,
        Err(err) => {
            if as_json {
                let report = SmcErrorReport {
                    ok: false,
                    error: err.to_string(),
                };
                if let Ok(s) = serde_json::to_string(&report) {
                    println!("{s}");
                } else {
                    println!("{{\"ok\":false,\"error\":\"internal encoding error\"}}");
                }
            } else {
                eprintln!("Error: {err}");
            }
            1
        }
    }
}

fn print_help() {
    println!(
        "thcap (thermocap) — Apple Silicon CPU/GPU thermal cap CLI\n\
         \n\
         Usage:\n\
         \x20 thcap <cap> [--ttl <sec>] [--reason <text>] [--owner-pid <pid>] [--json]\n\
         \x20 thcap run [<cap>] [--ttl <sec>] [--cooldown <sec>] [--reason <text>] -- <command...>\n\
         \x20 thcap off [--json]\n\
         \x20 thcap [status] [--json]\n\
         \x20 thcap sensors [--json]\n\
         \x20 thcap scan\n\
         \x20 thcap doctor [--json]\n\
         \x20 thcap version\n\
         \x20 thcap help\n\
         \x20 sudo thcap setup | uninstall\n\
         \n\
         Examples:\n\
         \x20 thcap\n\
         \x20 thcap 80 --ttl 600 --reason \"ollama qwen\"\n\
         \x20 thcap run 80 --cooldown 45 -- ollama run qwen2.5:32b\n\
         \x20 thcap run -- cargo build --release\n\
         \x20 thcap status --json\n\
         \x20 thcap off"
    );
}

pub fn run_cli(argv: &[String]) -> i32 {
    let (subcmd, rest): (String, Vec<String>) = if argv.is_empty() {
        ("status".to_string(), Vec::new())
    } else if argv[0] == "--json" {
        ("status".to_string(), argv.to_vec())
    } else {
        (argv[0].clone(), argv[1..].to_vec())
    };

    if matches!(subcmd.as_str(), "help" | "--help" | "-h") {
        print_help();
        return 0;
    }

    if matches!(subcmd.as_str(), "version" | "--version" | "-v") {
        println!("thermocap {PACKAGE_VERSION}");
        return 0;
    }

    if subcmd == "_watchdog" {
        run_watchdog_loop(default_state_file());
        return 0;
    }

    if matches!(subcmd.as_str(), "setup" | "install") {
        return match run_setup() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("[thermocap] Error: {err}");
                1
            }
        };
    }

    if subcmd == "uninstall" {
        return match run_uninstall() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("[thermocap] Error: {err}");
                1
            }
        };
    }

    let parsed = parse_flags(&rest);
    if parsed.bool_flag("help") {
        print_help();
        return 0;
    }
    let as_json = parsed.bool_flag("json");

    let backend = DarwinBackend::default();
    let lease_opts = LeaseOptions::default();

    let run_result: crate::error::Result<i32> = (|| match subcmd.as_str() {
        "status" => {
            let installed_ver = backend.probe_helper_version();
            let res = get_status(&backend, &lease_opts, installed_ver)?;
            let ok = res.ok;
            print_json_or_human(&res, as_json, format_status_human);
            Ok(if ok { 0 } else { 1 })
        }

        "sensors" => {
            let smc = SmcClient::open()?;
            let thermal = read_thermal_summary(&smc);
            print_json_or_human(&thermal, as_json, format_sensors_human);
            Ok(0)
        }

        "scan" => {
            let smc = SmcClient::open()?;
            println!("=== IOHID Thermal Sensors ===");
            for item in read_iohid_temperatures() {
                println!("  {:<32} : {:.1}°C", item.name, item.celsius);
            }
            println!("\n=== AppleSMC T* Keys ===");
            for item in smc.enumerate_temperature_keys() {
                println!(
                    "  {} ({}) : {:.1}°C",
                    item.key, item.data_type, item.celsius
                );
            }
            Ok(0)
        }

        "doctor" => {
            let res = run_doctor(&backend, &lease_opts);
            let ok = res.ok;
            print_json_or_human(&res, as_json, format_doctor_human);
            Ok(if ok { 0 } else { 1 })
        }

        "off" => {
            let res = force_auto(&backend, &lease_opts)?;
            let ok = res.ok;
            print_json_or_human(&res, as_json, format_force_auto_human);
            Ok(if ok { 0 } else { 1 })
        }

        "run" => {
            if parsed.has("pct") || parsed.has("prewarm") {
                eprintln!(
                    "[thermocap] Error: Percentage fan mode (--pct / --prewarm) is not supported. Use a temperature cap instead: `thcap run 80 -- <command...>`"
                );
                return Ok(2);
            }
            if parsed.has("temp") {
                eprintln!(
                    "[thermocap] Error: --temp is no longer needed. Pass the cap directly: `thcap run 80 -- <command...>`"
                );
                return Ok(2);
            }

            let (cap_arg, cmd_args) = if let Some(ref pass) = parsed.passthrough {
                if parsed.positionals.len() > 1 {
                    eprintln!("Usage: thcap run [<cap>] [options] -- <command...>");
                    return Ok(2);
                }
                (parsed.positionals.first().cloned(), pass.clone())
            } else if parsed.positionals.len() >= 2 && is_numeric_cap(&parsed.positionals[0]) {
                (
                    Some(parsed.positionals[0].clone()),
                    parsed.positionals[1..].to_vec(),
                )
            } else {
                (None, parsed.positionals.clone())
            };

            let code = run_wrapped_command(RunCommandArgs {
                cap_arg,
                cmd_args,
                ttl_sec: parsed.f64_flag("ttl"),
                cooldown_sec: parsed.f64_flag("cooldown"),
                lease_id: parsed.str_flag("lease").map(String::from),
                reason: parsed.str_flag("reason").map(String::from),
            });
            Ok(code)
        }

        other => {
            if is_numeric_cap(other) {
                let cap = other.parse::<f64>().unwrap_or(80.0);
                let unit = load_config().temp_unit;
                let res = set_temp_cap(
                    SetTempCapParams {
                        cap,
                        unit: Some(unit),
                        ttl_sec: Some(parsed.u64_flag("ttl").unwrap_or(DEFAULT_TTL_SEC)),
                        lease_id: parsed.str_flag("lease").map(String::from),
                        reason: parsed.str_flag("reason").map(String::from),
                        owner_pid: parsed.u32_flag("owner-pid"),
                    },
                    &backend,
                    &lease_opts,
                )?;
                let ok = res.ok;
                print_json_or_human(&res, as_json, format_temp_cap_human);
                return Ok(if ok { 0 } else { 1 });
            }

            if other == "auto" {
                eprintln!(
                    "Use 'thcap off' to clear all active caps and return to OS automatic control."
                );
                return Ok(2);
            }
            if other == "release" {
                eprintln!("The 'release' subcommand was removed. Use 'thcap run <cap> -- <command...>' for automatic per-command release, or 'thcap off' to clear all caps.");
                return Ok(2);
            }
            if other == "temp" {
                let hint = parsed
                    .positionals
                    .first()
                    .filter(|s| is_numeric_cap(s))
                    .map(String::as_str)
                    .unwrap_or("80");
                eprintln!("The 'temp' subcommand is no longer needed. Pass the target temperature directly: 'thcap {hint}'.");
                return Ok(2);
            }
            if is_percent_spec(other) {
                eprintln!("Percentage fan control ('{other}') is not supported. Thermocap focuses on temperature caps — use e.g. 'thcap 80'.");
                return Ok(2);
            }

            eprintln!("Unknown subcommand: {other}");
            print_help();
            Ok(2)
        }
    })();

    match run_result {
        Ok(code) => code,
        Err(err) => {
            if as_json {
                let report = SmcErrorReport {
                    ok: false,
                    error: err.to_string(),
                };
                if let Ok(s) = serde_json::to_string_pretty(&report) {
                    println!("{s}");
                } else {
                    println!("{{\"ok\":false,\"error\":\"internal encoding error\"}}");
                }
            } else {
                eprintln!("[thermocap] Error: {err}");
            }
            1
        }
    }
}
