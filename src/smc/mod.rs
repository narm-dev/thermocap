pub mod fan;
pub mod ffi;
pub mod sensors;

use crate::error::SmcError;
use ffi::SmcParamStruct;

pub const KERNEL_INDEX_SMC: u32 = 2;
pub const CMD_READ_BYTES: u8 = 5;
pub const CMD_WRITE_BYTES: u8 = 6;
pub const CMD_GET_KEY_FROM_INDEX: u8 = 8;
pub const CMD_GET_KEY_INFO: u8 = 9;

#[derive(Debug, Clone, PartialEq)]
pub struct SmcValue {
    pub key: String,
    pub data_type: String,
    pub data_size: u32,
    pub bytes: Vec<u8>,
}

impl SmcValue {
    pub fn float_value(&self) -> Option<f64> {
        match self.data_type.as_str() {
            "flt " => {
                if self.bytes.len() < 4 {
                    return None;
                }
                let bits = u32::from_le_bytes([
                    self.bytes[0],
                    self.bytes[1],
                    self.bytes[2],
                    self.bytes[3],
                ]);
                let val = f32::from_bits(bits) as f64;
                if val.is_finite() {
                    Some(val)
                } else {
                    None
                }
            }
            "fpe2" => {
                if self.bytes.len() < 2 {
                    return None;
                }
                let raw = u16::from_be_bytes([self.bytes[0], self.bytes[1]]);
                Some((raw as f64) / 4.0)
            }
            "sp78" => {
                if self.bytes.len() < 2 {
                    return None;
                }
                let raw = i16::from_be_bytes([self.bytes[0], self.bytes[1]]);
                Some((raw as f64) / 256.0)
            }
            "ui8 " | "flag" => self.bytes.first().map(|&b| b as f64),
            "ui16" => {
                if self.bytes.len() < 2 {
                    return None;
                }
                let raw = u16::from_be_bytes([self.bytes[0], self.bytes[1]]);
                Some(raw as f64)
            }
            "ui32" => {
                if self.bytes.len() < 4 {
                    return None;
                }
                let raw = u32::from_be_bytes([
                    self.bytes[0],
                    self.bytes[1],
                    self.bytes[2],
                    self.bytes[3],
                ]);
                Some(raw as f64)
            }
            _ => None,
        }
    }
}

pub fn fourcc(s: &str) -> Result<u32, SmcError> {
    let bytes = s.as_bytes();
    if bytes.len() != 4 {
        return Err(SmcError::InvalidKey(s.to_string()));
    }
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub fn fourcc_string(code: u32) -> String {
    let bytes = code.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii()) {
        String::from_utf8(bytes.to_vec()).unwrap_or_else(|_| "????".to_string())
    } else {
        "????".to_string()
    }
}

pub fn encode_rpm_bytes(data_type: &str, key: &str, rpm: f64) -> Result<(Vec<u8>, u32), SmcError> {
    match data_type {
        "flt " => {
            let bytes = (rpm as f32).to_le_bytes().to_vec();
            Ok((bytes, 4))
        }
        "fpe2" => {
            let clamped = (rpm.round() as i64).clamp(0, 16383) as u16;
            let encoded = clamped << 2;
            Ok((encoded.to_be_bytes().to_vec(), 2))
        }
        other => Err(SmcError::UnsupportedType {
            key: key.to_string(),
            data_type: other.to_string(),
        }),
    }
}

#[derive(Debug, Clone)]
pub struct SmcTempEntry {
    pub key: String,
    pub data_type: String,
    pub celsius: f64,
}

#[cfg(target_os = "macos")]
pub struct SmcClient {
    conn: ffi::macos::IoConnect,
}

#[cfg(target_os = "macos")]
impl SmcClient {
    pub fn open() -> Result<Self, SmcError> {
        use ffi::macos::*;
        use std::ffi::CString;

        let name = CString::new("AppleSMC").expect("static CString");
        let matching = unsafe { IOServiceMatching(name.as_ptr()) };
        if matching.is_null() {
            return Err(SmcError::ServiceNotFound);
        }

        // IOServiceGetMatchingService consumes one reference to `matching`.
        let service = unsafe { IOServiceGetMatchingService(K_IO_MAIN_PORT_DEFAULT, matching) };
        if service == 0 {
            return Err(SmcError::ServiceNotFound);
        }

        let mut conn: IoConnect = 0;
        let kr = unsafe { IOServiceOpen(service, mach_task_self_, 0, &mut conn) };
        unsafe { IOObjectRelease(service) };

        if kr != KERN_SUCCESS {
            return Err(SmcError::OpenFailed(kr));
        }
        Ok(Self { conn })
    }

