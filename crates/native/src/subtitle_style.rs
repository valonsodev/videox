//! How text subtitles look when the viewer restyles them.

/// The edge drawn around each letter of a text subtitle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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

/// Where each line sits across the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubtitleAlign {
    /// Against the left edge.
    Left,
    /// Centred, as subtitles usually are.
    #[default]
    Center,
    /// Against the right edge.
    Right,
}

/// A viewer's style for text subtitles (SRT, WebVTT and similar). ASS and
/// SSA tracks keep their author's styles, and picture subtitles (PGS,
/// VobSub) are unchanged. Colours are `0xRRGGBBAA`, `AA` the opacity.
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleStyle {
    /// Font size relative to the track's own, `1.0` to keep it.
    pub scale: f32,
    /// Letter colour.
    pub text: u32,
    /// Edge drawn around the letters.
    pub edge: SubtitleEdge,
    /// Colour of the outline or shadow.
    pub edge_color: u32,
    /// Width of the outline, or depth of the shadow, as a fraction of the
    /// picture's height. It also pads the background box.
    pub edge_width: f32,
    /// Box behind each line; fully transparent draws none.
    pub background: u32,
    /// Space under the bottom line, as a fraction of the picture's height.
    /// `None` keeps the track's own. Above half the height, text hangs from
    /// where one line would start, so further lines grow downwards and stay in
    /// the picture.
    pub bottom: Option<f32>,
    /// Font family, `None` to keep the track's own.
    pub font: Option<String>,
    /// Bold letters.
    pub bold: bool,
    /// Where lines sit across the picture.
    pub align: SubtitleAlign,
    /// The centre of each line across the picture, as a fraction of its width, in place of
    /// [`align`](Self::align). Lines near an edge wrap narrower to stay inside it.
    pub center: Option<f32>,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            scale: 1.0,
            text: 0xFFFF_FFFF,
            edge: SubtitleEdge::Outline,
            edge_color: 0x0000_00FF,
            edge_width: 0.005,
            background: 0x0000_0000,
            bottom: None,
            font: None,
            bold: false,
            align: SubtitleAlign::Center,
            center: None,
        }
    }
}
