//! Safe, testable Vulkan device/queue planning and hardware decoder selection policy.
//!
//! C (`gpu.h`, `interop.h`) performs only raw Vulkan loader queries, device/queue
//! creation, `libplacebo` import, and FFmpeg/CUDA/VAAPI context setup. All
//! capability checks, queue-family selection, internal-synchronization policy,
//! and decoder backend selection live here in pure Rust so every branch and
//! failure mode can be unit-tested on any host without a GPU.

#![cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]

use anyhow::{Result, bail};
use std::{
    ffi::{CStr, c_char},
    fmt,
};

pub(crate) const VK_MAX_QUEUE_FAMILIES: usize = 64;
pub(crate) const VK_API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);
pub(crate) const VK_QUEUE_GRAPHICS_BIT: u32 = 0x0000_0001;
pub(crate) const VK_QUEUE_COMPUTE_BIT: u32 = 0x0000_0002;
pub(crate) const VK_QUEUE_TRANSFER_BIT: u32 = 0x0000_0004;
pub(crate) const VK_QUEUE_VIDEO_DECODE_BIT_KHR: u32 = 0x0000_0020;
pub(crate) const VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR: u32 = 0x0000_0004;
pub(crate) const VENDOR_ID_NVIDIA: u32 = 0x10de;

const EXT_INTERNAL_SYNC: &[u8] = b"VK_KHR_internally_synchronized_queues";
const EXT_DRM: &[u8] = b"VK_EXT_physical_device_drm";
const EXT_DECODE_H264: &[u8] = b"VK_KHR_video_decode_h264";
const EXT_DECODE_H265: &[u8] = b"VK_KHR_video_decode_h265";
const EXT_DECODE_AV1: &[u8] = b"VK_KHR_video_decode_av1";
const EXT_DECODE_VP9: &[u8] = b"VK_KHR_video_decode_vp9";

/// ABI-matched queue family properties probed by C (`VideoVkQueueFamily`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawVkQueueFamily {
    pub queue_flags: u32,
    pub queue_count: u32,
    pub video_caps: u32,
}

/// ABI-matched physical device capability snapshot probed by C (`VideoVkProbe`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawVkProbe {
    pub api_version: u32,
    pub vendor_id: u32,
    pub queue_family_count: u32,
    pub internal_sync_supported: u32,
    pub ffmpeg_sync_queues: u32,
    pub families: [RawVkQueueFamily; VK_MAX_QUEUE_FAMILIES],
}

impl Default for RawVkProbe {
    fn default() -> Self {
        Self {
            api_version: 0,
            vendor_id: 0,
            queue_family_count: 0,
            internal_sync_supported: 0,
            ffmpeg_sync_queues: 0,
            families: [RawVkQueueFamily::default(); VK_MAX_QUEUE_FAMILIES],
        }
    }
}

/// ABI-matched `VkDeviceQueueCreateInfo` plan entry (`VideoVkQueueCreate`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawVkQueueCreate {
    pub family_index: u32,
    pub queue_count: u32,
}

/// ABI-matched `AVVulkanDeviceQueueFamily` export entry (`VideoVkFfmpegQueue`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawVkFfmpegQueue {
    pub family_index: u32,
    pub num_queues: u32,
    pub flags: u32,
    pub video_caps: u32,
}

/// ABI-matched execution plan consumed by `video_device_create` (`VideoVkPlan`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawVkPlan {
    pub graphics_family: u32,
    pub host_queue: u32,
    pub queue_create_flags: u32,
    pub has_drm_ext: u32,
    pub create_queue_count: u32,
    pub ffmpeg_queue_count: u32,
    pub create_queues: [RawVkQueueCreate; VK_MAX_QUEUE_FAMILIES],
    pub ffmpeg_queues: [RawVkFfmpegQueue; VK_MAX_QUEUE_FAMILIES],
}

impl Default for RawVkPlan {
    fn default() -> Self {
        Self {
            graphics_family: 0,
            host_queue: 0,
            queue_create_flags: 0,
            has_drm_ext: 0,
            create_queue_count: 0,
            ffmpeg_queue_count: 0,
            create_queues: [RawVkQueueCreate::default(); VK_MAX_QUEUE_FAMILIES],
            ffmpeg_queues: [RawVkFfmpegQueue::default(); VK_MAX_QUEUE_FAMILIES],
        }
    }
}

