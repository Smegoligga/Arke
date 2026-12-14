//! Format decoders and software renderers for Arke Design Preview.

pub(crate) mod ai;
pub(crate) mod cad_dxf;
pub(crate) mod cdr;
pub(crate) mod design_extra;
pub(crate) mod mesh3d;
pub(crate) mod psd;
pub(crate) mod tiff;

use std::io::Cursor;
use std::path::Path;

use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder as _, ImageFormat, ImageReader, Limits, RgbaImage};

use crate::protocol::PluginConfig;

/// Hard cap on reading an entire design/3D/CAD file into memory (256 MiB).
pub(crate) const MAX_FULL_READ: u64 = 256 * 1024 * 1024;
/// Cap on header / container scanning when extracting embedded previews (32 MiB).
pub(crate) const MAX_SCAN_BYTES: u64 = 32 * 1024 * 1024;
/// Hard pixel dimension cap when decoding untrusted embedded PNG/JPEG/TIFF/BMP previews.
const MAX_EMBEDDED_SIDE: u32 = 16_384;
/// Hard decoded pixel allocation cap (64 MiB) guarding against decompression bombs.
const MAX_EMBEDDED_ALLOC: u64 = 64 * 1024 * 1024;

/// Decoded RGBA preview together with multi-page and metadata information.
pub(crate) struct DecodedPreview {
    /// RGBA pixels (already downscaled to `<= max_side` on its long edge).
    pub(crate) image: RgbaImage,
    /// Zero-based page index rendered.
    pub(crate) page: u32,
    /// Total pages / artboards available (at least 1).
    pub(crate) pages: u32,
    /// Key-value metadata rows shown in Arke's preview details.
    pub(crate) meta: Vec<(String, String)>,
}

/// Dispatches `path` by extension to the appropriate specialized decoder or software renderer.
pub(crate) fn decode_file(
    path: &Path,
    page: u32,
    max_side: u32,
    config: &PluginConfig,
) -> Result<DecodedPreview, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "file has no extension".to_owned())?;
    let max_side = max_side.clamp(128, 3200);
    let mut out = match ext.as_str() {
        "psd" | "psb" => psd::decode(path, max_side, config.allow_shell_fallback)?,
        "tif" | "tiff" => tiff::decode(path, page, max_side, config.allow_shell_fallback)?,
        "ai" => ai::decode(path, page, max_side, config.allow_shell_fallback)?,
        "cdr" => cdr::decode(path, page, max_side, config.allow_shell_fallback)?,
        "eps" => design_extra::decode_eps(path, max_side, config.allow_shell_fallback)?,
        "indd" => design_extra::decode_indd(path, max_side, config.allow_shell_fallback)?,
        "af" | "afdesign" | "afphoto" | "afpub" => {
            design_extra::decode_affinity(path, &ext, max_side, config.allow_shell_fallback)?
        }
        "kra" | "ora" => design_extra::decode_krita(path, max_side)?,
        "sketch" => design_extra::decode_sketch(path, max_side)?,
        "clip" => design_extra::decode_clip(path, max_side, config.allow_shell_fallback)?,
        "xcf" => design_extra::decode_xcf(path, max_side, config.allow_shell_fallback)?,
        "stl" | "obj" | "glb" => mesh3d::decode(path, &ext, max_side)?,
        "dxf" => cad_dxf::decode(path, max_side)?,
        _ => return Err(format!("unsupported extension '.{ext}'")),
    };
    out.image = fit_max_side(out.image, max_side);
    out.pages = out.pages.max(1);
    out.page = out.page.min(out.pages - 1);
    Ok(out)
}

