use ethra_core::types::RgbaImageData;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetClassLongPtrW, GetIconInfo, SendMessageTimeoutW, GCLP_HICON, GCLP_HICONSM,
    HICON, ICONINFO, ICON_BIG, ICON_SMALL, ICON_SMALL2, SMTO_ABORTIFHUNG, WM_GETICON,
};

pub const MISS_RETRY: Duration = Duration::from_secs(10);

const ICON_CACHE_MAX_ENTRIES: usize = 512;
const ICON_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const ICON_TTL: Duration = Duration::from_secs(15 * 60);

enum CachedIcon {
    Loaded(RgbaImageData),
    MissingUntil(Instant),
}

struct IconEntry {
    value: CachedIcon,
    last_used: Instant,
}

#[derive(Default)]
struct IconCache {
    entries: HashMap<String, IconEntry>,
    bytes: usize,
}

impl IconCache {
    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            if let CachedIcon::Loaded(image) = entry.value {
                self.bytes -= image.rgba.len();
            }
        }
    }

    fn prune(&mut self, now: Instant) {
        let expired: Vec<_> = self.entries.iter().filter_map(|(key, entry)| {
            let expired = match &entry.value {
                CachedIcon::MissingUntil(deadline) => now >= *deadline,
                CachedIcon::Loaded(_) => now.saturating_duration_since(entry.last_used) >= ICON_TTL,
            };
            expired.then(|| key.clone())
        }).collect();
        for key in expired {
            self.remove(&key);
        }
    }

    fn insert(&mut self, key: String, value: CachedIcon, now: Instant) {
        self.prune(now);
        let bytes = match &value {
            CachedIcon::Loaded(image) => image.rgba.len(),
            CachedIcon::MissingUntil(_) => 0,
        };
        if bytes > ICON_CACHE_MAX_BYTES {
            return;
        }
        self.remove(&key);
        while self.entries.len() >= ICON_CACHE_MAX_ENTRIES
            || self.bytes + bytes > ICON_CACHE_MAX_BYTES
        {
            let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            self.remove(&oldest);
        }
        self.bytes += bytes;
        self.entries.insert(key, IconEntry { value, last_used: now });
    }
}

fn cached_icon(key: String, load: impl FnOnce() -> Option<RgbaImageData>) -> Option<RgbaImageData> {
    static ICON_CACHE: OnceLock<Mutex<IconCache>> = OnceLock::new();
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(IconCache::default()));
    let now = Instant::now();
    if let Ok(mut guard) = cache.lock() {
        guard.prune(now);
        if let Some(entry) = guard.entries.get_mut(&key) {
            entry.last_used = now;
            return match &entry.value {
                CachedIcon::Loaded(image) => Some(image.clone()),
                CachedIcon::MissingUntil(_) => None,
            };
        }
    }
    // Shell/WM_GETICON may be unavailable while an application is starting.
    let image = load();
    if let Ok(mut guard) = cache.lock() {
        let now = Instant::now();
        let value = match &image {
            Some(image) => CachedIcon::Loaded(image.clone()),
            None => CachedIcon::MissingUntil(now + MISS_RETRY),
        };
        guard.insert(key, value, now);
    }
    image
}

/// Read Chrome assets only on rendering workers. A dormant pin must
/// never cache an empty HWND lookup in place of the running web app's icon.
pub fn chrome_dock_image(profile: &str, web_app: Option<&str>) -> Option<RgbaImageData> {
    if profile.is_empty() || profile.contains(['/', '\\', ':']) || matches!(profile, "." | "..") {
        return None;
    }
    let key = format!("chrome-image:{profile}:{web_app:?}");
    cached_icon(key, || read_chrome_asset(profile, web_app))
}

fn read_chrome_asset(profile: &str, web_app: Option<&str>) -> Option<RgbaImageData> {
    let root = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join(r"Google\Chrome\User Data")
        .join(profile);
    if let Some(aumid) = web_app {
        let id = ethra_core::dock::chrome_web_app_id(aumid)?;
        let icons = root
            .join("Web Applications/Manifest Resources")
            .join(id)
            .join("Icons");
        [64, 48, 128, 96, 32, 192, 256, 512]
            .into_iter()
            .find_map(|size| read_chrome_image(&icons.join(format!("{size}.png"))))
    } else {
        [
            "Google Profile Picture.png",
            "Google Profile Picture",
            "Google Profile Picture.jpg",
        ]
        .iter()
        .find_map(|name| read_chrome_image(&root.join(name)))
    }
}

