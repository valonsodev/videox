use super::*;
use crate::vulkan::{QueueFamily, VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn feature_prefix_preserves_the_host_chain() {
    let mut tail = vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
    let host = vk::PhysicalDeviceFeatures2::default().push_next(&mut tail);
    let original = host.p_next;
    for internal in [false, true] {
        with_features(host, internal, |enabled| {
            let mut next = enabled.p_next;
            // SAFETY: with_features keeps every node live for this callback.
            // Inspect tags before accessing the extension-specific fields.
            unsafe {
                if internal {
                    let node = &*next.cast::<InternalSync>();
                    assert_eq!(node.s_type, InternalSync::new(false).s_type);
                    assert_eq!(node.enabled, vk::TRUE);
                    next = node.p_next;
                }
                let sync = &*next.cast::<vk::PhysicalDeviceSynchronization2Features<'_>>();
                assert_eq!(
                    sync.s_type,
                    vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES
                );
                assert_eq!(sync.synchronization2, vk::TRUE);
                let reset = &*sync
                    .p_next
                    .cast::<vk::PhysicalDeviceHostQueryResetFeatures<'_>>();
                assert_eq!(
                    reset.s_type,
                    vk::StructureType::PHYSICAL_DEVICE_HOST_QUERY_RESET_FEATURES
                );
                assert_eq!(reset.host_query_reset, vk::TRUE);
                assert_eq!(reset.p_next, original);
            }
        });
        assert_eq!(host.p_next, original);
    }
    assert!(tail.p_next.is_null());
    assert_eq!(tail.timeline_semaphore, vk::TRUE);
}

#[test]
fn ash_queues_match_graphics_and_decode_exports() {
    let mut caps = Capabilities {
        api_version: vk::API_VERSION_1_3,
        internal_sync_supported: 1,
        ffmpeg_sync_queues: 1,
        queue_family_count: 2,
        ..Default::default()
    };
    caps.families[0] = QueueFamily {
        queue_flags: (vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE).as_raw(),
        queue_count: 2,
        video_caps: 0,
    };
    caps.families[1] = QueueFamily {
        queue_flags: vk::QueueFlags::VIDEO_DECODE_KHR.as_raw(),
        queue_count: 1,
        video_caps: 1,
    };
    let ext = VulkanExtensionCaps {
        has_internal_sync: true,
        ..Default::default()
    };
    for (mode, count, flags) in [
        (QueueMode::Auto, 2, 0),
        (
            QueueMode::Shared,
            1,
            VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR,
        ),
    ] {
        let mut plan = plan_vulkan_device(&caps, ext, mode).unwrap();
        let infos = queue_infos(&plan).unwrap();
        assert_eq!(infos.len(), 2);
        for (i, q) in infos.iter().enumerate() {
            assert_eq!(q.queue_family_index, i as u32);
            assert_eq!(q.queue_count, if i == 0 { count } else { 1 });
            assert_eq!(q.flags.as_raw(), flags);
            assert!(!q.p_queue_priorities.is_null());
        }
        plan.raw.create_queues[0].queue_count = 3;
        assert!(queue_infos(&plan).is_err());
    }
}

#[test]
fn dispatch_waits_only_for_signaled_slots_and_destroys_once() {
    static WAITS: AtomicUsize = AtomicUsize::new(0);
    static DESTROYS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn wait(
        _: vk::Device,
        info: *const vk::SemaphoreWaitInfo<'_>,
        timeout: u64,
    ) -> vk::Result {
        // SAFETY: Called synchronously by wait_timeline with one semaphore and value.
        let valid = unsafe {
            (*info).semaphore_count == 1
                && (*(*info).p_semaphores).as_raw() == 77
                && *(*info).p_values == 42
                && timeout == u64::MAX
        };
        WAITS.fetch_add(if valid { 1 } else { 100 }, Ordering::Relaxed);
        vk::Result::SUCCESS
    }
    unsafe extern "system" fn destroy(_: vk::Device, _: *const vk::AllocationCallbacks<'_>) {
        DESTROYS.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: This table dispatches only to the matching test functions.
    let device = unsafe {
        ash::Device::load_with(
            |name| match name.to_bytes() {
                b"vkWaitSemaphores" => wait as vk::PFN_vkWaitSemaphores as *const c_void,
                b"vkDestroyDevice" => destroy as vk::PFN_vkDestroyDevice as *const c_void,
                _ => ptr::null(),
            },
            vk::Device::from_raw(1),
        )
    };
    let owned = LogicalDevice {
        uuid: [0; vk::UUID_SIZE],
        device,
        internal_sync: true,
    };
    // SAFETY: Fake handles are consumed exclusively by the mock table.
    unsafe {
        owned.wait_timeline(0, 0);
        owned.wait_timeline(77, 42);
    }
    assert_eq!(WAITS.load(Ordering::Relaxed), 1);
    drop(owned);
    assert_eq!(DESTROYS.load(Ordering::Relaxed), 1);
}

#[test]
fn probe_matches_video_capabilities_and_adapter_identity() {
    unsafe extern "system" fn properties(
        _: vk::PhysicalDevice,
        out: *mut vk::PhysicalDeviceProperties2<'_>,
    ) {
        // SAFETY: probe links the optional DRM node before the ID node.
        unsafe {
            (*out).properties.api_version = vk::API_VERSION_1_3;
            (*out).properties.vendor_id = 0x1002;
            let mut next = (*out).p_next;
            if (*next.cast::<vk::BaseOutStructure<'_>>()).s_type
                == vk::StructureType::PHYSICAL_DEVICE_DRM_PROPERTIES_EXT
            {
                let drm = &mut *next.cast::<vk::PhysicalDeviceDrmPropertiesEXT<'_>>();
                drm.has_render = vk::TRUE;
                drm.render_minor = 129;
                next = drm.p_next;
            }
            (*next.cast::<vk::PhysicalDeviceIDProperties<'_>>()).device_uuid = [17; vk::UUID_SIZE];
        }
    }

    unsafe extern "system" fn families(
        _: vk::PhysicalDevice,
        count: *mut u32,
        out: *mut vk::QueueFamilyProperties2<'_>,
    ) {
        // SAFETY: ash first requests the count, then supplies two initialized
        // queue descriptions, each with a separate video properties node.
        unsafe {
            if out.is_null() {
                *count = 2;
                return;
            }
            (*out).queue_family_properties.queue_count = 2;
            (*out).queue_family_properties.queue_flags =
                vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
            let decode = &mut *out.add(1);
            decode.queue_family_properties.queue_count = 1;
            decode.queue_family_properties.queue_flags = vk::QueueFlags::VIDEO_DECODE_KHR;
            (*decode
                .p_next
                .cast::<vk::QueueFamilyVideoPropertiesKHR<'_>>())
            .video_codec_operations = vk::VideoCodecOperationFlagsKHR::DECODE_AV1;
        }
    }

    unsafe extern "system" fn features(
        _: vk::PhysicalDevice,
        out: *mut vk::PhysicalDeviceFeatures2<'_>,
    ) {
        // SAFETY: Only the internal sync query calls this function.
        unsafe { (*(*out).p_next.cast::<InternalSync>()).enabled = vk::TRUE };
    }

    // SAFETY: The mock table supplies the exact Vulkan signatures used by probe.
    let instance = unsafe {
        Instance::load_with(
            |name| match name.to_bytes() {
                b"vkGetPhysicalDeviceProperties2" => {
                    properties as vk::PFN_vkGetPhysicalDeviceProperties2 as *const c_void
                }
                b"vkGetPhysicalDeviceQueueFamilyProperties2" => {
                    families as vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties2 as *const c_void
                }
                b"vkGetPhysicalDeviceFeatures2" => {
                    features as vk::PFN_vkGetPhysicalDeviceFeatures2 as *const c_void
                }
                _ => ptr::null(),
            },
            vk::Instance::from_raw(1),
        )
    };
    for enabled in [false, true] {
        let ext = VulkanExtensionCaps {
            has_drm: enabled,
            has_internal_sync: enabled,
            ..Default::default()
        };
        // SAFETY: This mock instance accepts any physical handle.
        let adapter = unsafe { probe(&instance, vk::PhysicalDevice::from_raw(2), ext) };
        let caps = adapter.capabilities;
        assert_eq!(adapter.uuid, [17; vk::UUID_SIZE]);
        assert!(adapter.drm.p_next.is_null());
        assert_eq!(adapter.drm.render_minor, if enabled { 129 } else { 0 });
        assert_eq!(caps.internal_sync_supported, u32::from(enabled));
        assert_eq!(caps.vendor_id, 0x1002);
        assert_eq!(caps.families[0].queue_count, 2);
        assert_eq!(caps.families[0].video_caps, 0);
        assert_eq!(
            caps.families[1].video_caps,
            vk::VideoCodecOperationFlagsKHR::DECODE_AV1.as_raw()
        );
    }
}
