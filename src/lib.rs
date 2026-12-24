//! Text layout and monochrome rasterization for tape labels.
//!
//! Each raster row represents one column of the label, in order from
//! left to right. Across the tape, the first bit is the bottom dot.
//! Bits are packed most significant bit first, with unused bits set to zero.

use anyhow::{Context, Result};
use std::ops::Range;

#[cfg(feature = "preview")]
pub mod preview;

/// BIZ UDPゴシック Regular — bundled directly in the binary so no system
/// font installation is required.
pub const DEFAULT_FONT_BYTES: &[u8] = include_bytes!("BIZUDPGothic-Regular.ttf");

/// Dot densities across and along the tape, respectively.
#[derive(Debug, Clone, Copy)]
pub struct Resolution {
    pub width_dpi: u16,
    pub feed_dpi: u16,
}

impl Resolution {
    /// Convert a physical length to the nearest feed-direction dot.
    pub fn mm_to_rows(self, mm: f32) -> u32 {
        (mm / 25.4 * f32::from(self.feed_dpi)).round() as u32
    }

    fn pt_to_px(self, pt: f32) -> f32 {
        pt * f32::from(self.width_dpi) / 72.0
    }

    fn px_to_pt(self, px: f32) -> f32 {
        px * 72.0 / f32::from(self.width_dpi)
    }

    pub(crate) fn feed_scale(self) -> f32 {
        f32::from(self.feed_dpi) / f32::from(self.width_dpi)
    }
}

/// Width of the bitmap (including margins), the non-printing edges in dots,
/// and the maximum number of lines the caller allows.
#[derive(Debug, Clone, Copy)]
pub struct RasterGeometry {
    pub resolution: Resolution,
    pub width_bits: usize,
    pub top_margin_bits: usize,
    pub bottom_margin_bits: usize,
    pub max_lines: usize,
}

impl RasterGeometry {
    pub fn printable_bits(self) -> usize {
        self.width_bits
            .saturating_sub(self.top_margin_bits.saturating_add(self.bottom_margin_bits))
    }

    fn row_bytes(self) -> usize {
        self.width_bits.div_ceil(8)
    }
}

/// Blank raster length added before and after the content.
#[derive(Debug, Clone, Copy)]
pub struct FeedMargins {
    pub left_rows: u32,
    pub right_rows: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct WrapOptions {
    /// Overall raster length in dots, including feed margins.
    pub length_rows: u32,
    pub align: TextAlign,
    /// Keep the full canvas (and use the exact requested size if supplied).
    /// If false, trim exterior blank columns and fit the ink to each line band.
    pub fixed_length: bool,
}

pub struct WrappedLabel {
    pub rows: Vec<Vec<u8>>,
    pub left_margin_rows: u32,
    /// Some text could not be placed within the available width and line count.
    pub overflow: bool,
}

/// Text alignment for multi-line (and single-line) output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    /// Left-align each line (default).
    #[default]
    Left,
    /// Center each line within the tape length.
    Center,
    /// Right-align each line.
    Right,
}

impl std::str::FromStr for TextAlign {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "left" => Ok(TextAlign::Left),
            "center" => Ok(TextAlign::Center),
            "right" => Ok(TextAlign::Right),
            other => Err(format!(
                "unknown alignment '{other}'; expected left, center, or right"
            )),
        }
    }
}

/// A loaded font, ready to rasterize text into label bitmaps.
pub struct FontRenderer {
    font: fontdue::Font,
}

impl FontRenderer {
    /// Load a font from a file path (`.ttf`, `.otf`, or `.ttc`; for `.ttc`
    /// collections, the first face is used).
    pub fn load(path: &str) -> Result<Self> {
        let data =
            std::fs::read(path).with_context(|| format!("failed to read font file: {path}"))?;
        Self::from_bytes(&data).map_err(|e| anyhow::anyhow!("failed to parse font {path}: {e}"))
    }