// `gpu.h` statically asserts the same sizes and Vulkan constant values.
const _: () = {
    assert!(std::mem::size_of::<RawVkProbe>() == 20 + VK_MAX_QUEUE_FAMILIES * 12);
    assert!(std::mem::size_of::<RawVkPlan>() == 24 + VK_MAX_QUEUE_FAMILIES * 24);
};

/// Vulkan Video codecs supported by a set of extensions or queues.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VulkanVideoDecodeCaps {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
    pub vp9: bool,
}

impl VulkanVideoDecodeCaps {
    /// `codec_name` is FFmpeg's `avcodec_get_name`, as reported by `MediaInfo`.
    pub(crate) fn supports_codec(self, codec_name: &str) -> bool {
        match codec_name {
            "h264" => self.h264,
            "hevc" => self.hevc,
            "av1" => self.av1,
            "vp9" => self.vp9,
            _ => false,
        }
    }
}

/// Device extensions relevant to native Vulkan setup and interop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VulkanExtensionCaps {
    pub has_internal_sync: bool,
    pub has_drm: bool,
    pub video_decode: VulkanVideoDecodeCaps,
}

impl VulkanExtensionCaps {
    fn observe_bytes(&mut self, name: &[u8]) {
        match name {
            EXT_INTERNAL_SYNC => self.has_internal_sync = true,
            EXT_DRM => self.has_drm = true,
            EXT_DECODE_H264 => self.video_decode.h264 = true,
            EXT_DECODE_H265 => self.video_decode.hevc = true,
            EXT_DECODE_AV1 => self.video_decode.av1 = true,
            EXT_DECODE_VP9 => self.video_decode.vp9 = true,
            _ => {}
        }
    }
}

/// Parses and validates a caller-supplied slice of C extension name pointers.
///
/// Rejects any null pointer so C/Vulkan never dereferences a null entry.
///
/// # Safety
/// Every non-null element in `extensions` must point to a valid NUL-terminated
/// C string for the duration of this call.
pub(crate) unsafe fn parse_extensions(extensions: &[*const c_char]) -> Result<VulkanExtensionCaps> {
    let mut caps = VulkanExtensionCaps::default();
    for (idx, &ptr) in extensions.iter().enumerate() {
        if ptr.is_null() {
            bail!("Vulkan extension entry {idx} is null");
        }
        // SAFETY: Caller guarantees every non-null entry points to a valid
        // NUL-terminated C string. We inspect raw bytes without assuming UTF-8.
        let name = unsafe { CStr::from_ptr(ptr) }.to_bytes();
        caps.observe_bytes(name);
    }
    Ok(caps)
}

/// Queue-sharing policy parsed from `WGPU_VIDEO_QUEUE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueMode {
    /// Prefer two queues on the graphics+compute family; fall back to a shared
    /// queue only if the chosen family exposes a single queue.
    Auto,
    /// Force host and video rendering onto queue index 0 with internal sync.
    Shared,
}

impl QueueMode {
    pub(crate) fn from_env_str(value: Option<&str>) -> Self {
        match value {
            Some("shared") => Self::Shared,
            _ => Self::Auto,
        }
    }

    pub(crate) fn from_env() -> Self {
        Self::from_env_str(std::env::var("WGPU_VIDEO_QUEUE").ok().as_deref())
    }
}

/// Structured reasons why a Vulkan physical device cannot be used for video interop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VulkanPlanError {
    UnsupportedApiVersion {
        found: u32,
        minimum: u32,
    },
    NoQueueFamilies,
    TooManyQueueFamilies {
        count: u32,
        max: usize,
    },
    NoGraphicsComputeQueue,
    InternalSyncUnavailable {
        forced_shared: bool,
        single_queue_family: bool,
        ffmpeg_requires_internal: bool,
    },
}

