/// Re-export of the matching `wgpu` 31 crate.
pub use ::wgpu31 as wgpu;

macro_rules! descriptor {
    ($mod:ident::$ty:ident { $($k:ident : $v:expr),* $(,)? }) => {
        $mod::$ty { texture_binding_view_dimension: None, $($k: $v),* }
    };
}

/// # Safety
/// `raw` must belong to `device`, match `desc`, and be in `state` when imported.
unsafe fn import<A: wgpu::hal::Api>(
    device: &wgpu::Device,
    raw: A::Texture,
    desc: &wgpu::TextureDescriptor<'_>,
    state: wgpu::TextureUses,
) -> wgpu::Texture {
    // SAFETY: Caller guarantees `raw` belongs to `device`, matches `desc`, and is
    // already transitioned to `state` with all texels initialized (`is_initialized = true`).
    unsafe { device.create_texture_from_hal::<A>(raw, desc, state, true) }
}

/// # Safety
/// `resource` must be a valid `ID3D12Resource` matching `desc` (1 mip, 1 sample)
/// belonging to the host DX12 device, backed by `frame`.
#[cfg(windows)]
unsafe fn dx_texture(
    resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    desc: &wgpu::TextureDescriptor<'_>,
    frame: wgpu_video::GpuFrame,
) -> wgpu::hal::dx12::Texture {
    // SAFETY: Caller guarantees `resource` is a valid D3D12 texture matching `desc`.
    // Moving `frame` into the HAL drop callback keeps the slot out of the decoder's
    // reuse pool until `wgpu-hal` retires the last GPU reference to the texture.
    unsafe {
        wgpu::hal::dx12::Device::texture_from_raw(
            resource,
            desc.format,
            desc.dimension,
            desc.size,
            1,
            1,
            Some(Box::new(move || drop(frame))),
        )
    }
}

#[allow(clippy::duplicate_mod)]
#[path = "bridge.rs"]
mod bridge;

pub use bridge::{Blitter, Output};
