//! Additional design & illustration format decoders:
//! - **EPS** (`.eps`): DOS Binary EPS embedded TIFF preview (`0xC5D0D3C6`), XMP thumbnail, PostScript metadata.
//! - **Adobe InDesign** (`.indd`): XMP embedded thumbnail (`xmpGImg:image`), page count & dimensions.
//! - **Affinity Suite** (`.af`, `.afdesign`, `.afphoto`, `.afpub`): tail-first `Thmb` preview PNG extraction.
//! - **Krita / OpenRaster** (`.kra`, `.ora`): ZIP `mergedimage.png` / `preview.png` + `maindoc.xml` metadata.
//! - **Sketch** (`.sketch`): ZIP `previews/preview.png` + `meta.json` page count.
//! - **Clip Studio Paint** (`.clip`): bounded embedded PNG extraction from SQLite container.
//! - **GIMP** (`.xcf`): header metadata (canvas size, color mode, precision) + Shell fallback.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use image::{ImageFormat, RgbaImage};

use super::ai::{find_ps_header_value, format_bbox_mm};
use super::{
    DecodedPreview, MAX_SCAN_BYTES, composite_checkerboard, decode_bounded_image, read_head,
    read_tail, shell_thumbnail_fallback,
};

/// PNG file signature (`\x89PNG\r\n\x1a\n`).
const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Maximum single PNG blob extracted from container scans (16 MiB).
const MAX_PNG_BLOB: usize = 16 * 1024 * 1024;
/// Maximum PNG signature occurrences inspected in one container (bounds worst-case scan time).
const MAX_PNG_SIG_SCANS: usize = 64;

/// Decodes an Encapsulated PostScript (`.eps`) file.
pub(crate) fn decode_eps(
    path: &Path,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let bytes = read_head(path, MAX_SCAN_BYTES)?;
    let mut meta = vec![(
        "Format".to_owned(),
        "Encapsulated PostScript (EPS)".to_owned(),
    )];

    // DOS Binary EPS header starts with 0xC5 0xD0 0xD3 0xC6 (30 bytes).
    let ps_slice = if bytes.len() >= 30 && &bytes[0..4] == b"\xC5\xD0\xD3\xC6" {
        let ps_off = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        let ps_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let tiff_off = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
        let tiff_len = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]) as usize;

        let ps_end = ps_off.saturating_add(ps_len).min(bytes.len());
        let ps = bytes.get(ps_off..ps_end).unwrap_or(&[]);
        append_ps_meta(&mut meta, ps);

        if tiff_off > 0
            && tiff_len > 8
            && let Some(tiff_bytes) =
                bytes.get(tiff_off..tiff_off.saturating_add(tiff_len).min(bytes.len()))
            && let Ok(mut rgba) = decode_bounded_image(tiff_bytes, None)
        {
            composite_checkerboard(&mut rgba);
            meta.push(("Preview".to_owned(), "Embedded TIFF".to_owned()));
            return Ok(DecodedPreview {
                image: rgba,
                page: 0,
                pages: 1,
                meta,
            });
        }
        ps
    } else {
        append_ps_meta(&mut meta, &bytes);
        &bytes
    };

    // XMP JPEG thumbnail (Photoshop/Illustrator EPS).
    if let Some(emb) = arke_formats::design::xmp_thumbnail(ps_slice)
        .or_else(|| arke_formats::design::xmp_thumbnail(&bytes))
        && let Ok(image) = decode_bounded_image(&emb.jpeg, None)
    {
        return Ok(DecodedPreview {
            image,
            page: 0,
            pages: 1,
            meta,
        });
    }

    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("EPS has no embedded TIFF/XMP preview".to_owned())
}

fn append_ps_meta(meta: &mut Vec<(String, String)>, ps: &[u8]) {
    if let Some(creator) = find_ps_header_value(ps, b"%%Creator:") {
        meta.push(("Creator".to_owned(), creator));
    }
    if let Some(bbox) = find_ps_header_value(ps, b"%%HiResBoundingBox:")
        .or_else(|| find_ps_header_value(ps, b"%%BoundingBox:"))
        && let Some(dims) = format_bbox_mm(&bbox)
    {
        meta.push(("Dimensions".to_owned(), dims));
    }
}