fn read_chrome_image(path: &std::path::Path) -> Option<RgbaImageData> {
    if std::fs::metadata(path).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    let image = image::load_from_memory(&std::fs::read(path).ok()?)
        .ok()?
        .thumbnail(64, 64)
        .to_rgba8();
    Some(RgbaImageData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

/// Convert an `HICON` directly to an in-memory `RgbaImageData` buffer via GDI `GetDIBits`.
pub fn hicon_to_rgba(hicon: HICON) -> Option<RgbaImageData> {
    if hicon.0.is_null() {
        return None;
    }
    unsafe {
        let mut icon_info = ICONINFO::default();
        if GetIconInfo(hicon, &mut icon_info).is_err() {
            return None;
        }
        let color_bmp: HBITMAP = icon_info.hbmColor;
        let mask_bmp: HBITMAP = icon_info.hbmMask;

        let result = if !color_bmp.0.is_null() {
            extract_color_bitmap(color_bmp, mask_bmp)
        } else {
            None
        };

        if !color_bmp.0.is_null() {
            let _ = DeleteObject(color_bmp.into());
        }
        if !mask_bmp.0.is_null() {
            let _ = DeleteObject(mask_bmp.into());
        }
        result
    }
}

/// Convert a caller-owned `HBITMAP` to RGBA pixels using the same GDI path as
/// icon extraction. The caller retains responsibility for deleting the bitmap.
pub fn hbitmap_to_rgba(bitmap: HBITMAP) -> Option<RgbaImageData> {
    if bitmap.0.is_null() {
        return None;
    }
    let mut image = unsafe { extract_color_bitmap(bitmap, HBITMAP::default()) }?;
    normalize_wic_alpha(&mut image);
    Some(image)
}

fn normalize_wic_alpha(image: &mut RgbaImageData) {
    let pixels = image.rgba.as_chunks::<4>().0;
    if pixels.iter().all(|pixel| pixel[3] == 0) {
        for pixel in image.rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        return;
    }

    for pixel in image.rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                let straight = (u32::from(*channel) * 255 + alpha / 2) / alpha;
                *channel = straight.min(255) as u8;
            }
        }
    }
}

unsafe fn extract_color_bitmap(color_bmp: HBITMAP, mask_bmp: HBITMAP) -> Option<RgbaImageData> {
    let mut bmp = BITMAP::default();
    if GetObjectW(
        color_bmp.into(),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp as *mut _ as *mut _),
    ) == 0
    {
        return None;
    }

    let width = bmp.bmWidth;
    let height = bmp.bmHeight;
    if width <= 0 || height <= 0 {
        return None;
    }

    let hdc = CreateCompatibleDC(None);
    if hdc.0.is_null() {
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let pixel_count = (width as usize) * (height as usize);
    let mut bgra = vec![0u8; pixel_count * 4];
    let rows = GetDIBits(
        hdc,
        color_bmp,
        0,
        height as u32,
        Some(bgra.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );

    if rows == 0 {
        let _ = DeleteDC(hdc);
        return None;
    }

    // Check if alpha channel is completely zero (legacy GDI icons)
    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if !has_alpha && !mask_bmp.0.is_null() {
        let mut mask_bgra = vec![0u8; pixel_count * 4];
        let mask_rows = GetDIBits(
            hdc,
            mask_bmp,
            0,
            height as u32,
            Some(mask_bgra.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        if mask_rows != 0 {
            for (px, mpx) in bgra
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask_bgra.as_chunks::<4>().0.iter())
            {
                px[3] = if mpx[0] == 0 { 255 } else { 0 };
            }
        }
    }

    let _ = DeleteDC(hdc);

    // Convert BGRA -> RGBA in place
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }

    Some(RgbaImageData {
        width: width as u32,
        height: height as u32,
        rgba: bgra,
    })
}

/// Extract an application icon as RGBA for a window (`hwnd` + `path`), with in-memory caching.
pub fn is_chrome_browser(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("chrome.exe"))
}

// Chrome's WM_GETICON may already include its own avatar. Always obtain a
// clean executable icon before placing Ethra's profile badge on top.
fn icon_source(hwnd: isize, path: &str) -> (isize, String) {
    if path.is_empty() {
        return (hwnd, format!("hwnd:{hwnd}"));
    }
    if is_chrome_browser(path) {
        return (0, format!("chrome-base:{}", path.to_lowercase()));
    }
    (hwnd, path.to_lowercase())
}

