use crate::config::{ThermalAutoConfig, ThermalStep, DEFAULT_CAP_C};
use crate::smc::fan::{FanSnapshot, ThermalSafetyFloor};
use crate::smc::sensors::ThermalSummary;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmoothThermalState {
    pub ema_cpu_c: Option<f64>,
    pub ema_gpu_c: Option<f64>,
    #[serde(default)]
    pub current_percent: u8,
    pub last_change_at: Option<i64>,
    pub up_candidate_since: Option<i64>,
    pub off_candidate_since: Option<i64>,
    #[serde(default)]
    pub saw_cool_sample: bool,
}

#[derive(Debug, Clone)]
pub struct SmoothStepOptions<'a> {
    pub alpha: f64,
    pub up_debounce_ms: i64,
    pub ramp_up_interval_ms: i64,
    pub ramp_down_interval_ms: i64,
    pub off_hold_ms: i64,
    pub ramp_up_max_step: u8,
    pub ramp_down_max_step: u8,
    pub start_max_percent: u8,
    pub auto_fan_percent: Option<u8>,
    pub fans: &'a [FanSnapshot],
}

impl<'a> Default for SmoothStepOptions<'a> {
    fn default() -> Self {
        Self {
            alpha: 0.25,
            up_debounce_ms: 3_000,
            ramp_up_interval_ms: 3_000,
            ramp_down_interval_ms: 8_000,
            off_hold_ms: 15_000,
            ramp_up_max_step: 10,
            ramp_down_max_step: 5,
            start_max_percent: 30,
            auto_fan_percent: None,
            fans: &[],
        }
    }
}

#[derive(Debug, Clone)]
pub struct SmoothStepOutput {
    pub next_percent: u8,
    pub state: SmoothThermalState,
    pub smoothed_thermal: Option<ThermalSummary>,
}

pub fn quantize_percent(raw: f64, step: u8) -> u8 {
    let s = (step.max(1)) as f64;
    let rounded = (raw / s).round() * s;
    (rounded as i32).clamp(0, 100) as u8
}

pub fn interpolate_steps(temp_c: f64, sorted: &[ThermalStep]) -> f64 {
    let first = &sorted[0];
    let last = &sorted[sorted.len() - 1];
    if temp_c <= first.temp_c {
        return first.percent as f64;
    }
    if temp_c >= last.temp_c {
        return last.percent as f64;
    }
    for pair in sorted.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if temp_c >= a.temp_c && temp_c <= b.temp_c {
            let span = b.temp_c - a.temp_c;
            if span <= 0.0 {
                return b.percent as f64;
            }
            let ratio = (temp_c - a.temp_c) / span;
            return (a.percent as f64) + ratio * ((b.percent as f64) - (a.percent as f64));
        }
    }
    last.percent as f64
}

pub fn evaluate_thermal_target(
    thermal: &ThermalSummary,
    thermal_auto: &ThermalAutoConfig,
    current_thermal_percent: u8,
) -> u8 {
    if !thermal_auto.enabled {
        return 0;
    }
    let hyst = thermal_auto.hysteresis_c;
    let use_smooth = thermal_auto.smooth;
    let step_pct = thermal_auto.step_percent.max(1);

    let eval_axis = |temp_opt: Option<f64>, steps: &[ThermalStep]| -> u8 {
        let Some(temp_c) = temp_opt else {
            return 0;
        };
        if !temp_c.is_finite() || steps.is_empty() {
            return 0;
        }
        let mut sorted = steps.to_vec();
        sorted.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));

        if use_smooth && sorted.len() >= 2 {
            let first = &sorted[0];
            if current_thermal_percent == 0 {
                if temp_c < first.temp_c {
                    return 0;
                }
                return quantize_percent(interpolate_steps(temp_c, &sorted), step_pct);
            }
            // Already spinning: stay active until temp cools below (start - hysteresis).
            if temp_c < first.temp_c - hyst {
                return 0;
            }
            if temp_c < first.temp_c {
                return quantize_percent(first.percent as f64, step_pct);
            }

            let direct = quantize_percent(interpolate_steps(temp_c, &sorted), step_pct);
            if direct < current_thermal_percent {
                // 1°C downward deadband suppresses ±0.5°C sensor wobbles without over-cooling.
                let deadband_c = hyst.min(1.0);
                let damped =
                    quantize_percent(interpolate_steps(temp_c + deadband_c, &sorted), step_pct);
                return current_thermal_percent.min(damped);
            }
            return direct;
        }

        // Discrete step mode (when smooth == false).
        let mut desired: u8 = 0;
        for step in &sorted {
            let threshold = if current_thermal_percent >= step.percent {
                step.temp_c - hyst
            } else {
                step.temp_c
            };
            if temp_c >= threshold {
                desired = desired.max(step.percent);
            }
        }
        desired
    };

    let gpu_desired = eval_axis(thermal.gpu_temp_c, &thermal_auto.gpu_steps);
    let cpu_desired = eval_axis(thermal.cpu_temp_c, &thermal_auto.cpu_steps);
    gpu_desired.max(cpu_desired)
}

