//! CorelDRAW (`.cdr`) 3-tier preview decoder.
//!
//! 1. **Tier 1 — Modern ZIP Container (CorelDRAW X4 through 2026)**:
//!    Reads multi-page previews (`previews/page1.png`, `previews/page2.png`, ...) and prefers the
//!    higher-resolution document preview (`previews/thumbnail.png`, `metadata/thumbnails/thumbnail.png`)
//!    on page 1 whenever it has more pixels or avoids a blank page frame, while keeping the full
//!    multi-page count for page navigation.
//! 2. **Tier 2 — Legacy RIFF Container (CorelDRAW v7–X3)**:
//!    Parses the `RIFF .... CDR*` chunk tree, locates the `DISP` Windows DIB bitmap chunk, prepends
//!    a valid 14-byte `BITMAPFILEHEADER`, and decodes it via `image`.
//! 3. **Tier 3 — Windows Shell Thumbnail Provider Fallback**:
//!    If the container has no usable embedded preview (or an icon-sized legacy RIFF thumbnail
//!    `< 128 px`) and CorelDRAW's Windows Shell Extension is installed, asks Windows' Shell
//!    Thumbnail Provider as a fallback.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use image::{ImageFormat, RgbaImage};

use super::{
    DecodedPreview, MAX_SCAN_BYTES, decode_bounded_image, read_head, shell_thumbnail_fallback,
};

/// Maximum single preview entry read out of a CDR ZIP container (16 MiB).
const MAX_ZIP_PREVIEW: u64 = 16 * 1024 * 1024;

/// Decodes page `page` of a CorelDRAW `.cdr` file.
pub(crate) fn decode(
    path: &Path,
    page: u32,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let head = read_head(path, 16)?;
    let mut best: Option<DecodedPreview> = None;

    if head.starts_with(b"PK\x03\x04") {
        if let Ok(zip_preview) = decode_cdr_zip(path, page) {
            best = Some(zip_preview);
        }
    } else if head.len() >= 12
        && &head[0..4] == b"RIFF"
        && let Ok(riff_preview) = decode_cdr_riff(path)
    {
        best = Some(riff_preview);
    }

    // Only fall back to Windows' Shell Thumbnail Provider when the container had no usable preview
    // (or an icon-sized legacy RIFF thumbnail < 128 px). CorelDRAW's own `ShellVista.dll` on modern
    // ZIP `.cdr` files only bilinearly stretches `previews/thumbnail.png`, which adds blur and IPC
    // bloat without adding real vector detail.
    let should_upgrade = match &best {
        None => true,
        Some(p) => page == 0 && p.image.width().max(p.image.height()) < 128,
    };
    if allow_shell_fallback
        && should_upgrade
        && let Some(shell_img) = shell_thumbnail_fallback(path, max_side)
    {
        let keep_shell = best.as_ref().is_none_or(|b| {
            shell_img.width().max(shell_img.height()) > b.image.width().max(b.image.height())
        });
        if keep_shell {
            let pages = best.as_ref().map_or(1, |b| b.pages);
            let mut meta = best.map_or_else(
                || vec![("Format".to_owned(), "CorelDRAW (CDR)".to_owned())],
                |b| b.meta,
            );
            meta.push(("Renderer".to_owned(), "Windows Shell Provider".to_owned()));
            return Ok(DecodedPreview {
                image: shell_img,
                page: 0,
                pages,
                meta,
            });
        }
    }

    best.ok_or_else(|| "CDR file has no embedded preview and no Windows Shell provider".to_owned())
}