/// Decodes an untrusted embedded raster image (PNG, JPEG, BMP, TIFF) with strict dimension and
/// memory limits before pixel allocation so decompression bombs cannot OOM the worker.
pub(crate) fn decode_bounded_image(
    bytes: &[u8],
    format: Option<ImageFormat>,
) -> Result<RgbaImage, String> {
    let mut reader = match format {
        Some(fmt) => ImageReader::with_format(Cursor::new(bytes), fmt),
        None => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("failed to detect image format: {e}"))?,
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EMBEDDED_SIDE);
    limits.max_image_height = Some(MAX_EMBEDDED_SIDE);
    limits.max_alloc = Some(MAX_EMBEDDED_ALLOC);
    reader.limits(limits);
    reader
        .decode()
        .map(|img| img.to_rgba8())
        .map_err(|e| format!("image decode failed: {e}"))
}

/// Encodes `img` to PNG bytes directly from its pixel slice (zero clone, fast compression).
pub(crate) fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let (w, h) = img.dimensions();
    let mut bytes = Vec::with_capacity((w as usize).saturating_mul(h as usize) / 2);
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, PngFilter::Adaptive)
        .write_image(img.as_raw(), w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(bytes)
}

/// Downscales `img` proportionally if either side exceeds `max_side`.
pub(crate) fn fit_max_side(img: RgbaImage, max_side: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || (w <= max_side && h <= max_side) {
        return img;
    }
    let scale = f64::from(max_side) / f64::from(w.max(h));
    let nw = (f64::from(w) * scale).round().max(1.0) as u32;
    let nh = (f64::from(h) * scale).round().max(1.0) as u32;
    image::imageops::resize(&img, nw, nh, FilterType::Triangle)
}

/// Composites semi-transparent RGBA pixels onto a subtle dark-friendly checkerboard so transparent
/// logos/artboards stay crisp and readable on dark preview backgrounds.
pub(crate) fn composite_checkerboard(img: &mut RgbaImage) {
    let (w, h) = img.dimensions();
    let raw: &mut [u8] = img.as_mut();
    let has_alpha = raw.as_chunks::<4>().0.iter().step_by(7).any(|p| p[3] < 250);
    if !has_alpha {
        return;
    }
    let w_usize = w as usize;
    for y in 0..h as usize {
        let row_tile = (y >> 4) & 1;
        let row_start = y * w_usize * 4;
        for x in 0..w_usize {
            let o = row_start + x * 4;
            let a = u16::from(raw[o + 3]);
            if a == 255 {
                continue;
            }
            let bg: u16 = if (((x >> 4) & 1) ^ row_tile) == 0 {
                228
            } else {
                204
            };
            let inv = 255 - a;
            raw[o] = ((u16::from(raw[o]) * a + bg * inv) / 255) as u8;
            raw[o + 1] = ((u16::from(raw[o + 1]) * a + bg * inv) / 255) as u8;
            raw[o + 2] = ((u16::from(raw[o + 2]) * a + bg * inv) / 255) as u8;
            raw[o + 3] = 255;
        }
    }
}

/// Reads at most `limit` bytes from the start of `path`.
pub(crate) fn read_head(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    Ok(buf)
}

/// Reads at most `limit` bytes from the end (tail) of `path`.
pub(crate) fn read_tail(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("metadata failed: {e}"))?
        .len();
    let start = len.saturating_sub(limit);
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .map_err(|e| format!("seek failed: {e}"))?;
    }
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    Ok(buf)
}

/// Asks Windows' registered `IThumbnailProvider` (`IShellItemImageFactory`) for a thumbnail of
/// `path`. Returns `None` on non-Windows or if no provider is registered.
#[cfg(windows)]
pub(crate) fn shell_thumbnail_fallback(path: &Path, max_side: u32) -> Option<RgbaImage> {
    let thumb = arke_platform::windows::icons::video_thumbnail_why(path, max_side).ok()?;
    RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba)
}

/// Non-Windows stub: no Windows Shell Thumbnail Provider available.
#[cfg(not(windows))]
pub(crate) fn shell_thumbnail_fallback(_path: &Path, _max_side: u32) -> Option<RgbaImage> {
    None
}
