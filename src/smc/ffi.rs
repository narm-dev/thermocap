use std::mem::{offset_of, size_of};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmcKeyDataVers {
    pub major: u8,
    pub minor: u8,
    pub build: u8,
    pub reserved: u8,
    pub release: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmcKeyDataPLimitData {
    pub version: u16,
    pub length: u16,
    pub cpu_p_limit: u32,
    pub gpu_p_limit: u32,
    pub mem_p_limit: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmcKeyDataKeyInfo {
    pub data_size: u32,
    pub data_type: u32,
    pub data_attributes: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmcParamStruct {
    pub key: u32,
    pub vers: SmcKeyDataVers,
    pub p_limit_data: SmcKeyDataPLimitData,
    pub key_info: SmcKeyDataKeyInfo,
    pub result: u8,
    pub status: u8,
    pub data8: u8,
    pub data32: u32,
    pub bytes: [u8; 32],
}

// Compile-time ABI layout verification matching macOS AppleSMC 80-byte SMCKeyData_t
const _: () = assert!(size_of::<SmcParamStruct>() == 80);
const _: () = assert!(offset_of!(SmcParamStruct, key) == 0);
const _: () = assert!(offset_of!(SmcParamStruct, vers) == 4);
const _: () = assert!(offset_of!(SmcParamStruct, p_limit_data) == 12);
const _: () = assert!(offset_of!(SmcParamStruct, key_info) == 28);
const _: () = assert!(offset_of!(SmcParamStruct, result) == 40);
const _: () = assert!(offset_of!(SmcParamStruct, status) == 41);
const _: () = assert!(offset_of!(SmcParamStruct, data8) == 42);
const _: () = assert!(offset_of!(SmcParamStruct, data32) == 44);
const _: () = assert!(offset_of!(SmcParamStruct, bytes) == 48);

#[cfg(target_os = "macos")]
pub mod macos {
    use libc::{c_char, c_int, c_void};

    pub type KernReturn = i32;
    pub type MachPort = u32;
    pub type IoObject = u32;
    pub type IoService = u32;
    pub type IoConnect = u32;

    pub type CFAllocatorRef = *const c_void;
    pub type CFTypeRef = *const c_void;
    pub type CFArrayRef = *const c_void;
    pub type CFDictionaryRef = *const c_void;
    pub type CFMutableDictionaryRef = *mut c_void;
    pub type CFNumberRef = *const c_void;
    pub type CFStringRef = *const c_void;

    pub type IOHIDEventSystemClientRef = *mut c_void;
    pub type IOHIDServiceClientRef = *mut c_void;
    pub type IOHIDEventRef = *mut c_void;

    pub const KERN_SUCCESS: KernReturn = 0;
    pub const K_IO_MAIN_PORT_DEFAULT: MachPort = 0;
    pub const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    extern "C" {
        pub static mach_task_self_: MachPort;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        pub fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
        pub fn IOServiceGetMatchingService(
            main_port: MachPort,
            matching: CFDictionaryRef,
        ) -> IoService;
        pub fn IOServiceOpen(
            service: IoService,
            owning_task: MachPort,
            r#type: u32,
            connect: *mut IoConnect,
        ) -> KernReturn;
        pub fn IOServiceClose(connect: IoConnect) -> KernReturn;
        pub fn IOObjectRelease(object: IoObject) -> KernReturn;
        pub fn IOConnectCallStructMethod(
            connection: IoConnect,
            selector: u32,
            input_struct: *const c_void,
            input_struct_cnt: usize,
            output_struct: *mut c_void,
            output_struct_cnt: *mut usize,
        ) -> KernReturn;

        // Private IOHID thermal sensor APIs (used only by `scan`)
        pub fn IOHIDEventSystemClientCreate(allocator: CFAllocatorRef)
            -> IOHIDEventSystemClientRef;
        pub fn IOHIDEventSystemClientSetMatching(
            client: IOHIDEventSystemClientRef,
            r#match: CFDictionaryRef,
        ) -> c_int;
        pub fn IOHIDEventSystemClientCopyServices(client: IOHIDEventSystemClientRef) -> CFArrayRef;
        pub fn IOHIDServiceClientCopyProperty(
            service: IOHIDServiceClientRef,
            key: CFStringRef,
        ) -> CFTypeRef;
        pub fn IOHIDServiceClientCopyEvent(
            service: IOHIDServiceClientRef,
            r#type: i64,
            options: i32,
            timestamp: i64,
        ) -> IOHIDEventRef;
        pub fn IOHIDEventGetFloatValue(event: IOHIDEventRef, field: i32) -> f64;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub static kCFAllocatorDefault: CFAllocatorRef;
        pub static kCFTypeDictionaryKeyCallBacks: c_void;
        pub static kCFTypeDictionaryValueCallBacks: c_void;

        pub fn CFRelease(cf: CFTypeRef);
        pub fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        pub fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        pub fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        pub fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        pub fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        pub fn CFStringGetTypeID() -> usize;
        pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
        pub fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
    }
}