fn decode_cdr_zip(path: &Path, page: u32) -> Result<DecodedPreview, String> {
    let file = File::open(path).map_err(|e| format!("open CDR failed: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("not a valid CDR ZIP: {e}"))?;

    let mut page_entries: Vec<(u32, usize)> = Vec::new();
    let mut fallback_entries: Vec<(u8, usize)> = Vec::new();
    let mut has_content_riff = false;

    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(i) else {
            continue;
        };
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let name = raw_name.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if lower == "content/riffdata.cdr" || lower == "content/root.dat" {
            has_content_riff = true;
        }
        if let Some(num) = parse_cdr_page_image(&lower) {
            page_entries.push((num, i));
        } else if lower == "previews/thumbnail.png" {
            fallback_entries.push((0, i));
        } else if lower == "metadata/thumbnails/thumbnail.png" {
            fallback_entries.push((1, i));
        } else if (lower.starts_with("previews/") || lower.starts_with("metadata/thumbnails/"))
            && is_raster_ext(&lower)
        {
            fallback_entries.push((2, i));
        }
    }

    page_entries.sort_by_key(|(num, _)| *num);
    // Prefer `previews/thumbnail.png` over `metadata/thumbnails/thumbnail.png` (often higher res).
    fallback_entries.sort_by_key(|(rank, _)| *rank);

    let mut meta = vec![
        ("Format".to_owned(), "CorelDRAW (CDR · X4+)".to_owned()),
        (
            "Container".to_owned(),
            if has_content_riff {
                "ZIP / RIFF".to_owned()
            } else {
                "ZIP".to_owned()
            },
        ),
    ];

    if !page_entries.is_empty() {
        let pages = page_entries.len() as u32;
        let idx = (page as usize).min(page_entries.len() - 1);
        let (_, zip_index) = page_entries[idx];
        let (mut image, page_bytes) = read_zip_image_by_index(&mut archive, zip_index)?;
        // On page 1 (`idx == 0`), compare `previews/page1.png` (typically 181×256, or blank white
        // when artwork sits outside the page frame) against `previews/thumbnail.png` (typically
        // 256×350–384 px with the full composition) while keeping the full multi-page count.
        if idx == 0 {
            for &(_, fb_index) in &fallback_entries {
                if let Ok((thumb, thumb_bytes)) = read_zip_image_by_index(&mut archive, fb_index) {
                    if prefers_cdr_thumbnail(&image, page_bytes, &thumb, thumb_bytes) {
                        image = thumb;
                    }
                    break;
                }
            }
        }
        meta.push((
            "Preview Size".to_owned(),
            format!("{} × {} px (Corel embedded)", image.width(), image.height()),
        ));
        return Ok(DecodedPreview {
            image,
            page: idx as u32,
            pages,
            meta,
        });
    }

    for &(_, zip_index) in &fallback_entries {
        if let Ok((image, _)) = read_zip_image_by_index(&mut archive, zip_index) {
            meta.push((
                "Preview Size".to_owned(),
                format!("{} × {} px (Corel embedded)", image.width(), image.height()),
            ));
            return Ok(DecodedPreview {
                image,
                page: 0,
                pages: 1,
                meta,
            });
        }
    }

    Err("CDR ZIP archive contains no preview images".to_owned())
}

/// Returns `true` when `previews/thumbnail.png` should replace `previews/page1.png` on page 1.
fn prefers_cdr_thumbnail(
    page_img: &RgbaImage,
    page_bytes: usize,
    thumb_img: &RgbaImage,
    thumb_bytes: usize,
) -> bool {
    let page_area = u64::from(page_img.width()) * u64::from(page_img.height());
    let thumb_area = u64::from(thumb_img.width()) * u64::from(thumb_img.height());
    let page_looks_blank = page_bytes < 2048 && thumb_bytes >= page_bytes.saturating_mul(2);
    page_looks_blank
        || thumb_area > page_area
        || (thumb_area == page_area && thumb_bytes > page_bytes)
}

fn parse_cdr_page_image(lower: &str) -> Option<u32> {
    let rest = lower
        .strip_prefix("previews/page")
        .or_else(|| lower.strip_prefix("metadata/thumbnails/page"))?;
    let stem = rest
        .strip_suffix(".png")
        .or_else(|| rest.strip_suffix(".jpg"))
        .or_else(|| rest.strip_suffix(".bmp"))?;
    let digits = stem.trim_start_matches(['_', '-']);
    digits.parse::<u32>().ok()
}

fn is_raster_ext(path_str: &str) -> bool {
    Path::new(path_str)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            e.eq_ignore_ascii_case("png")
                || e.eq_ignore_ascii_case("jpg")
                || e.eq_ignore_ascii_case("jpeg")
                || e.eq_ignore_ascii_case("bmp")
        })
}

