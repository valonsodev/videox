//! Vulkan dispatch for a borrowed host instance and a Rust-owned logical device.
use super::{
    Capabilities, QueueMode, VK_MAX_QUEUE_FAMILIES, VulkanDevicePlan, VulkanExtensionCaps,
    parse_extensions, plan_vulkan_device,
};
use crate::ffi::{self, NativeDevice, NativeSlot};
use anyhow::{Context, Result, ensure};
use ash::{
    Entry, Instance,
    vk::{self, Handle},
};
use std::{
    ffi::{c_char, c_int, c_void},
    ptr::{self, NonNull},
};

// ash 0.38 predates VK_KHR_internally_synchronized_queues. Keep this one
// missing feature structure local; gpu.h checks the extension constants.
#[repr(C)]
struct InternalSync {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    enabled: vk::Bool32,
}

impl InternalSync {
    fn new(enabled: bool) -> Self {
        Self {
            s_type: vk::StructureType::from_raw(1_000_504_000),
            p_next: ptr::null_mut(),
            enabled: enabled.into(),
        }
    }
}

struct Adapter {
    capabilities: Capabilities,
    uuid: [u8; vk::UUID_SIZE],
    drm: vk::PhysicalDeviceDrmPropertiesEXT<'static>,
}

/// The physical device must belong to this live instance.
unsafe fn probe(
    instance: &Instance,
    physical: vk::PhysicalDevice,
    ext: VulkanExtensionCaps,
) -> Adapter {
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    if ext.has_drm {
        properties = properties.push_next(&mut drm);
    }
    // SAFETY: The caller guarantees matching handles and both output nodes are live.
    let count = unsafe {
        instance.get_physical_device_properties2(physical, &mut properties);
        instance.get_physical_device_queue_family_properties2_len(physical)
    };
    let mut caps = Capabilities {
        api_version: properties.properties.api_version,
        vendor_id: properties.properties.vendor_id,
        queue_family_count: count as u32,
        // SAFETY: This reads the FFmpeg ABI configuration without accessing a device.
        ffmpeg_sync_queues: unsafe { ffi::video_ffmpeg_queue_locks() } as u32,
        ..Default::default()
    };
    if (1..=VK_MAX_QUEUE_FAMILIES).contains(&count) {
        let mut video = vec![vk::QueueFamilyVideoPropertiesKHR::default(); count];
        let mut queues: Vec<_> = video
            .iter_mut()
            .map(|v| vk::QueueFamilyProperties2::default().push_next(v))
            .collect();
        // SAFETY: Each family has a distinct output node, and the length came
        // from the same immutable physical device.
        unsafe { instance.get_physical_device_queue_family_properties2(physical, &mut queues) };
        for (out, queue) in caps.families.iter_mut().zip(queues) {
            let props = queue.queue_family_properties;
            out.queue_flags = props.queue_flags.as_raw();
            out.queue_count = props.queue_count;
        }
        for (out, v) in caps.families.iter_mut().zip(video) {
            out.video_caps = v.video_codec_operations.as_raw();
        }
    }
    if ext.has_internal_sync {
        let mut internal = InternalSync::new(false);
        let mut features = vk::PhysicalDeviceFeatures2 {
            p_next: (&raw mut internal).cast(),
            ..Default::default()
        };
        // SAFETY: The extension was advertised and its output node lives through the query.
        unsafe { instance.get_physical_device_features2(physical, &mut features) };
        caps.internal_sync_supported = internal.enabled;
    }
    // Do not retain the pNext pointer to the stack-local ID structure.
    drm.p_next = ptr::null_mut();
    Adapter {
        capabilities: caps,
        uuid: id.device_uuid,
        drm,
    }
}

fn queue_infos(plan: &VulkanDevicePlan) -> Result<Vec<vk::DeviceQueueCreateInfo<'static>>> {
    const PRIORITIES: [f32; 2] = [1.0; 2];
    let raw = &plan.raw;
    // SAFETY: Fully initialized input. The import validator checks counts, family
    // uniqueness, queue sharing and that all FFmpeg queues will actually exist.
    let valid = unsafe { ffi::video_vk_plan_valid(raw) };
    ensure!(valid != 0, "invalid Vulkan queue plan");
    Ok(raw.create_queues[..raw.create_queue_count as usize]
        .iter()
        .map(|q| {
            vk::DeviceQueueCreateInfo::default()
                .flags(vk::DeviceQueueCreateFlags::from_raw(raw.queue_create_flags))
                .queue_family_index(q.family_index)
                .queue_priorities(&PRIORITIES[..q.queue_count as usize])
        })
        .collect())
}

