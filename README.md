# label-renderer

[![crates.io version](https://img.shields.io/crates/v/label-renderer.svg)](https://crates.io/crates/label-renderer)
[![Release workflow status](https://github.com/ruimo/label-renderer/actions/workflows/release.yml/badge.svg?branch=main)](https://github.com/ruimo/label-renderer/actions/workflows/release.yml)
[![License: Apache-2.0](https://img.shields.io/github/license/ruimo/label-renderer.svg)](LICENSE)

`label-renderer` is a printer-independent Rust library that lays out text and
turns it into 1-bit raster data for tape labels. The caller supplies the tape
geometry and resolution, positions the raster on the print head, and handles
the printer protocol and transport.

## Features

- Set the tape width, margins, maximum line count, and independent DPI values
  across and along the tape.
- Render at a specified point size with `render_text`, or use
  `render_text_multiline` to wrap to a specified length, align text left,
  center, or right, and detect overflow.
- Use the bundled BIZ UDP Gothic Regular font without installing a system
  font, or load a custom font with `FontRenderer::load` or `FontRenderer::from_bytes`.
- Generate an SVG preview from the same raster data with the optional `preview`
  feature.

## Installation

This library uses Rust edition 2024. Add the crates.io release to your
application's `Cargo.toml`:

```toml
[dependencies]
label-renderer = "0.1.1"
```

For a local checkout next to your application, use
`label-renderer = { path = "../label-renderer" }` instead. The `tpsr3700` and
`pt-p900w` CLI projects use this sibling-directory layout.

## Quick start

Render a label at 12 pt using the bundled font:

```rust
use label_renderer::{DEFAULT_FONT_BYTES, FeedMargins, FontRenderer, RasterGeometry, Resolution};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let resolution = Resolution {
        width_dpi: 360,
        feed_dpi: 360,
    };
    let geometry = RasterGeometry {
        resolution,
        width_bits: 128,
        top_margin_bits: 8,
        bottom_margin_bits: 8,
        max_lines: 1,
    };
    let margins = FeedMargins {
        left_rows: resolution.mm_to_rows(2.0),
        right_rows: resolution.mm_to_rows(2.0),
    };

    let text = "ラベル / Label";
    let renderer = FontRenderer::from_bytes(DEFAULT_FONT_BYTES)?;
    let (rows, left_margin_rows) = renderer.render_text(text, 12.0, geometry, margins);

    println!("{} raster rows, including {left_margin_rows} leading blank rows", rows.len());
    Ok(())
}
```

When using `render_text_multiline`, check `WrappedLabel::overflow` before
printing if all the text must fit on the label.

## SVG preview

Enable the `preview` feature in your `Cargo.toml`:

```toml
[dependencies]
label-renderer = { version = "0.1.1", features = ["preview"] }
```

To save the bitmap from the example as an SVG, insert the following before
`Ok(())`:

```rust
let svg = label_renderer::preview::build_svg_preview(
    &rows,
    geometry,
    text,
    left_margin_rows,
    margins.right_rows,
);
std::fs::write("label.svg", svg)?;
```

For interactive CLI applications, `preview::show_preview` writes a temporary
SVG, attempts to open it in the default viewer, and asks for confirmation in
the terminal.

## Raster format

Each element of `Vec<Vec<u8>>` is one vertical column of the label. The columns
run from left to right along the feed direction. Within each column, dots run
from the bottom of the tape to the top, most significant bit first in each
byte. Each column contains `ceil(width_bits / 8)` bytes; unused bits in the
last byte are zero.

## Development

```sh
cargo test --all-features
cargo doc --all-features --no-deps --open
```

## Releasing

For a new version, update `version` in `Cargo.toml` and push the change to
`main` on GitHub.

On GitHub, open **Actions → Release → Run workflow** and select `main`.
After the tests pass, the workflow tags that commit with `v` followed by the
package version (for example, `v0.1.0`) and publishes a GitHub Release with
generated release notes.

To also publish to crates.io, create a [crates.io API token][crate-token]
with `publish-new` scope for the initial publication or `publish-update`
scope for later versions. Save it as the `CARGO_REGISTRY_TOKEN` repository
secret, then select **Publish to crates.io** when running the workflow.
After a stable version is published to crates.io, the workflow updates both
dependency examples in this README on `main`. If publishing or updating
the README fails, fix the issue and use **Re-run failed jobs**.

[crate-token]: https://crates.io/settings/tokens

## License

- Library code: [Apache License 2.0](LICENSE)
- Bundled BIZ UDP Gothic Regular font: [SIL Open Font License 1.1](src/OFL.txt)
