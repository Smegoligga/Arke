//! Adobe Illustrator (`.ai`) high-resolution multi-page decoder.
//!
//! Modern Adobe Illustrator files (CS / CC) are PDF-compatible streams (`%PDF-1.x`), where each
//! artboard is stored as a PDF page. On Windows, we render the requested artboard at crisp vector
//! resolution via Windows' built-in `Windows.Data.Pdf.PdfDocument` engine (zero external binaries
//! needed!), returning the total artboard/page count so Arke's page switcher works seamlessly.
//!
//! For legacy non-PDF `.ai` files (Illustrator 8 and earlier) or non-Windows systems, we fall back
//! to extracting the embedded XMP JPEG thumbnail (`xmpGImg:image`) and PostScript header metadata
//! (`%%Creator`, `%%BoundingBox`), then Windows Shell Thumbnail Provider if enabled.

use std::path::Path;

use image::RgbaImage;

use super::{DecodedPreview, decode_bounded_image, read_head, shell_thumbnail_fallback};

/// Bytes scanned from the start of an `.ai` file for PDF signature, PostScript comments, and XMP.
const AI_HEAD_SCAN: u64 = 2 * 1024 * 1024;

/// Decodes page `page` of an Adobe Illustrator `.ai` file.
pub(crate) fn decode(
    path: &Path,
    page: u32,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let head = read_head(path, AI_HEAD_SCAN)?;
    let mut meta = vec![("Format".to_owned(), "Adobe Illustrator (AI)".to_owned())];
    if let Some(creator) = find_ps_header_value(&head, b"%%Creator:") {
        meta.push(("Creator".to_owned(), creator));
    }
    if let Some(bbox) = find_ps_header_value(&head, b"%%HiResBoundingBox:")
        .or_else(|| find_ps_header_value(&head, b"%%BoundingBox:"))
        && let Some(dims) = format_bbox_mm(&bbox)
    {
        meta.push(("Artboard".to_owned(), dims));
    }

    // Tier 1: PDF-compatible AI stream → high-res vector render of any artboard/page!
    if is_pdf_compatible(&head)
        && let Some((image, pages)) = render_pdf_stream(path, page, max_side)
    {
        meta.push(("PDF Stream".to_owned(), "Compatible (Vector)".to_owned()));
        return Ok(DecodedPreview {
            image,
            page: page.min(pages.saturating_sub(1)),
            pages: pages.max(1),
            meta,
        });
    }

    // Tier 2: Embedded XMP JPEG thumbnail (`xmpGImg:image`).
    if let Some(emb) = arke_formats::design::xmp_thumbnail(&head)
        && let Ok(image) = decode_bounded_image(&emb.jpeg, None)
    {
        return Ok(DecodedPreview {
            image,
            page: 0,
            pages: 1,
            meta,
        });
    }

    // Tier 3: Windows Shell Thumbnail Provider fallback.
    if allow_shell_fallback && let Some(image) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("AI file has no PDF-compatible stream or embedded XMP preview".to_owned())
}

fn is_pdf_compatible(head: &[u8]) -> bool {
    let prefix = &head[..head.len().min(1024)];
    prefix.windows(5).any(|w| w == b"%PDF-")
}

#[cfg(windows)]
fn render_pdf_stream(path: &Path, page: u32, max_side: u32) -> Option<(RgbaImage, u32)> {
    let rendered =
        arke_platform::windows::pdf::render_page(path, page, (max_side, max_side)).ok()?;
    let img = RgbaImage::from_raw(
        rendered.image.width,
        rendered.image.height,
        rendered.image.rgba,
    )?;
    Some((img, rendered.pages.max(1)))
}

#[cfg(not(windows))]
fn render_pdf_stream(_path: &Path, _page: u32, _max_side: u32) -> Option<(RgbaImage, u32)> {
    None
}

/// Extracts a PostScript comment header value like `%%Creator: Adobe Illustrator(R) 28.0`.
pub(crate) fn find_ps_header_value(bytes: &[u8], key: &[u8]) -> Option<String> {
    // PostScript deferred-header marker `"(at" + "end)"` means the real value lives in the trailer.
    const DEFERRED_HEADER: &str = concat!("(", "at", "end)");
    let scan = &bytes[..bytes.len().min(128 * 1024)];
    let pos = scan.windows(key.len()).position(|w| w == key)?;
    let rest = &scan[pos + key.len()..];
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(rest.len())
        .min(120);
    let val = std::str::from_utf8(&rest[..end]).ok()?.trim();
    (!val.is_empty() && !val.starts_with(DEFERRED_HEADER)).then(|| val.to_owned())
}

/// Converts a PostScript `x0 y0 x1 y1` bounding box (in pt, 72 pt = 25.4 mm) into human dimensions.
pub(crate) fn format_bbox_mm(raw: &str) -> Option<String> {
    let nums: Vec<f64> = raw
        .split_whitespace()
        .take(4)
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    if nums.len() != 4 {
        return None;
    }
    let w_pt = (nums[2] - nums[0]).abs();
    let h_pt = (nums[3] - nums[1]).abs();
    if w_pt < 0.1 || h_pt < 0.1 {
        return None;
    }
    let w_mm = w_pt * 25.4 / 72.0;
    let h_mm = h_pt * 25.4 / 72.0;
    Some(format!(
        "{w_mm:.0} × {h_mm:.0} mm ({w_pt:.0} × {h_pt:.0} pt)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_postscript_headers_and_bbox() {
        let sample =
            b"%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator 28.0\n%%BoundingBox: 0 0 595 842\n";
        assert_eq!(
            find_ps_header_value(sample, b"%%Creator:").as_deref(),
            Some("Adobe Illustrator 28.0")
        );
        let bbox = find_ps_header_value(sample, b"%%BoundingBox:").unwrap();
        assert_eq!(
            format_bbox_mm(&bbox).as_deref(),
            Some("210 × 297 mm (595 × 842 pt)")
        );
    }
}
