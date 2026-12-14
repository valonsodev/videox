// Reconfiguring or destroying a wgpu swapchain calls vkDeviceWaitIdle.
// Vulkan requires that call to exclude submissions on *all* queues, even
// those unknown to wgpu. Use a device-local dispatch table for this host.
// Keep only weak references here, so idle devices can always be destroyed.
use ash::vk::{self, Handle};
use std::sync::{Arc, Mutex, Weak};
use wgpu_video::Device as Native;

struct RegisteredDevice {
    handle: u64,
    device: Weak<Native>,
    get_device_queue2: vk::PFN_vkGetDeviceQueue2,
}

static DEVICES: Mutex<Vec<RegisteredDevice>> = Mutex::new(Vec::new());

pub(crate) struct Registration(Arc<Native>);
impl Drop for Registration {
    fn drop(&mut self) {
        let owner = Arc::as_ptr(&self.0);
        DEVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|entry| {
                entry.device.strong_count() > 0 && !std::ptr::eq(entry.device.as_ptr(), owner)
            });
    }
}

/// Dispatch hook replacing `vkDeviceWaitIdle` on negotiated Vulkan devices.
///
/// # Safety
/// Invoked by `wgpu-hal` while holding exclusive access to the host queue for `handle`.
unsafe extern "system" fn wait_idle(handle: vk::Device) -> vk::Result {
    let owner = DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|entry| entry.handle == handle.as_raw())
        .and_then(|entry| entry.device.upgrade());
    match owner {
        Some(device) => {
            // SAFETY: `wgpu-hal` owns the host queue and serializes host access when
            // invoking `vkDeviceWaitIdle`. `Device::wait_idle` locks native media queues.
            vk::Result::from_raw(unsafe { device.wait_idle() })
        }
        None => vk::Result::ERROR_DEVICE_LOST,
    }
}

// wgpu-hal 30/31 call vkGetDeviceQueue. Flagged queues must be fetched
// with vkGetDeviceQueue2 and exactly the flags supplied at device creation.
/// Dispatch hook forwarding `vkGetDeviceQueue` to the device's `vkGetDeviceQueue2`
/// with `VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR`.
///
/// # Safety
/// `handle` must be a live registered `VkDevice` and `out` must be a valid writable
/// pointer to a `vk::Queue` (or NULL, which is ignored).
unsafe extern "system" fn get_flagged_queue(
    handle: vk::Device,
    family: u32,
    index: u32,
    out: *mut vk::Queue,
) {
    if out.is_null() {
        return;
    }
    // ash 0.38 predates VK_KHR_internally_synchronized_queues.
    const INTERNAL: vk::DeviceQueueCreateFlags = vk::DeviceQueueCreateFlags::from_raw(0x4);
    let info = vk::DeviceQueueInfo2::default()
        .queue_family_index(family)
        .queue_index(index)
        .flags(INTERNAL);
    let entry = DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|entry| entry.handle == handle.as_raw())
        .and_then(|entry| {
            entry
                .device
                .upgrade()
                .map(|dev| (dev, entry.get_device_queue2))
        });
    if let Some((_device, get_device_queue2)) = entry {
        // SAFETY: `_device` keeps `handle` alive for this call, `get_device_queue2`
        // was loaded from `ash::Device::fp_v1_1()` for this Vulkan 1.3+ device, `info`
        // is a valid `VkDeviceQueueInfo2`, and caller guarantees `out` is writable.
        unsafe { get_device_queue2(handle, &info, out) };
    } else {
        // SAFETY: `out` is non-null and caller guarantees it points to a writable `vk::Queue`.
        unsafe { out.write(vk::Queue::null()) };
    }
}

pub(crate) fn register(raw: ash::Device, native: &Arc<Native>) -> (ash::Device, Registration) {
    let handle = native.handle();
    let mut devices = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
    devices.retain(|entry| entry.handle != handle && entry.device.strong_count() > 0);
    devices.push(RegisteredDevice {
        handle,
        device: Arc::downgrade(native),
        get_device_queue2: raw.fp_v1_1().get_device_queue2,
    });
    drop(devices);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unregistered_device_hooks_fail_safely() {
        for dev in [vk::Device::null(), vk::Device::from_raw(0xdead_beef)] {
            // SAFETY: Neither handle is registered in `DEVICES`, so `wait_idle`
            // returns `ERROR_DEVICE_LOST` without calling into Vulkan.
            let res = unsafe { wait_idle(dev) };
            assert_eq!(res, vk::Result::ERROR_DEVICE_LOST);

            // SAFETY: NULL `out` is explicitly ignored by `get_flagged_queue`.
            unsafe { get_flagged_queue(dev, 0, 0, std::ptr::null_mut()) };

            let mut queue = vk::Queue::from_raw(0x1234);
            // SAFETY: `queue` is a valid writable local; unregistered handle zeroes it.
            unsafe { get_flagged_queue(dev, 0, 0, &mut queue) };
            assert_eq!(queue, vk::Queue::null());
        }
    }
}
