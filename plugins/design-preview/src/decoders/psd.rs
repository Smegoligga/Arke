//! Full Adobe Photoshop (`.psd` v1 and `.psb` v2) composite image decoder.
//!
//! Decodes the merged composite Image Data section at the end of a PSD/PSB file (supporting both
//! Raw `compression=0` and PackBits RLE `compression=1`, across RGB/RGBA, Grayscale, Indexed,
//! and CMYK, in 8-bit and 16-bit channel depths) with streaming downsampling so even large print
//! canvases stay memory-bounded. Also parses Resource 1005 (DPI), layer count, and falls back
//! gracefully to the embedded JPEG thumbnail (Resource 1036/1033) or Windows Shell when a file was
//! saved without "Maximize Compatibility" or uses an exotic compression/color mode.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use image::RgbaImage;

use super::{
    DecodedPreview, composite_checkerboard, decode_bounded_image, shell_thumbnail_fallback,
};

/// Maximum canvas side we attempt to decode from the composite stream (avoids absurd allocations).
const MAX_COMPOSITE_DIM: u32 = 30_000;
/// Maximum channel count accepted in PSD/PSB header (Adobe spec max is 56).
const MAX_PSD_CHANNELS: u16 = 64;
/// Maximum total RLE scanline count (`height * channels`) allocated upfront.
const MAX_RLE_LINES: usize = 1_000_000;
/// Maximum raw uncompressed bytes we stream across all channels for one composite decode (2 GiB).
/// Safe because decoding streams a single scanline buffer (`<= 60 KiB`) directly into downsampled
/// output planes (`<= 12 MiB`) and skips unsampled scanlines via `Seek`.
const MAX_COMPOSITE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Resource ID for resolution info (DPI).
const RES_RESOLUTION_INFO: u16 = 1005;

#[derive(Debug)]
struct PsdHeader {
    version: u16,
    channels: u16,
    height: u32,
    width: u32,
    depth: u16,
    color_mode: u16,
}

impl PsdHeader {
    const fn is_psb(&self) -> bool {
        self.version == 2
    }

    const fn mode_name(&self) -> &'static str {
        match self.color_mode {
            0 => "Bitmap",
            1 => "Grayscale",
            2 => "Indexed",
            3 => "RGB",
            4 => "CMYK",
            7 => "Multichannel",
            8 => "Duotone",
            9 => "Lab",
            _ => "Unknown",
        }
    }
}

