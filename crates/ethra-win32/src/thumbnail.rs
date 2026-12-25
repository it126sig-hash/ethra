use ethra_core::types::RgbaImageData;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, IsWindow, WINDOWPLACEMENT,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc_blt: HDC, flags: u32) -> i32;
}

struct GdiCaptureHandles {
    screen_dc: HDC,
    memory_dc: HDC,
    bitmap: HBITMAP,
    previous_object: HGDIOBJ,
    object_selected: bool,
}

impl Drop for GdiCaptureHandles {
    fn drop(&mut self) {
        unsafe {
            if self.object_selected && !self.memory_dc.0.is_null() {
                let _ = SelectObject(self.memory_dc, self.previous_object);
            }
            if !self.memory_dc.0.is_null() {
                let _ = DeleteDC(self.memory_dc);
            }
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.screen_dc.0.is_null() {
                let _ = ReleaseDC(None, self.screen_dc);
            }
        }
    }
}

/// Captures an HWND to a base64-encoded PNG thumbnail, scaling it down if it
/// exceeds max_width x max_height.
pub fn capture_hwnd_to_base64(hwnd: isize, max_width: u32, max_height: u32) -> Option<String> {
    let data = capture_hwnd_rgba(hwnd, max_width, max_height)?;
    let image = image::RgbaImage::from_raw(data.width, data.height, data.rgba)?;
    let mut output = std::io::Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut output,
        &image,
        image.width(),
        image.height(),
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .ok()?;
    use base64::Engine;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(output.into_inner())
    ))
}

/// Captures an HWND as scaled RGBA pixels for direct Slint texture upload.
pub fn capture_hwnd_rgba(hwnd: isize, max_width: u32, max_height: u32) -> Option<RgbaImageData> {
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }

        let mut rect = RECT::default();
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        );
        if rect.right == 0 && rect.bottom == 0 && GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }

        let mut width = rect.right - rect.left;
        let mut height = rect.bottom - rect.top;
        if width <= 10 || height <= 10 {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut placement).is_ok() {
                width = placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                height = placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
            }
        }
        if width <= 100 || height <= 100 || width > 7680 || height > 4320 {
            return None;
        }

        let screen_dc = GetDC(None);
        let mut handles = GdiCaptureHandles {
            screen_dc,
            memory_dc: HDC::default(),
            bitmap: HBITMAP::default(),
            previous_object: HGDIOBJ::default(),
            object_selected: false,
        };
        if screen_dc.0.is_null() {
            return None;
        }

        handles.memory_dc = CreateCompatibleDC(Some(screen_dc));
        if handles.memory_dc.0.is_null() {
            return None;
        }
        handles.bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if handles.bitmap.0.is_null() {
            return None;
        }
        handles.previous_object = SelectObject(handles.memory_dc, handles.bitmap.into());
        handles.object_selected =
            !handles.previous_object.0.is_null() && handles.previous_object.0 as isize != -1;
        if !handles.object_selected {
            return None;
        }

        if PrintWindow(hwnd, handles.memory_dc, 2) == 0 {
            return None;
        }

        let selected_bitmap = SelectObject(handles.memory_dc, handles.previous_object);
        if selected_bitmap.0.is_null() || selected_bitmap.0 as isize == -1 {
            return None;
        }
        handles.object_selected = false;

        let mut bitmap_info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [windows::Win32::Graphics::Gdi::RGBQUAD::default(); 1],
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        if GetDIBits(
            handles.memory_dc,
            handles.bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut bitmap_info,
            DIB_RGB_COLORS,
        ) == 0
        {
            return None;
        }

        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }

        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut image = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
            if image.width() > max_width || image.height() > max_height {
                image = image::DynamicImage::ImageRgba8(image)
                    .resize(max_width, max_height, image::imageops::FilterType::Triangle)
                    .into_rgba8();
            }
            Some(RgbaImageData {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
            })
        }))
        .ok()?
    }
}
