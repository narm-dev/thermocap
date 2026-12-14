use crate::smc::SmcClient;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThermalSummary {
    pub cpu_temp_c: Option<f64>,
    pub cpu_peak_c: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub gpu_peak_c: Option<f64>,
    pub soc_temp_c: Option<f64>,
    pub ssd_temp_c: Option<f64>,
    pub battery_temp_c: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipGen {
    M1,
    M2,
    M3,
    M4Base,
    M4ProMax,
    M5,
    M6,
    Unknown,
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn classify_brand_string(brand_raw: &str) -> ChipGen {
    let brand = brand_raw.to_ascii_lowercase();
    if brand.contains("m6") {
        return ChipGen::M6;
    }
    if brand.contains("m5") {
        return ChipGen::M5;
    }
    if brand.contains("m4") {
        return if brand.contains("pro") || brand.contains("max") || brand.contains("ultra") {
            ChipGen::M4ProMax
        } else {
            ChipGen::M4Base
        };
    }
    if brand.contains("m3") {
        return ChipGen::M3;
    }
    if brand.contains("m2") {
        return ChipGen::M2;
    }
    if brand.contains("m1") {
        return ChipGen::M1;
    }
    ChipGen::Unknown
}

#[cfg(target_os = "macos")]
pub fn detect_chip_gen() -> ChipGen {
    use std::ffi::{CStr, CString};
    use std::ptr;

    let name = CString::new("machdep.cpu.brand_string").expect("static CString");
    let mut size: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return ChipGen::Unknown;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return ChipGen::Unknown;
    }
    let brand = CStr::from_bytes_until_nul(&buf)
        .ok()
        .and_then(|s| s.to_str().ok())
        .unwrap_or("");
    classify_brand_string(brand)
}

#[cfg(not(target_os = "macos"))]
pub fn detect_chip_gen() -> ChipGen {
    ChipGen::Unknown
}

/// Exact generational Apple Silicon SMC sensor key tables (M1 through M6).
pub fn stats_sensor_keys(gen: ChipGen) -> (&'static [&'static str], &'static [&'static str]) {
    match gen {
        ChipGen::M1 => (
            &[
                "Tp09", "Tp0T", "Tp01", "Tp05", "Tp0D", "Tp0H", "Tp0L", "Tp0P", "Tp0X", "Tp0b",
            ],
            &["Tg05", "Tg0D", "Tg0L", "Tg0T"],
        ),
        ChipGen::M2 => (
            &[
                "Tp1h", "Tp1t", "Tp1p", "Tp1l", "Tp01", "Tp05", "Tp09", "Tp0D", "Tp0X", "Tp0b",
                "Tp0f", "Tp0j",
            ],
            &["Tg0f", "Tg0j"],
        ),
        ChipGen::M3 => (
            &[
                "Te05", "Te0L", "Te0P", "Te0S", "Tf04", "Tf09", "Tf0A", "Tf0B", "Tf0D", "Tf0E",
                "Tf44", "Tf49", "Tf4A", "Tf4B", "Tf4D", "Tf4E",
            ],
            &[
                "Tf14", "Tf18", "Tf19", "Tf1A", "Tf24", "Tf28", "Tf29", "Tf2A",
            ],
        ),
        ChipGen::M4Base => (
            &[
                "Te05", "Te0S", "Te09", "Te0H", "Tp01", "Tp05", "Tp09", "Tp0D", "Tp0V", "Tp0Y",
                "Tp0b", "Tp0e",
            ],
            &[
                "Tg0G", "Tg0H", "Tg0K", "Tg0L", "Tg0d", "Tg0e", "Tg0j", "Tg0k",
            ],
        ),
        ChipGen::M4ProMax => (
            &[
                "Te05", "Te0S", "Te09", "Te0H", "Tp01", "Tp05", "Tp09", "Tp0D", "Tp0V", "Tp0Y",
                "Tp0b", "Tp0e",
            ],
            &[
                "Tg1U", "Tg1k", "Tg0K", "Tg0L", "Tg0d", "Tg0e", "Tg0j", "Tg0k",
            ],
        ),
        ChipGen::M5 => (
            &[
                "Tp00", "Tp04", "Tp08", "Tp0C", "Tp0G", "Tp0K", "Tp0O", "Tp0R", "Tp0U", "Tp0X",
                "Tp0a", "Tp0d", "Tp0g", "Tp0j", "Tp0m", "Tp0p", "Tp0u", "Tp0y",
            ],
            &[
                "Tg0U", "Tg0X", "Tg0d", "Tg0g", "Tg0j", "Tg1Y", "Tg1c", "Tg1g",
            ],
        ),
        ChipGen::M6 => (
            &[
                "Tp0j", "Tp0g", "Tp09", "Tp07", "Tp0m", "Tp0L", "Tp0I", "Tp0d", "Tp0E", "Tp0G",
                "Tp0b", "Tp05", "Te07", "Te08", "Te09", "Te0c", "Te0h", "Te0i",
            ],
            &[
                "Tg1e", "Tg0d", "Tg0c", "Tg0b", "Tg1c", "Tg1d", "Tg07", "Tg1f", "Tg09", "Tg0a",
                "Tg1g", "Tg1h",
            ],
        ),
        ChipGen::Unknown => (
            &[
                "Te05", "Te0S", "Tp01", "Tp05", "Tp09", "Tp0D", "Tp0H", "Tp0L", "Tp0P", "Tp0T",
                "Tp0X", "Tp0b",
            ],
            &[
                "Tg1U", "Tg1k", "Tg0K", "Tg0L", "Tg0d", "Tg0e", "Tg0j", "Tg0k", "Tg05", "Tg0D",
                "Tg0f",
            ],
        ),
    }
}

