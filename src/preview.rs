//! SVG print preview.
//!
//! Renders the same `rows` bitmap that will be sent to the printer into an
//! SVG file, opens it with the OS default viewer when possible, and asks the
//! user to confirm in the terminal before printing. This avoids depending on
//! GPU-backed GUI textures while still showing the exact raster data.

use crate::RasterGeometry;
use anyhow::{Context, Result};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

// Each run uses five QPainterPath elements. Keep the path below Qt SVG's
// 32,767-element limit.
const MAX_RUNS_PER_PATH: usize = 6_000;

/// Outcome of showing the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewResult {
    /// User confirmed printing.
    Print,
    /// User declined printing.
    Cancel,
}

/// Shows a preview of the rendered bitmap and blocks until the user confirms
/// or cancels.
///
/// `rows` is a sequence of feed-direction raster rows, each a bit-packed row
/// `geometry.width_bits` dots wide (MSB-first, bottom dot first).
///
/// `left_margin_rows` / `right_margin_rows` are the blank feed-direction
/// rows already included in `rows`. The margins are shaded in gray.
pub fn show_preview(
    rows: &[Vec<u8>],
    geometry: RasterGeometry,
    label_text: &str,
    left_margin_rows: u32,
    right_margin_rows: u32,
) -> Result<PreviewResult> {
    let svg = build_svg_preview(
        rows,
        geometry,
        label_text,
        left_margin_rows,
        right_margin_rows,
    );
    let path = write_temp_svg(&svg)?;

    eprintln!("preview written to {}", path.display());
    match open_file(&path) {
        Ok(()) => eprintln!("opened preview in the default viewer"),
        Err(err) => eprintln!("could not open preview automatically: {err}"),
    }

    if confirm_print()? {
        Ok(PreviewResult::Print)
    } else {
        Ok(PreviewResult::Cancel)
    }
}

/// Build an SVG preview without opening a file or prompting.
pub fn build_svg_preview(
    rows: &[Vec<u8>],
    geometry: RasterGeometry,
    label_text: &str,
    left_margin_rows: u32,
    right_margin_rows: u32,
) -> String {
    let total_bits = geometry.width_bits;
    let feed_len = rows.len().max(1);
    let head_offset = geometry.bottom_margin_bits.min(total_bits);
    let head_end = head_offset + geometry.printable_bits();
    let left_margin_rows = (left_margin_rows as usize).min(feed_len);
    let right_margin_rows = (right_margin_rows as usize).min(feed_len);
    let content_end = feed_len.saturating_sub(right_margin_rows);
    let title = escape_xml(label_text);
    let display_width = feed_len as f32 / geometry.resolution.feed_scale();
    let display_height = total_bits.max(1);

    let mut svg = String::new();
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{display_width}" height="{display_height}" viewBox="0 0 {feed_len} {display_height}" preserveAspectRatio="none" shape-rendering="crispEdges">"#
    );
    let _ = writeln!(svg, "<title>{title}</title>");
    let _ = writeln!(svg, r#"<rect width="100%" height="100%" fill="white"/>"#);

    if head_end < total_bits {
        let _ = writeln!(
            svg,
            r##"<rect x="0" y="0" width="{feed_len}" height="{}" fill="#e0e0e0"/>"##,
            total_bits - head_end
        );
    }
    if head_offset > 0 {
        let y = total_bits - head_offset;
        let _ = writeln!(
            svg,
            r##"<rect x="0" y="{y}" width="{feed_len}" height="{head_offset}" fill="#e0e0e0"/>"##
        );
    }
    if left_margin_rows > 0 {
        let _ = writeln!(
            svg,
            r##"<rect x="0" y="0" width="{left_margin_rows}" height="{total_bits}" fill="#e0e0e0"/>"##
        );
    }
    if right_margin_rows > 0 {
        let x = content_end;
        let _ = writeln!(
            svg,
            r##"<rect x="{x}" y="0" width="{right_margin_rows}" height="{total_bits}" fill="#e0e0e0"/>"##
        );
    }

    write_ink_paths(&mut svg, rows, total_bits);
    let _ = writeln!(
        svg,
        r##"<rect x="0" y="0" width="{feed_len}" height="{total_bits}" fill="none" stroke="#808080" stroke-width="1" vector-effect="non-scaling-stroke"/>"##
    );
    let _ = writeln!(svg, "</svg>");
    svg
}

