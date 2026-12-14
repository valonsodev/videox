//! VideoToolbox frames stay borrowed until the Metal command completes.
use crate::{
    ffi::{self, NativeDecoder, NativeDevice, Output},
    pixels::{Layer, Layers},
    platform::SlotSpec,
};
use anyhow::{Context, Result, ensure};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CGAffineTransform, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceITUR_2100_PQ, kCGColorSpaceSRGB};
use objc2_core_image::*;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetIOSurface};
use objc2_foundation::{NSData, NSDictionary, NSNumber, NSString, ns_string};
use objc2_metal::*;
use std::{ffi::c_void, ptr::NonNull};

pub(crate) type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
pub(crate) struct Backend {
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    context: Retained<CIContext>,
    tone_map: Option<&'static CIImageOption>,
}

// A direct extern static forces dyld to resolve the symbol at startup, even
// behind a runtime availability check. Keep pre-macOS 14 hosts loadable.
fn tone_map_option() -> Option<&'static CIImageOption> {
    let process = libloading::os::unix::Library::this();
    // SAFETY: Core Image is linked for the process lifetime. Its exported
    // NSString constant is a pointer stored at the symbol address.
    unsafe {
        let symbol = process
            .get::<*const *const CIImageOption>(b"kCIImageToneMapHDRtoSDR")
            .ok()?;
        (*symbol).as_ref()?.as_ref()
    }
}

fn transform(a: f64, d: f64, tx: f64, ty: f64) -> CGAffineTransform {
    CGAffineTransform {
        a,
        b: 0.,
        c: 0.,
        d,
        tx,
        ty,
    }
}

fn composite(
    base: &CIImage,
    layer: &Layer<'_>,
    sx: f64,
    sy: f64,
    height: f64,
) -> Result<(Retained<CIImage>, u64)> {
    let m = layer.info();
    let bytes = layer.packed()?;
    let data = NSData::with_bytes(&bytes);
    let bitmap = m.rgba != 0;
    let size = CGSize::new(m.width.into(), m.height.into());
    // SAFETY: NSData copies the complete packed rows in the selected CI format.
    // The filter dictionary contains CIImages for both required image inputs.
    unsafe {
        let image = CIImage::imageWithBitmapData_bytesPerRow_size_format_colorSpace(
            &data,
            bytes.len() / m.height as usize,
            size,
            if bitmap { kCIFormatRGBA8 } else { kCIFormatA8 },
            None,
        );
        let x = f64::from(m.x);
        let y = f64::from(m.y);
        let overlay = if bitmap {
            image
                .imageByPremultiplyingAlpha()
                .imageByApplyingTransform(transform(sx, -sy, x * sx, height - y * sy))
        } else {
            let mask = image.imageByApplyingTransform(transform(1., -1., x, height - y));
            let [r, g, b, t] = m.color.to_be_bytes().map(|v| f64::from(v) / 255.);
            let ink = CIColor::colorWithRed_green_blue_alpha(r, g, b, 1. - t);
            let empty = CIImage::emptyImage();
            let params = NSDictionary::<NSString, AnyObject>::from_slices(
                &[kCIInputBackgroundImageKey, kCIInputMaskImageKey],
                &[&empty, &mask],
            );
            CIImage::imageWithColor(&ink).imageByApplyingFilter_withInputParameters(
                ns_string!("CIBlendWithAlphaMask"),
                &params,
            )
        };
        Ok((
            overlay.imageByCompositingOverImage(base),
            bytes.len() as u64,
        ))
    }
}
impl Backend {
    pub(crate) unsafe fn new(
        device: *mut c_void,
        _queue: *mut c_void,
    ) -> Result<(Self, NonNull<NativeDevice>)> {
        autoreleasepool(|_| {
            // SAFETY: The host provides a live MTLDevice. Both retained objects keep it alive.
            let device = unsafe { device.cast::<ProtocolObject<dyn MTLDevice>>().as_ref() }
                .context("null Metal device")?;
            let queue = device
                .newCommandQueue()
                .context("cannot allocate Metal queue")?;
            // SAFETY: The context uses the same device as the queue.
            let context = unsafe { CIContext::contextWithMTLDevice(device) };
            // SAFETY: Transfers one owned FFmpeg device to Device on success.
            let raw = NonNull::new(unsafe { ffi::video_metal_import() })
                .context("VideoToolbox unavailable")?;
            Ok((
                Self {
                    queue,
                    context,
                    tone_map: tone_map_option(),
                },
                raw,
            ))
        })
    }