impl fmt::Display for VulkanPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnsupportedApiVersion { found, minimum } => write!(
                f,
                "Vulkan API version 0x{found:x} is below required minimum 0x{minimum:x} (1.3)"
            ),
            Self::NoQueueFamilies => {
                f.write_str("Vulkan physical device reported 0 queue families")
            }
            Self::TooManyQueueFamilies { count, max } => write!(
                f,
                "Vulkan physical device reported {count} queue families (maximum supported: {max})"
            ),
            Self::NoGraphicsComputeQueue => {
                f.write_str("no Vulkan graphics+compute queue family with nonzero queue count")
            }
            Self::InternalSyncUnavailable {
                forced_shared,
                single_queue_family,
                ffmpeg_requires_internal,
            } => write!(
                f,
                "Vulkan internal queue synchronization is required \
                 (forced_shared={forced_shared}, single_queue_family={single_queue_family}, \
                 ffmpeg_requires_internal={ffmpeg_requires_internal}) but unavailable"
            ),
        }
    }
}

impl std::error::Error for VulkanPlanError {}

/// Validated Vulkan device creation plan and cached device capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VulkanDevicePlan {
    pub raw: RawVkPlan,
    pub vendor_id: u32,
    pub video_decode_caps: VulkanVideoDecodeCaps,
}

impl VulkanDevicePlan {
    pub(crate) fn graphics_family(&self) -> u32 {
        self.raw.graphics_family
    }

    pub(crate) fn host_queue(&self) -> u32 {
        self.raw.host_queue
    }

    pub(crate) fn internally_synchronized(&self) -> bool {
        self.raw.queue_create_flags != 0
    }
}

/// Computes the Vulkan logical-device queue plan from probed physical-device
/// properties, negotiated extensions, and queue-sharing mode.
pub(crate) fn plan_vulkan_device(
    probe: &RawVkProbe,
    ext_caps: VulkanExtensionCaps,
    queue_mode: QueueMode,
) -> std::result::Result<VulkanDevicePlan, VulkanPlanError> {
    if probe.api_version < VK_API_VERSION_1_3 {
        return Err(VulkanPlanError::UnsupportedApiVersion {
            found: probe.api_version,
            minimum: VK_API_VERSION_1_3,
        });
    }
    let count = probe.queue_family_count as usize;
    if count == 0 {
        return Err(VulkanPlanError::NoQueueFamilies);
    }
    if count > VK_MAX_QUEUE_FAMILIES {
        return Err(VulkanPlanError::TooManyQueueFamilies {
            count: probe.queue_family_count,
            max: VK_MAX_QUEUE_FAMILIES,
        });
    }

    let families = &probe.families[..count];
    let both = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
    let mut graphics_family: Option<usize> = None;
    for (idx, q) in families.iter().enumerate() {
        if (q.queue_flags & both) != both || q.queue_count == 0 {
            continue;
        }
        if graphics_family.is_none() || q.queue_count >= 2 {
            graphics_family = Some(idx);
        }
        if q.queue_count >= 2 {
            break;
        }
    }
    let Some(graphics_idx) = graphics_family else {
        return Err(VulkanPlanError::NoGraphicsComputeQueue);
    };

    let forced_shared = queue_mode == QueueMode::Shared;
    let single_queue_family = families[graphics_idx].queue_count < 2;
    let shared = forced_shared || single_queue_family;
    let host_queue = u32::from(!shared);

    // Once FFmpeg's queue lock callbacks disappear (FF_API_VULKAN_SYNC_QUEUES == 0),
    // even a dedicated media queue needs internal synchronization with libplacebo.
    let ffmpeg_requires_internal = probe.ffmpeg_sync_queues == 0;
    let need_internal = shared || ffmpeg_requires_internal;
    let queue_create_flags = if need_internal {
        if !ext_caps.has_internal_sync || probe.internal_sync_supported == 0 {
            return Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared,
                single_queue_family,
                ffmpeg_requires_internal,
            });
        }
        VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR
    } else {
        0
    };

    let mut raw = RawVkPlan {
        graphics_family: graphics_idx as u32,
        host_queue,
        queue_create_flags,
        has_drm_ext: u32::from(ext_caps.has_drm),
        ..RawVkPlan::default()
    };

    let mut decode_ops = 0;
    for (idx, q) in families.iter().enumerate() {
        let is_graphics = idx == graphics_idx;
        let is_video_decode =
            (q.queue_flags & VK_QUEUE_VIDEO_DECODE_BIT_KHR) != 0 && q.queue_count > 0;

        if is_video_decode {
            decode_ops |= q.video_caps;
        }
        if is_graphics || is_video_decode {
            let create_idx = raw.create_queue_count as usize;
            raw.create_queues[create_idx] = RawVkQueueCreate {
                family_index: idx as u32,
                queue_count: if is_graphics { host_queue + 1 } else { 1 },
            };
            raw.create_queue_count += 1;
        }

        let mut used_flags = if is_video_decode {
            VK_QUEUE_VIDEO_DECODE_BIT_KHR
        } else {
            0
        };
        if is_graphics {
            used_flags |= VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT;
        }
        if used_flags != 0 {
            let ff_idx = raw.ffmpeg_queue_count as usize;
            raw.ffmpeg_queues[ff_idx] = RawVkFfmpegQueue {
                family_index: idx as u32,
                num_queues: 1,
                flags: used_flags,
                video_caps: q.video_caps,
            };
            raw.ffmpeg_queue_count += 1;
        }
    }

    // A codec extension alone cannot decode a frame. At least one of the
    // queues exported to FFmpeg must support the corresponding operation.
    let enabled = ext_caps.video_decode;
    Ok(VulkanDevicePlan {
        raw,
        vendor_id: probe.vendor_id,
        video_decode_caps: VulkanVideoDecodeCaps {
            h264: enabled.h264 && decode_ops & 1 != 0,
            hevc: enabled.hevc && decode_ops & 2 != 0,
            av1: enabled.av1 && decode_ops & 4 != 0,
            vp9: enabled.vp9 && decode_ops & 8 != 0,
        },
    })
}