/// AppsFolder entries have a Shell parsing name rather than a filesystem path.
/// Call on a COM-initialized worker. Never open documents to obtain thumbnails.
pub fn application_icon(path: &str) -> Option<RgbaImageData> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
    };
    if !path.starts_with(r"shell:AppsFolder\") {
        return get_window_icon_rgba(0, path);
    }
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let bitmap = factory
            .GetImage(SIZE { cx: 48, cy: 48 }, SIIGBF_ICONONLY)
            .ok()?;
        if bitmap.0.is_null() {
            return None;
        }
        let result = hbitmap_to_rgba(bitmap);
        let _ = DeleteObject(bitmap.into());
        result
    }
}

/// The Alt+Tab cards use one image, so composite the badge on the worker.
pub fn switcher_icon(hwnd: isize, path: &str) -> Option<RgbaImageData> {
    if !is_chrome_browser(path) {
        return get_window_icon_rgba(hwnd, path);
    }
    let (profile, app) = crate::dock_windows::chrome_identity(HWND(hwnd as *mut _), path);
    if let Some(id) = app {
        return chrome_dock_image(profile.as_deref().unwrap_or("Default"), Some(&id))
            .or_else(|| get_window_icon_rgba(hwnd, ""));
    }
    let mut base = get_window_icon_rgba(0, path)?;
    if let Some(profile) = profile {
        stamp_profile(&mut base, &profile, chrome_dock_image(&profile, None));
    }
    Some(base)
}

fn stamp_profile(base: &mut RgbaImageData, profile: &str, avatar: Option<RgbaImageData>) {
    let size = base.width.min(base.height).div_ceil(2);
    let photo = avatar
        .and_then(|a| image::RgbaImage::from_raw(a.width, a.height, a.rgba))
        .map(|img| {
            image::imageops::resize(&img, size, size, image::imageops::FilterType::Triangle)
        });
    let hash = profile
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(16777619) ^ u32::from(b));
    let hash = hash.wrapping_mul(0x9e3779b9);
    let fallback = [hash as u8, (hash >> 8) as u8, (hash >> 16) as u8, 255];
    for y in 0..size {
        for x in 0..size {
            let distance = (2 * x + 1).abs_diff(size).pow(2) + (2 * y + 1).abs_diff(size).pow(2);
            if distance > size.pow(2) {
                continue;
            }
            let pixel = if distance > size.saturating_sub(2).pow(2) {
                [32, 32, 32, 255]
            } else {
                photo.as_ref().map_or(fallback, |img| img.get_pixel(x, y).0)
            };
            let start =
                (((base.height - size + y) * base.width + base.width - size + x) * 4) as usize;
            base.rgba[start..start + 4].copy_from_slice(&pixel);
        }
    }
}

fn shell_app_id(path: &str) -> Option<&str> {
    let id = path.strip_prefix(r"shell:AppsFolder\").unwrap_or(path);
    (!id.contains(['\\', '/', ':', '\0'])
        && (id.contains('!')
            || id.contains("._crx_")
            || ethra_core::dock::chrome_web_app_id(id).is_some()))
    .then_some(id)
}

/// Installed web apps may use a shortened AUMID unrelated to the manifest
/// directory. Resolve that exact Shell entry even for a pin without a HWND.
pub fn dock_icon(hwnd: isize, path: &str, profile: Option<&str>) -> Option<RgbaImageData> {
    let Some(id) = shell_app_id(path) else {
        return get_window_icon_rgba(hwnd, path);
    };
    let manifest = |profile: &str| {
        ethra_core::dock::chrome_web_app_id(id)?;
        chrome_dock_image(profile, Some(id))
    };
    profile
        .and_then(manifest)
        .or_else(|| {
            let shell_path = format!(r"shell:AppsFolder\{id}");
            cached_icon(shell_path.clone(), || {
                use windows::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
                };
                unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                    .ok()
                    .ok()?;
                let icon = application_icon(&shell_path);
                unsafe { CoUninitialize() };
                icon
            })
        })
        .or_else(|| {
            (hwnd != 0)
                .then(|| get_window_icon_rgba(hwnd, ""))
                .flatten()
        })
        .or_else(|| {
            if profile.is_none() {
                manifest("Default")
            } else {
                None
            }
        })
}

pub fn get_window_icon_rgba(hwnd: isize, path: &str) -> Option<RgbaImageData> {
    let (hwnd, cache_key) = icon_source(hwnd, path);
    cached_icon(cache_key, || unsafe {
        extract_icon_for_window(HWND(hwnd as *mut _), path)
    })
}