/// Decodes a PSD/PSB file at high resolution with rich metadata.
pub(crate) fn decode(
    path: &Path,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let file = File::open(path).map_err(|e| format!("cannot open PSD: {e}"))?;
    let mut reader = BufReader::new(file);
    let header = read_header(&mut reader)?;

    // Section 2: Color Mode Data (768-byte palette for Indexed mode).
    let color_len = read_u32_be(&mut reader)?;
    let palette = if header.color_mode == 2 && color_len == 768 {
        let mut pal = vec![0u8; 768];
        reader
            .read_exact(&mut pal)
            .map_err(|e| format!("PSD palette read failed: {e}"))?;
        Some(pal)
    } else {
        skip_bytes(&mut reader, u64::from(color_len))?;
        None
    };

    // Section 3: Image Resources (extract DPI from resource 1005).
    let res_len = u64::from(read_u32_be(&mut reader)?);
    let res_start = reader
        .stream_position()
        .map_err(|e| format!("seek failed: {e}"))?;
    let res_end = res_start
        .checked_add(res_len)
        .ok_or_else(|| "PSD resources section offset overflow".to_owned())?;
    let dpi = read_dpi_from_resources(&mut reader, res_len);
    reader
        .seek(SeekFrom::Start(res_end))
        .map_err(|e| format!("seek past PSD resources failed: {e}"))?;

    // Section 4: Layer and Mask Information (read layer count if present, then jump to Image Data).
    let layer_section_len = read_section_len(&mut reader, header.is_psb())?;
    let layer_start = reader
        .stream_position()
        .map_err(|e| format!("seek failed: {e}"))?;
    let layer_end = layer_start
        .checked_add(layer_section_len)
        .ok_or_else(|| "PSD layer section offset overflow".to_owned())?;
    let layer_count = read_layer_count(&mut reader, header.is_psb(), layer_section_len);
    reader
        .seek(SeekFrom::Start(layer_end))
        .map_err(|e| format!("seek past PSD layers failed: {e}"))?;

    let meta = build_metadata(&header, dpi, layer_count);

    // Section 5: Composite Image Data.
    if let Ok(mut img) = decode_composite(&mut reader, &header, palette.as_deref(), max_side) {
        composite_checkerboard(&mut img);
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    // Fallback 1: embedded JPEG thumbnail in Resource 1036 / 1033 (fast, always present when saved
    // with Photoshop thumbnails enabled).
    if let Ok(mut f) = File::open(path)
        && let Some(emb) = arke_formats::design::psd_thumbnail(&mut f)
        && let Ok(mut rgba) = decode_bounded_image(&emb.jpeg, None)
    {
        if emb.bgr {
            for px in rgba.pixels_mut() {
                px.0.swap(0, 2);
            }
        }
        return Ok(DecodedPreview {
            image: rgba,
            page: 0,
            pages: 1,
            meta,
        });
    }

    // Fallback 2: Windows Shell Thumbnail Provider (if installed).
    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages: 1,
            meta,
        });
    }

    Err("PSD has no readable composite image or embedded thumbnail".to_owned())
}

fn build_metadata(
    header: &PsdHeader,
    dpi: Option<f32>,
    layer_count: Option<u32>,
) -> Vec<(String, String)> {
    let mut meta = Vec::new();
    meta.push((
        "Format".to_owned(),
        if header.is_psb() {
            "Photoshop Large (PSB)".to_owned()
        } else {
            "Adobe Photoshop (PSD)".to_owned()
        },
    ));
    meta.push((
        "Dimensions".to_owned(),
        format!("{} × {} px", header.width, header.height),
    ));
    meta.push((
        "Color".to_owned(),
        format!("{} · {}-bit", header.mode_name(), header.depth),
    ));
    if let Some(dpi) = dpi
        && dpi > 1.0
        && dpi < 10_000.0
    {
        meta.push(("Resolution".to_owned(), format!("{dpi:.0} DPI")));
    }
    if let Some(layers) = layer_count {
        meta.push(("Layers".to_owned(), layers.to_string()));
    }
    meta
}

fn read_header(r: &mut impl Read) -> Result<PsdHeader, String> {
    let mut buf = [0u8; 26];
    r.read_exact(&mut buf)
        .map_err(|e| format!("PSD header truncated: {e}"))?;
    if &buf[0..4] != b"8BPS" {
        return Err("not a PSD/PSB file (missing 8BPS signature)".to_owned());
    }
    let version = u16::from_be_bytes([buf[4], buf[5]]);
    if !matches!(version, 1 | 2) {
        return Err(format!("unsupported PSD version {version}"));
    }
    let channels = u16::from_be_bytes([buf[12], buf[13]]);
    let height = u32::from_be_bytes([buf[14], buf[15], buf[16], buf[17]]);
    let width = u32::from_be_bytes([buf[18], buf[19], buf[20], buf[21]]);
    let depth = u16::from_be_bytes([buf[22], buf[23]]);
    let color_mode = u16::from_be_bytes([buf[24], buf[25]]);
    if width == 0 || height == 0 || channels == 0 || channels > MAX_PSD_CHANNELS {
        return Err("PSD has invalid dimensions or channel count".to_owned());
    }
    Ok(PsdHeader {
        version,
        channels,
        height,
        width,
        depth,
        color_mode,
    })
}