fn read_valid_temps(smc: &SmcClient, keys: &[&str]) -> Vec<f64> {
    let mut vals = Vec::with_capacity(keys.len());
    for &key in keys {
        if let Ok(v) = smc.read(key) {
            if let Some(c) = v.float_value() {
                // Ignore 0, broken <10°C readings, or >110°C sentinel values
                if (10.0..=110.0).contains(&c) {
                    vals.push(c);
                }
            }
        }
    }
    vals
}

fn average_round1(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let sum: f64 = vals.iter().sum();
    Some(round1(sum / (vals.len() as f64)))
}

fn max_round1(vals: &[f64]) -> Option<f64> {
    vals.iter().copied().reduce(f64::max).map(round1)
}

pub fn read_thermal_summary(smc: &SmcClient) -> ThermalSummary {
    let gen = detect_chip_gen();
    let (cpu_keys, gpu_keys) = stats_sensor_keys(gen);
    let (fallback_cpu, fallback_gpu) = stats_sensor_keys(ChipGen::Unknown);

    let mut cpu_vals = read_valid_temps(smc, cpu_keys);
    if cpu_vals.is_empty() && gen != ChipGen::Unknown {
        cpu_vals = read_valid_temps(smc, fallback_cpu);
    }

    let mut gpu_vals = read_valid_temps(smc, gpu_keys);
    if gpu_vals.is_empty() && gen != ChipGen::Unknown {
        gpu_vals = read_valid_temps(smc, fallback_gpu);
    }

    let soc_vals = read_valid_temps(smc, &["Ts00", "Ts04", "Ts08", "Ts0C", "Ts0G", "Ts0K"]);
    let ssd_vals = read_valid_temps(smc, &["TH0a", "TH0b", "TH0x"]);
    let bat_vals = read_valid_temps(smc, &["TB0T", "TB1T", "TB2T"]);

    ThermalSummary {
        cpu_temp_c: average_round1(&cpu_vals),
        cpu_peak_c: max_round1(&cpu_vals),
        gpu_temp_c: average_round1(&gpu_vals),
        gpu_peak_c: max_round1(&gpu_vals),
        soc_temp_c: average_round1(&soc_vals),
        ssd_temp_c: average_round1(&ssd_vals),
        battery_temp_c: average_round1(&bat_vals),
    }
}