unsafe fn extract_icon_for_window(hwnd: HWND, path: &str) -> Option<RgbaImageData> {
    if !hwnd.0.is_null() {
        for icon_type in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
            let mut result = 0usize;
            let ok = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(icon_type as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                100,
                Some(&mut result),
            );
            if ok.0 != 0 && result != 0 {
                if let Some(rgba) = hicon_to_rgba(HICON(result as *mut _)) {
                    return Some(rgba);
                }
            }
        }

        for index in [GCLP_HICON, GCLP_HICONSM] {
            let hicon_ptr = GetClassLongPtrW(hwnd, index);
            if hicon_ptr != 0 {
                if let Some(rgba) = hicon_to_rgba(HICON(hicon_ptr as *mut _)) {
                    return Some(rgba);
                }
            }
        }
    }

    if !path.is_empty() && !path.contains('!') {
        let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
        let mut shfi = SHFILEINFOW::default();
        let res = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            Default::default(),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res != 0 && !shfi.hIcon.0.is_null() {
            let rgba = hicon_to_rgba(shfi.hIcon);
            let _ = DestroyIcon(shfi.hIcon);
            return rgba;
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_cache_is_bounded_and_expires_misses() {
        let now = Instant::now();
        let mut cache = IconCache::default();
        for index in 0..(ICON_CACHE_MAX_ENTRIES + 10) {
            cache.insert(index.to_string(), CachedIcon::MissingUntil(now + MISS_RETRY), now);
        }
        assert_eq!(cache.entries.len(), ICON_CACHE_MAX_ENTRIES);
        cache.prune(now + MISS_RETRY);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn icon_cache_enforces_byte_budget() {
        let now = Instant::now();
        let mut cache = IconCache::default();
        for index in 0..5 {
            let image = RgbaImageData {
                width: 1024,
                height: 1024,
                rgba: vec![0; 4 * 1024 * 1024],
            };
            cache.insert(index.to_string(), CachedIcon::Loaded(image), now);
        }
        assert_eq!(cache.entries.len(), 4);
        assert_eq!(cache.bytes, ICON_CACHE_MAX_BYTES);
        cache.prune(now + ICON_TTL);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn icon_cache_throttles_immediate_retries() {
        let key = "test:missing-icon".to_owned();
        assert!(cached_icon(key.clone(), || None).is_none());
        assert!(cached_icon(key, || panic!("retried too soon")).is_none());
    }

    #[test]
    fn dock_resolves_short_chrome_ids_without_treating_them_as_manifest_paths() {
        let short = "Chrome._crx_abcdefghijklmnopabcdefghij";
        assert!(ethra_core::dock::chrome_web_app_id(short).is_none());
        assert_eq!(shell_app_id(short), Some(short));
        assert_eq!(
            shell_app_id(r"shell:AppsFolder\Office_123!Mail"),
            Some("Office_123!Mail")
        );
        assert_eq!(shell_app_id(r"C:\Apps!\Chrome.exe"), None);
        assert_eq!(shell_app_id(r"Chrome._crx_..\other"), None);
    }

    #[test]
    fn switcher_stamps_only_the_lower_right() {
        let mut icon = RgbaImageData {
            width: 16,
            height: 16,
            rgba: vec![0; 16 * 16 * 4],
        };
        stamp_profile(&mut icon, "Profile 1", None);
        assert!(icon.rgba[..16 * 8 * 4].iter().all(|&v| v == 0));
        let first = icon.rgba.clone();
        stamp_profile(&mut icon, "Profile 2", None);
        assert_ne!(icon.rgba, first);
    }

    #[test]
    fn chrome_profiles_share_only_the_clean_executable_icon() {
        let base = icon_source(43, r"C:\Browser\Chrome.exe");
        assert_eq!(base.0, 0);
        assert_eq!(base, icon_source(55, r"c:\browser\chrome.exe"));
        assert_eq!(base, icon_source(0, r"c:\browser\chrome.exe"));
        assert_eq!(icon_source(43, "notchrome.exe").0, 43);
        assert_eq!(icon_source(43, "").0, 43);
        assert_ne!(icon_source(43, ""), icon_source(55, ""));
    }

    #[test]
    fn zero_alpha_fallback_makes_missing_alpha_opaque() {
        let mut image = RgbaImageData {
            width: 2,
            height: 1,
            rgba: vec![10, 20, 30, 0, 40, 50, 60, 0],
        };
        normalize_wic_alpha(&mut image);
        assert_eq!(image.rgba, vec![10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn partially_transparent_pixels_are_unpremultiplied() {
        let mut image = RgbaImageData {
            width: 3,
            height: 1,
            rgba: vec![64, 32, 0, 128, 10, 20, 30, 0, 255, 127, 1, 255],
        };
        normalize_wic_alpha(&mut image);
        assert_eq!(
            image.rgba,
            vec![128, 64, 0, 128, 0, 0, 0, 0, 255, 127, 1, 255]
        );
    }
}