fn read_dpi_from_resources(r: &mut (impl Read + Seek), section_len: u64) -> Option<f32> {
    let mut left = section_len.min(64 * 1024 * 1024);
    for _ in 0..4096 {
        if left < 12 {
            break;
        }
        let mut sig = [0u8; 4];
        r.read_exact(&mut sig).ok()?;
        if &sig != b"8BIM" {
            break;
        }
        let res_id = read_u16_be(r).ok()?;
        let mut name_len = [0u8; 1];
        r.read_exact(&mut name_len).ok()?;
        // Pascal string padded to even total length (length byte + name bytes).
        let name_pad = if name_len[0] % 2 == 0 {
            u64::from(name_len[0]) + 1
        } else {
            u64::from(name_len[0])
        };
        skip_bytes(r, name_pad).ok()?;
        let data_size = u64::from(read_u32_be(r).ok()?);
        let padded = data_size + (data_size & 1);
        let consumed = 4 + 2 + 1 + name_pad + 4 + padded;
        if consumed > left {
            break;
        }
        left -= consumed;
        if res_id == RES_RESOLUTION_INFO && data_size >= 4 {
            let fixed = read_u32_be(r).ok()?;
            // 16.16 fixed-point horizontal resolution in pixels per inch.
            return Some(fixed as f32 / 65536.0);
        }
        skip_bytes(r, padded).ok()?;
    }
    None
}

fn read_layer_count(r: &mut impl Read, is_psb: bool, section_len: u64) -> Option<u32> {
    if section_len < 8 {
        return None;
    }
    let layer_info_len = read_section_len(r, is_psb).ok()?;
    if layer_info_len < 2 {
        return None;
    }
    let mut buf = [0u8; 2];
    r.read_exact(&mut buf).ok()?;
    let raw = i16::from_be_bytes(buf);
    Some(u32::from(raw.unsigned_abs()))
}

