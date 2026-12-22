//! Viewer styling and rendered bounds for text subtitles.

use crate::ffi;
use std::{
    ffi::{CStr, CString, c_int},
    ptr,
};

/// An sRGB colour with alpha (`0` transparent, `255` opaque).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubtitleColor {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Opacity (`0` transparent, `255` opaque).
    pub a: u8,
}

impl SubtitleColor {
    /// Opaque white (`#FFFFFFFF`).
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    /// Opaque black (`#000000FF`).
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    /// Fully transparent (`#00000000`).
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    /// Construct a colour from red, green, blue, and alpha channels.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Construct an opaque colour (`a = 255`).
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    /// Unpack a big-endian `0xRRGGBBAA` colour.
    #[must_use]
    pub const fn from_rgba_u32(rgba: u32) -> Self {
        Self {
            r: ((rgba >> 24) & 0xFF) as u8,
            g: ((rgba >> 16) & 0xFF) as u8,
            b: ((rgba >> 8) & 0xFF) as u8,
            a: (rgba & 0xFF) as u8,
        }
    }

    /// Pack as a big-endian `0xRRGGBBAA` integer.
    #[must_use]
    pub const fn to_rgba_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | self.a as u32
    }
}

impl From<[u8; 4]> for SubtitleColor {
    fn from([r, g, b, a]: [u8; 4]) -> Self {
        Self::rgba(r, g, b, a)
    }
}

impl From<SubtitleColor> for [u8; 4] {
    fn from(c: SubtitleColor) -> Self {
        [c.r, c.g, c.b, c.a]
    }
}

/// The edge drawn around each letter of a restyled text subtitle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubtitleEdge {
    /// No edge.
    None,
    /// An outline in [`SubtitleStyle::edge_color`].
    #[default]
    Outline,
    /// A drop shadow in [`SubtitleStyle::edge_color`]. Not drawn over a
    /// [`SubtitleStyle::background`] box.
    Shadow,
}

/// Horizontal placement of restyled text subtitles.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum SubtitleAlign {
    /// Against the left edge.
    Left,
    /// Centred across the picture.
    #[default]
    Center,
    /// Against the right edge.
    Right,
    /// Centred around a horizontal fraction of the picture width (`0.0` left,
    /// `1.0` right).
    ///
    /// Clamped to `0.1..=0.9` so lines retain room to wrap; non-finite values
    /// fall back to `0.5`.
    CenterAt(f32),
}

/// Vertical anchor and margin of restyled text subtitles, as a fraction of the
/// picture height (`0.0..=1.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum SubtitlePosition {
    /// Distance from the bottom edge to the bottom of the cue. Additional lines
    /// grow upward.
    Bottom(f32),
    /// Distance from the top edge to the top of the cue. Additional lines grow
    /// downward.
    Top(f32),
}

/// Normalized bounding box of rendered text subtitles in coded frame orientation.
///
/// Coordinates are fractions of the rendered picture in `0.0..=1.0`, with
/// `(0.0, 0.0)` at the top-left of the coded frame. Hosts that apply
/// [`VideoFormat::rotation`](videox_core::VideoFormat::rotation) during display should rotate
/// these coordinates the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubtitleBounds {
    /// Left edge as a fraction of rendered width (`0.0..=1.0`).
    pub x: f32,
    /// Top edge as a fraction of rendered height (`0.0..=1.0`).
    pub y: f32,
    /// Width as a fraction of rendered width (`0.0..=1.0`).
    pub width: f32,
    /// Height as a fraction of rendered height (`0.0..=1.0`).
    pub height: f32,
}

