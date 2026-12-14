pub use ::wgpu30 as wgpu;

macro_rules! descriptor {
    ($mod:ident::$ty:ident { $($k:ident : $v:expr),* $(,)? }) => {
        $mod::$ty { $($k: $v),* }
    };
}

unsafe fn import<A: wgpu::hal::Api>(
    device: &wgpu::Device,
    raw: A::Texture,
    desc: &wgpu::TextureDescriptor<'_>,
    state: wgpu::TextureUses,
) -> wgpu::Texture {
    unsafe { device.create_texture_from_hal::<A>(raw, desc, state) }
}

#[cfg(windows)]
unsafe fn dx_texture(
    resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    desc: &wgpu::TextureDescriptor<'_>,
    mut frame: wgpu_video::GpuFrame,
) -> wgpu::hal::dx12::Texture {
    // This HAL version cannot notify us when the last GPU read retires.
    frame.disable_reuse();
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
