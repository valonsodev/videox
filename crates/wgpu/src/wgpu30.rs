/// Re-export of the matching `wgpu` 30 crate.
pub use ::wgpu30 as wgpu;

macro_rules! descriptor {
    ($mod:ident::$ty:ident { $($k:ident : $v:expr),* $(,)? }) => {
        $mod::$ty { $($k: $v),* }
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
    // already transitioned to `state`.
    unsafe { device.create_texture_from_hal::<A>(raw, desc, state) }
}

/// # Safety
/// `resource` must be a valid `ID3D12Resource` matching `desc` (1 mip, 1 sample)
/// belonging to the host DX12 device.
#[cfg(windows)]
unsafe fn dx_texture(
    resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    desc: &wgpu::TextureDescriptor<'_>,
    mut frame: wgpu_video::GpuFrame,
) -> wgpu::hal::dx12::Texture {
    // This HAL version cannot notify us when the last GPU read retires.
    // Disabling reuse ensures the decoder never overwrites `resource` while DX12 reads it.
    frame.disable_reuse();
    // SAFETY: Caller guarantees `resource` is a valid D3D12 texture matching `desc`.
    // `wgpu-hal` owns its cloned COM reference to `resource`, and `disable_reuse`
    // prevents the decoder from ever recycling the underlying texture.
    unsafe {
        wgpu::hal::dx12::Device::texture_from_raw(
            resource,
            desc.format,
            desc.dimension,
            desc.size,
            1,
            1,
        )
    }
}

#[allow(clippy::duplicate_mod)]
#[path = "bridge.rs"]
mod bridge;

pub use bridge::{Blitter, Output};