/// Viewer style overrides for plain text subtitles (SRT, WebVTT and similar).
///
/// ASS and SSA tracks keep their author's styles, and picture subtitles (PGS,
/// VobSub) are unchanged. Start from [`SubtitleStyle::default`] and chain
/// `with_*` builders or assign fields directly.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SubtitleStyle {
    /// Font size multiplier relative to the track's own (`1.0` keeps it).
    /// Finite values are clamped to `0.25..=4.0`; non-finite values use `1.0`.
    pub scale: f32,
    /// Letter colour.
    pub text: SubtitleColor,
    /// Edge drawn around the letters.
    pub edge: SubtitleEdge,
    /// Colour of the outline or drop shadow.
    pub edge_color: SubtitleColor,
    /// Width of the outline or depth of the shadow as a fraction of the picture
    /// height, clamped to `0.0..=0.05`. Also pads a visible
    /// [`background`](Self::background) box.
    pub edge_width: f32,
    /// Box behind the cue; fully transparent (`a == 0`) draws none.
    pub background: SubtitleColor,
    /// Vertical anchor and margin, or `None` to keep the track's own.
    pub position: Option<SubtitlePosition>,
    /// Font family override, or `None` to keep the track's own.
    pub font: Option<String>,
    /// Force bold letters.
    pub bold: bool,
    /// Horizontal placement across the picture.
    pub align: SubtitleAlign,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            scale: 1.0,
            text: SubtitleColor::WHITE,
            edge: SubtitleEdge::Outline,
            edge_color: SubtitleColor::BLACK,
            edge_width: 0.005,
            background: SubtitleColor::TRANSPARENT,
            position: None,
            font: None,
            bold: false,
            align: SubtitleAlign::Center,
        }
    }
}

/// `value` clamped to a range, or `fallback` when it is not finite.
fn clamped(value: f32, min: f32, max: f32, fallback: f32) -> f64 {
    f64::from(if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    })
}

impl SubtitleStyle {
    /// The requested font family as a C string, if it is usable.
    pub(crate) fn font_name(&self) -> Option<CString> {
        let name = self.font.as_deref()?.trim();
        (!name.is_empty())
            .then(|| CString::new(name).ok())
            .flatten()
    }

    /// The native form of this style, which borrows `font`.
    pub(crate) fn to_native(&self, font: Option<&CStr>) -> ffi::SubStyle {
        let (v_anchor, v_margin) = match self.position {
            None => (0, 0.0),
            Some(SubtitlePosition::Bottom(m)) => (1, clamped(m, 0.0, 1.0, 0.0)),
            Some(SubtitlePosition::Top(m)) => (2, clamped(m, 0.0, 1.0, 0.0)),
        };
        let (align, center) = match self.align {
            SubtitleAlign::Left => (0, 0.5),
            SubtitleAlign::Center => (1, 0.5),
            SubtitleAlign::Right => (2, 0.5),
            SubtitleAlign::CenterAt(c) => (3, clamped(c, 0.1, 0.9, 0.5)),
        };
        ffi::SubStyle {
            enabled: 1,
            scale: clamped(self.scale, 0.25, 4.0, 1.0),
            text: self.text.to_rgba_u32(),
            outline: self.edge_color.to_rgba_u32(),
            back: self.background.to_rgba_u32(),
            edge: match self.edge {
                SubtitleEdge::None => 0,
                SubtitleEdge::Outline => 1,
                SubtitleEdge::Shadow => 2,
            },
            edge_width: clamped(self.edge_width, 0.0, 0.05, 0.005),
            v_anchor,
            v_margin,
            font: font.map_or(ptr::null(), CStr::as_ptr),
            bold: c_int::from(self.bold),
            align,
            center,
        }
    }

