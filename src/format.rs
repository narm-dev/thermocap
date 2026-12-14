use crate::config::format_temp;
use crate::lease::{DoctorResponse, ForceAutoResponse, StatusResponse, TempCapResponse};
use crate::smc::fan::SmcStatusReport;
use crate::smc::sensors::ThermalSummary;

pub fn format_smc_report_human(report: &SmcStatusReport) -> String {
    let mut lines = Vec::new();
    if let Some(ftst) = report.ftst {
        lines.push(format!("FNum: {} | Ftst: {}", report.fan_count, ftst));
    } else {
        lines.push(format!("FNum: {}", report.fan_count));
    }
    for f in &report.fans {
        lines.push(format!(
            "Fan {}: current {} RPM ({}%), target {} RPM, min {}, max {} ({})",
            f.index, f.current_rpm, f.percent, f.target_rpm, f.min_rpm, f.max_rpm, f.mode_name
        ));
    }
    let thermal_line = format_thermal_inline(&report.thermal);
    if !thermal_line.is_empty() {
        lines.push(format!("Thermal: {thermal_line}"));
    }
    if let Some(ref note) = report.safety_note {
        lines.push(format!("Safety: {note}"));
    }
    lines.join("\n")
}

pub fn format_thermal_inline(t: &ThermalSummary) -> String {
    let mut parts = Vec::new();
    if let Some(cpu) = t.cpu_temp_c {
        if let Some(peak) = t.cpu_peak_c {
            parts.push(format!("CPU {cpu:.1}°C peak {peak:.1}°C"));
        } else {
            parts.push(format!("CPU {cpu:.1}°C"));
        }
    }
    if let Some(gpu) = t.gpu_temp_c {
        if let Some(peak) = t.gpu_peak_c {
            parts.push(format!("GPU {gpu:.1}°C peak {peak:.1}°C"));
        } else {
            parts.push(format!("GPU {gpu:.1}°C"));
        }
    }
    if let Some(soc) = t.soc_temp_c {
        parts.push(format!("SoC {soc:.1}°C"));
    }
    if let Some(ssd) = t.ssd_temp_c {
        parts.push(format!("SSD {ssd:.1}°C"));
    }
    parts.join(" | ")
}

pub fn format_sensors_human(t: &ThermalSummary) -> String {
    let mut lines = Vec::new();
    if let Some(v) = t.cpu_temp_c {
        lines.push(format!(
            "CPU: {v:.1} C (peak {:.1} C)",
            t.cpu_peak_c.unwrap_or(v)
        ));
    }
    if let Some(v) = t.gpu_temp_c {
        lines.push(format!(
            "GPU: {v:.1} C (peak {:.1} C)",
            t.gpu_peak_c.unwrap_or(v)
        ));
    }
    if let Some(v) = t.soc_temp_c {
        lines.push(format!("SoC: {v:.1} C"));
    }
    if let Some(v) = t.ssd_temp_c {
        lines.push(format!("SSD: {v:.1} C"));
    }
    if let Some(v) = t.battery_temp_c {
        lines.push(format!("Battery: {v:.1} C"));
    }
    lines.join("\n")
}

pub fn format_status_human(res: &StatusResponse) -> String {
    let mut lines = Vec::new();
    if !res.ok {
        lines.push(format!(
            "[thermocap] Error: {}",
            res.error
                .as_deref()
                .unwrap_or("hardware backend unavailable")
        ));
        if let Some(ref hint) = res.hint {
            lines.push(format!("Hint: {hint}"));
        }
    } else {
        let hw_tag = if let Some(ftst) = res.ftst {
            format!(" (Ftst={ftst})")
        } else {
            format!(" ({})", res.backend_id)
        };
        let smc_tag = res
            .helper_version
            .as_deref()
            .map(|v| format!(" | smc {v}"))
            .unwrap_or_default();
        lines.push(format!(
            "[thermocap v{}{smc_tag}] Target: {}{hw_tag}",
            res.version, res.effective_target
        ));
        if res.helper_outdated {
            lines.push(format!(
                "  Warning: thermocap-smc helper is outdated (expected {}) — run: sudo thcap setup",
                res.expected_helper_version.as_deref().unwrap_or("latest")
            ));
        }
        if res.fans.is_empty() {
            lines.push(
                "  Fans: none detected (fanless device — temperature monitoring only)".to_string(),
            );
        } else {
            for f in &res.fans {
                lines.push(format!(
                    "  Fan {}: {} RPM ({}%), target {} RPM, range {}-{} [{}]",
                    f.index,
                    f.current_rpm,
                    f.percent,
                    f.target_rpm,
                    f.min_rpm,
                    f.max_rpm,
                    f.mode_name
                ));
            }
        }
        if let Some(ref t) = res.thermal {
            let mut parts = Vec::new();
            if let Some(v) = t.cpu_temp_c {
                parts.push(format!("CPU {v:.1}°C"));
            }
            if let Some(v) = t.gpu_temp_c {
                parts.push(format!("GPU {v:.1}°C"));
            }
            if let Some(v) = t.soc_temp_c {
                parts.push(format!("SoC {v:.1}°C"));
            }
            if let Some(v) = t.ssd_temp_c {
                parts.push(format!("SSD {v:.1}°C"));
            }
            if !parts.is_empty() {
                lines.push(format!("Thermal: {}", parts.join(" | ")));
            }
        }
    }

    if res.active_leases.is_empty() {
        lines.push("Active caps: none (OS auto)".to_string());
    } else {
        lines.push(format!("Active caps ({}):", res.active_leases.len()));
        for l in &res.active_leases {
            let tag = if l.cooldown { "cooldown" } else { "active" };
            let reason = if l.reason.is_empty() {
                String::new()
            } else {
                format!(" — {}", l.reason)
            };
            lines.push(format!(
                "  - {} [{}, {}, {}s left]{reason}",
                l.id, l.mode, tag, l.remaining_sec
            ));
        }
    }

    lines.join("\n")
}