fn write_ink_paths(svg: &mut String, rows: &[Vec<u8>], total_bits: usize) {
    let mut path = String::new();
    let mut runs = 0;
    let mut last_blank = None;
    for (x, row) in rows.iter().enumerate() {
        let mut bit = 0;
        let mut has_ink = false;
        while bit < total_bits {
            if !bit_is_set(row, bit) {
                bit += 1;
                continue;
            }

            let start = bit;
            bit += 1;
            while bit < total_bits && bit_is_set(row, bit) {
                bit += 1;
            }

            if runs == MAX_RUNS_PER_PATH {
                // Prefer the last blank column so adjacent ink stays in one
                // path when the preview is scaled.
                let (end, flushed_runs) = last_blank.take().unwrap_or((path.len(), runs));
                let _ = writeln!(svg, r#"<path fill="black" d="{}"/>"#, &path[..end]);
                drop(path.drain(..end));
                runs -= flushed_runs;
            }

            let y = total_bits - bit;
            let h = bit - start;
            let _ = write!(path, "M{x} {y}h1v{h}h-1z");
            runs += 1;
            has_ink = true;
        }
        if !has_ink && runs > 0 {
            last_blank = Some((path.len(), runs));
        }
    }
    if !path.is_empty() {
        let _ = writeln!(svg, r#"<path fill="black" d="{path}"/>"#);
    }
}

fn bit_is_set(row: &[u8], bit: usize) -> bool {
    let byte_i = bit / 8;
    let bit_j = bit % 8;
    byte_i < row.len() && (row[byte_i] >> (7 - bit_j)) & 1 == 1
}

fn write_temp_svg(svg: &str) -> Result<PathBuf> {
    let mut path = std::env::temp_dir();
    path.push(format!("label-preview-{}.svg", std::process::id()));
    std::fs::write(&path, svg).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

fn open_file(path: &Path) -> Result<()> {
    let mut command = open_command(path);
    command
        .spawn()
        .with_context(|| format!("failed to launch viewer for {}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_command(path: &Path) -> Command {
    let mut command = Command::new("open");
    command.arg(path);
    command
}

#[cfg(target_os = "windows")]
fn open_command(path: &Path) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg("start").arg("").arg(path);
    command
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_command(path: &Path) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(path);
    command
}

fn confirm_print() -> Result<bool> {
    eprint!("Print this label? [y/N] ");
    std::io::stderr().flush()?;

    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    Ok(matches!(input.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Resolution;

    #[test]
    fn escape_xml_escapes_special_chars() {
        assert_eq!(escape_xml("A&B<C>\"'"), "A&amp;B&lt;C&gt;&quot;&apos;");
    }

    #[test]
    fn ink_paths_group_vertical_runs() {
        let rows = vec![vec![0b0111_0000]];
        let mut svg = String::new();
        write_ink_paths(&mut svg, &rows, 8);
        assert_eq!(svg.trim_end(), r#"<path fill="black" d="M0 4h1v3h-1z"/>"#);
    }

    #[test]
    fn ink_paths_split_inside_a_column_when_needed() {
        let total_bits = (MAX_RUNS_PER_PATH + 1) * 2;
        let rows = vec![vec![0b1010_1010; total_bits.div_ceil(8)]];
        let mut svg = String::new();
        write_ink_paths(&mut svg, &rows, total_bits);

        let paths: Vec<_> = svg.lines().collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].matches('M').count(), MAX_RUNS_PER_PATH);
        assert!(paths[0].ends_with(r#"M0 3h1v1h-1z"/>"#));
        assert_eq!(paths[1], r#"<path fill="black" d="M0 1h1v1h-1z"/>"#);
    }

    #[test]
    fn ink_paths_prefer_a_blank_column() {
        let mut rows = vec![vec![0b1000_0000]; MAX_RUNS_PER_PATH + 2];
        let blank = MAX_RUNS_PER_PATH - 2;
        rows[blank][0] = 0;
        let mut svg = String::new();
        write_ink_paths(&mut svg, &rows, 8);

        let paths: Vec<_> = svg.lines().collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].matches('M').count(), blank);
        assert!(paths[0].ends_with(&format!(r#"M{} 7h1v1h-1z"/>"#, blank - 1)));
        assert!(paths[1].starts_with(&format!(r#"<path fill="black" d="M{} 7"#, blank + 1)));
        assert_eq!(paths[1].matches('M').count(), 3);
    }

    #[test]
    fn svg_contains_margin_and_ink() {
        let rows = vec![vec![0b0100_0000], vec![0]];
        let geometry = RasterGeometry {
            resolution: Resolution {
                width_dpi: 360,
                feed_dpi: 720,
            },
            width_bits: 64,
            top_margin_bits: 1,
            bottom_margin_bits: 1,
            max_lines: 2,
        };
        let svg = build_svg_preview(&rows, geometry, "A&B", 1, 0);
        assert!(svg.contains(r#"width="1" height="64" viewBox="0 0 2 64""#));
        assert!(svg.contains("A&amp;B"));
        assert!(svg.contains("#e0e0e0"));
        assert!(svg.contains(r#"<path fill="black" d="M0 62h1v1h-1z"/>"#));
    }
}