    /// Default viewer subtitle style. Equivalent to [`SubtitleStyle::default`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Set [`scale`](Self::scale).
    #[must_use]
    pub fn with_scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
    /// Set [`text`](Self::text).
    #[must_use]
    pub fn with_text(mut self, text: SubtitleColor) -> Self {
        self.text = text;
        self
    }
    /// Set [`edge`](Self::edge).
    #[must_use]
    pub fn with_edge(mut self, edge: SubtitleEdge) -> Self {
        self.edge = edge;
        self
    }
    /// Set [`edge_color`](Self::edge_color).
    #[must_use]
    pub fn with_edge_color(mut self, edge_color: SubtitleColor) -> Self {
        self.edge_color = edge_color;
        self
    }
    /// Set [`edge_width`](Self::edge_width).
    #[must_use]
    pub fn with_edge_width(mut self, edge_width: f32) -> Self {
        self.edge_width = edge_width;
        self
    }
    /// Set [`background`](Self::background).
    #[must_use]
    pub fn with_background(mut self, background: SubtitleColor) -> Self {
        self.background = background;
        self
    }
    /// Set [`position`](Self::position).
    #[must_use]
    pub fn with_position(mut self, position: Option<SubtitlePosition>) -> Self {
        self.position = position;
        self
    }
    /// Set [`font`](Self::font).
    #[must_use]
    pub fn with_font(mut self, font: Option<String>) -> Self {
        self.font = font;
        self
    }
    /// Set [`bold`](Self::bold).
    #[must_use]
    pub fn with_bold(mut self, bold: bool) -> Self {
        self.bold = bold;
        self
    }
    /// Set [`align`](Self::align).
    #[must_use]
    pub fn with_align(mut self, align: SubtitleAlign) -> Self {
        self.align = align;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_packing_round_trips() {
        let c = SubtitleColor::rgba(0x12, 0x34, 0x56, 0x78);
        assert_eq!(c.to_rgba_u32(), 0x1234_5678);
        assert_eq!(SubtitleColor::from_rgba_u32(0x1234_5678), c);
        assert_eq!(<[u8; 4]>::from(c), [0x12, 0x34, 0x56, 0x78]);
        assert_eq!(SubtitleColor::from([0x12, 0x34, 0x56, 0x78]), c);
        assert_eq!(SubtitleColor::rgb(1, 2, 3).a, 255);
        assert_eq!(SubtitleColor::TRANSPARENT.a, 0);
    }

    #[test]
    fn native_style_clamps_and_replaces_nonfinite_values() {
        let native = |s: SubtitleStyle| s.to_native(None);
        let wild = native(
            SubtitleStyle::new()
                .with_scale(f32::INFINITY)
                .with_edge_width(f32::NAN)
                .with_position(Some(SubtitlePosition::Bottom(-5.0)))
                .with_align(SubtitleAlign::CenterAt(0.0)),
        );
        assert_eq!(wild.scale, 1.0);
        assert_eq!(wild.edge_width, f64::from(0.005_f32));
        assert_eq!((wild.v_anchor, wild.v_margin), (1, 0.0));
        assert_eq!((wild.align, wild.center), (3, f64::from(0.1_f32)));
        assert_eq!(native(SubtitleStyle::new().with_scale(9.0)).scale, 4.0);
    }

    #[test]
    fn unusable_font_names_keep_the_track_font() {
        let font = |f: &str| SubtitleStyle::new().with_font(Some(f.into())).font_name();
        assert_eq!(font(" DejaVu Sans ").unwrap().as_c_str(), c"DejaVu Sans");
        assert_eq!(font("  "), None);
        assert_eq!(font("a\0b"), None);
    }

    #[test]
    fn style_builder_sets_fields() {
        let s = SubtitleStyle::new()
            .with_scale(1.5)
            .with_text(SubtitleColor::rgb(255, 225, 75))
            .with_edge(SubtitleEdge::Shadow)
            .with_edge_color(SubtitleColor::BLACK)
            .with_edge_width(0.01)
            .with_background(SubtitleColor::rgba(0, 0, 0, 128))
            .with_position(Some(SubtitlePosition::Top(0.1)))
            .with_font(Some("DejaVu Sans".into()))
            .with_bold(true)
            .with_align(SubtitleAlign::CenterAt(0.25));
        assert_eq!(s.scale, 1.5);
        assert_eq!(s.edge, SubtitleEdge::Shadow);
        assert_eq!(s.position, Some(SubtitlePosition::Top(0.1)));
        assert_eq!(s.font.as_deref(), Some("DejaVu Sans"));
        assert!(s.bold);
        assert_eq!(s.align, SubtitleAlign::CenterAt(0.25));
    }
}
