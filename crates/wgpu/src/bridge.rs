#[cfg(windows)]
use super::dx_texture;
use super::{import, wgpu};
#[cfg(not(any(windows, target_os = "macos")))]
use crate::vulkan;
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use videox::{Device as Native, FrameLease, Pixels};

/// How long importing a frame waits for its render before giving up on it.
#[cfg(not(any(windows, target_os = "macos")))]
const RENDER_TIMEOUT_NS: u64 = 2_000_000_000;

fn frame_texture_format(hdr: bool) -> wgpu::TextureFormat {
    if hdr {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    }
}

fn validate_frame_extent(width: u32, height: u32, max_dim: u32) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && width <= max_dim && height <= max_dim,
        "frame extent {width}x{height} out of device limits (1..={max_dim})"
    );
    Ok(())
}

fn rgba_upload_layout(width: u32, height: u32, bytes_len: usize) -> Result<(u32, usize)> {
    let bytes_per_row = width.checked_mul(4).context("RGBA row stride overflow")?;
    let expected_len = (bytes_per_row as usize)
        .checked_mul(height as usize)
        .context("RGBA buffer size overflow")?;
    ensure!(
        bytes_len >= expected_len,
        "RGBA buffer smaller than frame extent"
    );
    Ok((bytes_per_row, expected_len))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn validate_vulkan_handles(image: u64, sem: u64, value: u64) -> Result<()> {
    ensure!(
        image != 0 && sem != 0 && value != 0,
        "empty Vulkan frame handle"
    );
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn non_null_handle_addr(handle: u64, kind: &str) -> Result<usize> {
    usize::try_from(handle)
        .ok()
        .filter(|&addr| addr != 0)
        .with_context(|| format!("empty {kind}"))
}

/// Host `wgpu` device and queue paired with an optional native video [`Device`](Native).
#[derive(Clone)]
pub struct Output {
    device: wgpu::Device,
    queue: wgpu::Queue,
    native: Option<Arc<Native>>,
}

impl Output {
    /// Wrap an existing host `wgpu` device and queue for CPU RGBA texture uploads.
    pub fn attach(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            native: None,
        }
    }
    /// The host `wgpu` device.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    /// The host `wgpu` queue.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    /// Native video device to pass to `Player::builder(...).device(...)`, or
    /// `None` when attached for CPU uploads only.
    pub fn native(&self) -> Option<Arc<Native>> {
        self.native.clone()
    }

    /// Negotiate a shared Vulkan device before the host creates its renderer.
    /// On failure, request a regular device from `adapter` and call
    /// [`Self::attach`] for CPU RGBA uploads.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn negotiate(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Result<Self> {
        use ash::vk::{self, Handle};
        use wgpu::hal::api::Vulkan;
        ensure!(
            adapter.features().contains(desc.required_features),
            "unsupported host features"
        );
        ensure!(
            desc.required_limits.check_limits(&adapter.limits()),
            "unsupported host limits"
        );
        // SAFETY: Accessing the adapter's Vulkan HAL handle; the returned guard is
        // dropped before `create_device_from_hal` acquires internal adapter state.
        let hal = unsafe { adapter.as_hal::<Vulkan>() }.context("not a Vulkan adapter")?;
        let instance = hal.shared_instance().raw_instance();
        let mut extensions = hal.required_device_extensions(desc.required_features);
        let capabilities = hal.physical_device_capabilities();
        for name in [
            c"VK_KHR_internally_synchronized_queues",
            c"VK_EXT_physical_device_drm",
            c"VK_KHR_video_queue",
            c"VK_KHR_video_decode_queue",
            c"VK_KHR_video_decode_h264",
            c"VK_KHR_video_decode_h265",
            c"VK_KHR_video_decode_av1",
            c"VK_KHR_video_decode_vp9",
            c"VK_KHR_external_memory_fd",
            c"VK_EXT_external_memory_dma_buf",
            c"VK_EXT_image_drm_format_modifier",
            c"VK_KHR_external_semaphore_fd",
        ] {
            if capabilities.supports_extension(name) && !extensions.contains(&name) {
                extensions.push(name)
            }
        }
        let mut features = hal.physical_device_features(&extensions, desc.required_features);
        let mut required = vk::PhysicalDeviceFeatures2::default().features(features.get_core());
        let info = features.add_to_device_create(vk::DeviceCreateInfo::default());
        required.p_next = info.p_next.cast_mut();
        let names = extensions
            .iter()
            .map(|name| name.as_ptr())
            .collect::<Vec<_>>();
        // SAFETY: `instance` and `hal.raw_physical_device()` are live handles from
        // `adapter`. Every pointer in `names` is a `'static` extension name supported
        // by this physical device. `required` and the `features` chain it points into
        // remain live for the duration of `Native::new`. Passing `adapter.clone()` as
        // `owner` keeps the `VkInstance` alive until after `Device::drop`.
        let native = unsafe {
            Native::new(
                instance.handle().as_raw(),
                hal.raw_physical_device().as_raw(),
                &names,
                (&raw const required).cast(),
                adapter.clone(),
            )
        }?;
        // SAFETY: `native.handle()` is the live `VkDevice` just created on `instance`
        // by `Native::new`, and `instance.fp_v1_0()` is the matching Vulkan 1.0 loader table.
        let raw =
            unsafe { ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(native.handle())) };
        let (raw, owner) = vulkan::register(raw, &native);
        // SAFETY: `raw` was created on `hal.raw_physical_device()` with `extensions`,
        // `desc.required_features`, and `native.family()` / `native.host_queue()`.
        // Moving `owner` into the drop callback keeps `native` (and its `VkDevice`)
        // alive until `wgpu-hal` finishes destroying the device. Shared queues use
        // `VK_KHR_internally_synchronized_queues` via `vulkan::register`.
        let opened = unsafe {
            hal.device_from_raw(
                raw,
                Some(Box::new(move || drop(owner))),
                &extensions,
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                native.family(),
                native.host_queue(),
            )
        }?;
        drop(hal);
        // SAFETY: `opened` was constructed from `adapter`'s Vulkan HAL with features
        // and limits already checked against `adapter` above.
        let (device, queue) = unsafe { adapter.create_device_from_hal::<Vulkan>(opened, desc) }?;
        Ok(Self {
            device,
            queue,
            native: Some(native),
        })
    }

    /// Import a [`FrameLease`] as a read-only sampled `wgpu::Texture`, or upload
    /// packed CPU RGBA bytes when `frame.pixels` is [`Pixels::Rgba`]. Cloning the
    /// texture or retaining a bind group extends the underlying lease lifetime,
    /// including across seeks. Release replaced views so GPU slots can return to
    /// the decoder pool.
    pub fn texture(&self, frame: FrameLease) -> Result<wgpu::Texture> {
        validate_frame_extent(
            frame.width,
            frame.height,
            self.device.limits().max_texture_dimension_2d,
        )?;
        let hdr = matches!(&frame.pixels, Pixels::Gpu(f) if f.hdr());
        let mut desc = descriptor!(wgpu::TextureDescriptor {
            label: Some("video frame"),
            size: wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: frame_texture_format(hdr),
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[]
        });
        match frame.pixels {
            Pixels::Rgba(bytes) => {
                let (bytes_per_row, expected_len) =
                    rgba_upload_layout(frame.width, frame.height, bytes.len())?;
                desc.usage |= wgpu::TextureUsages::COPY_DST;
                let texture = self.device.create_texture(&desc);
                self.queue.write_texture(
                    texture.as_image_copy(),
                    &bytes[..expected_len],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bytes_per_row),
                        rows_per_image: None,
                    },
                    desc.size,
                );
                Ok(texture)
            }
            Pixels::Gpu(f) => {
                ensure!(
                    self.native
                        .as_ref()
                        .is_some_and(|d| Arc::ptr_eq(d, f.device())),
                    "GPU device mismatch"
                );
                ensure!(
                    f.size() == (frame.width, frame.height),
                    "frame extent mismatch"
                );
                self.import_gpu(f, &desc)
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn import_gpu(
        &self,
        f: videox::GpuFrame,
        desc: &wgpu::TextureDescriptor<'_>,
    ) -> Result<wgpu::Texture> {
        use ash::vk::{self, Handle};
        use wgpu::hal::{self, api::Vulkan};
        let (sem, value) = f.ready();
        validate_vulkan_handles(f.image(), sem, value)?;
        let image = vk::Image::from_raw(f.image());
        // A semaphore wait only orders the commands of the batch that carries it, and the
        // batch below carries none: the frame that samples this texture is a later one. So
        // the render is waited for here, before the texture can reach any submission.
        // Without it a texture still being written can be sampled, and a reused slot then
        // shows part of its previous picture. A frame rendered ahead of display, the usual
        // case, has long been signaled and costs one query.
        // SAFETY: `sem` is a live timeline semaphore on this Vulkan device, owned by
        // `f`, and `value` is the signal libplacebo submitted for this render.
        let waited = unsafe {
            let semaphores = [vk::Semaphore::from_raw(sem)];
            let values = [value];
            let wait = vk::SemaphoreWaitInfo::default()
                .semaphores(&semaphores)
                .values(&values);
            self.device
                .as_hal::<Vulkan>()
                .context("not a Vulkan device")?
                .raw_device()
                .wait_semaphores(&wait, RENDER_TIMEOUT_NS)
        };
        if let Err(e) = waited {
            anyhow::bail!("video frame render did not finish: {e}");
        }
        let retained = Arc::new(f);
        let owned = retained.clone();
        let hd = descriptor!(hal::TextureDescriptor {
            label: None,
            size: desc.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: desc.dimension,
            format: desc.format,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: hal::MemoryFlags::empty(),
            view_formats: vec![]
        });
        // SAFETY: `image` was created on `self.native` (verified via `Arc::ptr_eq`)
        // with format/extent matching `hd` and is owned externally by `owned`,
        // which stays alive until `wgpu-hal` invokes the drop callback.
        let raw = unsafe {
            self.device
                .as_hal::<Vulkan>()
                .context("not a Vulkan device")?
                .texture_from_raw(
                    image,
                    &hd,
                    Some(Box::new(move || drop(owned))),
                    hal::vulkan::TextureMemory::External,
                )
        };
        // SAFETY: `sem` is a live timeline semaphore on this Vulkan device owned
        // by `retained`; libplacebo signaled `value` after transitioning `image`
        // to `SHADER_READ_ONLY_OPTIMAL`. The HAL queue guard drops before `submit`.
        unsafe {
            self.queue
                .as_hal::<Vulkan>()
                .context("not a Vulkan queue")?
                .add_wait_semaphore(
                    vk::Semaphore::from_raw(sem),
                    Some(value),
                    vk::PipelineStageFlags::ALL_COMMANDS,
                );
        }
        // Submit now so even an unused texture has a definite semaphore
        // retirement point.
        self.queue.submit([]);
        self.queue.on_submitted_work_done(move || drop(retained));
        // SAFETY: `raw` belongs to `self.device`, matches `desc`, was fully
        // written by libplacebo, and is in `SHADER_READ_ONLY_OPTIMAL` (`RESOURCE`),
        // synchronized by the timeline semaphore wait submitted above.
        Ok(unsafe { import::<Vulkan>(&self.device, raw, desc, wgpu::TextureUses::RESOURCE) })
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Output {
    /// Request a device from `adapter` and attach native DX12 or Metal video
    /// rendering. On failure, call `adapter.request_device` and [`Self::attach`]
    /// for CPU RGBA uploads.
    pub fn negotiate(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(desc))?;
        Self::try_attach(&device, &queue)
    }

    /// Attach native video rendering to an existing Windows DX12 or macOS Metal
    /// `wgpu` device and queue.
    pub fn try_attach(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self> {
        let native = Self::platform(device)?;
        let (device, queue) = (device.clone(), queue.clone());
        Ok(Self {
            device,
            queue,
            native: Some(native),
        })
    }

    fn platform(device: &wgpu::Device) -> Result<Arc<Native>> {
        #[cfg(windows)]
        {
            use windows::core::Interface;
            // SAFETY: Reading the DX12 HAL device guard to extract its raw COM handles;
            // the guard drops before `platform` returns.
            let hal =
                unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.context("not a DX12 adapter")?;
            // SAFETY: `raw_device()` and `raw_queue()` are the host `ID3D12Device` and
            // its direct `ID3D12CommandQueue`; passing `device.clone()` as `owner` keeps
            // both alive for the entire lifetime of the returned `Native` device.
            unsafe {
                Native::platform(
                    hal.raw_device().as_raw(),
                    hal.raw_queue().as_raw(),
                    device.clone(),
                )
            }
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: Reading the Metal HAL device guard to extract its raw `MTLDevice`.
            let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
                .context("not a Metal adapter")?;
            let ptr = objc2::rc::Retained::as_ptr(hal.raw_device())
                .cast_mut()
                .cast();
            // SAFETY: `ptr` is the host `id<MTLDevice>`; passing `device.clone()` as
            // `owner` keeps it alive until after `Device::drop`.
            unsafe { Native::platform(ptr, std::ptr::null_mut(), device.clone()) }
        }
    }

    fn import_gpu(
        &self,
        frame: videox::GpuFrame,
        desc: &wgpu::TextureDescriptor<'_>,
    ) -> Result<wgpu::Texture> {
        #[cfg(windows)]
        {
            use windows::{Win32::Graphics::Direct3D12::ID3D12Resource, core::Interface};
            let addr = non_null_handle_addr(frame.image(), "resource")?;
            let ptr: *mut std::ffi::c_void = std::ptr::with_exposed_provenance_mut(addr);
            // SAFETY: `frame` belongs to `self.native` (verified via `Arc::ptr_eq`), so
            // `ptr` is a live `ID3D12Resource*` owned by `frame`'s slot for this borrow.
            // Cloning acquires an independent COM reference before transferring `frame`.
            let resource = unsafe { ID3D12Resource::from_raw_borrowed(&ptr) }
                .context("empty resource")?
                .clone();
            // SAFETY: `resource` is a valid shared D3D12 texture matching `desc` on this
            // device; the decoder queued a fence wait on the host queue before publishing.
            let raw = unsafe { dx_texture(resource, desc, frame) };
            // SAFETY: `raw` belongs to `self.device`, matches `desc`, and simultaneous-access
            // shared textures decay to `COMMON` (`TextureUses::empty()`).
            Ok(unsafe {
                import::<wgpu::hal::api::Dx12>(&self.device, raw, desc, wgpu::TextureUses::empty())
            })
        }
        #[cfg(target_os = "macos")]
        {
            use objc2::rc::Retained;
            let addr = non_null_handle_addr(frame.image(), "Metal texture")?;
            let ptr = std::ptr::with_exposed_provenance_mut(addr);
            // SAFETY: `frame` belongs to `self.native` (verified via `Arc::ptr_eq`), so
            // `ptr` is a live `id<MTLTexture>` owned by `frame`'s slot. `Retained::retain`
            // increments its reference count for `wgpu-hal`.
            let texture = unsafe { Retained::retain(ptr) }.context("empty Metal texture")?;
            // SAFETY: `texture` matches `desc` (2D, 1 mip, 1 sample) and Core Image
            // completed rendering before publishing. Moving `frame` into the HAL drop
            // callback prevents slot reuse until `wgpu-hal` releases the texture.
            let raw = unsafe {
                wgpu::hal::metal::Device::texture_from_raw(
                    texture,
                    desc.format,
                    objc2_metal::MTLTextureType::Type2D,
                    1,
                    1,
                    desc.size.into(),
                    Some(Box::new(move || drop(frame))),
                )
            };
            // SAFETY: `raw` belongs to `self.device`, matches `desc`, and was fully
            // rendered and synchronized on the decode worker before publishing.
            Ok(unsafe {
                import::<wgpu::hal::api::Metal>(
                    &self.device,
                    raw,
                    desc,
                    wgpu::TextureUses::RESOURCE,
                )
            })
        }
    }
}

/// Encodes a linear-sampled GPU blit into a host render attachment.
///
/// The target must use the negotiated transfer function (sRGB-encoded UNORM or
/// BT.2100 PQ). `Blitter` copies coded orientation directly and does not apply
/// stream rotation.
pub struct Blitter(wgpu::util::TextureBlitter);
impl Blitter {
    /// Create a blitter targeting `target_format`.
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self(
            wgpu::util::TextureBlitterBuilder::new(device, target_format)
                .sample_type(wgpu::FilterMode::Linear)
                .build(),
        )
    }
    /// Record a render pass copying `source` into `target`.
    pub fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        target: &wgpu::TextureView,
    ) {
        self.0.copy(device, encoder, source, target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_format_matches_sdr_and_hdr_contract() {
        assert_eq!(frame_texture_format(false), wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(frame_texture_format(true), wgpu::TextureFormat::Rgba16Float);
    }

    #[test]
    fn frame_extent_and_rgba_layout_validate_bounds() {
        assert!(validate_frame_extent(1, 1, 16_384).is_ok());
        assert!(validate_frame_extent(16_384, 16_384, 16_384).is_ok());
        assert!(validate_frame_extent(0, 1080, 16_384).is_err());
        assert!(validate_frame_extent(1920, 0, 16_384).is_err());
        assert!(validate_frame_extent(8_193, 1080, 8_192).is_err());
        assert!(validate_frame_extent(1920, 8_193, 8_192).is_err());

        assert_eq!(rgba_upload_layout(4, 3, 48).unwrap(), (16, 48));
        // Padded buffers larger than width * height * 4 are accepted and sliced to expected_len.
        assert_eq!(rgba_upload_layout(4, 3, 64).unwrap(), (16, 48));
        assert!(rgba_upload_layout(4, 3, 47).is_err());
        assert!(rgba_upload_layout(u32::MAX, 1, usize::MAX).is_err());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn vulkan_handle_validation_rejects_empty_handles_or_zero_value() {
        assert!(validate_vulkan_handles(1, 2, 1).is_ok());
        assert!(validate_vulkan_handles(0, 2, 1).is_err());
        assert!(validate_vulkan_handles(1, 0, 1).is_err());
        assert!(validate_vulkan_handles(1, 2, 0).is_err());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn platform_handle_validation_rejects_zero() {
        assert_eq!(non_null_handle_addr(0x1000, "resource").unwrap(), 0x1000);
        assert!(non_null_handle_addr(0, "resource").is_err());
    }
}