/// Estimate current OS automatic fan duty percentage (0..100) while fans are under OS `auto`.
/// Returns 0 when fans are already in manual mode or stopped.
pub fn get_hardware_auto_percent(fans: &[FanSnapshot]) -> u8 {
    if fans.is_empty() {
        return 0;
    }
    let any_manual = fans.iter().any(|f| f.mode == 1 || f.mode_name == "manual");
    if any_manual {
        return 0;
    }

    let mut sum: u32 = 0;
    let mut count: u32 = 0;
    for f in fans {
        if f.current_rpm <= 0 {
            continue;
        }
        let pct = if f.percent > 0 {
            f.percent
        } else if f.max_rpm > f.min_rpm && f.current_rpm > f.min_rpm {
            let raw = ((f.current_rpm - f.min_rpm) as f64 / (f.max_rpm - f.min_rpm) as f64) * 100.0;
            (raw.round() as i32).clamp(0, 100) as u8
        } else {
            0
        };
        sum += pct as u32;
        count += 1;
    }

    if count == 0 {
        return 0;
    }
    ((sum as f64 / count as f64).round() as i32).clamp(0, 100) as u8
}

/// Pure smooth thermal state machine:
/// - EMA temperature smoothing (ignores 1-2s micro-spikes)
/// - 3s sustained start debounce when waking from silent idle
/// - OS `auto` floor guard (never overrides OS auto with a slower manual fan speed)
/// - Slew-rate limited ramp-up (+10% / 3s, faster at cap) and gentle ramp-down (-5% / 8s)
/// - 15s cool-down hold before releasing back to OS auto (avoids Apple Silicon Ftst spin-up loops)
pub fn advance_smooth_thermal_state(
    prev_state: Option<&SmoothThermalState>,
    raw_thermal: Option<&ThermalSummary>,
    thermal_auto: &ThermalAutoConfig,
    now_ms: i64,
    options: &SmoothStepOptions<'_>,
) -> SmoothStepOutput {
    let mut state = prev_state.cloned().unwrap_or_default();

    let Some(raw) = raw_thermal else {
        state.current_percent = 0;
        state.up_candidate_since = None;
        state.off_candidate_since = None;
        return SmoothStepOutput {
            next_percent: 0,
            state,
            smoothed_thermal: None,
        };
    };

    if !thermal_auto.enabled {
        state.current_percent = 0;
        state.up_candidate_since = None;
        state.off_candidate_since = None;
        return SmoothStepOutput {
            next_percent: 0,
            state,
            smoothed_thermal: None,
        };
    }

    let raw_cpu = raw.cpu_temp_c.filter(|v| v.is_finite());
    let raw_gpu = raw.gpu_temp_c.filter(|v| v.is_finite());

    if let Some(c) = raw_cpu {
        state.ema_cpu_c = Some(match state.ema_cpu_c {
            None => c,
            Some(prev) => options.alpha * c + (1.0 - options.alpha) * prev,
        });
    }
    if let Some(g) = raw_gpu {
        state.ema_gpu_c = Some(match state.ema_gpu_c {
            None => g,
            Some(prev) => options.alpha * g + (1.0 - options.alpha) * prev,
        });
    }

    let mut smoothed = raw.clone();
    smoothed.cpu_temp_c = state.ema_cpu_c.or(raw_cpu);
    smoothed.gpu_temp_c = state.ema_gpu_c.or(raw_gpu);

    let all_steps_iter = thermal_auto
        .gpu_steps
        .iter()
        .chain(thermal_auto.cpu_steps.iter());

    let cap_c = all_steps_iter
        .clone()
        .map(|s| s.temp_c)
        .reduce(f64::max)
        .unwrap_or(DEFAULT_CAP_C as f64);
    let min_floor_pct = all_steps_iter.map(|s| s.percent).min().unwrap_or(20);

    let raw_max_temp = raw_cpu.unwrap_or(0.0).max(raw_gpu.unwrap_or(0.0));
    let at_cap = raw_max_temp >= cap_c;

    let desired = evaluate_thermal_target(&smoothed, thermal_auto, state.current_percent);
    let cur = state.current_percent;

    // Case 1: Idle and staying idle
    if cur == 0 && desired == 0 {
        state.saw_cool_sample = true;
        state.up_candidate_since = None;
        state.off_candidate_since = None;
        return SmoothStepOutput {
            next_percent: 0,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    // Case 2: Waking up from idle / OS auto (0% -> gentle start, never slower than current OS auto)
    if cur == 0 && desired > 0 {
        let auto_fan_pct = options
            .auto_fan_percent
            .unwrap_or_else(|| get_hardware_auto_percent(options.fans))
            .min(100);

        if auto_fan_pct > 0 && desired <= auto_fan_pct {
            state.up_candidate_since = None;
            state.off_candidate_since = None;
            return SmoothStepOutput {
                next_percent: 0,
                state,
                smoothed_thermal: Some(smoothed),
            };
        }

        state.off_candidate_since = None;
        if state.saw_cool_sample && !at_cap {
            let since = *state.up_candidate_since.get_or_insert(now_ms);
            if now_ms - since < options.up_debounce_ms {
                return SmoothStepOutput {
                    next_percent: 0,
                    state,
                    smoothed_thermal: Some(smoothed),
                };
            }
        }

        let base_init = if at_cap {
            options.start_max_percent.max(50)
        } else {
            options.start_max_percent
        };
        let max_init = if auto_fan_pct > 0 {
            base_init.max(auto_fan_pct.saturating_add(options.ramp_up_max_step))
        } else {
            base_init
        };
        let next = desired.min(max_init);
        state.current_percent = next;
        state.last_change_at = Some(now_ms);
        state.up_candidate_since = None;
        return SmoothStepOutput {
            next_percent: next,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    // Case 3: Already spinning and need MORE cooling
    if desired > cur {
        state.off_candidate_since = None;
        state.up_candidate_since = None;
        let min_interval = if at_cap {
            options.ramp_up_interval_ms.min(1_500)
        } else {
            options.ramp_up_interval_ms
        };
        if let Some(last) = state.last_change_at {
            if now_ms - last < min_interval {
                return SmoothStepOutput {
                    next_percent: cur,
                    state,
                    smoothed_thermal: Some(smoothed),
                };
            }
        }
        let max_step = if at_cap {
            options.ramp_up_max_step.saturating_mul(2).max(20)
        } else {
            options.ramp_up_max_step
        };
        let next = desired.min(cur.saturating_add(max_step));
        if next != cur {
            state.current_percent = next;
            state.last_change_at = Some(now_ms);
        }
        return SmoothStepOutput {
            next_percent: state.current_percent,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    // Case 4: Already spinning and target is steady
    if desired == cur {
        state.off_candidate_since = None;
        state.up_candidate_since = None;
        return SmoothStepOutput {
            next_percent: cur,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    // Case 5: Already spinning and target is LOWER (but > 0) -> dwell 8s, step down gently by -5%
    if desired > 0 && desired < cur {
        state.off_candidate_since = None;
        if let Some(last) = state.last_change_at {
            if now_ms - last < options.ramp_down_interval_ms {
                return SmoothStepOutput {
                    next_percent: cur,
                    state,
                    smoothed_thermal: Some(smoothed),
                };
            }
        }
        let next = desired.max(cur.saturating_sub(options.ramp_down_max_step));
        if next != cur {
            state.current_percent = next;
            state.last_change_at = Some(now_ms);
        }
        return SmoothStepOutput {
            next_percent: state.current_percent,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    // Case 6: Already spinning and target dropped to 0 -> glide down to min floor, then hold 15s
    if cur > min_floor_pct {
        state.off_candidate_since = None;
        if let Some(last) = state.last_change_at {
            if now_ms - last < options.ramp_down_interval_ms {
                return SmoothStepOutput {
                    next_percent: cur,
                    state,
                    smoothed_thermal: Some(smoothed),
                };
            }
        }
        let next = min_floor_pct.max(cur.saturating_sub(options.ramp_down_max_step));
        state.current_percent = next;
        state.last_change_at = Some(now_ms);
        return SmoothStepOutput {
            next_percent: next,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    let off_since = *state.off_candidate_since.get_or_insert(now_ms);
    if now_ms - off_since < options.off_hold_ms {
        return SmoothStepOutput {
            next_percent: cur,
            state,
            smoothed_thermal: Some(smoothed),
        };
    }

    state.current_percent = 0;
    state.last_change_at = Some(now_ms);
    state.off_candidate_since = None;
    state.saw_cool_sample = true;
    SmoothStepOutput {
        next_percent: 0,
        state,
        smoothed_thermal: Some(smoothed),
    }
}

pub fn is_cooled_below_threshold(
    thermal: &ThermalSummary,
    thermal_auto: &ThermalAutoConfig,
) -> bool {
    let threshold = thermal_auto.auto_revert_below_c;
    if !threshold.is_finite() || threshold <= 0.0 {
        return false;
    }
    let temps: Vec<f64> = [thermal.cpu_temp_c, thermal.gpu_temp_c]
        .into_iter()
        .flatten()
        .filter(|v| v.is_finite())
        .collect();
    if temps.is_empty() {
        return false;
    }
    let max_t = temps.into_iter().reduce(f64::max).unwrap_or(f64::INFINITY);
    max_t <= threshold
}

/// Layer-2 runtime emergency safety floor (used by watchdog alongside hardware Layer-1 guard).
pub fn compute_emergency_safety_floor(thermal: &ThermalSummary) -> ThermalSafetyFloor {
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
                "emergency safety override (avg {avg_hot:.1}°C / peak {peak_hot:.1}°C -> 100%)"
            )),
        };
    }
    if avg_hot >= 80.0 {
        return ThermalSafetyFloor {
            min_percent: 70,
            reason: Some(format!(
                "thermal safety floor ({avg_hot:.1}°C >= 80°C -> min 70%)"
            )),
        };
    }
    ThermalSafetyFloor {
        min_percent: 0,
        reason: None,
    }
}
