// Reconfiguring or destroying a wgpu swapchain calls vkDeviceWaitIdle.
// Vulkan requires that call to exclude submissions on *all* queues, even
// those unknown to wgpu. Use a device-local dispatch table for this host.
// Keep only weak references here, so idle devices can always be destroyed.
use ash::vk::{self, Handle};
use std::sync::{Arc, Mutex, Weak};
use wgpu_video::Device as Native;

static DEVICES: Mutex<Vec<(u64, Weak<Native>)>> = Mutex::new(Vec::new());

pub(crate) struct Registration(Arc<Native>);
impl Drop for Registration {
    fn drop(&mut self) {
        DEVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(h, _)| *h != self.0.handle());
    }
}

unsafe extern "system" fn wait_idle(handle: vk::Device) -> vk::Result {
    let owner = DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(h, _)| *h == handle.as_raw())
        .and_then(|(_, d)| d.upgrade());
    // SAFETY: the HAL owns the host queue and already serializes access
    // when it invokes this entry point. The native side locks media queues.
    match owner {
        Some(device) => vk::Result::from_raw(unsafe { device.wait_idle() }),
        None => vk::Result::ERROR_DEVICE_LOST,
    }
}

// wgpu-hal 30/31 call vkGetDeviceQueue. Flagged queues must be fetched
// with vkGetDeviceQueue2 and exactly the flags supplied at device creation.
unsafe extern "system" fn get_flagged_queue(
    handle: vk::Device,
    family: u32,
    index: u32,
    out: *mut vk::Queue,
) {
    // ash 0.38 predates VK_KHR_internally_synchronized_queues.
    const INTERNAL: vk::DeviceQueueCreateFlags = vk::DeviceQueueCreateFlags::from_raw(0x4);
    let info = vk::DeviceQueueInfo2::default()
        .queue_family_index(family)
        .queue_index(index)
        .flags(INTERNAL);
    unsafe {
        unsafe extern "system" {
            fn vkGetDeviceQueue2(
                device: vk::Device,
                info: *const vk::DeviceQueueInfo2<'_>,
                out: *mut vk::Queue,
            );
        }
        vkGetDeviceQueue2(handle, &info, out);
    }
}

pub(crate) fn register(raw: ash::Device, native: &Arc<Native>) -> (ash::Device, Registration) {
    DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((native.handle(), Arc::downgrade(native)));
    let mut table = raw.fp_v1_0().clone();
    if native.internally_synchronized() {
        table.get_device_queue = get_flagged_queue;
    }
    table.device_wait_idle = wait_idle;
    (
        ash::Device::from_parts_1_3(
            raw.handle(),
            table,
            raw.fp_v1_1().clone(),
            raw.fp_v1_2().clone(),
            raw.fp_v1_3().clone(),
        ),
        Registration(native.clone()),
    )
}
