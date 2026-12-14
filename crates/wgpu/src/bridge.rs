#[cfg(windows)]
use super::dx_texture;
use super::{import, wgpu};
#[cfg(not(any(windows, target_os = "macos")))]
use crate::vulkan;
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use wgpu_video::{Device as Native, FrameLease, Pixels};

/// A host's graphics handles and the optional matching video device.
#[derive(Clone)]
pub struct Output {
    device: wgpu::Device,
    queue: wgpu::Queue,
    native: Option<Arc<Native>>,
}

impl Output {
    pub fn attach(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let native = None;
        Self {
            device: device.clone(),
            queue: queue.clone(),
            native,
        }
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn native(&self) -> Option<Arc<Native>> {
        self.native.clone()
    }

    /// Request a shared device before the framework initializes its renderer.
    /// On failure the host can use request_device and attach for CPU uploads.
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
        // SAFETY: the native backend creates the device on precisely this adapter, using
        // HAL's required extensions and feature chain. Both HAL and the video
        // device retain the adapter. A shared queue uses internal synchronization.
        unsafe {
            let hal = adapter.as_hal::<Vulkan>().context("not a Vulkan adapter")?;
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
            let native = Native::new(
                instance.handle().as_raw(),
                hal.raw_physical_device().as_raw(),
                &names,
                (&raw const required).cast(),
                adapter.clone(),
            )?;
            let raw = ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(native.handle()));
            let (raw, owner) = vulkan::register(raw, &native);
            let opened = hal.device_from_raw(
                raw,
                Some(Box::new(move || drop(owner))),
                &extensions,
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                native.family(),
                native.host_queue(),
            )?;
            drop(hal);
            let (device, queue) = adapter.create_device_from_hal::<Vulkan>(opened, desc)?;
            Ok(Self {
                device,
                queue,
                native: Some(native),
            })
        }
    }

    /// Imports a lease as a read-only sampled texture. Cloning the texture or
    /// retaining a bind group extends its lifetime, even across a seek.
    pub fn texture(&self, frame: FrameLease) -> Result<wgpu::Texture> {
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
            format: if hdr {
                wgpu::TextureFormat::Rgba16Float
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            },
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[]
        });
        match frame.pixels {
            Pixels::Rgba(bytes) => {
                desc.usage |= wgpu::TextureUsages::COPY_DST;
                let texture = self.device.create_texture(&desc);
                self.queue.write_texture(
                    texture.as_image_copy(),
                    &bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(frame.width * 4),
                        rows_per_image: None,
                    },
                    desc.size,
                );
                Ok(texture)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            Pixels::Gpu(f) => {
                use ash::vk::{self, Handle};
                use wgpu::hal::{self, api::Vulkan};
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
                let (sem, value) = f.ready();
                let image = vk::Image::from_raw(f.image());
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
                // SAFETY: libplacebo filled the complete image and handed off
                // SHADER_READ_ONLY_OPTIMAL, matching RESOURCE. The timeline
                // wait precedes all host sampling. Neither HAL nor wgpu owns
                // the allocation. Retire the lease after the last GPU use.
                unsafe {
                    let raw = self.device.as_hal::<Vulkan>().unwrap().texture_from_raw(
                        image,
                        &hd,
                        Some(Box::new(move || drop(owned))),
                        hal::vulkan::TextureMemory::External,
                    );
                    self.queue.as_hal::<Vulkan>().unwrap().add_wait_semaphore(
                        vk::Semaphore::from_raw(sem),
                        Some(value),
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                    );
                    // vkQueueSubmit wait scope includes later operations in
                    // submission order on this queue. Submit now so even an
                    // unused texture has a definite semaphore retirement point.
                    self.queue.submit([]);
                    self.queue.on_submitted_work_done(move || drop(retained));
                    Ok(import::<Vulkan>(
                        &self.device,
                        raw,
                        &desc,
                        wgpu::TextureUses::RESOURCE,
                    ))
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Pixels::Gpu(f) => self.import_platform(f, &desc),
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Output {
    pub fn negotiate(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(desc))?;
        Self::try_attach(&device, &queue)
    }

    /// Accelerate an existing host on Metal or DX12.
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
        // SAFETY: retain the host device, including its queue, for every
        // decoder and outstanding native resource.
        #[cfg(windows)]
        unsafe {
            use windows::core::Interface;
            let hal = device
                .as_hal::<wgpu::hal::api::Dx12>()
                .context("not a DX12 adapter")?;
            Native::platform(
                hal.raw_device().as_raw(),
                hal.raw_queue().as_raw(),
                device.clone(),
            )
        }
        #[cfg(target_os = "macos")]
        unsafe {
            let hal = device
                .as_hal::<wgpu::hal::api::Metal>()
                .context("not a Metal adapter")?;
            let ptr = objc2::rc::Retained::as_ptr(hal.raw_device())
                .cast_mut()
                .cast();
            Native::platform(ptr, std::ptr::null_mut(), device.clone())
        }
    }

    fn import_platform(
        &self,
        frame: wgpu_video::GpuFrame,
        desc: &wgpu::TextureDescriptor<'_>,
    ) -> Result<wgpu::Texture> {
        ensure!(
            self.native
                .as_ref()
                .is_some_and(|d| Arc::ptr_eq(d, frame.device())),
            "GPU device mismatch"
        );
        ensure!(
            frame.size() == (desc.size.width, desc.size.height),
            "frame extent mismatch"
        );
        #[cfg(windows)]
        unsafe {
            use windows::{Win32::Graphics::Direct3D12::ID3D12Resource, core::Interface};
            let ptr = frame.image() as *mut std::ffi::c_void;
            // Keep a separate COM reference. The decoder queues a wait on
            // the host queue before publishing the frame.
            let resource = ID3D12Resource::from_raw_borrowed(&ptr)
                .context("empty resource")?
                .clone();
            let raw = dx_texture(resource, desc, frame);
            Ok(import::<wgpu::hal::api::Dx12>(
                &self.device,
                raw,
                desc,
                wgpu::TextureUses::empty(),
            ))
        }
        #[cfg(target_os = "macos")]
        unsafe {
            use objc2::rc::Retained;
            // Core Image completed on the decode worker. Recycle the slot only
            // after both HAL's reference and all queued work have retired.
            let texture =
                Retained::retain(frame.image() as *mut _).context("empty Metal texture")?;
            let raw = wgpu::hal::metal::Device::texture_from_raw(
                texture,
                desc.format,
                objc2_metal::MTLTextureType::Type2D,
                1,
                1,
                desc.size.into(),
                Some(Box::new(move || drop(frame))),
            );
            Ok(import::<wgpu::hal::api::Metal>(
                &self.device,
                raw,
                desc,
                wgpu::TextureUses::RESOURCE,
            ))
        }
    }
}

/// Encodes a GPU blit into a host render attachment. The target must use
/// the negotiated transfer function (sRGB-encoded UNORM or BT.2100 PQ).
pub struct Blitter(wgpu::util::TextureBlitter);
impl Blitter {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self(
            wgpu::util::TextureBlitterBuilder::new(device, target_format)
                .sample_type(wgpu::FilterMode::Linear)
                .build(),
        )
    }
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
