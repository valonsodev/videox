//! Packed RGBA operations and borrowed libass / FFmpeg subtitle rows.
use crate::ffi::{self, NativeDecoder, Output};
use anyhow::{Result, ensure};
use std::{marker::PhantomData, ptr::NonNull};

pub(crate) struct Layers<'a> {
    cursor: ffi::LayerCursor,
    _decoder: PhantomData<&'a mut NativeDecoder>,
}
impl<'a> Layers<'a> {
    /// The caller must exclusively borrow the decoder for the output borrow.
    pub(crate) unsafe fn new(
        decoder: NonNull<NativeDecoder>,
        out: &'a mut Output,
        time: i64,
    ) -> Self {
        let mut cursor = ffi::LayerCursor::default();
        // SAFETY: The caller holds the decoder and output through iteration.
        unsafe { ffi::video_layers(decoder.as_ptr(), out, time, &mut cursor) };
        Self {
            cursor,
            _decoder: PhantomData,
        }
    }
}

pub(crate) struct Layer<'a> {
    info: ffi::Layer,
    _data: PhantomData<&'a [u8]>,
}

impl<'a> Iterator for Layers<'a> {
    type Item = Layer<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let mut info = ffi::Layer::default();
            // SAFETY: Only advances the cursor, leaving previously yielded rows alive.
            if unsafe { ffi::video_next_layer(&mut self.cursor, &mut info) } == 0 {
                return None;
            }
            if valid(&info) {
                return Some(Layer {
                    info,
                    _data: PhantomData,
                });
            }
        }
    }
}

fn valid(info: &ffi::Layer) -> bool {
    let row = i64::from(info.width) * if info.rgba != 0 { 4 } else { 1 };
    !info.data.is_null()
        && row > 0
        && info.height > 0
        && i64::from(info.stride) >= row
        && i64::from(info.height - 1) * i64::from(info.stride) + row <= isize::MAX as i64
}

impl Layer<'_> {
    #[cfg(target_os = "macos")]
    pub(crate) fn info(&self) -> &ffi::Layer {
        &self.info
    }
    fn row(&self, y: usize) -> &[u8] {
        let m = &self.info;
        assert!(y < m.height as usize);
        let len = m.width as usize * if m.rgba != 0 { 4 } else { 1 };
        // SAFETY: The decoder owns the validated rows throughout the borrow.
        // libass does not guarantee any padding after the final row.
        unsafe { std::slice::from_raw_parts(m.data.add(y * m.stride as usize), len) }
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn packed(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(self.row(0).len() * self.info.height as usize)?;
        for y in 0..self.info.height as usize {
            bytes.extend_from_slice(self.row(y));
        }
        Ok(bytes)
    }
    pub(crate) fn blend(&self, dst: &mut [u8], (w, h): (usize, usize), coded: (i32, i32)) {
        let m = &self.info;
        let bitmap = m.rgba != 0;
        let (cw, ch) = if bitmap { coded } else { (w as i32, h as i32) };
        if cw <= 0 || ch <= 0 {
            return;
        }
        let axis = |start: i32, len: i32, src: i32, out: usize| {
            let first = i64::from(start);
            let scale =
                |v: i64| (v.clamp(0, src.into()) as u64 * out as u64).div_ceil(src as u64) as usize;
            (scale(first)..scale(first + i64::from(len)))
                .map(move |d| (d, ((d as i64 * src as i64) / out as i64 - first) as usize))
        };
        let xs = axis(m.x, m.width, cw, w);
        let ink = m.color.to_be_bytes();
        for (dy, y) in axis(m.y, m.height, ch, h) {
            let row = self.row(y);
            for (dx, x) in xs.clone() {
                let (rgb, a) = if bitmap {
                    let p = &row[x * 4..][..4];
                    (p, u32::from(p[3]))
                } else {
                    (&ink[..], u32::from(row[x]) * u32::from(255 - ink[3]) / 255)
                };
                if a == 0 {
                    continue;
                }
                let offset = (dy * w + dx) * 4;
                for (d, s) in dst[offset..offset + 3].iter_mut().zip(rgb) {
                    *d = ((u32::from(*d) * (255 - a) + u32::from(*s) * a + 127) / 255) as u8;
                }
            }
        }
    }
}