    /// Parse a font directly from raw bytes (`.ttf`, `.otf`, or `.ttc`).
    /// Useful for embedding fonts via `include_bytes!` without filesystem access.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        let font = fontdue::Font::from_bytes(data, fontdue::FontSettings::default())
            .map_err(|e| anyhow::anyhow!("failed to parse font from bytes: {e}"))?;
        Ok(Self { font })
    }

    /// Returns this font's line height (ascent - descent) in dots
    /// (fontdue `px` units) for a given `px` size. fontdue's line metrics
    /// scale linearly with `px`, so this is also usable as a per-font
    /// dots-per-`px` ratio (i.e. `line_height_px(1.0)`).
    fn line_height_px(&self, size_px: f32) -> f32 {
        match self.font.horizontal_line_metrics(size_px) {
            Some(m) => m.ascent - m.descent,
            None => size_px,
        }
    }

    /// Returns the largest point size at which this font's line height
    /// (ascent - descent) fits within the usable dot range.
    pub fn max_size_pt(&self, geometry: RasterGeometry) -> f32 {
        let ratio_per_px = self.line_height_px(1.0);
        let head_bits = geometry.printable_bits().max(1);
        let max_px = head_bits as f32 / ratio_per_px;
        geometry.resolution.px_to_pt(max_px)
    }

    /// Returns `true` if rendering at `size_pt` would clip the top or
    /// bottom of the printable area (based on the font's vertical metrics).
    pub fn would_clip(&self, size_pt: f32, geometry: RasterGeometry) -> bool {
        let size_px = geometry.resolution.pt_to_px(size_pt);
        self.line_height_px(size_px) > geometry.printable_bits().max(1) as f32
    }

    /// Render one line of text into a framebuffer using font metrics.
    ///
    /// The framebuffer uses a logical coordinate system where row 0 is the
    /// top of the line.  Glyph placement follows the font's `ascent` so all
    /// characters share a common baseline.  The framebuffer height is
    /// `ascent - descent` (i.e. `line_height_px`); glyphs are not clipped.
    ///
    /// Returns `(columns, advance_width)` where `columns[x][y]` is true if
    /// dot (x, y) is inked.  `y=0` is the topmost row.
    fn rasterize_line(&self, text: &str, size_px: f32, feed_scale: f32) -> (Vec<Vec<bool>>, f32) {
        let line_metrics = self.font.horizontal_line_metrics(size_px);
        let ascent = match line_metrics {
            Some(m) => m.ascent,
            None => size_px,
        };
        let line_height = self.line_height_px(size_px).ceil() as usize;

        let mut columns: Vec<Vec<bool>> = Vec::new();
        let mut cursor_x = 0.0f32;

        for ch in text.chars() {
            let (metrics, bitmap) = self.font.rasterize(ch, size_px);
            let glyph_width = (metrics.width as f32 * feed_scale).ceil() as usize;
            let glyph_height = metrics.height;

            let start_col = cursor_x.round() as usize;
            while columns.len() < start_col + glyph_width.max(1) {
                columns.push(vec![false; line_height]);
            }

            for gy in 0..glyph_height {
                for gx in 0..glyph_width {
                    let source_x = (gx as f32 / feed_scale) as usize;
                    let coverage = bitmap[gy * metrics.width + source_x.min(metrics.width - 1)];
                    if coverage > 127 {
                        let glyph_top = ascent - (metrics.ymin as f32 + glyph_height as f32);
                        let row = (glyph_top + gy as f32).round() as isize;
                        if row >= 0 && (row as usize) < line_height {
                            let col = start_col + gx;
                            columns[col][row as usize] = true;
                        }
                    }
                }
            }
            cursor_x += metrics.advance_width * feed_scale;
        }

        (columns, cursor_x)
    }

    /// Returns the topmost inked row index across all columns, or 0 if no ink.
    fn ink_top(columns: &[Vec<bool>]) -> usize {
        let mut top: Option<usize> = None;
        for col in columns {
            for (y, &ink) in col.iter().enumerate() {
                if ink {
                    top = Some(top.map_or(y, |v| v.min(y)));
                    break; // only need the topmost in this column
                }
            }
        }
        top.unwrap_or(0)
    }

    /// Returns the span from the topmost to bottommost inked row (inclusive).
    /// Returns 0 if there is no ink.
    fn ink_height(columns: &[Vec<bool>]) -> usize {
        let mut top: Option<usize> = None;
        let mut bot: Option<usize> = None;
        for col in columns {
            for (y, &ink) in col.iter().enumerate() {
                if ink {
                    top = Some(top.map_or(y, |v| v.min(y)));
                    bot = Some(bot.map_or(y, |v| v.max(y)));
                }
            }
        }
        match (top, bot) {
            (Some(t), Some(b)) => b - t + 1,
            _ => 0,
        }
    }

    /// Place a pre-rasterized framebuffer into the tape bitmap.
    ///
    /// `bit_start_signed` is the framebuffer row-0 position within the
    /// printable area (may be negative when centering pushes the top up).
    /// Only dots within `band` are written, so ink never bleeds into adjacent lines.
    fn place_framebuf_at(
        framebuf: &[Vec<bool>],
        merged: &mut [Vec<bool>],
        geometry: RasterGeometry,
        bit_start_signed: isize,
        band: Range<usize>,
        h_offset: usize,
    ) {
        let head_bits = geometry.printable_bits().max(1);
        for (col_bits, dest_col) in framebuf.iter().zip(merged.iter_mut().skip(h_offset)) {
            for (row, &ink) in col_bits.iter().enumerate() {
                if !ink {
                    continue;
                }
                let abs_head_row = bit_start_signed + row as isize;
                if abs_head_row < 0 {
                    continue;
                }
                let abs_head_row = abs_head_row as usize;
                // Clamp to this line's band.
                if !band.contains(&abs_head_row) || abs_head_row >= head_bits {
                    continue;
                }
                // Mirror within printable area, then offset into bitmap.
                let bit_pos = geometry.bottom_margin_bits + (head_bits - 1 - abs_head_row);
                if let Some(dot) = dest_col.get_mut(bit_pos) {
                    *dot = true;
                }
            }
        }
    }

    /// Render `text` at the given point size, adding blank tape feed before
    /// and after the printed content.
    ///
    /// If `text` contains `'\n'` characters the text is split into lines and
    /// each line is rendered into an equal vertical band, matching the
    /// behaviour of [`Self::render_text_multiline`] but without a fixed tape length.
    ///
    /// Returns `(rows, margin_rows)` where `margin_rows` is the number of
    /// leading (left) blank rows.
    pub fn render_text(
        &self,
        text: &str,
        size_pt: f32,
        geometry: RasterGeometry,
        margins: FeedMargins,
    ) -> (Vec<Vec<u8>>, u32) {
        let size_px = geometry.resolution.pt_to_px(size_pt);
        let feed_scale = geometry.resolution.feed_scale();
        let total_bits = geometry.width_bits;
        let head_bits = geometry.printable_bits().max(1);
        let head_offset = geometry.bottom_margin_bits;

        // Multi-line path: split on '\n' and render each band separately.
        let line_strs: Vec<&str> = text.split('\n').collect();
        if line_strs.len() > 1 {
            let num_lines = line_strs.len().min(geometry.max_lines.max(1));
            let band_head_bits = head_bits / num_lines;

            // Rasterize each line and find the widest advance width.
            let rasterized: Vec<(Vec<Vec<bool>>, f32)> = line_strs[..num_lines]
                .iter()
                .map(|s| self.rasterize_line(s, size_px, feed_scale))
                .collect();

            let max_width = rasterized
                .iter()
                .map(|(_, w)| w.ceil() as usize)
                .max()
                .unwrap_or(1)
                .max(1);

            let mut merged: Vec<Vec<bool>> = vec![vec![false; total_bits]; max_width];

            for (line_idx, (fb, _advance)) in rasterized.iter().enumerate() {
                let band_start = line_idx * band_head_bits;
                let ink_h = Self::ink_height(fb);
                let ink_top = Self::ink_top(fb);
                let v_offset = if ink_h < band_head_bits {
                    (band_head_bits - ink_h) / 2
                } else {
                    0
                };
                let bit_start_signed = band_start as isize + v_offset as isize - ink_top as isize;

                Self::place_framebuf_at(
                    fb,
                    &mut merged,
                    geometry,
                    bit_start_signed,
                    band_start..band_start + band_head_bits,
                    0,
                );
            }

            return pack_label(&merged, geometry, margins, true);
        }

        // Single-line path (original behaviour).
        let bit_depth = total_bits;
        let mut columns: Vec<Vec<bool>> = Vec::new();

        // Align glyphs to the top of the printable area, using the font's
        // overall ascent extent (not per-glyph metrics), so that all
        // characters in a string sit on a common baseline.
        let line_metrics = self.font.horizontal_line_metrics(size_px);
        let ascent = match line_metrics {
            Some(m) => m.ascent,
            None => size_px,
        };

        let mut cursor_x = 0.0f32;
        for ch in text.chars() {
            let (metrics, bitmap) = self.font.rasterize(ch, size_px);
            let glyph_width = (metrics.width as f32 * feed_scale).ceil() as usize;
            let glyph_height = metrics.height;

            // Ensure we have enough columns allocated.
            let start_col = cursor_x.round() as usize;
            while columns.len() < start_col + glyph_width {
                columns.push(vec![false; bit_depth]);
            }

            for gy in 0..glyph_height {
                for gx in 0..glyph_width {
                    let source_x = (gx as f32 / feed_scale) as usize;
                    let coverage = bitmap[gy * metrics.width + source_x.min(metrics.width - 1)];
                    if coverage > 127 {
                        // fontdue's bitmap is top-left origin, with row 0
                        // at `ascent - (ymin + height)` relative to the
                        // baseline. Convert to a row within the printable area.
                        let glyph_top = ascent - (metrics.ymin as f32 + glyph_height as f32);
                        let row = (glyph_top + gy as f32).round() as isize;
                        // Clip to printable area.
                        if row < 0 || row as usize >= head_bits {
                            continue;
                        }
                        // Mirror within printable area, then offset into bitmap.
                        let bit_pos = head_offset + (head_bits - 1 - row as usize);
                        if bit_pos < bit_depth {
                            let col = start_col + gx;
                            columns[col][bit_pos] = true;
                        }
                    }
                }
            }

            cursor_x += metrics.advance_width * feed_scale;
        }

        pack_label(&columns, geometry, margins, true)
    }

    /// Wrap text to the label length. Start with one band per explicit line
    /// and retry with more bands as needed, up to `geometry.max_lines`.
    /// Each line is centered vertically in its band. Check
    /// [`WrappedLabel::overflow`] before printing when all text must fit.
    pub fn render_text_multiline(
        &self,
        text: &str,
        size_pt: Option<f32>,
        geometry: RasterGeometry,
        margins: FeedMargins,
        options: WrapOptions,
    ) -> WrappedLabel {
        let total_bits = geometry.width_bits;
        let head_bits = geometry.printable_bits().max(1);
        let resolution = geometry.resolution;
        let feed_scale = resolution.feed_scale();
        let content_length_dots =
            (options.length_rows as f32 - margins.left_rows as f32 - margins.right_rows as f32)
                .max(1.0);
        let content_dots = content_length_dots as usize;
        let exact_size = options.fixed_length && size_pt.is_some();

        let max_lines = geometry.max_lines.max(1);

        // Step 1: split on explicit \n.  num_lines is fixed by the \n count,
        // but may grow (up to max_lines) if wrap overflow exceeds remaining bands.
        let initial_segments: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();

        let mut num_lines = initial_segments.len().min(max_lines).max(1);

        // Outer retry loop: re-run with num_lines+1 when overflow can't be absorbed.
        let (confirmed, mut overflow) = 'retry: loop {
            let band_head_bits = head_bits / num_lines;

            // provisional_px: size such that font's ascent–descent fills one band.
            let provisional_px = match size_pt {
                Some(pt) => resolution.pt_to_px(pt),
                None => {
                    let ratio = self.line_height_px(1.0);
                    band_head_bits as f32 / ratio
                }
            };

            let mut pending: std::collections::VecDeque<String> =
                initial_segments.iter().cloned().collect();
            let mut confirmed: Vec<(String, f32)> = Vec::new();

            'band: loop {
                let Some(segment) = pending.pop_front() else {
                    break 'band;
                };
                let bands_left = num_lines - confirmed.len();

                // Step 3a: split at content width using provisional size.
                let (mut fit_text, mut overflow) =
                    self.split_at_width(&segment, provisional_px, content_length_dots, feed_scale);

                // Step 3b–d: measure actual ink height, scale, re-check width.
                let final_px = loop {
                    if exact_size {
                        break provisional_px;
                    }
                    let (fb, _) = self.rasterize_line(&fit_text, provisional_px, feed_scale);
                    let ink_h = Self::ink_height(&fb);
                    let scaled_px = if ink_h > 0 {
                        provisional_px * band_head_bits as f32 / ink_h as f32
                    } else {
                        provisional_px
                    };

                    let (refit, new_ov) =
                        self.split_at_width(&fit_text, scaled_px, content_length_dots, feed_scale);
                    if refit == fit_text {
                        break scaled_px;
                    }
                    // scaled_px caused new overflow — merge and retry with shorter text.
                    overflow = if overflow.is_empty() {
                        new_ov
                    } else {
                        format!("{}{}", new_ov, overflow)
                    };
                    fit_text = refit;
                };

                // Prepend leftover back to pending.
                if !overflow.is_empty() {
                    pending.push_front(overflow);
                }

                confirmed.push((fit_text, final_px));

                // Step 3e: check if pending overflows remaining bands.
                let remaining_bands = bands_left - 1; // we just used one
                if pending.len() > remaining_bands {
                    if num_lines < max_lines {
                        // Restart with one more line.
                        num_lines += 1;
                        continue 'retry;
                    } else {
                        // Can't grow further — discard overflow.
                        break 'band;
                    }
                }

                if confirmed.len() >= num_lines {
                    break 'band;
                }
            }

            break 'retry (confirmed, !pending.is_empty());
        };

        // Step 4: render confirmed lines into tape bitmap.
        let num_confirmed = confirmed.len().max(1);
        let band_head_bits = head_bits / num_confirmed;

        let mut merged: Vec<Vec<bool>> = vec![vec![false; total_bits]; content_dots];

        for (line_idx, (line_text, final_px)) in confirmed.iter().enumerate() {
            let band_start = line_idx * band_head_bits;

            let (fb, advance) = self.rasterize_line(line_text, *final_px, feed_scale);

            // Center ink vertically within the band.
            let ink_h = Self::ink_height(&fb);
            let ink_top = Self::ink_top(&fb);
            let v_offset = if ink_h < band_head_bits {
                (band_head_bits - ink_h) / 2
            } else {
                0
            };
            // bit_start: where row 0 of this band lands, adjusted so that
            // the ink block is centred.  We subtract ink_top so the
            // framebuffer's logical row 0 maps to (band_start + v_offset - ink_top).
            let bit_start_signed = band_start as isize + v_offset as isize - ink_top as isize;

            let line_width_dots = advance.round() as usize;
            let extra_space = content_dots.saturating_sub(line_width_dots);
            let h_offset = match options.align {
                TextAlign::Left => 0,
                TextAlign::Center => extra_space / 2,
                TextAlign::Right => extra_space,
            };

            overflow |= fb
                .iter()
                .skip(content_dots - h_offset)
                .any(|col| col.contains(&true));
            overflow |= exact_size && ink_h > band_head_bits;
            Self::place_framebuf_at(
                &fb,
                &mut merged,
                geometry,
                bit_start_signed,
                band_start..band_start + band_head_bits,
                h_offset,
            );
        }

        let (rows, left_margin_rows) =
            pack_label(&merged, geometry, margins, !options.fixed_length);
        WrappedLabel {
            rows,
            left_margin_rows,
            overflow,
        }
    }

    /// Split `text` at the first character that would cause the cumulative
    /// advance width to exceed `max_width` when rasterized at `size_px`.
    /// Returns `(fit, overflow)` where `fit` is the prefix that fits and
    /// `overflow` is the remainder (may be empty).
    fn split_at_width(
        &self,
        text: &str,
        size_px: f32,
        max_width: f32,
        feed_scale: f32,
    ) -> (String, String) {
        let mut width = 0.0f32;
        let mut split_byte = text.len(); // default: everything fits
        for (byte_idx, ch) in text.char_indices() {
            let advance = self.font.metrics(ch, size_px).advance_width * feed_scale;
            if width + advance > max_width && byte_idx > 0 {
                split_byte = byte_idx;
                break;
            }
            width += advance;
        }
        (
            text[..split_byte].to_string(),
            text[split_byte..].to_string(),
        )
    }
}