pub fn format_temp_cap_human(res: &TempCapResponse) -> String {
    let mut lines = Vec::new();
    if !res.ok {
        lines.push(format!(
            "[thermocap] failed: {}",
            if res.backend.stderr.is_empty() {
                "unknown error"
            } else {
                &res.backend.stderr
            }
        ));
        if let Some(ref hint) = res.backend.hint {
            lines.push(format!("Hint: {hint}"));
        }
        return lines.join("\n");
    }

    let steps: Vec<String> = res
        .policy
        .thermal_auto
        .gpu_steps
        .iter()
        .map(|s| {
            format!(
                "{}→{}%",
                format_temp(Some(s.temp_c), res.unit, 0),
                s.percent
            )
        })
        .collect();
    let revert = format_temp(
        Some(res.policy.thermal_auto.auto_revert_below_c),
        res.unit,
        0,
    );
    lines.push(format!(
        "[thermocap] Keep ≤{} (CPU/GPU): ramps {} | auto-revert ≤{}",
        format_temp(Some(res.cap_c as f64), res.unit, 0),
        steps.join(", "),
        revert
    ));

    let thermal_str = res
        .thermal
        .as_ref()
        .map(|t| {
            format!(
                " | Current: CPU {} · GPU {}",
                format_temp(t.cpu_temp_c, res.unit, 1),
                format_temp(t.gpu_temp_c, res.unit, 1)
            )
        })
        .unwrap_or_default();
    lines.push(format!(
        "Lease: {} (TTL {}s){thermal_str} -> {}",
        res.lease_id, res.ttl_sec, res.target.label
    ));
    lines.join("\n")
}

pub fn format_force_auto_human(res: &ForceAutoResponse) -> String {
    let mut lines = Vec::new();
    if !res.ok {
        lines.push(format!(
            "[thermocap] off failed: {}",
            if res.backend.stderr.is_empty() {
                "unknown error"
            } else {
                &res.backend.stderr
            }
        ));
        if let Some(ref hint) = res.backend.hint {
            lines.push(format!("Hint: {hint}"));
        }
        return lines.join("\n");
    }

    lines.push(format!(
        "[thermocap] off OK -> effective target: {}",
        res.target.label
    ));
    if let Some(ref hw) = res.hardware {
        if !hw.fans.is_empty() {
            let f_text: Vec<String> = hw
                .fans
                .iter()
                .map(|f| {
                    format!(
                        "Fan{}={}->{}rpm({})",
                        f.index, f.current_rpm, f.target_rpm, f.mode_name
                    )
                })
                .collect();
            lines.push(format!("Hardware: {}", f_text.join(", ")));
        }
    }
    lines.push("Active caps: none (OS auto)".to_string());
    lines.join("\n")
}

pub fn format_doctor_human(r: &DoctorResponse) -> String {
    let helper_status = if r.backend_id == "darwin-smc" {
        if r.helper_outdated {
            format!(
                "{} (OUTDATED — expected {}; run: sudo thcap setup)",
                r.helper_version.as_deref().unwrap_or("unknown"),
                r.expected_helper_version.as_deref().unwrap_or("latest")
            )
        } else if let Some(ref ver) = r.helper_version {
            format!("{ver} (up to date)")
        } else {
            "not installed (run: sudo thcap setup)".to_string()
        }
    } else {
        "n/a".to_string()
    };

    let backend_bin = r
        .backend_bin
        .as_deref()
        .map(|b| format!(" ({b})"))
        .unwrap_or_default();

    let mut lines = vec![
        format!("Version: thermocap {}", r.version),
        format!("Helper version: {helper_status}"),
        format!("Platform: {}/{}", r.platform, r.arch),
        format!("Backend: {}{backend_bin}", r.backend_id),
        format!(
            "Sensors readable: {}",
            if r.sensors_readable { "YES" } else { "NO" }
        ),
        format!(
            "Fan write ready: {} ({})",
            if r.write_ready { "YES" } else { "NO" },
            r.write_note
        ),
        format!("Config file: {}", r.config_file),
        format!("State file: {}", r.state_file),
    ];

    if !r.fans.is_empty() {
        let f_text: Vec<String> = r
            .fans
            .iter()
            .map(|f| {
                format!(
                    "Fan{} {}rpm ({}-{})",
                    f.index, f.current_rpm, f.min_rpm, f.max_rpm
                )
            })
            .collect();
        lines.push(format!("Fans: {}", f_text.join(", ")));
    } else if r.sensors_readable {
        lines
            .push("Fans: none detected (fanless device — temperature monitoring only)".to_string());
    }

    if let Some(ref t) = r.thermal {
        let cpu = t
            .cpu_temp_c
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "?".to_string());
        let gpu = t
            .gpu_temp_c
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "?".to_string());
        lines.push(format!("Thermal: CPU {cpu}°C | GPU {gpu}°C"));
    }
    if let Some(ref err) = r.error {
        lines.push(format!("Error: {err}"));
    }
    if !r.hint.is_empty() {
        lines.push(format!("Note: {}", r.hint));
    }
    lines.join("\n")
}