/// Hardware decode backend selected for a Vulkan renderer on Linux.
///
/// Numeric discriminants match `VIDEO_VK_DECODE_*` in `gpu.h` / `interop.h`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VulkanDecodeBackend {
    Software = 0,
    VulkanVideo = 1,
    Nvdec = 2,
    Vaapi = 3,
}

impl VulkanDecodeBackend {
    pub(crate) const fn as_native(self) -> i32 {
        self as i32
    }
}

/// Selects the Linux hardware decoder backend for a video stream.
///
/// Preserves the existing policy from `interop.h`:
/// - Non-NVIDIA adapters with no `WGPU_VIDEO_DECODER` override use Vulkan Video
///   when both the enabled extensions and a decode queue support the codec.
/// - NVIDIA (`0x10de`) prefers NVDEC + explicit CUDA-to-Vulkan device transfer
///   because FFmpeg allocates separate DPB images even on coincident-output profiles.
/// - `WGPU_VIDEO_DECODER=software` forces software decoding.
/// - Any other `WGPU_VIDEO_DECODER` override bypasses Vulkan Video and uses the
///   vendor-matched native backend (NVDEC on NVIDIA, VAAPI elsewhere).
pub(crate) fn select_decoder_backend(
    vendor_id: u32,
    caps: VulkanVideoDecodeCaps,
    codec_name: &str,
    env_override: Option<&str>,
) -> VulkanDecodeBackend {
    let is_nvidia = vendor_id == VENDOR_ID_NVIDIA;
    match env_override {
        Some("software") => VulkanDecodeBackend::Software,
        None if !is_nvidia && caps.supports_codec(codec_name) => VulkanDecodeBackend::VulkanVideo,
        _ if is_nvidia => VulkanDecodeBackend::Nvdec,
        _ => VulkanDecodeBackend::Vaapi,
    }
}

