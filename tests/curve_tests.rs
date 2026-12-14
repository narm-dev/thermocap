use thermocap::config::build_temp_cap_policy;
use thermocap::curve::{
    advance_smooth_thermal_state, evaluate_thermal_target, get_hardware_auto_percent,
    is_cooled_below_threshold, SmoothStepOptions, SmoothThermalState,
};
use thermocap::smc::fan::FanSnapshot;
use thermocap::smc::sensors::ThermalSummary;

fn thermal(cpu: f64, gpu: f64) -> ThermalSummary {
    ThermalSummary {
        cpu_temp_c: Some(cpu),
        cpu_peak_c: Some(cpu + 3.0),
        gpu_temp_c: Some(gpu),
        gpu_peak_c: Some(gpu + 2.0),
        ..Default::default()
    }
}

#[test]
fn linear_curve_matches_cap_minus_6_minus_3_and_cap() {
    let policy = build_temp_cap_policy(80.0);
    let ta = &policy.thermal_auto;

    // Below T-6 (74°C) while idle => 0%
    assert_eq!(evaluate_thermal_target(&thermal(73.9, 50.0), ta, 0), 0);
    // T-6 (74°C) => 15%
    assert_eq!(evaluate_thermal_target(&thermal(74.0, 50.0), ta, 0), 15);
    // Midpoint between 74°C (15%) and 77°C (45%): 75.5°C => 30%
    assert_eq!(evaluate_thermal_target(&thermal(75.5, 50.0), ta, 0), 30);
    // T-3 (77°C) => 45%
    assert_eq!(evaluate_thermal_target(&thermal(77.0, 50.0), ta, 0), 45);
    // Cap (80°C) => 100%
    assert_eq!(evaluate_thermal_target(&thermal(80.0, 50.0), ta, 0), 100);
}

#[test]
fn downward_deadband_suppresses_small_sensor_wobbles() {
    let policy = build_temp_cap_policy(80.0);
    let ta = &policy.thermal_auto;

    // Currently at 45% (77°C). Small dip to 76.4°C is damped by +1°C deadband -> 77.4°C -> stays 45%.
    assert_eq!(evaluate_thermal_target(&thermal(76.4, 50.0), ta, 45), 45);
    // Larger drop to 75.0°C (+1°C deadband = 76.0°C -> 35%) steps down smoothly.
    assert_eq!(evaluate_thermal_target(&thermal(75.0, 50.0), ta, 45), 35);
    // Below T-6 (74°C) but above T-6-hysteresis (69°C): stays at floor 15%.
    assert_eq!(evaluate_thermal_target(&thermal(70.0, 50.0), ta, 15), 15);
    // Below T-6-hysteresis (68.9°C): drops to 0%.
    assert_eq!(evaluate_thermal_target(&thermal(68.9, 50.0), ta, 15), 0);
}

#[test]
fn start_debounce_and_15s_off_hold_work_as_designed() {
    let policy = build_temp_cap_policy(80.0);
    let ta = &policy.thermal_auto;
    let opts = SmoothStepOptions {
        alpha: 1.0, // disable EMA lag for deterministic timing check
        ..SmoothStepOptions::default()
    };

    // t=0: cool sample establishes saw_cool_sample
    let r0 = advance_smooth_thermal_state(None, Some(&thermal(60.0, 50.0)), ta, 0, &opts);
    assert_eq!(r0.next_percent, 0);
    assert!(r0.state.saw_cool_sample);

    // t=1000: jumps to 75°C (desired 25%), debounced (< 3000ms)
    let r1 = advance_smooth_thermal_state(
        Some(&r0.state),
        Some(&thermal(75.0, 50.0)),
        ta,
        1_000,
        &opts,
    );
    assert_eq!(r1.next_percent, 0);
    assert_eq!(r1.state.up_candidate_since, Some(1_000));

    // t=3500: still < 3000ms elapsed (2500ms) -> still 0%
    let r2 = advance_smooth_thermal_state(
        Some(&r1.state),
        Some(&thermal(75.0, 50.0)),
        ta,
        3_500,
        &opts,
    );
    assert_eq!(r2.next_percent, 0);

    // t=4000: 3000ms sustained -> engages at 25%
    let r3 = advance_smooth_thermal_state(
        Some(&r2.state),
        Some(&thermal(75.0, 50.0)),
        ta,
        4_000,
        &opts,
    );
    assert_eq!(r3.next_percent, 25);

    // Cool down to 65°C (below hysteresis -> desired 0%):
    // First glides down to min floor (15%) in -5% / 8s steps:
    let r4 = advance_smooth_thermal_state(
        Some(&r3.state),
        Some(&thermal(65.0, 50.0)),
        ta,
        12_000,
        &opts,
    );
    assert_eq!(r4.next_percent, 20);
    let r5 = advance_smooth_thermal_state(
        Some(&r4.state),
        Some(&thermal(65.0, 50.0)),
        ta,
        20_000,
        &opts,
    );
    assert_eq!(r5.next_percent, 15);

    // At min floor (15%): starts 15s hold
    let r6 = advance_smooth_thermal_state(
        Some(&r5.state),
        Some(&thermal(65.0, 50.0)),
        ta,
        21_000,
        &opts,
    );
    assert_eq!(r6.next_percent, 15);
    assert_eq!(r6.state.off_candidate_since, Some(21_000));

    // After 14s (t=35000): still holding 15%
    let r7 = advance_smooth_thermal_state(
        Some(&r6.state),
        Some(&thermal(65.0, 50.0)),
        ta,
        35_000,
        &opts,
    );
    assert_eq!(r7.next_percent, 15);

    // After 15s (t=36000): releases to OS auto (0%)
    let r8 = advance_smooth_thermal_state(
        Some(&r7.state),
        Some(&thermal(65.0, 50.0)),
        ta,
        36_000,
        &opts,
    );
    assert_eq!(r8.next_percent, 0);
}

#[test]
fn os_auto_floor_guard_prevents_slowing_down_macos_auto_fans() {
    let policy = build_temp_cap_policy(80.0);
    let ta = &policy.thermal_auto;

    let fans = vec![FanSnapshot {
        index: 0,
        current_rpm: 3040,
        target_rpm: 3040,
        min_rpm: 1200,
        max_rpm: 5800,
        percent: 40,
        mode: 0,
        mode_name: "auto".into(),
    }];
    assert_eq!(get_hardware_auto_percent(&fans), 40);

    let opts = SmoothStepOptions {
        alpha: 1.0,
        fans: &fans,
        ..SmoothStepOptions::default()
    };

    // At 75°C desired is 25%, which is <= OS auto 40% -> do NOT override OS auto!
    let r = advance_smooth_thermal_state(None, Some(&thermal(75.0, 50.0)), ta, 1_000, &opts);
    assert_eq!(r.next_percent, 0);

    // At 78°C desired is 65% > OS auto 40% -> take over, capped at max(30, 40+10) = 50%
    let r2 = advance_smooth_thermal_state(None, Some(&thermal(78.0, 50.0)), ta, 2_000, &opts);
    assert_eq!(r2.next_percent, 50);
}

#[test]
fn auto_revert_below_threshold_check() {
    let policy = build_temp_cap_policy(80.0);
    assert!(is_cooled_below_threshold(
        &thermal(45.0, 42.0),
        &policy.thermal_auto
    ));
    assert!(!is_cooled_below_threshold(
        &thermal(52.0, 42.0),
        &policy.thermal_auto
    ));
    let _ = SmoothThermalState::default();
}
