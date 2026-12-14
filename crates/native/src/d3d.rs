//! D3D11VA and libplacebo render into a shared DX12 texture on the host adapter.
use crate::{
    ffi::{self, NativeDecoder, NativeDevice, Output},
    platform::SlotSpec,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};
use windows::{
    Win32::{
        Foundation::{GENERIC_ALL, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Direct3D12::*,
            Dxgi::{Common::*, CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4},
        },
    },
    core::{Interface, PCWSTR},
};

pub(crate) struct Backend {
    host: ID3D12Device,
    queue: ID3D12CommandQueue,
    device: ID3D11Device5,
    context: ID3D11DeviceContext4,
    fence: ID3D12Fence,
    signal: ID3D11Fence,
    value: AtomicU64,
}

pub(crate) struct Texture {
    shared: ID3D11Texture2D,
    resource: ID3D12Resource,
}

impl Backend {
    pub(crate) unsafe fn new(
        device: *mut c_void,
        queue: *mut c_void,
    ) -> Result<(Self, NonNull<NativeDevice>)> {
        // SAFETY: Device::platform guarantees borrowed, matching DX12 interfaces.
        // Clone before retaining either COM pointer beyond this call.
        let (host, queue) = unsafe {
            (
                ID3D12Device::from_raw_borrowed(&device)
                    .context("missing DX12 device")?
                    .clone(),
                ID3D12CommandQueue::from_raw_borrowed(&queue)
                    .context("missing DX12 queue")?
                    .clone(),
            )
        };
        // SAFETY: All out parameters are initialized Options. The LUID selects the
        // host adapter. OwnedHandle closes the shared NT handle even on errors.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(host.GetAdapterLuid())?;
            let (mut base, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut base),
                None,
                Some(&mut context),
            )?;
            let base = base.context("missing D3D11 device")?;
            let device: ID3D11Device5 = base.cast()?;
            let context = context.context("missing D3D11 context")?.cast()?;
            let fence: ID3D12Fence = host.CreateFence(0, D3D12_FENCE_FLAG_SHARED)?;
            let handle = host.CreateSharedHandle(&fence, None, GENERIC_ALL.0, PCWSTR::null())?;
            let _handle = OwnedHandle::from_raw_handle(handle.0);
            let mut signal = None;
            device.OpenSharedFence(handle, &mut signal)?;
            let signal = signal.context("missing shared D3D11 fence")?;
            let media = NonNull::new(ffi::video_d3d_import(base.as_raw()))
                .context("D3D11 media import failed")?;
            Ok((
                Self {
                    host,
                    queue,
                    device,
                    context,
                    fence,
                    signal,
                    value: AtomicU64::new(0),
                },
                media,
            ))
        }
    }

    fn texture(&self, spec: SlotSpec) -> Result<Texture> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: spec.width.into(),
            Height: spec.height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: if spec.format.is_hdr() {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_R8G8B8A8_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        // SAFETY: Both devices use the same adapter. The returned interfaces retain
        // the allocation after OpenSharedResource1 consumes the borrowed handle.
        unsafe {
            let mut resource: Option<ID3D12Resource> = None;
            self.host.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )?;
            let resource = resource.context("missing DX12 texture")?;
            let handle =
                self.host
                    .CreateSharedHandle(&resource, None, GENERIC_ALL.0, PCWSTR::null())?;
            let _handle = OwnedHandle::from_raw_handle(handle.0);
            let shared = self.device.OpenSharedResource1(handle)?;
            Ok(Texture { shared, resource })
        }
    }

    pub(crate) unsafe fn render(
        &self,
        media: NonNull<NativeDevice>,
        decoder: NonNull<NativeDecoder>,
        out: &mut Output,
        slot: &mut Option<Texture>,
        spec: SlotSpec,
        now: i64,
    ) -> Result<()> {
        struct Lock(NonNull<NativeDevice>);
        impl Drop for Lock {
            fn drop(&mut self) {
                // SAFETY: Paired on this thread while the media device is live.
                unsafe { ffi::video_d3d_lock(self.0.as_ptr(), false) }
            }
        }
        if slot.is_none() {
            *slot = Some(self.texture(spec)?);
        }
        let tex = slot.as_ref().context("missing shared texture")?;
        // SAFETY: The slot is exclusively retired, belongs to this decoder's
        // device, and stays live through the host's read. Serialize libplacebo,
        // immediate-context submission and fence values with FFmpeg's lock.
        unsafe {
            ffi::video_d3d_lock(media.as_ptr(), true);
            let _lock = Lock(media);
            crate::check(ffi::video_d3d_render(
                decoder.as_ptr(),
                out,
                tex.shared.as_raw(),
                spec.format.is_hdr().into(),
                now,
            ))?;
            let value = self.value.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            ensure!(value != 0, "DX12 fence exhausted");
            self.context.Signal(&self.signal, value)?;
            self.context.Flush();
            self.queue.Wait(&self.fence, value)?;
        }
        out.image = tex.resource.as_raw().addr() as u64;
        Ok(())
    }
}
