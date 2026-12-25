//! Windows shelf preview generation. Native preview work stays here so the
//! native host only adapts the result to its wire DTO.

use std::io::{Read, Seek};
use std::path::Path;

use ethra_core::types::RgbaImageData;
use windows::core::HSTRING;

/// Host-independent preview result; images are bounded RGBA thumbnails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelfPreviewData {
    pub image: Option<RgbaImageData>,
    pub text: Option<String>,
    pub folder: bool,
}

const TEXT_PREVIEW_CHARS: usize = 400;
const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff",
];
const OFFICE_EXTS: &[&str] = &[
    "docx", "docm", "dotx", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp",
];
const TEXT_EXTS: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "tsv", "json", "xml", "yml", "yaml", "toml", "ini",
    "cfg", "conf", "env", "js", "jsx", "ts", "tsx", "mjs", "cjs", "py", "rs", "c", "h", "cpp",
    "hpp", "cs", "java", "kt", "go", "rb", "php", "swift", "html", "htm", "css", "scss", "sh",
    "ps1", "bat", "cmd", "sql", "lua", "srt", "vtt",
];

/// Generate a preview while preserving the legacy folder, image, office,
/// shell-thumbnail, and text fallback order.
pub fn preview(path: &str) -> ShelfPreviewData {
    let p = Path::new(path);
    let folder = p.is_dir();
    if folder {
        return ShelfPreviewData {
            image: shell_thumbnail(path),
            text: None,
            folder,
        };
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let ext = ext.as_str();
    let mut text = None;
    let image = if IMAGE_EXTS.contains(&ext) {
        image_thumbnail(p)
    } else if ext == "pdf" {
        pdf_thumbnail(path)
    } else if OFFICE_EXTS.contains(&ext) {
        let embedded = office_thumbnail(p);
        if embedded.is_none() {
            text = office_text(p, ext);
        }
        embedded
    } else {
        None
    };
    let image = image.or_else(|| {
        if text.is_none() {
            shell_thumbnail(path)
        } else {
            None
        }
    });
    if image.is_none() && text.is_none() && TEXT_EXTS.contains(&ext) {
        text = plain_text(p);
    }
    ShelfPreviewData {
        image,
        text,
        folder,
    }
}

fn decode_thumbnail<R: std::io::BufRead + Seek>(
    reader: image::ImageReader<R>,
) -> Option<RgbaImageData> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = reader.with_guessed_format().ok()?;
    reader.limits(limits);
    let thumb = reader.decode().ok()?.thumbnail(256, 256).to_rgba8();
    Some(RgbaImageData {
        width: thumb.width(),
        height: thumb.height(),
        rgba: thumb.into_raw(),
    })
}

fn image_thumbnail(path: &Path) -> Option<RgbaImageData> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }
    decode_thumbnail(image::ImageReader::open(path).ok()?)
}

fn image_from_bytes(bytes: Vec<u8>) -> Option<RgbaImageData> {
    decode_thumbnail(image::ImageReader::new(std::io::Cursor::new(bytes)))
}