/// Pack the columns, optionally remove glyph side bearings, then add the
/// requested physical length of blank tape before and after the content.
fn pack_label(
    columns: &[Vec<bool>],
    geometry: RasterGeometry,
    margins: FeedMargins,
    trim: bool,
) -> (Vec<Vec<u8>>, u32) {
    let columns = if trim {
        let first = columns.iter().position(|col| col.contains(&true));
        let last = columns.iter().rposition(|col| col.contains(&true));
        match (first, last) {
            (Some(first), Some(last)) => &columns[first..=last],
            _ => &[],
        }
    } else {
        columns
    };
    let left_rows = margins.left_rows;
    let right_rows = margins.right_rows;
    let row_bytes = geometry.row_bytes();
    let mut rows = Vec::with_capacity(columns.len() + left_rows as usize + right_rows as usize);
    rows.resize(left_rows as usize, vec![0; row_bytes]);
    rows.extend(columns.iter().map(|col| pack_bits(col, row_bytes)));
    rows.resize(rows.len() + right_rows as usize, vec![0; row_bytes]);
    (rows, left_rows)
}

/// Packs a boolean slice (MSB-first) into bytes.
fn pack_bits(bits: &[bool], out_len: usize) -> Vec<u8> {
    let mut out = vec![0u8; out_len];
    for (i, &bit) in bits.iter().enumerate() {
        if bit {
            let byte_idx = i / 8;
            let bit_idx = 7 - (i % 8);
            if byte_idx < out.len() {
                out[byte_idx] |= 1 << bit_idx;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_renderer() -> FontRenderer {
        FontRenderer::from_bytes(DEFAULT_FONT_BYTES).expect("bundled test font must parse")
    }

    #[test]
    fn text_align_from_str() {
        assert_eq!("left".parse::<TextAlign>().unwrap(), TextAlign::Left);
        assert_eq!("center".parse::<TextAlign>().unwrap(), TextAlign::Center);
        assert_eq!("right".parse::<TextAlign>().unwrap(), TextAlign::Right);
        assert!("other".parse::<TextAlign>().is_err());
    }

    #[test]
    fn split_at_width_fits_single_line() {
        let renderer = default_renderer();
        let size_px = 35.0;
        // A very wide max width: everything fits, overflow is empty.
        let (fit, overflow) = renderer.split_at_width("ABC", size_px, 10000.0, 1.0);
        assert_eq!(fit, "ABC");
        assert_eq!(overflow, "");
    }

    #[test]
    fn split_at_width_wraps_when_narrow() {
        let renderer = default_renderer();
        let size_px = 35.0;
        // Width=1: only the first char (or nothing extra) fits.
        let (fit, overflow) = renderer.split_at_width("ABC", size_px, 1.0, 1.0);
        assert!(!overflow.is_empty(), "expected overflow for narrow width");
        assert!(fit.len() < "ABC".len());
    }

    #[test]
    fn split_at_width_explicit_newline_handled_by_caller() {
        let renderer = default_renderer();
        let size_px = 35.0;
        // \n splitting is done before split_at_width (by render_text_multiline).
        // split_at_width sees each segment without \n.
        let segments: Vec<&str> = "AB\nCD".split('\n').collect();
        assert_eq!(segments.len(), 2);
        let (fit0, ov0) = renderer.split_at_width(segments[0], size_px, 10000.0, 1.0);
        let (fit1, ov1) = renderer.split_at_width(segments[1], size_px, 10000.0, 1.0);
        assert_eq!(fit0, "AB");
        assert_eq!(ov0, "");
        assert_eq!(fit1, "CD");
        assert_eq!(ov1, "");
    }

    #[test]
    fn split_at_width_empty_segment() {
        let renderer = default_renderer();
        let size_px = 35.0;
        let (fit, overflow) = renderer.split_at_width("", size_px, 10000.0, 1.0);
        assert_eq!(fit, "");
        assert_eq!(overflow, "");
    }

    #[test]
    fn faster_feed_scales_width_and_preserves_height() {
        let renderer = default_renderer();
        let mut geometry = RasterGeometry {
            resolution: Resolution {
                width_dpi: 360,
                feed_dpi: 360,
            },
            width_bits: 64,
            top_margin_bits: 0,
            bottom_margin_bits: 0,
            max_lines: 2,
        };
        let margins = FeedMargins {
            left_rows: 0,
            right_rows: 0,
        };
        let (square, _) = renderer.render_text("A", 8.0, geometry, margins);
        geometry.resolution.feed_dpi = 720;
        let (wide, _) = renderer.render_text("A", 8.0, geometry, margins);

        assert_eq!(wide.len(), square.len() * 2);
        for (pair, row) in wide.as_chunks::<2>().0.iter().zip(&square) {
            assert_eq!(&pair[0], row);
            assert_eq!(&pair[1], row);
        }
    }

    #[test]
    fn fixed_length_keeps_alignment_and_reports_overflow() {
        let renderer = default_renderer();
        let geometry = RasterGeometry {
            resolution: Resolution {
                width_dpi: 360,
                feed_dpi: 360,
            },
            width_bits: 64,
            top_margin_bits: 0,
            bottom_margin_bits: 0,
            max_lines: 1,
        };
        let margins = FeedMargins {
            left_rows: 5,
            right_rows: 5,
        };
        let options = WrapOptions {
            length_rows: 100,
            align: TextAlign::Right,
            fixed_length: true,
        };
        let label = renderer.render_text_multiline("A", Some(8.0), geometry, margins, options);
        let first_ink = label
            .rows
            .iter()
            .position(|row| row.iter().any(|&byte| byte != 0));
        assert!(!label.overflow);
        assert_eq!(label.rows.len(), 100);
        assert!(first_ink.is_some_and(|index| index > 50));

        let long = renderer.render_text_multiline("ABCDEF", Some(8.0), geometry, margins, options);
        assert!(long.overflow);
    }
}
