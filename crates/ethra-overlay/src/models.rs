use ethra_core::types::RgbaImageData;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Convert raw RGBA pixel buffer from `ethra-win32` into a `slint::Image`.
pub fn rgba_to_slint_image(data: &RgbaImageData) -> Image {
    if data.width == 0
        || data.height == 0
        || data.rgba.len() != (data.width * data.height * 4) as usize
    {
        return Image::default();
    }
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data.rgba, data.width, data.height);
    Image::from_rgba8(buffer)
}