pub(crate) fn select_decoder_backend_from_env(
    vendor_id: u32,
    caps: VulkanVideoDecodeCaps,
    codec_name: &str,
) -> VulkanDecodeBackend {
    let override_val = std::env::var("WGPU_VIDEO_DECODER").ok();
    select_decoder_backend(vendor_id, caps, codec_name, override_val.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn make_probe(families: &[RawVkQueueFamily]) -> RawVkProbe {
        let mut probe = RawVkProbe {
            api_version: VK_API_VERSION_1_3,
            vendor_id: 0x1002, // AMD
            queue_family_count: families.len() as u32,
            internal_sync_supported: 0,
            ffmpeg_sync_queues: 1,
            ..RawVkProbe::default()
        };
        for (i, &f) in families.iter().enumerate().take(VK_MAX_QUEUE_FAMILIES) {
            probe.families[i] = f;
        }
        probe
    }

    fn qf(flags: u32, count: u32, video_caps: u32) -> RawVkQueueFamily {
        RawVkQueueFamily {
            queue_flags: flags,
            queue_count: count,
            video_caps,
        }
    }

    #[test]
    fn rejects_vulkan_below_1_3() {
        let mut probe = make_probe(&[qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0)]);
        probe.api_version = (1 << 22) | (2 << 12); // Vulkan 1.2
        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::UnsupportedApiVersion {
                found: (1 << 22) | (2 << 12),
                minimum: VK_API_VERSION_1_3,
            })
        );

        // 1.3 and 1.4 both succeed.
        probe.api_version = VK_API_VERSION_1_3;
        assert!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto).is_ok()
        );
        probe.api_version = (1 << 22) | (4 << 12);
        assert!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto).is_ok()
        );
    }

    #[test]
    fn rejects_zero_and_excess_queue_families() {
        let empty = make_probe(&[]);
        assert_eq!(
            plan_vulkan_device(&empty, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::NoQueueFamilies)
        );

        let mut too_many = make_probe(&[qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0)]);
        too_many.queue_family_count = (VK_MAX_QUEUE_FAMILIES + 1) as u32;
        assert_eq!(
            plan_vulkan_device(&too_many, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::TooManyQueueFamilies { count: 65, max: 64 })
        );

        // Exact upper bound (64) succeeds.
        let max_families = [qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0); 64];
        let at_limit = make_probe(&max_families);
        let plan =
            plan_vulkan_device(&at_limit, VulkanExtensionCaps::default(), QueueMode::Auto).unwrap();
        assert_eq!(plan.graphics_family(), 0);
        assert_eq!(plan.raw.create_queue_count, 1);
    }

    #[test]
    fn prefers_multi_queue_graphics_compute_family_over_single_queue_and_incomplete_families() {
        let probe = make_probe(&[
            qf(VK_QUEUE_TRANSFER_BIT, 4, 0),
            qf(VK_QUEUE_COMPUTE_BIT, 4, 0),
            qf(VK_QUEUE_GRAPHICS_BIT, 4, 0),
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 0, 0), // 0 queues: invalid
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 1, 0), // fallback candidate
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0), // preferred >= 2
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 8, 0), // later >= 2 ignored
        ]);
        let plan =
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto).unwrap();
        assert_eq!(plan.graphics_family(), 5);
        assert_eq!(plan.host_queue(), 1);
        assert!(!plan.internally_synchronized());
        assert_eq!(plan.raw.create_queue_count, 1);
        assert_eq!(
            plan.raw.create_queues[0],
            RawVkQueueCreate {
                family_index: 5,
                queue_count: 2,
            }
        );
    }

    #[test]
    fn rejects_when_no_usable_graphics_compute_family_exists() {
        let probe = make_probe(&[
            qf(VK_QUEUE_GRAPHICS_BIT, 2, 0),
            qf(VK_QUEUE_COMPUTE_BIT, 2, 0),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x1),
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 0, 0),
        ]);
        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::NoGraphicsComputeQueue)
        );
    }

    #[test]
    fn single_queue_family_falls_back_to_first_and_requires_internal_sync() {
        let mut probe = make_probe(&[
            qf(VK_QUEUE_TRANSFER_BIT, 2, 0),
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 1, 0),
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 1, 0),
        ]);

        // Without extension or feature, shared queue is rejected.
        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared: false,
                single_queue_family: true,
                ffmpeg_requires_internal: false,
            })
        );

        // Extension present, but physical device feature is false -> rejected.
        let ext = VulkanExtensionCaps {
            has_internal_sync: true,
            ..Default::default()
        };
        assert_eq!(
            plan_vulkan_device(&probe, ext, QueueMode::Auto),
            Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared: false,
                single_queue_family: true,
                ffmpeg_requires_internal: false,
            })
        );

        // Feature true, but extension NOT enabled -> rejected.
        probe.internal_sync_supported = 1;
        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared: false,
                single_queue_family: true,
                ffmpeg_requires_internal: false,
            })
        );

        // Both extension and feature present -> succeeds on first G|C family (index 1).
        let plan = plan_vulkan_device(&probe, ext, QueueMode::Auto).unwrap();
        assert_eq!(plan.graphics_family(), 1);
        assert_eq!(plan.host_queue(), 0);
        assert!(plan.internally_synchronized());
        assert_eq!(
            plan.raw.queue_create_flags,
            VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR
        );
        assert_eq!(plan.raw.create_queues[0].queue_count, 1);
    }

    #[test]
    fn forced_shared_mode_uses_queue_zero_even_when_multiple_queues_exist() {
        let mut probe = make_probe(&[qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 4, 0)]);
        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Shared),
            Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared: true,
                single_queue_family: false,
                ffmpeg_requires_internal: false,
            })
        );

        probe.internal_sync_supported = 1;
        let ext = VulkanExtensionCaps {
            has_internal_sync: true,
            ..Default::default()
        };
        let plan = plan_vulkan_device(&probe, ext, QueueMode::Shared).unwrap();
        assert_eq!(plan.host_queue(), 0);
        assert!(plan.internally_synchronized());
        assert_eq!(plan.raw.create_queues[0].queue_count, 1);
    }

    #[test]
    fn ffmpeg_without_sync_callbacks_requires_internal_sync_on_dedicated_queues() {
        let mut probe = make_probe(&[qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0)]);
        probe.ffmpeg_sync_queues = 0;

        assert_eq!(
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto),
            Err(VulkanPlanError::InternalSyncUnavailable {
                forced_shared: false,
                single_queue_family: false,
                ffmpeg_requires_internal: true,
            })
        );

        probe.internal_sync_supported = 1;
        let ext = VulkanExtensionCaps {
            has_internal_sync: true,
            ..Default::default()
        };
        let plan = plan_vulkan_device(&probe, ext, QueueMode::Auto).unwrap();
        assert_eq!(plan.host_queue(), 1);
        assert!(plan.internally_synchronized());
        assert_eq!(plan.raw.create_queues[0].queue_count, 2);
    }

    #[test]
    fn includes_video_decode_families_and_skips_zero_count_decode_families() {
        let probe = make_probe(&[
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0),
            qf(VK_QUEUE_TRANSFER_BIT, 2, 0),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 0, 0x0f), // 0 queues: safely skipped
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x05),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 2, 0x0a),
        ]);
        let ext = VulkanExtensionCaps {
            has_drm: true,
            ..Default::default()
        };
        let plan = plan_vulkan_device(&probe, ext, QueueMode::Auto).unwrap();
        assert_eq!(plan.raw.has_drm_ext, 1);
        assert_eq!(plan.raw.create_queue_count, 3);
        assert_eq!(
            &plan.raw.create_queues[..3],
            &[
                RawVkQueueCreate {
                    family_index: 0,
                    queue_count: 2,
                },
                RawVkQueueCreate {
                    family_index: 3,
                    queue_count: 1,
                },
                RawVkQueueCreate {
                    family_index: 4,
                    queue_count: 1,
                },
            ]
        );
        assert_eq!(plan.raw.ffmpeg_queue_count, 3);
        assert_eq!(
            &plan.raw.ffmpeg_queues[..3],
            &[
                RawVkFfmpegQueue {
                    family_index: 0,
                    num_queues: 1,
                    flags: VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT,
                    video_caps: 0,
                },
                RawVkFfmpegQueue {
                    family_index: 3,
                    num_queues: 1,
                    flags: VK_QUEUE_VIDEO_DECODE_BIT_KHR,
                    video_caps: 0x05,
                },
                RawVkFfmpegQueue {
                    family_index: 4,
                    num_queues: 1,
                    flags: VK_QUEUE_VIDEO_DECODE_BIT_KHR,
                    video_caps: 0x0a,
                },
            ]
        );
    }

    #[test]
    fn combined_graphics_and_video_decode_family_is_emitted_once() {
        let probe = make_probe(&[qf(
            VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_VIDEO_DECODE_BIT_KHR,
            2,
            0x03,
        )]);
        let plan =
            plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto).unwrap();
        assert_eq!(plan.raw.create_queue_count, 1);
        assert_eq!(plan.raw.ffmpeg_queue_count, 1);
        assert_eq!(
            plan.raw.ffmpeg_queues[0],
            RawVkFfmpegQueue {
                family_index: 0,
                num_queues: 1,
                flags: VK_QUEUE_GRAPHICS_BIT
                    | VK_QUEUE_COMPUTE_BIT
                    | VK_QUEUE_TRANSFER_BIT
                    | VK_QUEUE_VIDEO_DECODE_BIT_KHR,
                video_caps: 0x03,
            }
        );
    }

    #[test]
    fn queue_mode_parses_env_strings() {
        assert_eq!(QueueMode::from_env_str(None), QueueMode::Auto);
        assert_eq!(QueueMode::from_env_str(Some("")), QueueMode::Auto);
        assert_eq!(QueueMode::from_env_str(Some("dedicated")), QueueMode::Auto);
        assert_eq!(QueueMode::from_env_str(Some("SHARED")), QueueMode::Auto);
        assert_eq!(QueueMode::from_env_str(Some("shared")), QueueMode::Shared);
    }

    #[test]
    fn parse_extensions_detects_capabilities_and_rejects_null_entries() {
        let owned: Vec<CString> = [
            "VK_KHR_swapchain",
            "VK_KHR_internally_synchronized_queues",
            "VK_EXT_physical_device_drm",
            "VK_KHR_video_decode_h264",
            "VK_KHR_video_decode_h265",
            "VK_KHR_video_decode_av1",
            "VK_KHR_video_decode_vp9",
            "VK_KHR_video_decode_h264", // duplicate
        ]
        .into_iter()
        .map(|s| CString::new(s).unwrap())
        .collect();
        let ptrs: Vec<*const c_char> = owned.iter().map(|s| s.as_ptr()).collect();

        // SAFETY: All pointers point into `owned` valid CStrings.
        let caps = unsafe { parse_extensions(&ptrs) }.unwrap();
        assert!(caps.has_internal_sync);
        assert!(caps.has_drm);
        assert!(caps.video_decode.h264);
        assert!(caps.video_decode.hevc);
        assert!(caps.video_decode.av1);
        assert!(caps.video_decode.vp9);

        // Non-UTF-8 extension bytes are safely ignored.
        let bad_utf8 = [0xffu8, 0xfe, 0];
        let mixed = [bad_utf8.as_ptr().cast::<c_char>()];
        // SAFETY: `bad_utf8` is a live NUL-terminated stack array.
        let empty = unsafe { parse_extensions(&mixed) }.unwrap();
        assert_eq!(empty, VulkanExtensionCaps::default());

        // Null pointer entry is rejected cleanly.
        let with_null = [ptrs[0], std::ptr::null()];
        // SAFETY: `ptrs[0]` is a valid CString and the second entry is NULL,
        // which `parse_extensions` explicitly rejects before dereferencing.
        assert!(unsafe { parse_extensions(&with_null) }.is_err());
    }

    #[test]
    fn decoder_requires_both_a_codec_extension_and_a_usable_queue() {
        let probe = make_probe(&[
            qf(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 2, 0),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 0, 0x02),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x05),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x08),
        ]);
        let mut ext = VulkanExtensionCaps::default();
        for name in [EXT_DECODE_H264, EXT_DECODE_H265, EXT_DECODE_VP9] {
            ext.observe_bytes(name);
        }
        let plan = plan_vulkan_device(&probe, ext, QueueMode::Auto).unwrap();
        let backend =
            |codec| select_decoder_backend(plan.vendor_id, plan.video_decode_caps, codec, None);
        assert_eq!(backend("h264"), VulkanDecodeBackend::VulkanVideo);
        assert_eq!(backend("vp9"), VulkanDecodeBackend::VulkanVideo);
        assert_eq!(backend("hevc"), VulkanDecodeBackend::Vaapi);
        assert_eq!(backend("av1"), VulkanDecodeBackend::Vaapi);
    }

    #[test]
    fn select_decoder_backend_covers_vendor_codecs_and_overrides() {
        let all_vk = VulkanVideoDecodeCaps {
            h264: true,
            hevc: true,
            av1: true,
            vp9: true,
        };
        let only_hevc = VulkanVideoDecodeCaps {
            hevc: true,
            ..Default::default()
        };

        // Non-NVIDIA uses Vulkan Video when codec extension is enabled.
        for codec in ["h264", "hevc", "av1", "vp9"] {
            assert_eq!(
                select_decoder_backend(0x1002, all_vk, codec, None),
                VulkanDecodeBackend::VulkanVideo
            );
        }
        // Missing codec extension or unsupported codec falls back to VAAPI.
        assert_eq!(
            select_decoder_backend(0x8086, only_hevc, "h264", None),
            VulkanDecodeBackend::Vaapi
        );
        assert_eq!(
            select_decoder_backend(0x8086, only_hevc, "hevc", None),
            VulkanDecodeBackend::VulkanVideo
        );
        assert_eq!(
            select_decoder_backend(0x1002, all_vk, "mpeg2video", None),
            VulkanDecodeBackend::Vaapi
        );

        // NVIDIA prefers NVDEC even when Vulkan Video extensions are enabled.
        for codec in ["h264", "hevc", "av1", "vp9", "mpeg2video"] {
            assert_eq!(
                select_decoder_backend(VENDOR_ID_NVIDIA, all_vk, codec, None),
                VulkanDecodeBackend::Nvdec
            );
        }

        // Software override disables hardware decoding on all vendors.
        assert_eq!(
            select_decoder_backend(0x1002, all_vk, "h264", Some("software")),
            VulkanDecodeBackend::Software
        );
        assert_eq!(
            select_decoder_backend(VENDOR_ID_NVIDIA, all_vk, "hevc", Some("software")),
            VulkanDecodeBackend::Software
        );

        // Non-software overrides bypass Vulkan Video and pick vendor-matched backend.
        assert_eq!(
            select_decoder_backend(0x1002, all_vk, "h264", Some("vaapi")),
            VulkanDecodeBackend::Vaapi
        );
        assert_eq!(
            select_decoder_backend(0x1002, all_vk, "h264", Some("")),
            VulkanDecodeBackend::Vaapi
        );
        assert_eq!(
            select_decoder_backend(VENDOR_ID_NVIDIA, all_vk, "h264", Some("nvdec")),
            VulkanDecodeBackend::Nvdec
        );
    }

    /// Every plan Rust emits must pass the C validator in `gpu.h`, so the two
    /// sides cannot drift apart silently.
    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn every_rust_plan_passes_native_validator() {
        const GC: u32 = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
        let kinds = [
            qf(GC, 1, 0),
            qf(GC, 2, 0),
            qf(GC | VK_QUEUE_VIDEO_DECODE_BIT_KHR, 4, 0x3),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x5),
            qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 0, 0x5),
            qf(VK_QUEUE_TRANSFER_BIT, 2, 0),
        ];
        let valid = |plan: &RawVkPlan| {
            // SAFETY: `plan` is a live, fully initialized `RawVkPlan`.
            unsafe { crate::ffi::video_vk_plan_valid(plan) != 0 }
        };
        let mut accepted = 0;
        for len in 1..=4u32 {
            for mut code in 0..kinds.len().pow(len) {
                let families: Vec<_> = (0..len)
                    .map(|_| {
                        let f = kinds[code % kinds.len()];
                        code /= kinds.len();
                        f
                    })
                    .collect();
                let mut probe = make_probe(&families);
                for (sync, ffmpeg_locks, mode) in [
                    (false, 1, QueueMode::Auto),
                    (true, 1, QueueMode::Auto),
                    (true, 0, QueueMode::Auto),
                    (true, 1, QueueMode::Shared),
                ] {
                    probe.internal_sync_supported = u32::from(sync);
                    probe.ffmpeg_sync_queues = ffmpeg_locks;
                    let ext = VulkanExtensionCaps {
                        has_internal_sync: sync,
                        ..Default::default()
                    };
                    if let Ok(plan) = plan_vulkan_device(&probe, ext, mode) {
                        assert!(valid(&plan.raw), "{families:?} {mode:?}: {plan:?}");
                        accepted += 1;
                    }
                }
            }
        }
        assert!(accepted > 1000, "only {accepted} plans exercised");

        let probe = make_probe(&[qf(GC, 2, 0), qf(VK_QUEUE_VIDEO_DECODE_BIT_KHR, 1, 0x1)]);
        let plan = plan_vulkan_device(&probe, VulkanExtensionCaps::default(), QueueMode::Auto)
            .unwrap()
            .raw;
        assert!(valid(&plan));
        let mut duplicate = plan;
        duplicate.create_queues[1].family_index = 0;
        assert!(!valid(&duplicate), "repeated queue family");
        let mut uncreated = plan;
        uncreated.ffmpeg_queues[1].family_index = 7;
        assert!(!valid(&uncreated), "FFmpeg queue on a family never created");
        let mut unsynced_shared = plan;
        unsynced_shared.host_queue = 0;
        unsynced_shared.create_queues[0].queue_count = 1;
        assert!(
            !valid(&unsynced_shared),
            "shared queue without internal sync"
        );
    }
}