#[expect(
    clippy::too_many_lines,
    reason = "decodes planar raw/RLE channels directly into downsampled output image"
)]
fn decode_composite(
    r: &mut (impl Read + Seek),
    header: &PsdHeader,
    palette: Option<&[u8]>,
    max_side: u32,
) -> Result<RgbaImage, String> {
    if header.width > MAX_COMPOSITE_DIM || header.height > MAX_COMPOSITE_DIM {
        return Err("canvas exceeds composite decode dimension cap".to_owned());
    }
    if !matches!(header.depth, 8 | 16) {
        return Err(format!("unsupported PSD bit depth {}", header.depth));
    }
    let needed_channels: usize = match header.color_mode {
        1 | 2 => usize::from(header.channels.min(2)), // Grayscale/Indexed (+ optional alpha)
        3 => usize::from(header.channels.min(4)),     // RGB (+ optional alpha)
        4 => usize::from(header.channels.min(5)),     // CMYK (+ optional alpha)
        _ => return Err(format!("unsupported PSD color mode {}", header.color_mode)),
    };
    let bytes_per_sample = usize::from(header.depth / 8);
    let row_bytes = (header.width as usize)
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "row size overflow".to_owned())?;
    let total_raw = (row_bytes as u64)
        .saturating_mul(u64::from(header.height))
        .saturating_mul(u64::from(header.channels));
    if total_raw > MAX_COMPOSITE_BYTES {
        return Err("composite stream exceeds memory cap".to_owned());
    }

    let compression = read_u16_be(r)?;
    if !matches!(compression, 0 | 1) {
        return Err(format!("unsupported PSD compression {compression}"));
    }

    // Read RLE per-scanline byte counts table (for all channels × height) upfront if RLE.
    let rle_counts: Vec<usize> = if compression == 1 {
        let total_lines = (header.height as usize)
            .checked_mul(usize::from(header.channels))
            .filter(|&n| n <= MAX_RLE_LINES)
            .ok_or_else(|| "RLE scanline table exceeds cap".to_owned())?;
        let mut counts = Vec::with_capacity(total_lines);
        for _ in 0..total_lines {
            let n = if header.is_psb() {
                read_u32_be(r)? as usize
            } else {
                usize::from(read_u16_be(r)?)
            };
            counts.push(n);
        }
        counts
    } else {
        Vec::new()
    };

    // Compute downsampled output grid so memory stays tiny even for 8K canvases.
    let (out_w, out_h) = target_dims(header.width, header.height, max_side);
    let out_pixels = (out_w as usize) * (out_h as usize);
    let mut planes: Vec<Vec<u8>> = (0..needed_channels)
        .map(|_| vec![0u8; out_pixels])
        .collect();

    // Map each output y -> source y, and output x -> source x (nearest-stride sampling on huge
    // canvases, exact 1:1 when <= max_side).
    let y_map: Vec<u32> = (0..out_h)
        .map(|oy| ((u64::from(oy) * u64::from(header.height)) / u64::from(out_h)) as u32)
        .collect();
    let x_map: Vec<usize> = (0..out_w)
        .map(|ox| ((u64::from(ox) * u64::from(header.width)) / u64::from(out_w)) as usize)
        .collect();

    let mut row_buf = vec![0u8; row_bytes];
    let mut rle_buf = Vec::new();
    let h = header.height as usize;

    for ch in 0..needed_channels {
        let mut next_oy = 0usize;
        for sy in 0..h {
            let need_row = next_oy < y_map.len() && y_map[next_oy] as usize == sy;
            if compression == 0 {
                if need_row {
                    r.read_exact(&mut row_buf)
                        .map_err(|e| format!("PSD raw scanline truncated: {e}"))?;
                } else {
                    skip_bytes(r, row_bytes as u64)?;
                    continue;
                }
            } else {
                let packed_len = rle_counts[ch * h + sy];
                if packed_len > row_bytes * 2 + 128 {
                    return Err("corrupt PSD RLE scanline length".to_owned());
                }
                if need_row {
                    rle_buf.resize(packed_len, 0);
                    r.read_exact(&mut rle_buf)
                        .map_err(|e| format!("PSD RLE scanline truncated: {e}"))?;
                    decode_packbits(&rle_buf, &mut row_buf)?;
                } else {
                    skip_bytes(r, packed_len as u64)?;
                    continue;
                }
            }
            while next_oy < y_map.len() && y_map[next_oy] as usize == sy {
                let dst_row =
                    &mut planes[ch][next_oy * (out_w as usize)..(next_oy + 1) * (out_w as usize)];
                if bytes_per_sample == 1 {
                    for (ox, &sx) in x_map.iter().enumerate() {
                        dst_row[ox] = row_buf[sx];
                    }
                } else {
                    // 16-bit big-endian: high byte is exact 8-bit sample.
                    for (ox, &sx) in x_map.iter().enumerate() {
                        dst_row[ox] = row_buf[sx * 2];
                    }
                }
                next_oy += 1;
            }
        }
    }

    // If an alpha channel is completely zeroed out (e.g. a print spot channel stored as channel 4),
    // treat the canvas as opaque rather than blanking the entire preview.
    let alpha_plane_opaque = |plane: &[u8]| plane.iter().all(|&a| a == 0);

    let mut rgba = vec![255u8; out_pixels * 4];
    match header.color_mode {
        1 => {
            // Grayscale (+ optional alpha)
            let has_a = planes.len() >= 2 && !alpha_plane_opaque(&planes[1]);
            for i in 0..out_pixels {
                let g = planes[0][i];
                let a = if has_a { planes[1][i] } else { 255 };
                let o = i * 4;
                rgba[o] = g;
                rgba[o + 1] = g;
                rgba[o + 2] = g;
                rgba[o + 3] = a;
            }
        }
        2 => {
            // Indexed (768-byte planar palette: 256 R, 256 G, 256 B)
            let pal = palette.ok_or_else(|| "indexed PSD missing palette".to_owned())?;
            for (i, &p) in planes[0].iter().enumerate().take(out_pixels) {
                let idx = usize::from(p);
                let o = i * 4;
                rgba[o] = pal[idx];
                rgba[o + 1] = pal[256 + idx];
                rgba[o + 2] = pal[512 + idx];
                rgba[o + 3] = 255;
            }
        }
        3 => {
            // RGB (+ optional alpha)
            if planes.len() < 3 {
                return Err("RGB PSD has fewer than 3 channels".to_owned());
            }
            let has_a = planes.len() >= 4 && !alpha_plane_opaque(&planes[3]);
            for i in 0..out_pixels {
                let o = i * 4;
                rgba[o] = planes[0][i];
                rgba[o + 1] = planes[1][i];
                rgba[o + 2] = planes[2][i];
                rgba[o + 3] = if has_a { planes[3][i] } else { 255 };
            }
        }
        4 => {
            // PSD stores CMYK channels inverted (0 = 100% ink, 255 = 0% ink).
            if planes.len() < 4 {
                return Err("CMYK PSD has fewer than 4 channels".to_owned());
            }
            let has_a = planes.len() >= 5 && !alpha_plane_opaque(&planes[4]);
            for i in 0..out_pixels {
                let c = u32::from(planes[0][i]);
                let m = u32::from(planes[1][i]);
                let y = u32::from(planes[2][i]);
                let k = u32::from(planes[3][i]);
                let o = i * 4;
                rgba[o] = ((c * k) / 255) as u8;
                rgba[o + 1] = ((m * k) / 255) as u8;
                rgba[o + 2] = ((y * k) / 255) as u8;
                rgba[o + 3] = if has_a { planes[4][i] } else { 255 };
            }
        }
        _ => return Err("unsupported color mode".to_owned()),
    }

    RgbaImage::from_raw(out_w, out_h, rgba).ok_or_else(|| "failed to build RGBA buffer".to_owned())
}