    pub(crate) unsafe fn render(
        &self,
        _media: NonNull<NativeDevice>,
        decoder: NonNull<NativeDecoder>,
        out: &mut Output,
        slot: &mut Option<Texture>,
        spec: SlotSpec,
        time: i64,
    ) -> Result<()> {
        autoreleasepool(|_| {
            let mut rotation = 0;
            // SAFETY: FFmpeg retains the current VideoToolbox buffer through this render.
            let buffer = unsafe {
                ffi::video_pixel_buffer(decoder.as_ptr(), &mut rotation)
                    .cast::<CVPixelBuffer>()
                    .as_ref()
            }
            .context("no VideoToolbox buffer")?;
            ensure!(
                CVPixelBufferGetIOSurface(Some(buffer)).is_some(),
                "missing IOSurface"
            );
            let hdr = spec.format.is_hdr();
            if slot.is_none() {
                let format = if hdr {
                    MTLPixelFormat::RGBA16Float
                } else {
                    MTLPixelFormat::RGBA8Unorm
                };
                // SAFETY: SlotSpec has a validated nonzero extent and color format.
                let desc = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                        format,
                        spec.width as usize,
                        spec.height as usize,
                        false,
                    )
                };
                desc.setUsage(
                    MTLTextureUsage::ShaderRead
                        | MTLTextureUsage::ShaderWrite
                        | MTLTextureUsage::RenderTarget,
                );
                desc.setStorageMode(MTLStorageMode::Private);
                *slot = self.queue.device().newTextureWithDescriptor(&desc);
            }
            let tex = slot.as_ref().context("cannot allocate Metal texture")?;
            let w = f64::from(spec.width);
            let h = f64::from(spec.height);
            // SAFETY: The optional key is present only on supported systems. Core Image
            // retains the inputs, and every transform uses finite validated dimensions.
            let (mut image, sx, sy) = unsafe {
                let options = self.tone_map.map(|key| {
                    NSDictionary::<CIImageOption, AnyObject>::from_slices(
                        &[key],
                        &[&NSNumber::new_bool(!hdr)],
                    )
                });
                let mut image = CIImage::imageWithCVPixelBuffer_options(buffer, options.as_deref());
                if rotation != 0 {
                    image = image.imageByApplyingOrientation([1, 6, 3, 8][rotation as usize]);
                }
                let size = image.extent().size;
                ensure!(
                    size.width > 0. && size.height > 0.,
                    "empty Core Image extent"
                );
                let (sx, sy) = (w / size.width, h / size.height);
                if sx != 1. || sy != 1. {
                    image = image.imageByApplyingTransform(transform(sx, sy, 0., 0.));
                }
                (image, sx, sy)
            };
            let mut bytes = 0;
            // SAFETY: Exclusive decoder borrow lasts through traversal of all layers.
            for layer in unsafe { Layers::new(decoder, out, time) } {
                let (next, n) = composite(&image, &layer, sx, sy, h)?;
                image = next;
                bytes += n;
            }
            let command = self
                .queue
                .commandBuffer()
                .context("cannot allocate Metal command buffer")?;
            // SAFETY: Texture and command buffer share the CIContext device. The
            // slot is exclusively held until the command finishes on the worker.
            unsafe {
                let image = image.imageByApplyingTransform(transform(1., -1., 0., h));
                let space = CGColorSpace::with_name(Some(if hdr {
                    kCGColorSpaceITUR_2100_PQ
                } else {
                    kCGColorSpaceSRGB
                }))
                .context("missing output color space")?;
                let bounds = CGRect::new(CGPoint::new(0., 0.), CGSize::new(w, h));
                self.context
                    .render_toMTLTexture_commandBuffer_bounds_colorSpace(
                        &image,
                        tex,
                        Some(&command),
                        bounds,
                        &space,
                    );
                command.commit();
                command.waitUntilCompleted();
                ensure!(
                    command.status() == MTLCommandBufferStatus::Completed,
                    "Metal render failed"
                );
                out.pass_ns = ((command.GPUEndTime() - command.GPUStartTime()) * 1e9) as u64;
            }
            out.mask_bytes = bytes;
            out.image = Retained::as_ptr(tex) as u64;
            Ok(())
        })
    }
}