/// Decodes an Adobe InDesign (`.indd`) file via its embedded XMP preview and document metadata.
pub(crate) fn decode_indd(
    path: &Path,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let head = read_head(path, 8 * 1024 * 1024)?;
    let mut meta = vec![("Format".to_owned(), "Adobe InDesign (INDD)".to_owned())];
    if let Some(pages) = extract_xml_tag_value(&head, b"xmpTPg:NPages") {
        meta.push(("Pages".to_owned(), pages));
    }
    if let (Some(w), Some(h)) = (
        extract_xml_tag_value(&head, b"stDim:w"),
        extract_xml_tag_value(&head, b"stDim:h"),
    ) {
        let unit = extract_xml_tag_value(&head, b"stDim:unit").unwrap_or_default();
        meta.push((
            "Page Size".to_owned(),
            format!("{w} × {h} {unit}").trim().to_owned(),
        ));
    }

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

    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("INDD file has no embedded XMP preview".to_owned())
}

/// Decodes Affinity Suite files (`.af`, `.afdesign`, `.afphoto`, `.afpub`).
///
/// Affinity's Persona binary container appends incremental revisions and stores the rendered
/// document thumbnail near the tail, preceded within ~24–40 bytes by a `Thmb` marker. Scanning the
/// tail first finds the true page preview even on multi-hundred-MB files and avoids returning raw
/// embedded raster layers (`#Fil` / `kniL`).
pub(crate) fn decode_affinity(
    path: &Path,
    ext: &str,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    const AFFINITY_SCAN_LIMIT: u64 = 16 * 1024 * 1024;
    let label = match ext {
        "af" => "Affinity",
        "afdesign" => "Affinity Designer",
        "afphoto" => "Affinity Photo",
        "afpub" => "Affinity Publisher",
        _ => "Affinity Document",
    };
    let file_len = std::fs::metadata(path).map_or(0, |m| m.len());
    let tail = read_tail(path, AFFINITY_SCAN_LIMIT)?;
    let mut meta = vec![("Format".to_owned(), label.to_owned())];

    let embedded = extract_affinity_thmb_png(&tail)
        .or_else(|| {
            if file_len > AFFINITY_SCAN_LIMIT {
                read_head(path, AFFINITY_SCAN_LIMIT).ok().and_then(|head| {
                    extract_affinity_thmb_png(&head).or_else(|| extract_largest_embedded_png(&head))
                })
            } else {
                None
            }
        })
        .or_else(|| extract_largest_embedded_png(&tail));

    if let Some(mut img) = embedded {
        composite_checkerboard(&mut img);
        meta.push((
            "Preview Size".to_owned(),
            format!("{} × {} px", img.width(), img.height()),
        ));
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err(format!("{label} file contains no readable PNG preview"))
}

/// Locates the latest Affinity Persona `Thmb`-tagged document preview PNG inside `buf`.
fn extract_affinity_thmb_png(buf: &[u8]) -> Option<RgbaImage> {
    const THMB: &[u8; 4] = b"Thmb";
    const MAX_GAP: usize = 96;
    let mut end_cursor = buf.len();
    let mut attempts = 0usize;

    while end_cursor >= THMB.len() && attempts < MAX_PNG_SIG_SCANS {
        let Some(pos) = buf[..end_cursor]
            .windows(THMB.len())
            .rposition(|w| w == THMB)
        else {
            break;
        };
        attempts += 1;
        let search_start = pos + THMB.len();
        let search_end = search_start
            .saturating_add(MAX_GAP + PNG_SIG.len())
            .min(buf.len());
        if let Some(rel) = buf[search_start..search_end]
            .windows(PNG_SIG.len())
            .position(|w| w == PNG_SIG)
        {
            let png_start = search_start + rel;
            if let Some(png_end) = png_stream_end(buf, png_start)
                && png_end - png_start <= MAX_PNG_BLOB
                && let Ok(rgba) =
                    decode_bounded_image(&buf[png_start..png_end], Some(ImageFormat::Png))
            {
                return Some(rgba);
            }
        }
        end_cursor = pos;
    }
    None
}

/// Decodes Krita (`.kra`) and OpenRaster (`.ora`) ZIP containers.
pub(crate) fn decode_krita(path: &Path, _max_side: u32) -> Result<DecodedPreview, String> {
    let file = File::open(path).map_err(|e| format!("open Krita file failed: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("invalid Krita ZIP: {e}"))?;
    let mut meta = vec![("Format".to_owned(), "Krita Document (KRA)".to_owned())];

    if let Ok(doc) = archive.by_name("maindoc.xml") {
        let mut xml = String::new();
        let _ = doc.take(256 * 1024).read_to_string(&mut xml);
        if let (Some(w), Some(h)) = (
            extract_xml_attr(&xml, "width"),
            extract_xml_attr(&xml, "height"),
        ) {
            meta.push(("Dimensions".to_owned(), format!("{w} × {h} px")));
        }
        if let Some(cs) = extract_xml_attr(&xml, "colorspacename") {
            meta.push(("Color".to_owned(), cs));
        }
    }

    for candidate in ["mergedimage.png", "preview.png", "Thumbnails/thumbnail.png"] {
        if let Ok(entry) = archive.by_name(candidate) {
            let mut bytes = Vec::new();
            if entry
                .take(MAX_PNG_BLOB as u64)
                .read_to_end(&mut bytes)
                .is_ok()
                && let Ok(mut rgba) = decode_bounded_image(&bytes, None)
            {
                composite_checkerboard(&mut rgba);
                return Ok(DecodedPreview {
                    image: rgba,
                    page: 0,
                    pages: 1,
                    meta,
                });
            }
        }
    }

    Err("Krita archive has no mergedimage.png or preview.png".to_owned())
}

/// Decodes Sketch (`.sketch`) ZIP containers.
pub(crate) fn decode_sketch(path: &Path, _max_side: u32) -> Result<DecodedPreview, String> {
    let file = File::open(path).map_err(|e| format!("open Sketch file failed: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("invalid Sketch ZIP: {e}"))?;
    let mut meta = vec![("Format".to_owned(), "Sketch Document".to_owned())];

    if let Ok(entry) = archive.by_name("meta.json") {
        let mut raw = String::new();
        if entry.take(512 * 1024).read_to_string(&mut raw).is_ok()
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(app_ver) = val.get("appVersion").and_then(serde_json::Value::as_str) {
                meta.push(("Sketch Version".to_owned(), app_ver.to_owned()));
            }
            if let Some(pages) = val
                .get("pagesAndArtboards")
                .and_then(serde_json::Value::as_object)
            {
                meta.push(("Artboard Pages".to_owned(), pages.len().to_string()));
            }
        }
    }

    if let Ok(entry) = archive.by_name("previews/preview.png") {
        let mut bytes = Vec::new();
        entry
            .take(MAX_PNG_BLOB as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("reading Sketch preview failed: {e}"))?;
        let mut rgba = decode_bounded_image(&bytes, None)
            .map_err(|e| format!("decoding Sketch preview failed: {e}"))?;
        composite_checkerboard(&mut rgba);
        return Ok(DecodedPreview {
            image: rgba,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("Sketch file has no previews/preview.png".to_owned())
}

/// Decodes Clip Studio Paint (`.clip`) files by scanning the SQLite container for embedded PNGs.
pub(crate) fn decode_clip(
    path: &Path,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let head = read_head(path, MAX_SCAN_BYTES)?;
    let mut meta = vec![("Format".to_owned(), "Clip Studio Paint (CLIP)".to_owned())];

    if let Some(mut img) = extract_largest_embedded_png(&head) {
        composite_checkerboard(&mut img);
        meta.push((
            "Preview Size".to_owned(),
            format!("{} × {} px", img.width(), img.height()),
        ));
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("CLIP file contains no embedded PNG thumbnail".to_owned())
}

/// Decodes GIMP (`.xcf`) header metadata and uses Windows Shell Thumbnail Provider if available.
pub(crate) fn decode_xcf(
    path: &Path,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let head = read_head(path, 64)?;
    if head.len() < 26 || !head.starts_with(b"gimp xcf ") {
        return Err("not a valid GIMP XCF file".to_owned());
    }
    let version = std::str::from_utf8(&head[9..13]).unwrap_or("file").trim();
    let width = u32::from_be_bytes([head[14], head[15], head[16], head[17]]);
    let height = u32::from_be_bytes([head[18], head[19], head[20], head[21]]);
    let base_type = u32::from_be_bytes([head[22], head[23], head[24], head[25]]);
    let mode = match base_type {
        0 => "RGB",
        1 => "Grayscale",
        2 => "Indexed",
        _ => "Unknown",
    };
    let meta = vec![
        ("Format".to_owned(), format!("GIMP XCF ({version})")),
        ("Dimensions".to_owned(), format!("{width} × {height} px")),
        ("Color".to_owned(), mode.to_owned()),
    ];

    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("XCF requires a GIMP thumbnail provider on Windows (no flat composite stored)".to_owned())
}

/// Scans `buf` for embedded complete PNG streams (`\x89PNG...IEND`) and returns the highest-pixel
/// decoded PNG (capped at 8 decoded images and [`MAX_PNG_SIG_SCANS`] total signature inspections).
fn extract_largest_embedded_png(buf: &[u8]) -> Option<RgbaImage> {
    let mut best: Option<RgbaImage> = None;
    let mut best_area = 0u64;
    let mut pos = 0usize;
    let mut found = 0usize;
    let mut attempts = 0usize;

    while pos + 8 < buf.len() && found < 8 && attempts < MAX_PNG_SIG_SCANS {
        let Some(rel) = buf[pos..].windows(8).position(|w| w == PNG_SIG) else {
            break;
        };
        attempts += 1;
        let start = pos + rel;
        if let Some(end) = png_stream_end(buf, start) {
            if end - start <= MAX_PNG_BLOB
                && let Ok(rgba) = decode_bounded_image(&buf[start..end], Some(ImageFormat::Png))
            {
                let area = u64::from(rgba.width()) * u64::from(rgba.height());
                if area > best_area {
                    best_area = area;
                    best = Some(rgba);
                }
            }
            pos = end;
            found += 1;
        } else {
            pos = start + 8;
        }
    }
    best
}

/// Walks PNG chunks starting at `start` to find the exact end offset after the `IEND` chunk.
fn png_stream_end(buf: &[u8], start: usize) -> Option<usize> {
    let mut p = start.checked_add(8)?;
    for _ in 0..4096 {
        if p + 12 > buf.len() {
            return None;
        }
        let len = u32::from_be_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]]) as usize;
        let ctype = &buf[p + 4..p + 8];
        let next = p.checked_add(12)?.checked_add(len)?;
        if next > buf.len() || next - start > MAX_PNG_BLOB {
            return None;
        }
        if ctype == b"IEND" {
            return Some(next);
        }
        p = next;
    }
    None
}

fn extract_xml_tag_value(bytes: &[u8], tag: &[u8]) -> Option<String> {
    let open = [b"<", tag, b">"].concat();
    let close = [b"</", tag, b">"].concat();
    let start = bytes.windows(open.len()).position(|w| w == open)? + open.len();
    let rest = &bytes[start..bytes.len().min(start + 128)];
    let end = rest.windows(close.len()).position(|w| w == close)?;
    let val = std::str::from_utf8(&rest[..end]).ok()?.trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn extract_xml_attr(xml: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = xml.find(&needle)? + needle.len();
    let end = xml[start..].find('"')?;
    let val = xml[start..start + end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn sample_png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, image::Rgba([80, 140, 210, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn extracts_largest_embedded_png_from_affinity_and_clip() {
        let mut blob = Vec::new();
        blob.extend_from_slice(b"SQLite format 3\0random-header");
        blob.extend_from_slice(&sample_png_bytes(8, 8));
        blob.extend_from_slice(b"padding-between-pages");
        blob.extend_from_slice(&sample_png_bytes(32, 24));
        blob.extend_from_slice(b"trailing-bytes");

        let dir = tempfile::tempdir().unwrap();
        let clip_path = dir.path().join("manga.clip");
        std::fs::write(&clip_path, &blob).unwrap();
        let decoded = decode_clip(&clip_path, 800, false).expect("CLIP preview");
        assert_eq!(decoded.image.dimensions(), (32, 24));

        let af_path = dir.path().join("poster.afdesign");
        std::fs::write(&af_path, &blob).unwrap();
        let af = decode_affinity(&af_path, "afdesign", 800, false).expect("Affinity preview");
        assert_eq!(af.image.dimensions(), (32, 24));
    }

    #[test]
    fn affinity_prefers_latest_thmb_png_over_larger_embedded_photo() {
        let make_png = |w: u32, h: u32, rgba: [u8; 4]| {
            let img = RgbaImage::from_pixel(w, h, image::Rgba(rgba));
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        let mut blob = Vec::new();
        blob.extend_from_slice(b"\x00\xFFKA\x0B\x00\x00\x00Persona-header");
        // Larger linked photo asset inside the document (must NOT win over `Thmb`).
        blob.extend_from_slice(b"kniL..eziS~c......-ataD~c..");
        blob.extend_from_slice(&make_png(64, 48, [10, 200, 10, 255]));
        // Older revision `Thmb` (red).
        blob.extend_from_slice(b"doc.dat\0\0\0\0Thmb\0\0\0\0padding123456");
        blob.extend_from_slice(&make_png(16, 20, [220, 30, 30, 255]));
        // Latest revision `Thmb` near tail (blue).
        blob.extend_from_slice(b"edc/\0\0\0\0Thmb\0\0\0\0latest-rev-hdr");
        blob.extend_from_slice(&make_png(24, 32, [30, 90, 240, 255]));
        blob.extend_from_slice(b"eof-trailer");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.af");
        std::fs::write(&path, &blob).unwrap();
        let decoded = decode_affinity(&path, "af", 800, false).expect("Affinity .af preview");
        assert_eq!(decoded.image.dimensions(), (24, 32));
        assert_eq!(decoded.image.get_pixel(0, 0).0, [30, 90, 240, 255]);
    }

    #[test]
    fn decodes_krita_and_sketch_zip_containers() {
        let dir = tempfile::tempdir().unwrap();
        let kra = dir.path().join("art.kra");
        {
            let f = File::create(&kra).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("maindoc.xml", opts).unwrap();
            z.write_all(b"<IMAGE width=\"1920\" height=\"1080\" colorspacename=\"RGBA\"/>")
                .unwrap();
            z.start_file("mergedimage.png", opts).unwrap();
            z.write_all(&sample_png_bytes(24, 16)).unwrap();
            z.finish().unwrap();
        }
        let k = decode_krita(&kra, 800).expect("KRA preview");
        assert_eq!(k.image.dimensions(), (24, 16));
        assert!(
            k.meta
                .iter()
                .any(|(k, v)| k == "Dimensions" && v == "1920 × 1080 px")
        );

        let sk = dir.path().join("ui.sketch");
        {
            let f = File::create(&sk).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("meta.json", opts).unwrap();
            z.write_all(br#"{"appVersion":"99.1","pagesAndArtboards":{"p1":{},"p2":{}}}"#)
                .unwrap();
            z.start_file("previews/preview.png", opts).unwrap();
            z.write_all(&sample_png_bytes(20, 20)).unwrap();
            z.finish().unwrap();
        }
        let s = decode_sketch(&sk, 800).expect("Sketch preview");
        assert_eq!(s.image.dimensions(), (20, 20));
        assert!(
            s.meta
                .iter()
                .any(|(k, v)| k == "Artboard Pages" && v == "2")
        );
    }

    #[test]
    fn decodes_dos_binary_eps_with_embedded_tiff() {
        let img = RgbaImage::from_pixel(12, 10, image::Rgba([200, 60, 120, 255]));
        let mut tiff = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut tiff),
                image::ImageFormat::Tiff,
            )
            .unwrap();
        let ps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n";
        let ps_off: u32 = 30;
        let ps_len = ps.len() as u32;
        let tiff_off = ps_off + ps_len;
        let tiff_len = tiff.len() as u32;

        let mut eps = Vec::new();
        eps.extend_from_slice(b"\xC5\xD0\xD3\xC6");
        eps.extend_from_slice(&ps_off.to_le_bytes());
        eps.extend_from_slice(&ps_len.to_le_bytes());
        eps.extend_from_slice(&0u32.to_le_bytes()); // WMF off
        eps.extend_from_slice(&0u32.to_le_bytes()); // WMF len
        eps.extend_from_slice(&tiff_off.to_le_bytes());
        eps.extend_from_slice(&tiff_len.to_le_bytes());
        eps.extend_from_slice(&0xFFFFu16.to_le_bytes());
        eps.extend_from_slice(ps);
        eps.extend_from_slice(&tiff);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logo.eps");
        std::fs::write(&path, &eps).unwrap();
        let decoded = decode_eps(&path, 800, false).expect("EPS TIFF preview");
        assert_eq!(decoded.image.dimensions(), (12, 10));
    }
}