/// Prepend our features to a copy of the host's head. Never append through
/// the borrowed chain: it can contain host-owned extension structures.
fn with_features<T>(
    mut features: vk::PhysicalDeviceFeatures2<'_>,
    internal_sync: bool,
    run: impl FnOnce(&vk::PhysicalDeviceFeatures2<'_>) -> T,
) -> T {
    let mut reset = vk::PhysicalDeviceHostQueryResetFeatures {
        p_next: features.p_next,
        host_query_reset: vk::TRUE,
        ..Default::default()
    };
    let mut sync = vk::PhysicalDeviceSynchronization2Features {
        p_next: (&raw mut reset).cast(),
        synchronization2: vk::TRUE,
        ..Default::default()
    };
    features.p_next = (&raw mut sync).cast();
    let mut internal = InternalSync::new(true);
    if internal_sync {
        internal.p_next = features.p_next;
        features.p_next = (&raw mut internal).cast();
    }
    run(&features)
}

pub(crate) struct LogicalDevice {
    pub(crate) uuid: [u8; vk::UUID_SIZE],
    device: ash::Device,
    pub(crate) internal_sync: bool,
}

impl LogicalDevice {
    /// Requires the handle and pointer guarantees of Device::new.
    pub(crate) unsafe fn create(
        instance: u64,
        physical: u64,
        extensions: &[*const c_char],
        features: *const c_void,
    ) -> Result<(Self, NonNull<NativeDevice>, VulkanDevicePlan)> {
        let count = c_int::try_from(extensions.len()).context("too many Vulkan extensions")?;
        // SAFETY: The caller provides static C strings; null entries are rejected.
        let ext = unsafe { parse_extensions(extensions) }?;
        let entry = Entry::linked();
        // SAFETY: The host retains its instance until after the logical device is dropped.
        let instance =
            unsafe { Instance::load(entry.static_fn(), vk::Instance::from_raw(instance)) };
        let physical = vk::PhysicalDevice::from_raw(physical);
        // SAFETY: Both handles come from the same host instance.
        let adapter = unsafe { probe(&instance, physical, ext) };
        let plan = plan_vulkan_device(&adapter.capabilities, ext, QueueMode::from_env())
            .context("no compatible Vulkan video device or safely synchronized graphics queue")?;
        let queues = queue_infos(&plan)?;
        let internal_sync = plan.internally_synchronized();
        // SAFETY: The host guarantees a readable VkPhysicalDeviceFeatures2 and chain.
        let features = unsafe { *features.cast::<vk::PhysicalDeviceFeatures2<'_>>() };
        with_features(features, internal_sync, |enabled| {
            let info = vk::DeviceCreateInfo {
                p_next: ptr::from_ref(enabled).cast(),
                ..vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(extensions)
            };
            // SAFETY: The queues match the probe. Feature and extension storage
            // stays live through creation and both synchronous media imports.
            let device = unsafe { instance.create_device(physical, &info, None) }
                .context("creating Vulkan video device")?;
            let owned = Self {
                device,
                internal_sync,
                uuid: adapter.uuid,
            };
            // SAFETY: C copies the adapter data and extension array, imports the
            // same feature chain and borrows the device until video_device_free.
            let media = NonNull::new(unsafe {
                ffi::video_device_import(
                    instance.handle(),
                    physical,
                    owned.device.handle(),
                    extensions.as_ptr(),
                    count,
                    enabled,
                    &plan.raw,
                    &adapter.drm,
                    entry.static_fn().get_instance_proc_addr,
                )
            })
            .context("importing Vulkan device into libplacebo and FFmpeg")?;
            Ok((owned, media, plan))
        })
    }

    pub(crate) fn handle(&self) -> u64 {
        self.device.handle().as_raw()
    }

    /// The caller excludes host submissions and retains the matching media device.
    pub(crate) unsafe fn wait_idle(&self, media: NonNull<NativeDevice>) -> i32 {
        struct Locked(NonNull<NativeDevice>);
        impl Drop for Locked {
            fn drop(&mut self) {
                // SAFETY: This guard exists only for a matching lock on this thread.
                unsafe { ffi::video_unlock_queues(self.0.as_ptr()) };
            }
        }
        let _guard = (!self.internal_sync).then(|| {
            // SAFETY: The caller retains the matching media queues until return.
            unsafe { ffi::video_lock_queues(media.as_ptr()) };
            Locked(media)
        });
        // SAFETY: The host is excluded and media submissions are locked or internally synchronized.
        unsafe { self.device.device_wait_idle() }
            .err()
            .unwrap_or(vk::Result::SUCCESS)
            .as_raw()
    }

    /// The caller owns a retired slot allocated by this device.
    pub(crate) unsafe fn wait_slot(&self, slot: *const NativeSlot) {
        let mut sem = 0;
        // SAFETY: The slot is exclusively owned through this call, even on render failure.
        let value = unsafe { ffi::video_slot_ready(slot, &mut sem) };
        // SAFETY: video_slot_ready returns the slot's own semaphore and last signal.
        unsafe { self.wait_timeline(sem, value) };
    }

    unsafe fn wait_timeline(&self, sem: u64, value: u64) {
        if value != 0 {
            let semaphores = [vk::Semaphore::from_raw(sem)];
            let values = [value];
            let wait = vk::SemaphoreWaitInfo::default()
                .semaphores(&semaphores)
                .values(&values);
            // SAFETY: The timeline belongs to this slot and device. A failed
            // submission never advances the stored value. Teardown must also
            // release the slot on device loss.
            let _ = unsafe { self.device.wait_semaphores(&wait, u64::MAX) };
        }
    }
}

impl Drop for LogicalDevice {
    fn drop(&mut self) {
        // SAFETY: Unique owner. Import failure releases partial imports first;
        // on success Device::drop releases them before this field is dropped.
        unsafe { self.device.destroy_device(None) };
    }
}

#[cfg(test)]
mod tests;