fn target_dims(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    if w <= max_side && h <= max_side {
        return (w, h);
    }
    let scale = f64::from(max_side) / f64::from(w.max(h));
    (
        (f64::from(w) * scale).round().max(1.0) as u32,
        (f64::from(h) * scale).round().max(1.0) as u32,
    )
}

/// Decodes one Apple PackBits RLE scanline into `dst`.
fn decode_packbits(src: &[u8], dst: &mut [u8]) -> Result<(), String> {
    let mut si = 0usize;
    let mut di = 0usize;
    while si < src.len() && di < dst.len() {
        let header = src[si].cast_signed();
        si += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            if si + count > src.len() {
                return Err("PackBits literal overrun".to_owned());
            }
            let take = count.min(dst.len() - di);
            dst[di..di + take].copy_from_slice(&src[si..si + take]);
            si += count;
            di += take;
        } else if header != -128 {
            let count = (1 - i32::from(header)) as usize;
            if si >= src.len() {
                return Err("PackBits run missing value".to_owned());
            }
            let val = src[si];
            si += 1;
            let take = count.min(dst.len() - di);
            dst[di..di + take].fill(val);
            di += take;
        }
    }
    if di < dst.len() {
        dst[di..].fill(0);
    }
    Ok(())
}

fn read_u16_be(r: &mut impl Read) -> Result<u16, String> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)
        .map_err(|e| format!("EOF reading u16: {e}"))?;
    Ok(u16::from_be_bytes(b))
}

fn read_u32_be(r: &mut impl Read) -> Result<u32, String> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .map_err(|e| format!("EOF reading u32: {e}"))?;
    Ok(u32::from_be_bytes(b))
}