fn read_zip_image_by_index(
    archive: &mut zip::ZipArchive<File>,
    zip_index: usize,
) -> Result<(RgbaImage, usize), String> {
    let entry = archive
        .by_index(zip_index)
        .map_err(|e| format!("missing ZIP entry #{zip_index}: {e}"))?;
    let mut bytes = Vec::new();
    entry
        .take(MAX_ZIP_PREVIEW)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading ZIP entry #{zip_index}: {e}"))?;
    let raw_len = bytes.len();
    let img = decode_bounded_image(&bytes, None)?;
    Ok((img, raw_len))
}

fn decode_cdr_riff(path: &Path) -> Result<DecodedPreview, String> {
    let data = read_head(path, MAX_SCAN_BYTES)?;
    if data.len() < 12 || &data[0..4] != b"RIFF" {
        return Err("not a RIFF file".to_owned());
    }
    let fourcc = std::str::from_utf8(&data[8..12]).unwrap_or("CDR").trim();
    let version_label = match fourcc {
        "CDR7" => "CorelDRAW 7",
        "CDR8" => "CorelDRAW 8",
        "CDR9" => "CorelDRAW 9",
        "CDRA" => "CorelDRAW 10",
        "CDRB" => "CorelDRAW 11",
        "CDRC" => "CorelDRAW 12",
        "CDRD" => "CorelDRAW X3",
        _ => "CorelDRAW (RIFF)",
    };

    let dib = find_riff_disp_chunk(&data)
        .ok_or_else(|| "legacy RIFF CDR has no DISP preview chunk".to_owned())?;
    let bmp = wrap_dib_as_bmp(dib)?;
    let img = decode_bounded_image(&bmp, Some(ImageFormat::Bmp))
        .map_err(|e| format!("failed decoding CDR DISP bitmap: {e}"))?;

    let meta = vec![
        ("Format".to_owned(), format!("{version_label} (CDR)")),
        ("Container".to_owned(), format!("RIFF ({fourcc})")),
        (
            "Preview Size".to_owned(),
            format!("{} × {} px", img.width(), img.height()),
        ),
    ];
    Ok(DecodedPreview {
        image: img,
        page: 0,
        pages: 1,
        meta,
    })
}

/// Walks top-level RIFF chunks looking for a `DISP` chunk containing CF_DIB (type 8) bitmap data.
fn find_riff_disp_chunk(data: &[u8]) -> Option<&[u8]> {
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let tag = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(size)?.min(data.len());
        if tag == b"DISP" && size > 44 && payload_start + 4 <= payload_end {
            // DISP starts with a 4-byte clipboard format id (`8` = CF_DIB), followed by BITMAPINFOHEADER.
            let cf_type = u32::from_le_bytes([
                data[payload_start],
                data[payload_start + 1],
                data[payload_start + 2],
                data[payload_start + 3],
            ]);
            if cf_type == 8 {
                return Some(&data[payload_start + 4..payload_end]);
            }
        }
        let padded = size.saturating_add(size & 1);
        pos = payload_start.checked_add(padded)?;
    }
    None
}

