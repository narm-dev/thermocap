use crate::error::SmcError;
use crate::smc::sensors::{read_thermal_summary, ThermalSummary};
use crate::smc::SmcClient;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FanSnapshot {
    pub index: usize,
    pub current_rpm: i32,
    pub target_rpm: i32,
    pub min_rpm: i32,
    pub max_rpm: i32,
    pub percent: u8,
    pub mode: i32,
    pub mode_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmcStatusReport {
    pub ok: bool,
    pub helper_version: String,
    pub action: String,
    pub fan_count: usize,
    pub ftst: Option<i32>,
    pub fans: Vec<FanSnapshot>,
    pub thermal: ThermalSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_floor_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThermalSafetyFloor {
    pub min_percent: u8,
    pub reason: Option<String>,
}

pub fn mode_name(mode: i32) -> String {
    match mode {
        0 => "auto".to_string(),
        1 => "manual".to_string(),
        3 => "system".to_string(),
        other => format!("mode({other})"),
    }
}

pub fn compute_percent(rpm: i32, min_rpm: i32, max_rpm: i32) -> u8 {
    if rpm <= 0 || max_rpm <= min_rpm {
        return 0;
    }
    let pct = ((rpm - min_rpm) as f64 / (max_rpm - min_rpm) as f64) * 100.0;
    (pct.round() as i32).clamp(0, 100) as u8
}

/// Hardware-level thermal safety floor (80°C -> min 70%, 90°C avg / 98°C peak -> forced 100%).
pub fn compute_thermal_safety_floor(thermal: &ThermalSummary) -> ThermalSafetyFloor {
    let avg_hot = thermal
        .cpu_temp_c
        .unwrap_or(0.0)
        .max(thermal.gpu_temp_c.unwrap_or(0.0));
    let peak_hot = thermal
        .cpu_peak_c
        .unwrap_or(0.0)
        .max(thermal.gpu_peak_c.unwrap_or(0.0));

    if avg_hot >= 90.0 || peak_hot >= 98.0 {
        return ThermalSafetyFloor {
            min_percent: 100,
            reason: Some(format!(
                "Thermal safety override: avg {avg_hot:.1}°C / peak {peak_hot:.1}°C >= emergency limit -> forced 100%"
            )),
        };
    }
    if avg_hot >= 80.0 {
        return ThermalSafetyFloor {
            min_percent: 70,
            reason: Some(format!(
                "Thermal safety floor: {avg_hot:.1}°C >= 80°C -> minimum 70%"
            )),
        };
    }
    ThermalSafetyFloor {
        min_percent: 0,
        reason: None,
    }
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn require_root() -> Result<(), SmcError> {
    if !is_root() {
        return Err(SmcError::RootRequired);
    }
    Ok(())
}

pub fn read_fans(smc: &SmcClient) -> Result<(usize, Option<i32>, Vec<FanSnapshot>), SmcError> {
    let fnum_val = smc.read("FNum")?;
    let fan_count = fnum_val.float_value().unwrap_or(0.0).max(0.0).round() as usize;
    let ftst = smc
        .read("Ftst")
        .ok()
        .and_then(|v| v.float_value())
        .map(|v| v as i32);

    let mut fans = Vec::with_capacity(fan_count);
    for i in 0..fan_count {
        let ac = smc
            .read(&format!("F{i}Ac"))
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(0.0)
            .round() as i32;
        let tg = smc
            .read(&format!("F{i}Tg"))
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(0.0)
            .round() as i32;
        let mn = smc
            .read(&format!("F{i}Mn"))
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(1200.0)
            .round() as i32;
        let mx = smc
            .read(&format!("F{i}Mx"))
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(5800.0)
            .round() as i32;
        let md = smc
            .read(&format!("F{i}Md"))
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(-1.0)
            .round() as i32;

        fans.push(FanSnapshot {
            index: i,
            current_rpm: ac,
            target_rpm: tg,
            min_rpm: mn,
            max_rpm: mx,
            percent: compute_percent(ac, mn, mx),
            mode: md,
            mode_name: mode_name(md),
        });
    }
    Ok((fan_count, ftst, fans))
}

pub fn build_report(
    smc: &SmcClient,
    action: &str,
    safety_floor_percent: Option<u8>,
    safety_note: Option<String>,
) -> Result<SmcStatusReport, SmcError> {
    let (fan_count, ftst, fans) = read_fans(smc)?;
    let thermal = read_thermal_summary(smc);
    Ok(SmcStatusReport {
        ok: true,
        helper_version: HELPER_VERSION.to_string(),
        action: action.to_string(),
        fan_count,
        ftst,
        fans,
        thermal,
        safety_floor_percent,
        safety_note,
    })
}

pub fn unlock_manual_mode(smc: &SmcClient, fan_count: usize) -> Result<(), SmcError> {
    let has_ftst = smc.read_key_info("Ftst").is_ok();
    if has_ftst {
        let cur_ftst = smc
            .read("Ftst")
            .ok()
            .and_then(|v| v.float_value())
            .unwrap_or(0.0) as i32;
        if cur_ftst != 1 {
            smc.write_u8("Ftst", 1)?;
        }
    }

    // On M3/M4 Pro, waking from 0 RPM System Mode (Mode 3) after Ftst=1 can take up to ~10-13s.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let mut all_manual = true;
        for i in 0..fan_count {
            let md_key = format!("F{i}Md");
            let _ = smc.write_u8(&md_key, 1);
            let cur_md = smc
                .read(&md_key)
                .ok()
                .and_then(|v| v.float_value())
                .unwrap_or(-1.0) as i32;
            if cur_md != 1 {
                all_manual = false;
            }
        }
        if all_manual {
            return Ok(());
        }
        if Instant::now() >= deadline {
            if has_ftst {
                let _ = smc.write_u8("Ftst", 0);
            }
            for i in 0..fan_count {
                let _ = smc.write_u8(&format!("F{i}Md"), 0);
            }
            return Err(SmcError::UnlockTimeout(
                "F*Md stayed locked by thermalmonitord after 15s".to_string(),
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

pub fn set_fans_target<F>(
    smc: &SmcClient,
    mut resolver: F,
) -> Result<(Option<u8>, Option<String>), SmcError>
where
    F: FnMut(&FanSnapshot) -> f64,
{
    require_root()?;
    let (fan_count, _, fans) = read_fans(smc)?;
    if fan_count == 0 {
        return Err(SmcError::NoFans);
    }

    let thermal = read_thermal_summary(smc);
    let floor = compute_thermal_safety_floor(&thermal);

    unlock_manual_mode(smc, fan_count)?;

    let mut expected_targets: HashMap<usize, i32> = HashMap::new();
    let mut floor_triggered = false;

    for fan in &fans {
        let desired = resolver(fan);
        let mut target = desired.clamp(fan.min_rpm as f64, fan.max_rpm as f64);
        if floor.min_percent > 0 {
            let span = (fan.max_rpm - fan.min_rpm) as f64;
            let floor_rpm = (fan.min_rpm as f64) + span * (floor.min_percent as f64 / 100.0);
            if target < floor_rpm - 1.0 {
                target = floor_rpm;
                floor_triggered = true;
            }
        }
        if let Err(err) = smc.write_rpm(&format!("F{}Tg", fan.index), target) {
            // Roll back manual mode immediately so fans are never left stuck at a stale low RPM.
            let _ = set_fans_auto(smc);
            return Err(err);
        }
        expected_targets.insert(fan.index, target.round() as i32);
    }

    // Brief confirmation poll (up to 1.2s) so SMC target readback reflects the write.
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline {
        let mut all_confirmed = true;
        for (&idx, &expected) in &expected_targets {
            let tg = smc
                .read(&format!("F{idx}Tg"))
                .ok()
                .and_then(|v| v.float_value())
                .unwrap_or(-1.0)
                .round() as i32;
            if (tg - expected).abs() > 50 {
                all_confirmed = false;
                break;
            }
        }
        if all_confirmed {
            break;
        }
        thread::sleep(Duration::from_millis(120));
    }

    if floor_triggered {
        Ok((Some(floor.min_percent), floor.reason))
    } else {
        Ok((None, None))
    }
}

pub fn set_fans_auto(smc: &SmcClient) -> Result<(), SmcError> {
    require_root()?;
    let (fan_count, _, _) = read_fans(smc)?;
    if fan_count == 0 {
        return Err(SmcError::NoFans);
    }
    let has_ftst = smc.read_key_info("Ftst").is_ok();

    // Clear Ftst first so thermalmonitord can reclaim control cleanly.
    if has_ftst {
        smc.write_u8("Ftst", 0)?;
    }
    for i in 0..fan_count {
        let _ = smc.write_u8(&format!("F{i}Md"), 0);
    }

    // Confirm SMC exited manual mode (up to 2.5s).
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        let ftst_now = if has_ftst {
            smc.read("Ftst")
                .ok()
                .and_then(|v| v.float_value())
                .unwrap_or(0.0) as i32
        } else {
            0
        };
        let mut any_manual = false;
        for i in 0..fan_count {
            let md = smc
                .read(&format!("F{i}Md"))
                .ok()
                .and_then(|v| v.float_value())
                .unwrap_or(0.0) as i32;
            if md == 1 {
                any_manual = true;
            }
        }
        if ftst_now == 0 && !any_manual {
            break;
        }
        if has_ftst && ftst_now != 0 {
            let _ = smc.write_u8("Ftst", 0);
        }
        for i in 0..fan_count {
            let _ = smc.write_u8(&format!("F{i}Md"), 0);
        }
        thread::sleep(Duration::from_millis(200));
    }

    Ok(())
}