fn read_section_len(r: &mut impl Read, is_psb: bool) -> Result<u64, String> {
    if is_psb {
        let mut b = [0u8; 8];
        r.read_exact(&mut b)
            .map_err(|e| format!("EOF reading u64: {e}"))?;
        Ok(u64::from_be_bytes(b))
    } else {
        Ok(u64::from(read_u32_be(r)?))
    }
}

fn skip_bytes(r: &mut impl Seek, n: u64) -> Result<(), String> {
    let offset = i64::try_from(n).map_err(|e| format!("skip offset overflow: {e}"))?;
    r.seek(SeekFrom::Current(offset))
        .map_err(|e| format!("seek failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_psd(compression: u16) -> Vec<u8> {
        let mut buf = Vec::new();
        // Header: 8BPS, v1, 6 zero bytes, 3 channels, 4x4, 8-bit, RGB(3)
        buf.extend_from_slice(b"8BPS");
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        buf.extend_from_slice(&3u16.to_be_bytes());
        buf.extend_from_slice(&4u32.to_be_bytes());
        buf.extend_from_slice(&4u32.to_be_bytes());
        buf.extend_from_slice(&8u16.to_be_bytes());
        buf.extend_from_slice(&3u16.to_be_bytes());
        // Color Mode Data length = 0
        buf.extend_from_slice(&0u32.to_be_bytes());
        // Image Resources: Resource 1005 (300 DPI)
        let mut res = Vec::new();
        res.extend_from_slice(b"8BIM");
        res.extend_from_slice(&1005u16.to_be_bytes());
        res.extend_from_slice(&[0u8, 0u8]); // empty pascal string + pad
        res.extend_from_slice(&16u32.to_be_bytes());
        res.extend_from_slice(&(300u32 << 16).to_be_bytes());
        res.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(&(res.len() as u32).to_be_bytes());
        buf.extend_from_slice(&res);
        // Layer and Mask Info length = 0
        buf.extend_from_slice(&0u32.to_be_bytes());
        // Image Data
        buf.extend_from_slice(&compression.to_be_bytes());
        let channels: [u8; 3] = [240, 80, 30];
        if compression == 0 {
            for c in channels {
                buf.extend(std::iter::repeat_n(c, 16));
            }
        } else {
            // 3 channels × 4 scanlines: each scanline RLE = [(-3 as u8), c] (2 bytes, repeats 4×)
            for _ in 0..12 {
                buf.extend_from_slice(&2u16.to_be_bytes());
            }
            for c in channels {
                for _ in 0..4 {
                    buf.push((-3i8) as u8);
                    buf.push(c);
                }
            }
        }
        buf
    }

    #[test]
    fn decodes_raw_and_rle_psd_composites_with_dpi() {
        let dir = tempfile::tempdir().unwrap();
        for (name, comp) in [("raw.psd", 0u16), ("rle.psd", 1u16)] {
            let p = dir.path().join(name);
            std::fs::write(&p, build_synthetic_psd(comp)).unwrap();
            let decoded = decode(&p, 800, false).expect("PSD should decode");
            assert_eq!(decoded.image.dimensions(), (4, 4));
            assert_eq!(decoded.image.get_pixel(2, 2).0, [240, 80, 30, 255]);
            assert!(
                decoded
                    .meta
                    .iter()
                    .any(|(k, v)| k == "Resolution" && v == "300 DPI"),
                "meta: {:?}",
                decoded.meta
            );
        }
    }

    #[test]
    fn rejects_crafted_excessive_channel_psd_without_oom() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bomb.psd");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"8BPS");
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        buf.extend_from_slice(&6400u16.to_be_bytes()); // crafted channel count
        buf.extend_from_slice(&30_000u32.to_be_bytes()); // height
        buf.extend_from_slice(&1u32.to_be_bytes()); // width
        buf.extend_from_slice(&8u16.to_be_bytes());
        buf.extend_from_slice(&3u16.to_be_bytes());
        std::fs::write(&p, &buf).unwrap();
        assert!(decode(&p, 800, false).is_err());
    }
}