pub(crate) fn rotate(mut rgba: Vec<u8>, w: usize, h: usize, turns: i32) -> Result<Vec<u8>> {
    ensure!(
        w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(rgba.len()),
        "invalid RGBA extent"
    );
    match turns {
        0 => return Ok(rgba),
        2 => {
            rgba.as_chunks_mut::<4>().0.reverse();
            return Ok(rgba);
        }
        1 | 3 => {}
        _ => anyhow::bail!("invalid rotation"),
    }
    let mut out = Vec::new();
    out.try_reserve_exact(rgba.len())?;
    let pixels = rgba.as_chunks::<4>().0;
    for y in 0..h {
        for x in 0..w {
            let index = if turns == 1 {
                (w - 1 - x) * h + y
            } else {
                x * h + h - 1 - y
            };
            out.extend_from_slice(&pixels[index]);
        }
    }
    Ok(out)
}

// FFmpeg supplies native-endian AARRGGBB palette entries, sometimes fewer
// than the number of indices addressable by a byte.
fn expand(out: &mut [u8], indices: &[u8], palette: &[u8]) {
    let entries = palette.as_chunks::<4>().0;
    for (dst, &index) in out.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
        let argb = entries.get(index as usize).copied().unwrap_or_default();
        let [a, r, g, b] = u32::from_ne_bytes(argb).to_be_bytes();
        dst.copy_from_slice(&[r, g, b, a]);
    }
}

pub(crate) unsafe extern "C" fn palette_row(
    out: *mut u8,
    indices: *const u8,
    width: usize,
    palette: *const u8,
    colors: usize,
) {
    // SAFETY: bitmap_packet checks the allocated rectangle, row stride and
    // palette bounds. Its zeroed output is disjoint from both FFmpeg inputs.
    unsafe {
        expand(
            std::slice::from_raw_parts_mut(out, width * 4),
            std::slice::from_raw_parts(indices, width),
            std::slice::from_raw_parts(palette, colors * 4),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn palette_holes_are_transparent() {
        let mut out = [255; 8];
        expand(&mut out, &[0, 255], &0x80112233u32.to_ne_bytes());
        assert_eq!(out, [17, 34, 51, 128, 0, 0, 0, 0]);
    }
    #[test]
    fn rectangular_turns() {
        let src: Vec<u8> = (1..=6).flat_map(|x| [x; 4]).collect();
        for (turns, w, h, expected) in [
            (1, 2, 3, [4, 1, 5, 2, 6, 3]),
            (2, 3, 2, [6, 5, 4, 3, 2, 1]),
            (3, 2, 3, [3, 6, 2, 5, 1, 4]),
        ] {
            assert_eq!(
                rotate(src.clone(), w, h, turns).unwrap(),
                expected.map(|v| [v; 4]).concat()
            );
        }
        assert!(rotate(src, 2, 2, 1).is_err());
    }
    #[test]
    fn clipped_mask_with_short_last_row() {
        let data = [0, 255, 0, 0, 128];
        let mut info = ffi::Layer {
            data: data.as_ptr(),
            x: -1,
            width: 2,
            height: 2,
            stride: 1,
            color: 0xff00007f,
            ..Default::default()
        };
        assert!(!valid(&info));
        info.stride = 3;
        assert!(valid(&info));
        let mut dst = [0, 0, 0, 255, 0, 0, 0, 255];
        Layer {
            info,
            _data: PhantomData,
        }
        .blend(&mut dst, (1, 2), (4, 4));
        assert_eq!(dst, [128, 0, 0, 255, 64, 0, 0, 255]);
    }
    #[test]
    fn scaled_bitmap() {
        let data = [255, 0, 0, 128];
        let info = ffi::Layer {
            data: data.as_ptr(),
            x: 1,
            width: 1,
            height: 1,
            stride: 4,
            rgba: 1,
            ..Default::default()
        };
        let mut dst = [255; 16];
        Layer {
            info,
            _data: PhantomData,
        }
        .blend(&mut dst, (4, 1), (2, 1));
        assert_eq!(&dst[..8], &[255; 8]);
        assert_eq!(&dst[8..], &[255, 127, 127, 255, 255, 127, 127, 255]);
    }
}