    fn call(&self, input: &SmcParamStruct, key_label: &str) -> Result<SmcParamStruct, SmcError> {
        use ffi::macos::*;
        use libc::c_void;
        use std::mem::size_of;

        let mut out = SmcParamStruct::default();
        let mut out_size = size_of::<SmcParamStruct>();
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const SmcParamStruct as *const c_void,
                size_of::<SmcParamStruct>(),
                &mut out as *mut SmcParamStruct as *mut c_void,
                &mut out_size,
            )
        };
        if kr != KERN_SUCCESS || out.result != 0 {
            return Err(SmcError::CallFailed {
                key: key_label.to_string(),
                kern_return: kr,
                smc_result: out.result,
            });
        }
        Ok(out)
    }

    pub fn read_key_info(&self, key: &str) -> Result<(u32, String), SmcError> {
        let inp = SmcParamStruct {
            key: fourcc(key)?,
            data8: CMD_GET_KEY_INFO,
            ..Default::default()
        };
        let out = self.call(&inp, key)?;
        Ok((
            out.key_info.data_size,
            fourcc_string(out.key_info.data_type),
        ))
    }

    pub fn read(&self, key: &str) -> Result<SmcValue, SmcError> {
        let (data_size, data_type) = self.read_key_info(key)?;
        let mut inp = SmcParamStruct {
            key: fourcc(key)?,
            data8: CMD_READ_BYTES,
            ..Default::default()
        };
        inp.key_info.data_size = data_size;
        let out = self.call(&inp, key)?;

        let count = (data_size as usize).min(32);
        let bytes = out.bytes[..count].to_vec();
        Ok(SmcValue {
            key: key.to_string(),
            data_type,
            data_size,
            bytes,
        })
    }

    pub fn write_raw(&self, key: &str, bytes: &[u8], data_size: u32) -> Result<(), SmcError> {
        let mut inp = SmcParamStruct {
            key: fourcc(key)?,
            data8: CMD_WRITE_BYTES,
            ..Default::default()
        };
        inp.key_info.data_size = data_size;
        let count = bytes.len().min((data_size as usize).min(32));
        inp.bytes[..count].copy_from_slice(&bytes[..count]);
        self.call(&inp, key)?;
        Ok(())
    }

    pub fn write_u8(&self, key: &str, value: u8) -> Result<(), SmcError> {
        let (data_size, data_type) = self.read_key_info(key)?;
        if data_type != "ui8 " && data_type != "flag" {
            return Err(SmcError::UnsupportedType {
                key: key.to_string(),
                data_type,
            });
        }
        self.write_raw(key, &[value], data_size)
    }

    pub fn write_rpm(&self, key: &str, rpm: f64) -> Result<(), SmcError> {
        let (_data_size, data_type) = self.read_key_info(key)?;
        let (bytes, size) = encode_rpm_bytes(&data_type, key, rpm)?;
        self.write_raw(key, &bytes, size)
    }

    pub fn enumerate_temperature_keys(&self) -> Vec<SmcTempEntry> {
        let total = match self.read("#KEY").ok().and_then(|v| v.float_value()) {
            Some(v) if v > 0.0 => (v as usize).min(4096),
            _ => return Vec::new(),
        };
        let mut results = Vec::new();
        for idx in 0..total {
            let inp = SmcParamStruct {
                data8: CMD_GET_KEY_FROM_INDEX,
                data32: idx as u32,
                ..Default::default()
            };
            let label = format!("#{idx}");
            let Ok(out) = self.call(&inp, &label) else {
                continue;
            };
            let key_name = fourcc_string(out.key);
            if !key_name.starts_with('T') {
                continue;
            }
            if let Ok(val) = self.read(&key_name) {
                if let Some(c) = val.float_value() {
                    if c > 5.0 && c < 125.0 {
                        results.push(SmcTempEntry {
                            key: key_name,
                            data_type: val.data_type,
                            celsius: sensors::round1(c),
                        });
                    }
                }
            }
        }
        results
    }
}

#[cfg(target_os = "macos")]
impl Drop for SmcClient {
    fn drop(&mut self) {
        if self.conn != 0 {
            unsafe {
                ffi::macos::IOServiceClose(self.conn);
            }
            self.conn = 0;
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct SmcClient;

#[cfg(not(target_os = "macos"))]
impl SmcClient {
    pub fn open() -> Result<Self, SmcError> {
        Err(SmcError::UnsupportedPlatform)
    }

    pub fn read_key_info(&self, _key: &str) -> Result<(u32, String), SmcError> {
        Err(SmcError::UnsupportedPlatform)
    }

    pub fn read(&self, _key: &str) -> Result<SmcValue, SmcError> {
        Err(SmcError::UnsupportedPlatform)
    }

    pub fn write_u8(&self, _key: &str, _value: u8) -> Result<(), SmcError> {
        Err(SmcError::UnsupportedPlatform)
    }

    pub fn write_rpm(&self, _key: &str, _rpm: f64) -> Result<(), SmcError> {
        Err(SmcError::UnsupportedPlatform)
    }

    pub fn enumerate_temperature_keys(&self) -> Vec<SmcTempEntry> {
        Vec::new()
    }
}