fn pdf_thumbnail(path: &str) -> Option<RgbaImageData> {
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    com_init();
    let render = || -> windows::core::Result<Vec<u8>> {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()?;
        let document = PdfDocument::LoadFromFileAsync(&file)?.join()?;
        let page = document.GetPage(0)?;
        let options = PdfPageRenderOptions::new()?;
        options.SetDestinationWidth(256)?;
        let stream = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&stream, &options)?
            .join()?;
        let size = stream.Size()? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(bytes)
    };
    image_from_bytes(render().ok()?)
}

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    if entry.size() > MAX_ENTRY_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.take(MAX_ENTRY_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn open_archive(path: &Path) -> Option<zip::ZipArchive<std::fs::File>> {
    zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()
}

fn office_thumbnail(path: &Path) -> Option<RgbaImageData> {
    let mut archive = open_archive(path)?;
    [
        "docProps/thumbnail.jpeg",
        "docProps/thumbnail.jpg",
        "docProps/thumbnail.png",
        "Thumbnails/thumbnail.png",
    ]
    .iter()
    .find_map(|name| image_from_bytes(read_entry(&mut archive, name)?))
}

fn office_text(path: &Path, ext: &str) -> Option<String> {
    let entry = match ext {
        "docx" | "docm" | "dotx" => "word/document.xml",
        "pptx" | "pptm" => "ppt/slides/slide1.xml",
        "odt" | "odp" => "content.xml",
        _ => return None,
    };
    let xml = read_entry(&mut open_archive(path)?, entry)?;
    snippet(&xml_text(&String::from_utf8_lossy(&xml)))
}

fn xml_text(xml: &str) -> String {
    const PARAGRAPH_ENDS: &[&str] = &["</w:p>", "</a:p>", "</text:p>", "</text:h>"];
    let mut out = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        out.push_str(&unescape_xml(&rest[..start]));
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + end + 1];
        if PARAGRAPH_ENDS.contains(&tag) {
            out.push('\n');
        }
        rest = &rest[start + end + 1..];
        if out.len() > TEXT_PREVIEW_CHARS * 4 {
            break;
        }
    }
    out
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn plain_text(path: &Path) -> Option<String> {
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_end(&mut head)
        .ok()?;
    if head.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&head);
    snippet(text.trim_start_matches('\u{feff}'))
}

fn snippet(text: &str) -> Option<String> {
    let lines: Vec<String> = text
        .replace("\r\n", "\n")
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    let joined = lines.join("\n");
    let trimmed: String = joined.chars().take(TEXT_PREVIEW_CHARS).collect();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn com_init() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
}

fn shell_thumbnail(path: &str) -> Option<RgbaImageData> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };
    com_init();
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE { cx: 256, cy: 256 },
                SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_BIGGERSIZEOK.0),
            )
            .ok()?;
        if hbitmap.0.is_null() {
            return None;
        }
        let result = crate::icon::hbitmap_to_rgba(hbitmap);
        let _ = windows::Win32::Graphics::Gdi::DeleteObject(hbitmap.into());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ethra-shelf-preview-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn extracts_xml_paragraph_text_and_snippets() {
        let xml = r#"<w:document><w:p><w:t>Hello &amp; welcome</w:t></w:p><w:p><w:t>Second line</w:t></w:p></w:document>"#;
        assert_eq!(
            snippet(&xml_text(xml)).as_deref(),
            Some("Hello & welcome\nSecond line")
        );
        assert_eq!(
            snippet(&"x".repeat(1000)).unwrap().chars().count(),
            TEXT_PREVIEW_CHARS
        );
    }

    #[test]
    fn image_decoder_returns_bounded_rgba_and_rejects_invalid_format() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(600, 300, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let decoded = image_from_bytes(png).unwrap();
        assert_eq!((decoded.width, decoded.height), (256, 128));
        assert_eq!(decoded.rgba.len(), 256 * 128 * 4);
        assert!(image_from_bytes(vec![0, 1, 2, 3, 4]).is_none());
    }

    #[test]
    fn text_preview_handles_bom_and_rejects_binary() {
        let dir = temp_dir("text");
        let text = dir.join("sample.txt");
        std::fs::write(&text, "\u{feff}hello\r\nworld").unwrap();
        assert_eq!(plain_text(&text).as_deref(), Some("hello\nworld"));
        std::fs::write(&text, b"hello\0binary").unwrap();
        assert_eq!(plain_text(&text), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn entry_size_limit_is_enforced() {
        let dir = temp_dir("archive");
        let path = dir.join("large.zip");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("too-large.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&vec![b'x'; MAX_ENTRY_BYTES as usize + 1])
            .unwrap();
        zip.finish().unwrap();
        assert!(read_entry(&mut open_archive(&path).unwrap(), "too-large.xml").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_image_files_are_rejected_before_decode() {
        let dir = temp_dir("image-limit");
        let path = dir.join("oversized.png");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_IMAGE_FILE_BYTES + 1).unwrap();
        assert!(image_thumbnail(&path).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
