//! Software/GPU-independent vertical label rasterization.
//! Only the currently displayed label is retained; no per-app bitmap cache.
use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont, point};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::sync::OnceLock;

fn font() -> &'static FontArc {
    static FONT: OnceLock<FontArc> = OnceLock::new();
    FONT.get_or_init(|| {
        std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .and_then(|dir| std::fs::read(dir.join("Fonts").join("segoeui.ttf")).ok())
            .and_then(|bytes| FontArc::try_from_vec(bytes).ok())
            .unwrap_or_else(|| FontArc::try_from_slice(include_bytes!("../../../ui/assets/fonts/Syne-Variable.ttf")).expect("bundled font"))
    })
}

// Map horizontal source text into a -90 degree raster, reading bottom to top.
fn rotate_index(x: u32, y: u32, width: u32, height: u32) -> usize {
    ((width - 1 - x) * height + y) as usize
}

pub(super) fn vertical_label(text: &str, px_scale: f32) -> Image {
    let font = font();
    let scale = PxScale::from(px_scale.clamp(8.0, 80.0));
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();
    let height = (ascent - scaled.descent()).ceil().max(1.0) as u32 + 4;
    let mut advance = 2.0;
    let mut prev: Option<GlyphId> = None;
    let mut outlines = Vec::new();
    // App titles can be arbitrarily long. Bound allocation and work.
    for character in text.chars().take(160) {
        let mut id = scaled.glyph_id(character);
        if id.0 == 0 { id = scaled.glyph_id('?'); }
        if let Some(prev) = prev { advance += scaled.kern(prev, id); }
        let glyph = id.with_scale_and_position(scale, point(advance, ascent + 2.0));
        if let Some(outlined) = font.outline_glyph(glyph) { outlines.push(outlined); }
        advance += scaled.h_advance(id);
        if advance >= 8190.0 { break; }
        prev = Some(id);
    }
    let width = (advance.ceil() as u32 + 2).clamp(1, 8192);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(height, width);
    let pixels = buffer.make_mut_slice();
    for outlined in outlines {
        let bounds = outlined.px_bounds();
        outlined.draw(|x, y, coverage| {
            let source_x = bounds.min.x as i32 + x as i32;
            let source_y = bounds.min.y as i32 + y as i32;
            if source_x >= 0 && source_y >= 0 && (source_x as u32) < width && (source_y as u32) < height {
                let alpha = (coverage.clamp(0.0, 1.0) * 176.0).round() as u8;
                let pixel = &mut pixels[rotate_index(source_x as u32, source_y as u32, width, height)];
                pixel.r = 255; pixel.g = 255; pixel.b = 255; pixel.a = pixel.a.max(alpha);
            }
        });
    }
    Image::from_rgba8(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dock_label_rotates_counterclockwise_without_transform() {
        assert_eq!(rotate_index(0, 0, 3, 2), 4);
        assert_eq!(rotate_index(2, 0, 3, 2), 0);
        let label = vertical_label("Microsoft Edge", 24.0);
        let size = label.size();
        assert!(size.height > size.width * 2, "label must be vertical: {size:?}");
    }
}
