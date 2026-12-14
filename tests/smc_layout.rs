use std::mem::{offset_of, size_of};
use thermocap::smc::fan::{compute_percent, compute_thermal_safety_floor};
use thermocap::smc::ffi::SmcParamStruct;
use thermocap::smc::sensors::{classify_brand_string, stats_sensor_keys, ChipGen, ThermalSummary};
use thermocap::smc::{encode_rpm_bytes, fourcc, fourcc_string, SmcValue};

#[test]
fn smc_param_struct_is_80_bytes_with_exact_c_offsets() {
    assert_eq!(size_of::<SmcParamStruct>(), 80);
    assert_eq!(offset_of!(SmcParamStruct, key), 0);
    assert_eq!(offset_of!(SmcParamStruct, vers), 4);
    assert_eq!(offset_of!(SmcParamStruct, p_limit_data), 12);
    assert_eq!(offset_of!(SmcParamStruct, key_info), 28);
    assert_eq!(offset_of!(SmcParamStruct, result), 40);
    assert_eq!(offset_of!(SmcParamStruct, status), 41);
    assert_eq!(offset_of!(SmcParamStruct, data8), 42);
    assert_eq!(offset_of!(SmcParamStruct, data32), 44);
    assert_eq!(offset_of!(SmcParamStruct, bytes), 48);
}

#[test]
fn fourcc_roundtrip_and_validation() {
    let code = fourcc("F0Ac").unwrap();
    assert_eq!(code, 0x46304163);
    assert_eq!(fourcc_string(code), "F0Ac");

    assert!(fourcc("F0").is_err());
    assert!(fourcc("F0AcX").is_err());
}

#[test]
fn smc_value_decodes_all_supported_types() {
    let flt_val = SmcValue {
        key: "F0Ac".into(),
        data_type: "flt ".into(),
        data_size: 4,
        bytes: 2450.5f32.to_le_bytes().to_vec(),
    };
    assert!((flt_val.float_value().unwrap() - 2450.5).abs() < 1e-3);

    // fpe2: 2000 RPM => 2000 << 2 = 8000 = 0x1F40
    let fpe2_val = SmcValue {
        key: "F0Ac".into(),
        data_type: "fpe2".into(),
        data_size: 2,
        bytes: (2000u16 << 2).to_be_bytes().to_vec(),
    };
    assert_eq!(fpe2_val.float_value(), Some(2000.0));

    // sp78: 62.5°C => 62.5 * 256 = 16000
    let sp78_val = SmcValue {
        key: "Tp01".into(),
        data_type: "sp78".into(),
        data_size: 2,
        bytes: (16000i16).to_be_bytes().to_vec(),
    };
    assert_eq!(sp78_val.float_value(), Some(62.5));

    let ui8_val = SmcValue {
        key: "FNum".into(),
        data_type: "ui8 ".into(),
        data_size: 1,
        bytes: vec![2],
    };
    assert_eq!(ui8_val.float_value(), Some(2.0));

    let ui32_val = SmcValue {
        key: "#KEY".into(),
        data_type: "ui32".into(),
        data_size: 4,
        bytes: 512u32.to_be_bytes().to_vec(),
    };
    assert_eq!(ui32_val.float_value(), Some(512.0));
}

#[test]
fn encode_rpm_bytes_matches_flt_and_fpe2() {
    let (flt_bytes, flt_size) = encode_rpm_bytes("flt ", "F0Tg", 3500.0).unwrap();
    assert_eq!(flt_size, 4);
    assert_eq!(flt_bytes, 3500.0f32.to_le_bytes());

    let (fpe2_bytes, fpe2_size) = encode_rpm_bytes("fpe2", "F0Tg", 3500.0).unwrap();
    assert_eq!(fpe2_size, 2);
    assert_eq!(fpe2_bytes, (3500u16 << 2).to_be_bytes());

    assert!(encode_rpm_bytes("sp78", "F0Tg", 3500.0).is_err());
}

#[test]
fn chip_gen_detection_and_sensor_tables() {
    assert_eq!(classify_brand_string("Apple M4 Pro"), ChipGen::M4ProMax);
    assert_eq!(classify_brand_string("Apple M4 Max"), ChipGen::M4ProMax);
    assert_eq!(classify_brand_string("Apple M4"), ChipGen::M4Base);
    assert_eq!(classify_brand_string("Apple M3 Max"), ChipGen::M3);
    assert_eq!(classify_brand_string("Apple M5 Pro"), ChipGen::M5);
    assert_eq!(classify_brand_string("Apple M6"), ChipGen::M6);
    assert_eq!(classify_brand_string("Unknown CPU"), ChipGen::Unknown);

    for gen in [
        ChipGen::M1,
        ChipGen::M2,
        ChipGen::M3,
        ChipGen::M4Base,
        ChipGen::M4ProMax,
        ChipGen::M5,
        ChipGen::M6,
        ChipGen::Unknown,
    ] {
        let (cpu, gpu) = stats_sensor_keys(gen);
        assert!(!cpu.is_empty());
        assert!(!gpu.is_empty());
    }
}

#[test]
fn hardware_safety_floor_and_percent_calculation() {
    assert_eq!(compute_percent(0, 1200, 5800), 0);
    assert_eq!(compute_percent(1200, 1200, 5800), 0);
    assert_eq!(compute_percent(3500, 1200, 5800), 50);
    assert_eq!(compute_percent(5800, 1200, 5800), 100);

    let cool = ThermalSummary {
        cpu_temp_c: Some(72.0),
        cpu_peak_c: Some(78.0),
        ..Default::default()
    };
    assert_eq!(compute_thermal_safety_floor(&cool).min_percent, 0);

    let warm = ThermalSummary {
        cpu_temp_c: Some(80.0),
        cpu_peak_c: Some(85.0),
        ..Default::default()
    };
    assert_eq!(compute_thermal_safety_floor(&warm).min_percent, 70);

    let hot = ThermalSummary {
        cpu_temp_c: Some(90.0),
        cpu_peak_c: Some(95.0),
        ..Default::default()
    };
    assert_eq!(compute_thermal_safety_floor(&hot).min_percent, 100);

    let peak_hot = ThermalSummary {
        cpu_temp_c: Some(75.0),
        cpu_peak_c: Some(98.5),
        ..Default::default()
    };
    assert_eq!(compute_thermal_safety_floor(&peak_hot).min_percent, 100);
}
