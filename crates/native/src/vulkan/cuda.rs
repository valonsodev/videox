//! Match the Vulkan adapter in the process-visible CUDA device list.
use libloading::Library;

pub(crate) struct Adapter {
    pub(crate) ordinal: i32,
    // Keep the driver resident until FFmpeg has opened its own handle.
    _driver: Library,
}

impl Adapter {
    pub(crate) fn find(uuid: [u8; 16]) -> Option<Self> {
        type Init = unsafe extern "C" fn(u32) -> i32;
        type Count = unsafe extern "C" fn(*mut i32) -> i32;
        type Device = unsafe extern "C" fn(*mut i32, i32) -> i32;
        type Uuid = unsafe extern "C" fn(*mut [u8; 16], i32) -> i32;
        // SAFETY: Load the system CUDA driver using its published C ABI.
        // Each out pointer targets a live, correctly sized value. No symbol
        // escapes the driver borrow, including on early initialization failure.
        unsafe {
            let driver = Library::new("libcuda.so.1").ok()?;
            let init = driver.get::<Init>(b"cuInit").ok()?;
            let count = driver.get::<Count>(b"cuDeviceGetCount").ok()?;
            let get = driver.get::<Device>(b"cuDeviceGet").ok()?;
            let id = driver
                .get::<Uuid>(b"cuDeviceGetUuid_v2")
                .or_else(|_| driver.get::<Uuid>(b"cuDeviceGetUuid"))
                .ok()?;
            let mut n = 0;
            if init(0) != 0 || count(&mut n) != 0 {
                return None;
            }
            let ordinal = (0..n).find(|&i| {
                let mut device = 0;
                let mut bytes = [0; 16];
                get(&mut device, i) == 0 && id(&mut bytes, device) == 0 && bytes == uuid
            })?;
            Some(Self {
                ordinal,
                _driver: driver,
            })
        }
    }
}