/// Prepends a 14-byte `BITMAPFILEHEADER` to a raw Windows DIB (`BITMAPINFOHEADER` + palette + bits).
fn wrap_dib_as_bmp(dib: &[u8]) -> Result<Vec<u8>, String> {
    if dib.len() < 40 {
        return Err("DIB header too short".to_owned());
    }
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]);
    if header_size < 40 || (header_size as usize) > dib.len() {
        return Err("invalid DIB header size".to_owned());
    }
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]);
    let palette_entries = if clr_used > 0 {
        clr_used
    } else if bpp <= 8 {
        1u32 << bpp
    } else if compression == 3 && header_size == 40 {
        3 // BI_BITFIELDS 3 DWORD masks
    } else {
        0
    };
    let pixel_offset = 14u32
        .saturating_add(header_size)
        .saturating_add(palette_entries.saturating_mul(4));
    let file_size = 14u32.saturating_add(dib.len() as u32);

    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Ok(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn tiny_png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = RgbaImage::from_pixel(16, 12, image::Rgba([r, g, b, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn decodes_multipage_cdr_zip_container() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brochure.cdr");
        {
            let f = File::create(&path).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("previews/page1.png", opts).unwrap();
            zip.write_all(&tiny_png(220, 40, 40)).unwrap();
            zip.start_file("previews/page2.png", opts).unwrap();
            zip.write_all(&tiny_png(40, 180, 90)).unwrap();
            zip.finish().unwrap();
        }
        let p0 = decode(&path, 0, 800, false).expect("page 0");
        assert_eq!(p0.pages, 2);
        assert_eq!(p0.page, 0);
        assert_eq!(p0.image.get_pixel(1, 1).0, [220, 40, 40, 255]);

        let p1 = decode(&path, 1, 800, false).expect("page 1");
        assert_eq!(p1.pages, 2);
        assert_eq!(p1.page, 1);
        assert_eq!(p1.image.get_pixel(1, 1).0, [40, 180, 90, 255]);

        // Also verify Windows-style backslash entry names (`previews\page1.png`).
        let bs_path = dir.path().join("backslash.cdr");
        {
            let f = File::create(&bs_path).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file(r"previews\page1.png", opts).unwrap();
            zip.write_all(&tiny_png(12, 34, 56)).unwrap();
            zip.finish().unwrap();
        }
        let bs = decode(&bs_path, 0, 800, false).expect("backslash ZIP entry");
        assert_eq!(bs.image.get_pixel(0, 0).0, [12, 34, 56, 255]);
    }

    #[test]
    fn page0_prefers_higher_res_thumbnail_while_preserving_page_count() {
        let make_png = |w: u32, h: u32, rgb: [u8; 3]| {
            let img = RgbaImage::from_pixel(w, h, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.cdr");
        {
            let f = File::create(&path).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("previews/page1.png", opts).unwrap();
            zip.write_all(&make_png(16, 24, [200, 40, 40])).unwrap();
            zip.start_file("previews/page2.png", opts).unwrap();
            zip.write_all(&make_png(16, 24, [40, 200, 80])).unwrap();
            zip.start_file("previews/thumbnail.png", opts).unwrap();
            zip.write_all(&make_png(32, 48, [40, 90, 230])).unwrap();
            zip.finish().unwrap();
        }
        let p0 = decode(&path, 0, 800, false).expect("page 0");
        assert_eq!(p0.pages, 2);
        assert_eq!(p0.page, 0);
        assert_eq!(p0.image.dimensions(), (32, 48));
        assert_eq!(p0.image.get_pixel(1, 1).0, [40, 90, 230, 255]);

        let p1 = decode(&path, 1, 800, false).expect("page 1");
        assert_eq!(p1.pages, 2);
        assert_eq!(p1.page, 1);
        assert_eq!(p1.image.dimensions(), (16, 24));
        assert_eq!(p1.image.get_pixel(1, 1).0, [40, 200, 80, 255]);
    }

    #[test]
    fn decodes_legacy_riff_cdr_disp_chunk() {
        // Build a tiny 2x2 24-bit BMP and strip its 14-byte header to get a valid CF_DIB payload.
        let img = RgbaImage::from_pixel(2, 2, image::Rgba([10, 90, 200, 255]));
        let mut bmp = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let dib = &bmp[14..];

        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        let disp_size = (4 + dib.len()) as u32;
        let riff_size = 4 + 8 + disp_size + (disp_size & 1);
        riff.extend_from_slice(&riff_size.to_le_bytes());
        riff.extend_from_slice(b"CDRD");
        riff.extend_from_slice(b"DISP");
        riff.extend_from_slice(&disp_size.to_le_bytes());
        riff.extend_from_slice(&8u32.to_le_bytes()); // CF_DIB
        riff.extend_from_slice(dib);
        if disp_size & 1 == 1 {
            riff.push(0);
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.cdr");
        std::fs::write(&path, &riff).unwrap();
        let decoded = decode(&path, 0, 800, false).expect("RIFF CDR");
        assert_eq!(decoded.image.dimensions(), (2, 2));
        assert_eq!(decoded.image.get_pixel(0, 0).0, [10, 90, 200, 255]);
    }
}
