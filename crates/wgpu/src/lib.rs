//! Host device negotiation, texture import, and blitting for `wgpu-video`.
//!
//! Enable the feature matching your application's `wgpu` major version
//! (`wgpu30` or `wgpu31`) and import from the corresponding module.
//!
//! ```
//! # #[cfg(feature = "wgpu31")]
//! use wgpu_video_wgpu::wgpu31::{Blitter, Output, wgpu};
//! ```
//!
//! Features are additive and both modules can be enabled together. Neither
//! feature is enabled by default.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

#[cfg(all(
    any(feature = "wgpu30", feature = "wgpu31"),
    not(any(windows, target_os = "macos"))
))]
mod vulkan;

/// Texture import and presentation bridge for `wgpu` 30.
#[cfg(feature = "wgpu30")]
pub mod wgpu30;

/// Texture import and presentation bridge for `wgpu` 31.
#[cfg(feature = "wgpu31")]
pub mod wgpu31;

#[cfg(test)]
mod tests {
    #[cfg(feature = "wgpu30")]
    #[test]
    fn wgpu30_exports() {
        let _ = crate::wgpu30::Output::attach;
        let _ = crate::wgpu30::Output::negotiate;
        let _ = crate::wgpu30::Output::texture;
        let _ = crate::wgpu30::Blitter::new;
        let _ = crate::wgpu30::Blitter::draw;
    }

    #[cfg(feature = "wgpu31")]
    #[test]
    fn wgpu31_exports() {
        let _ = crate::wgpu31::Output::attach;
        let _ = crate::wgpu31::Output::negotiate;
        let _ = crate::wgpu31::Output::texture;
        let _ = crate::wgpu31::Blitter::new;
        let _ = crate::wgpu31::Blitter::draw;
    }

    #[cfg(all(feature = "wgpu30", feature = "wgpu31"))]
    #[test]
    fn version_modules_are_distinct() {
        use std::any::TypeId;
        assert_ne!(
            TypeId::of::<crate::wgpu30::Output>(),
            TypeId::of::<crate::wgpu31::Output>()
        );
        assert_ne!(
            TypeId::of::<crate::wgpu30::Blitter>(),
            TypeId::of::<crate::wgpu31::Blitter>()
        );
    }
}