#[derive(Debug, Clone)]
pub struct HidTempEntry {
    pub name: String,
    pub celsius: f64,
}

#[cfg(target_os = "macos")]
pub fn read_iohid_temperatures() -> Vec<HidTempEntry> {
    use crate::smc::ffi::macos::*;
    use libc::c_void;
    use std::ffi::{CStr, CString};

    let mut results = Vec::new();
    unsafe {
        let client = IOHIDEventSystemClientCreate(kCFAllocatorDefault);
        if client.is_null() {
            return results;
        }

        let k_page_c = CString::new("PrimaryUsagePage").expect("static");
        let k_usage_c = CString::new("PrimaryUsage").expect("static");
        let k_product_c = CString::new("Product").expect("static");

        let k_page = CFStringCreateWithCString(
            kCFAllocatorDefault,
            k_page_c.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let k_usage = CFStringCreateWithCString(
            kCFAllocatorDefault,
            k_usage_c.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let k_product = CFStringCreateWithCString(
            kCFAllocatorDefault,
            k_product_c.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );

        let page_val: i32 = 0xff00;
        let usage_val: i32 = 5;
        let v_page = CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_SINT32_TYPE,
            &page_val as *const i32 as *const c_void,
        );
        let v_usage = CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_SINT32_TYPE,
            &usage_val as *const i32 as *const c_void,
        );

        let keys: [*const c_void; 2] = [k_page, k_usage];
        let vals: [*const c_void; 2] = [v_page, v_usage];

        let matching = CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr(),
            vals.as_ptr(),
            2,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );

        if !matching.is_null() {
            IOHIDEventSystemClientSetMatching(client, matching);
            CFRelease(matching);
        }
        if !k_page.is_null() {
            CFRelease(k_page);
        }
        if !k_usage.is_null() {
            CFRelease(k_usage);
        }
        if !v_page.is_null() {
            CFRelease(v_page);
        }
        if !v_usage.is_null() {
            CFRelease(v_usage);
        }

        let services = IOHIDEventSystemClientCopyServices(client);
        if !services.is_null() {
            let count = CFArrayGetCount(services);
            let k_event_type_temp: i64 = 15;
            let temp_field: i32 = (k_event_type_temp as i32) << 16;
            let cf_string_type_id = CFStringGetTypeID();

            for i in 0..count {
                let raw = CFArrayGetValueAtIndex(services, i);
                if raw.is_null() {
                    continue;
                }
                let service = raw as IOHIDServiceClientRef;

                let mut product = String::from("unknown");
                if !k_product.is_null() {
                    let prop = IOHIDServiceClientCopyProperty(service, k_product);
                    if !prop.is_null() {
                        if CFGetTypeID(prop) == cf_string_type_id {
                            let mut buf = [0i8; 256];
                            if CFStringGetCString(
                                prop,
                                buf.as_mut_ptr(),
                                buf.len() as isize,
                                K_CF_STRING_ENCODING_UTF8,
                            ) != 0
                            {
                                if let Ok(s) = CStr::from_ptr(buf.as_ptr()).to_str() {
                                    product = s.to_string();
                                }
                            }
                        }
                        CFRelease(prop);
                    }
                }

                let event = IOHIDServiceClientCopyEvent(service, k_event_type_temp, 0, 0);
                if !event.is_null() {
                    let temp = IOHIDEventGetFloatValue(event, temp_field);
                    CFRelease(event);
                    if temp > 5.0 && temp < 125.0 {
                        results.push(HidTempEntry {
                            name: product,
                            celsius: round1(temp),
                        });
                    }
                }
            }
            CFRelease(services);
        }

        if !k_product.is_null() {
            CFRelease(k_product);
        }
        CFRelease(client as CFTypeRef);
    }

    results.sort_by(|a, b| a.name.cmp(&b.name));
    results
}

#[cfg(not(target_os = "macos"))]
pub fn read_iohid_temperatures() -> Vec<HidTempEntry> {
    Vec::new()
}
