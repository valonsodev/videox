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
