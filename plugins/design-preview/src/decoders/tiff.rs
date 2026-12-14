//! Streaming high-resolution Print TIFF & BigTIFF (`.tif`, `.tiff`) decoder.
//!
//! Designed specifically for large production print workflows (UV/DTF/PVC/offset print sheets
//! spanning 50 MB – 2 GB with 5+ channels such as `RGB + White + Varnish` spot channels or
//! `CMYK + Alpha/Spot`) that exceed standard image viewers' memory limits or fail with
//! `Unsupported ColorType`:
//! - Classic TIFF (`magic = 42`, 32-bit offsets) and BigTIFF (`magic = 43`, 64-bit offsets), both
//!   Little-Endian (`II`) and Big-Endian (`MM`), plus multi-page IFDs (with cycle protection).
//! - Sparse row-seeking streaming for Uncompressed (`1`), PackBits (`32773`), and LZW (`5`, with
//!   optional Horizontal Differencing Predictor `2`) stripped TIFFs — reading only sampled output
//!   rows so a 478 MB `7016×9921` 5-channel print TIFF decodes in tens of milliseconds using
//!   `< 15 MiB` RAM.
//! - Accurate print color conversion across Grayscale (`0`/`1`), RGB (`2`), Indexed Palette (`3`),
//!   and CMYK (`5`) in 8-bit and 16-bit depths, honoring `ExtraSamples` (`1` = associated alpha,
//!   `2` = unassociated alpha, `0` = spot ink channel kept opaque).
//! - Graceful fallback to bounded `image::ImageReader` (for Deflate/JPEG/tiled small TIFFs) and
//!   Windows Shell Thumbnail Provider.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use image::{ImageFormat, RgbaImage};

use super::{
    DecodedPreview, MAX_FULL_READ, composite_checkerboard, decode_bounded_image,
    shell_thumbnail_fallback,
};

/// Maximum canvas side supported by the streaming TIFF decoder.
const MAX_TIFF_DIM: u32 = 65_535;
/// Maximum channels per pixel accepted (`SamplesPerPixel`).
const MAX_SAMPLES_PER_PIXEL: u16 = 64;
/// Maximum IFD pages walked (guards against crafted cyclic or massive IFD chains).
const MAX_IFDS: usize = 256;
/// Maximum entries in a single IFD.
const MAX_IFD_ENTRIES: usize = 4_096;
/// Maximum compressed bytes read for a single strip (64 MiB).
const MAX_STRIP_BYTES: usize = 64 * 1024 * 1024;
/// Maximum decompressed bytes produced for a single strip (128 MiB).
const MAX_DECODED_STRIP_BYTES: usize = 128 * 1024 * 1024;

// Standard TIFF tag IDs.
const TAG_IMAGE_WIDTH: u16 = 256;
const TAG_IMAGE_LENGTH: u16 = 257;
const TAG_BITS_PER_SAMPLE: u16 = 258;
const TAG_COMPRESSION: u16 = 259;
const TAG_PHOTOMETRIC: u16 = 262;
const TAG_STRIP_OFFSETS: u16 = 273;
const TAG_ORIENTATION: u16 = 274;
const TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TAG_ROWS_PER_STRIP: u16 = 278;
const TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TAG_X_RESOLUTION: u16 = 282;
const TAG_PLANAR_CONFIG: u16 = 284;
const TAG_RESOLUTION_UNIT: u16 = 296;
const TAG_PREDICTOR: u16 = 317;
const TAG_COLOR_MAP: u16 = 320;
const TAG_EXTRA_SAMPLES: u16 = 338;

#[derive(Clone, Copy, Debug)]
struct TiffEndian {
    little: bool,
    big_tiff: bool,
}

impl TiffEndian {
    fn u16(self, b: [u8; 2]) -> u16 {
        if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    }

    fn u32(self, b: [u8; 4]) -> u32 {
        if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    }

    fn u64(self, b: [u8; 8]) -> u64 {
        if self.little {
            u64::from_le_bytes(b)
        } else {
            u64::from_be_bytes(b)
        }
    }
}

#[derive(Clone, Debug)]
struct IfdEntry {
    tag: u16,
    field_type: u16,
    count: u64,
    raw_value: [u8; 8],
}

#[derive(Debug)]
struct TiffPageInfo {
    width: u32,
    height: u32,
    bits_per_sample: Vec<u16>,
    compression: u16,
    photometric: u16,
    samples_per_pixel: u16,
    rows_per_strip: u32,
    planar_config: u16,
    predictor: u16,
    orientation: u16,
    dpi: Option<f32>,
    extra_samples: Vec<u16>,
    strip_offsets: Vec<u64>,
    strip_byte_counts: Vec<u64>,
    color_map: Option<Vec<u16>>,
}

impl TiffPageInfo {
    const fn photometric_name(&self) -> &'static str {
        match self.photometric {
            0 | 1 => "Grayscale",
            2 => "RGB",
            3 => "Indexed",
            5 => "CMYK",
            6 => "YCbCr",
            8 | 9 => "Lab",
            _ => "Other",
        }
    }

    const fn compression_name(&self) -> &'static str {
        match self.compression {
            1 => "Uncompressed",
            5 => "LZW",
            6 | 7 => "JPEG",
            8 | 32_946 => "Deflate",
            32_773 => "PackBits",
            _ => "Other",
        }
    }

    const fn base_channels(&self) -> u16 {
        match self.photometric {
            0 | 1 | 3 => 1,
            5 => 4,
            _ => 3,
        }
    }

    /// Finds the channel index of an alpha channel (`ExtraSamples` == 1 or 2), plus whether it is
    /// associated (premultiplied), and counts unspecified spot ink channels (`ExtraSamples` == 0).
    fn classify_extra_channels(&self) -> (Option<(usize, bool)>, usize) {
        let base = usize::from(self.base_channels());
        let total = usize::from(self.samples_per_pixel);
        if total <= base {
            return (None, 0);
        }
        let extra_count = total - base;
        let mut alpha: Option<(usize, bool)> = None;
        let mut spot_count = 0usize;
        if self.extra_samples.is_empty() {
            // Standard convention when ExtraSamples tag is omitted: 1 extra channel is unassociated
            // alpha; additional channels beyond that are spot channels.
            alpha = Some((base, false));
            spot_count = extra_count.saturating_sub(1);
        } else {
            for idx in 0..extra_count {
                let kind = self.extra_samples.get(idx).copied().unwrap_or(0);
                match kind {
                    1 if alpha.is_none() => alpha = Some((base + idx, true)),
                    2 if alpha.is_none() => alpha = Some((base + idx, false)),
                    _ => spot_count += 1,
                }
            }
        }
        (alpha, spot_count)
    }
}

/// Decodes `page` (0-based) of a TIFF / BigTIFF file at up to `max_side` px with rich print
/// metadata.
pub(crate) fn decode(
    path: &Path,
    page: u32,
    max_side: u32,
    allow_shell_fallback: bool,
) -> Result<DecodedPreview, String> {
    let file = File::open(path).map_err(|e| format!("cannot open TIFF: {e}"))?;
    let file_len = file.metadata().map_or(0, |m| m.len());
    let mut reader = BufReader::new(file);

    let (endian, first_ifd) = read_header(&mut reader)?;
    let ifd_offsets = collect_ifd_offsets(&mut reader, endian, first_ifd, file_len)?;
    if ifd_offsets.is_empty() {
        return Err("TIFF has no image directories".to_owned());
    }
    let pages = u32::try_from(ifd_offsets.len()).unwrap_or(1);
    let page_idx = page.min(pages - 1);
    let info = parse_ifd(
        &mut reader,
        endian,
        ifd_offsets[page_idx as usize],
        file_len,
    )?;
    let meta = build_metadata(&info, endian.big_tiff, pages);

    // Fast path: streaming sparse-row decoder (supports huge 5+ channel RGB/CMYK/Spot TIFFs).
    if let Ok(mut img) = decode_streaming(&mut reader, endian, &info, max_side, file_len) {
        composite_checkerboard(&mut img);
        let oriented = apply_orientation(img, info.orientation);
        return Ok(DecodedPreview {
            image: oriented,
            page: page_idx,
            pages,
            meta,
        });
    }

    // Fallback 1: standard `image` TIFF decoder for small Deflate/JPEG/tiled files.
    if file_len > 0
        && file_len <= MAX_FULL_READ
        && let Ok(bytes) = super::read_head(path, MAX_FULL_READ)
        && let Ok(mut img) = decode_bounded_image(&bytes, Some(ImageFormat::Tiff))
    {
        composite_checkerboard(&mut img);
        return Ok(DecodedPreview {
            image: img,
            page: 0,
            pages,
            meta,
        });
    }

    // Fallback 2: Windows Shell Thumbnail Provider (if installed).
    if allow_shell_fallback && let Some(img) = shell_thumbnail_fallback(path, max_side) {
        return Ok(DecodedPreview {
            image: img,
            page: page_idx,
            pages,
            meta,
        });
    }

    Err(format!(
        "TIFF ({}, {}, {} ch) could not be decoded",
        info.photometric_name(),
        info.compression_name(),
        info.samples_per_pixel
    ))
}

fn build_metadata(info: &TiffPageInfo, big_tiff: bool, pages: u32) -> Vec<(String, String)> {
    let mut meta = Vec::new();
    meta.push((
        "Format".to_owned(),
        if big_tiff {
            "BigTIFF".to_owned()
        } else {
            "TIFF".to_owned()
        },
    ));
    meta.push((
        "Dimensions".to_owned(),
        format!("{} × {} px", info.width, info.height),
    ));
    let bps = info.bits_per_sample.first().copied().unwrap_or(8);
    let (alpha, spots) = info.classify_extra_channels();
    let mut color_desc = format!(
        "{} · {bps}-bit · {} ch",
        info.photometric_name(),
        info.samples_per_pixel
    );
    match (alpha.is_some(), spots) {
        (true, 0) => color_desc.push_str(" (+alpha)"),
        (false, n) if n > 0 => {
            let _ = write!(color_desc, " (+{n} spot)");
        }
        (true, n) if n > 0 => {
            let _ = write!(color_desc, " (+alpha, +{n} spot)");
        }
        _ => {}
    }
    meta.push(("Color".to_owned(), color_desc));
    if let Some(dpi) = info.dpi
        && dpi > 1.0
        && dpi < 10_000.0
    {
        meta.push(("Resolution".to_owned(), format!("{dpi:.0} DPI")));
    }
    meta.push(("Compression".to_owned(), info.compression_name().to_owned()));
    if pages > 1 {
        meta.push(("Pages".to_owned(), pages.to_string()));
    }
    meta
}

fn read_header(r: &mut impl Read) -> Result<(TiffEndian, u64), String> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)
        .map_err(|e| format!("TIFF header truncated: {e}"))?;
    let little = match [head[0], head[1]] {
        [b'I', b'I'] => true,
        [b'M', b'M'] => false,
        _ => return Err("not a TIFF file (missing II/MM header)".to_owned()),
    };
    let tmp = TiffEndian {
        little,
        big_tiff: false,
    };
    let magic = tmp.u16([head[2], head[3]]);
    if magic == 42 {
        let ifd = u64::from(tmp.u32([head[4], head[5], head[6], head[7]]));
        Ok((
            TiffEndian {
                little,
                big_tiff: false,
            },
            ifd,
        ))
    } else if magic == 43 {
        let off_size = tmp.u16([head[4], head[5]]);
        let zero = tmp.u16([head[6], head[7]]);
        if off_size != 8 || zero != 0 {
            return Err("unsupported BigTIFF offset size".to_owned());
        }
        let mut ifd_bytes = [0u8; 8];
        r.read_exact(&mut ifd_bytes)
            .map_err(|e| format!("BigTIFF IFD offset truncated: {e}"))?;
        let endian = TiffEndian {
            little,
            big_tiff: true,
        };
        Ok((endian, endian.u64(ifd_bytes)))
    } else {
        Err(format!("unsupported TIFF magic {magic}"))
    }
}

fn collect_ifd_offsets(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    first: u64,
    file_len: u64,
) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = first;
    while cur != 0 && cur < file_len && out.len() < MAX_IFDS {
        if !seen.insert(cur) {
            return Err("cyclic TIFF IFD chain".to_owned());
        }
        r.seek(SeekFrom::Start(cur))
            .map_err(|e| format!("TIFF IFD seek failed: {e}"))?;
        let count = if endian.big_tiff {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)
                .map_err(|e| format!("BigTIFF IFD count truncated: {e}"))?;
            usize::try_from(endian.u64(b)).unwrap_or(usize::MAX)
        } else {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)
                .map_err(|e| format!("TIFF IFD count truncated: {e}"))?;
            usize::from(endian.u16(b))
        };
        if count > MAX_IFD_ENTRIES {
            return Err("TIFF IFD entry count exceeds cap".to_owned());
        }
        out.push(cur);
        let entry_bytes = if endian.big_tiff { 20u64 } else { 12u64 };
        let skip = (count as u64)
            .checked_mul(entry_bytes)
            .ok_or_else(|| "TIFF IFD size overflow".to_owned())?;
        let skip_i64 = i64::try_from(skip).map_err(|e| format!("TIFF IFD skip overflow: {e}"))?;
        r.seek(SeekFrom::Current(skip_i64))
            .map_err(|e| format!("TIFF IFD skip failed: {e}"))?;
        cur = if endian.big_tiff {
            let mut b = [0u8; 8];
            if r.read_exact(&mut b).is_ok() {
                endian.u64(b)
            } else {
                0
            }
        } else {
            let mut b = [0u8; 4];
            if r.read_exact(&mut b).is_ok() {
                u64::from(endian.u32(b))
            } else {
                0
            }
        };
    }
    Ok(out)
}

#[expect(
    clippy::too_many_lines,
    reason = "parses all TIFF/BigTIFF IFD tags needed for streaming print decode and metadata"
)]
fn parse_ifd(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    offset: u64,
    file_len: u64,
) -> Result<TiffPageInfo, String> {
    r.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("TIFF IFD seek failed: {e}"))?;
    let count = if endian.big_tiff {
        let mut b = [0u8; 8];
        r.read_exact(&mut b)
            .map_err(|e| format!("BigTIFF IFD count truncated: {e}"))?;
        usize::try_from(endian.u64(b)).unwrap_or(usize::MAX)
    } else {
        let mut b = [0u8; 2];
        r.read_exact(&mut b)
            .map_err(|e| format!("TIFF IFD count truncated: {e}"))?;
        usize::from(endian.u16(b))
    };
    if count > MAX_IFD_ENTRIES {
        return Err("TIFF IFD entry count exceeds cap".to_owned());
    }

    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if endian.big_tiff {
            let mut b = [0u8; 20];
            r.read_exact(&mut b)
                .map_err(|e| format!("BigTIFF entry truncated: {e}"))?;
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&b[12..20]);
            entries.push(IfdEntry {
                tag: endian.u16([b[0], b[1]]),
                field_type: endian.u16([b[2], b[3]]),
                count: endian.u64([b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11]]),
                raw_value: raw,
            });
        } else {
            let mut b = [0u8; 12];
            r.read_exact(&mut b)
                .map_err(|e| format!("TIFF entry truncated: {e}"))?;
            let mut raw = [0u8; 8];
            raw[..4].copy_from_slice(&b[8..12]);
            entries.push(IfdEntry {
                tag: endian.u16([b[0], b[1]]),
                field_type: endian.u16([b[2], b[3]]),
                count: u64::from(endian.u32([b[4], b[5], b[6], b[7]])),
                raw_value: raw,
            });
        }
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut bits_per_sample = Vec::new();
    let mut compression = 1u16;
    let mut photometric = 2u16;
    let mut samples_per_pixel = 1u16;
    let mut rows_per_strip = 0u32;
    let mut planar_config = 1u16;
    let mut predictor = 1u16;
    let mut orientation = 1u16;
    let mut x_res: Option<f32> = None;
    let mut res_unit = 2u16; // 2 = inches (DPI), 3 = cm
    let mut extra_samples = Vec::new();
    let mut strip_offsets = Vec::new();
    let mut strip_byte_counts = Vec::new();
    let mut color_map = None;

    for e in &entries {
        match e.tag {
            TAG_IMAGE_WIDTH => {
                width = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            TAG_IMAGE_LENGTH => {
                height = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            TAG_BITS_PER_SAMPLE => {
                bits_per_sample =
                    read_u64_values(r, endian, e, usize::from(MAX_SAMPLES_PER_PIXEL), file_len)?
                        .into_iter()
                        .filter_map(|v| u16::try_from(v).ok())
                        .collect();
            }
            TAG_COMPRESSION => {
                compression = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(1);
            }
            TAG_PHOTOMETRIC => {
                photometric = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(2);
            }
            TAG_SAMPLES_PER_PIXEL => {
                samples_per_pixel = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(1);
            }
            TAG_ROWS_PER_STRIP => {
                rows_per_strip = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            TAG_PLANAR_CONFIG => {
                planar_config = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(1);
            }
            TAG_PREDICTOR => {
                predictor = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(1);
            }
            TAG_ORIENTATION => {
                orientation = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(1);
            }
            TAG_RESOLUTION_UNIT => {
                res_unit = read_u64_values(r, endian, e, 1, file_len)?
                    .first()
                    .and_then(|&v| u16::try_from(v).ok())
                    .unwrap_or(2);
            }
            TAG_X_RESOLUTION => {
                x_res = read_rational(r, endian, e, file_len);
            }
            TAG_EXTRA_SAMPLES => {
                extra_samples =
                    read_u64_values(r, endian, e, usize::from(MAX_SAMPLES_PER_PIXEL), file_len)?
                        .into_iter()
                        .filter_map(|v| u16::try_from(v).ok())
                        .collect();
            }
            TAG_STRIP_OFFSETS => {
                strip_offsets = read_u64_values(r, endian, e, 250_000, file_len)?;
            }
            TAG_STRIP_BYTE_COUNTS => {
                strip_byte_counts = read_u64_values(r, endian, e, 250_000, file_len)?;
            }
            TAG_COLOR_MAP => {
                let vals = read_u64_values(r, endian, e, 768, file_len)?;
                if vals.len() >= 768 {
                    color_map = Some(vals.into_iter().map(|v| v as u16).collect());
                }
            }
            _ => {}
        }
    }

    if width == 0
        || height == 0
        || width > MAX_TIFF_DIM
        || height > MAX_TIFF_DIM
        || samples_per_pixel == 0
        || samples_per_pixel > MAX_SAMPLES_PER_PIXEL
    {
        return Err("TIFF has invalid dimensions or channel count".to_owned());
    }
    if bits_per_sample.is_empty() {
        bits_per_sample = vec![8; usize::from(samples_per_pixel)];
    }
    if rows_per_strip == 0 {
        rows_per_strip = height;
    }
    let dpi = x_res.map(|v| if res_unit == 3 { v * 2.54 } else { v });

    Ok(TiffPageInfo {
        width,
        height,
        bits_per_sample,
        compression,
        photometric,
        samples_per_pixel,
        rows_per_strip,
        planar_config,
        predictor,
        orientation,
        dpi,
        extra_samples,
        strip_offsets,
        strip_byte_counts,
        color_map,
    })
}

fn type_size(field_type: u16) -> Option<usize> {
    match field_type {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 | 13 => Some(4),
        5 | 10 | 12 | 16 | 17 | 18 => Some(8),
        _ => None,
    }
}

fn read_tag_bytes(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    entry: &IfdEntry,
    max_items: usize,
    file_len: u64,
) -> Result<(Vec<u8>, usize), String> {
    let elem_sz = type_size(entry.field_type).ok_or_else(|| "unsupported TIFF type".to_owned())?;
    let count = usize::try_from(entry.count)
        .map_err(|e| format!("TIFF tag count overflow: {e}"))?
        .min(max_items);
    let total_bytes = count
        .checked_mul(elem_sz)
        .ok_or_else(|| "TIFF tag byte size overflow".to_owned())?;
    let inline_cap = if endian.big_tiff { 8 } else { 4 };
    if total_bytes <= inline_cap {
        return Ok((entry.raw_value[..total_bytes].to_vec(), count));
    }
    let off = if endian.big_tiff {
        endian.u64(entry.raw_value)
    } else {
        u64::from(endian.u32([
            entry.raw_value[0],
            entry.raw_value[1],
            entry.raw_value[2],
            entry.raw_value[3],
        ]))
    };
    if off.saturating_add(total_bytes as u64) > file_len {
        return Err("TIFF tag value extends past EOF".to_owned());
    }
    r.seek(SeekFrom::Start(off))
        .map_err(|e| format!("TIFF tag seek failed: {e}"))?;
    let mut buf = vec![0u8; total_bytes];
    r.read_exact(&mut buf)
        .map_err(|e| format!("TIFF tag read failed: {e}"))?;
    Ok((buf, count))
}

fn read_u64_values(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    entry: &IfdEntry,
    max_items: usize,
    file_len: u64,
) -> Result<Vec<u64>, String> {
    let (buf, count) = read_tag_bytes(r, endian, entry, max_items, file_len)?;
    let mut out = Vec::with_capacity(count);
    match entry.field_type {
        1 => {
            for &b in &buf[..count] {
                out.push(u64::from(b));
            }
        }
        3 => {
            for &chunk in buf.as_chunks::<2>().0.iter().take(count) {
                out.push(u64::from(endian.u16(chunk)));
            }
        }
        4 | 13 => {
            for &chunk in buf.as_chunks::<4>().0.iter().take(count) {
                out.push(u64::from(endian.u32(chunk)));
            }
        }
        16 | 18 => {
            for &chunk in buf.as_chunks::<8>().0.iter().take(count) {
                out.push(endian.u64(chunk));
            }
        }
        _ => {}
    }
    Ok(out)
}

fn read_rational(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    entry: &IfdEntry,
    file_len: u64,
) -> Option<f32> {
    if entry.field_type != 5 || entry.count == 0 {
        return None;
    }
    let (buf, _) = read_tag_bytes(r, endian, entry, 1, file_len).ok()?;
    if buf.len() < 8 {
        return None;
    }
    let num = endian.u32([buf[0], buf[1], buf[2], buf[3]]);
    let den = endian.u32([buf[4], buf[5], buf[6], buf[7]]);
    if den == 0 {
        None
    } else {
        Some(num as f32 / den as f32)
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "streams sparse rows across uncompressed, PackBits, and LZW strips for 1-to-64-channel print TIFFs"
)]
fn decode_streaming(
    r: &mut (impl Read + Seek),
    endian: TiffEndian,
    info: &TiffPageInfo,
    max_side: u32,
    file_len: u64,
) -> Result<RgbaImage, String> {
    if !matches!(info.compression, 1 | 5 | 32_773) {
        return Err(format!("compression {} uses fallback", info.compression));
    }
    if !matches!(info.photometric, 0 | 1 | 2 | 3 | 5) {
        return Err(format!("photometric {} uses fallback", info.photometric));
    }
    if !matches!(info.planar_config, 1 | 2) {
        return Err("unsupported planar config".to_owned());
    }
    if !matches!(info.predictor, 1 | 2) {
        return Err("unsupported TIFF predictor".to_owned());
    }
    let bps = info.bits_per_sample.first().copied().unwrap_or(8);
    if !matches!(bps, 8 | 16) || info.bits_per_sample.iter().any(|&b| b != bps) {
        return Err(format!("bit depth {bps} uses fallback"));
    }
    if info.strip_offsets.is_empty() || info.strip_offsets.len() != info.strip_byte_counts.len() {
        return Err("missing strip table (possibly tiled TIFF)".to_owned());
    }

    let spp = usize::from(info.samples_per_pixel);
    let base_ch = usize::from(info.base_channels());
    if spp < base_ch {
        return Err("SamplesPerPixel smaller than photometric channels".to_owned());
    }
    let bytes_per_sample = usize::from(bps / 8);
    let (alpha_info, _) = info.classify_extra_channels();

    let (out_w, out_h) = target_dims(info.width, info.height, max_side);
    let y_map: Vec<u32> = (0..out_h)
        .map(|oy| ((u64::from(oy) * u64::from(info.height)) / u64::from(out_h)) as u32)
        .collect();
    let x_map: Vec<usize> = (0..out_w)
        .map(|ox| ((u64::from(ox) * u64::from(info.width)) / u64::from(out_w)) as usize)
        .collect();

    let strips_per_plane = info.height.div_ceil(info.rows_per_strip) as usize;
    let out_pixels = (out_w as usize) * (out_h as usize);
    let mut rgba = vec![255u8; out_pixels * 4];

    if info.planar_config == 1 {
        let row_bytes = (info.width as usize)
            .checked_mul(spp)
            .and_then(|n| n.checked_mul(bytes_per_sample))
            .ok_or_else(|| "TIFF row byte size overflow".to_owned())?;

        if info.compression == 1 && info.predictor == 1 {
            // Ultra-fast sparse seek path for uncompressed print TIFFs (e.g. 478 MB 7016×9921):
            // reads ONLY the `out_h` sampled rows directly from disk!
            let mut row_buf = vec![0u8; row_bytes];
            for (oy, &sy) in y_map.iter().enumerate() {
                let strip_idx = (sy / info.rows_per_strip) as usize;
                let row_in_strip = (sy % info.rows_per_strip) as usize;
                let strip_off = *info
                    .strip_offsets
                    .get(strip_idx)
                    .ok_or_else(|| "strip offset out of range".to_owned())?;
                let row_off = strip_off
                    .checked_add((row_in_strip as u64).saturating_mul(row_bytes as u64))
                    .ok_or_else(|| "row offset overflow".to_owned())?;
                if row_off.saturating_add(row_bytes as u64) > file_len {
                    return Err("uncompressed TIFF row past EOF".to_owned());
                }
                r.seek(SeekFrom::Start(row_off))
                    .map_err(|e| format!("TIFF row seek failed: {e}"))?;
                r.read_exact(&mut row_buf)
                    .map_err(|e| format!("TIFF row read failed: {e}"))?;
                write_chunky_row(
                    &row_buf,
                    &x_map,
                    spp,
                    bytes_per_sample,
                    endian.little,
                    info,
                    alpha_info,
                    &mut rgba[oy * (out_w as usize) * 4..(oy + 1) * (out_w as usize) * 4],
                );
            }
        } else {
            // Strip-level decode for PackBits / LZW / Predictor=2: decodes ONLY strips that hold at
            // least one sampled row in `y_map`.
            let mut cached_strip: Option<(usize, Vec<u8>)> = None;
            for (oy, &sy) in y_map.iter().enumerate() {
                let strip_idx = (sy / info.rows_per_strip) as usize;
                let row_in_strip = (sy % info.rows_per_strip) as usize;
                if cached_strip
                    .as_ref()
                    .is_none_or(|(idx, _)| *idx != strip_idx)
                {
                    let strip_rows = info.rows_per_strip.min(
                        info.height
                            .saturating_sub((strip_idx as u32) * info.rows_per_strip),
                    ) as usize;
                    let expected = strip_rows
                        .checked_mul(row_bytes)
                        .filter(|&n| n <= MAX_DECODED_STRIP_BYTES)
                        .ok_or_else(|| "TIFF strip decoded size exceeds cap".to_owned())?;
                    let mut decoded =
                        read_and_decode_strip(r, info, strip_idx, expected, file_len)?;
                    if info.predictor == 2 {
                        undo_horizontal_predictor(
                            &mut decoded,
                            info.width as usize,
                            strip_rows,
                            spp,
                            bytes_per_sample,
                            endian.little,
                        );
                    }
                    cached_strip = Some((strip_idx, decoded));
                }
                let (_, strip_buf) = cached_strip
                    .as_ref()
                    .ok_or_else(|| "missing strip buffer".to_owned())?;
                let start = row_in_strip * row_bytes;
                let end = start + row_bytes;
                if end > strip_buf.len() {
                    return Err("decoded TIFF strip shorter than expected".to_owned());
                }
                write_chunky_row(
                    &strip_buf[start..end],
                    &x_map,
                    spp,
                    bytes_per_sample,
                    endian.little,
                    info,
                    alpha_info,
                    &mut rgba[oy * (out_w as usize) * 4..(oy + 1) * (out_w as usize) * 4],
                );
            }
        }
    } else {
        // PlanarConfiguration == 2: separate strips per channel plane.
        let needed_channels: Vec<usize> = {
            let mut chs: Vec<usize> = (0..base_ch).collect();
            if let Some((a_idx, _)) = alpha_info {
                chs.push(a_idx);
            }
            chs
        };
        let row_bytes = (info.width as usize)
            .checked_mul(bytes_per_sample)
            .ok_or_else(|| "planar TIFF row size overflow".to_owned())?;
        let mut planes: Vec<Vec<u8>> = vec![vec![0u8; out_pixels]; needed_channels.len()];

        for (p_pos, &ch) in needed_channels.iter().enumerate() {
            let mut cached_strip: Option<(usize, Vec<u8>)> = None;
            for (oy, &sy) in y_map.iter().enumerate() {
                let local_strip = (sy / info.rows_per_strip) as usize;
                let strip_idx = ch * strips_per_plane + local_strip;
                let row_in_strip = (sy % info.rows_per_strip) as usize;
                let row_slice: Vec<u8> = if info.compression == 1 && info.predictor == 1 {
                    let strip_off = *info
                        .strip_offsets
                        .get(strip_idx)
                        .ok_or_else(|| "planar strip offset out of range".to_owned())?;
                    let row_off = strip_off
                        .checked_add((row_in_strip as u64).saturating_mul(row_bytes as u64))
                        .ok_or_else(|| "planar row offset overflow".to_owned())?;
                    if row_off.saturating_add(row_bytes as u64) > file_len {
                        return Err("planar TIFF row past EOF".to_owned());
                    }
                    r.seek(SeekFrom::Start(row_off))
                        .map_err(|e| format!("planar seek failed: {e}"))?;
                    let mut buf = vec![0u8; row_bytes];
                    r.read_exact(&mut buf)
                        .map_err(|e| format!("planar read failed: {e}"))?;
                    buf
                } else {
                    if cached_strip
                        .as_ref()
                        .is_none_or(|(idx, _)| *idx != strip_idx)
                    {
                        let strip_rows = info.rows_per_strip.min(
                            info.height
                                .saturating_sub((local_strip as u32) * info.rows_per_strip),
                        ) as usize;
                        let expected = strip_rows
                            .checked_mul(row_bytes)
                            .filter(|&n| n <= MAX_DECODED_STRIP_BYTES)
                            .ok_or_else(|| "planar strip exceeds cap".to_owned())?;
                        let mut decoded =
                            read_and_decode_strip(r, info, strip_idx, expected, file_len)?;
                        if info.predictor == 2 {
                            undo_horizontal_predictor(
                                &mut decoded,
                                info.width as usize,
                                strip_rows,
                                1,
                                bytes_per_sample,
                                endian.little,
                            );
                        }
                        cached_strip = Some((strip_idx, decoded));
                    }
                    let (_, strip_buf) = cached_strip
                        .as_ref()
                        .ok_or_else(|| "missing planar strip".to_owned())?;
                    let start = row_in_strip * row_bytes;
                    let end = start + row_bytes;
                    if end > strip_buf.len() {
                        return Err("planar strip truncated".to_owned());
                    }
                    strip_buf[start..end].to_vec()
                };
                let dst_row =
                    &mut planes[p_pos][oy * (out_w as usize)..(oy + 1) * (out_w as usize)];
                for (ox, &sx) in x_map.iter().enumerate() {
                    dst_row[ox] = sample_to_u8(&row_slice, sx, bytes_per_sample, endian.little);
                }
            }
        }

        let has_alpha = alpha_info.is_some();
        let premul = alpha_info.is_some_and(|(_, pm)| pm);
        for i in 0..out_pixels {
            let a = if has_alpha {
                planes[needed_channels.len() - 1][i]
            } else {
                255
            };
            let (mut r_ch, mut g_ch, mut b_ch) = match info.photometric {
                0 => {
                    let g = 255 - planes[0][i];
                    (g, g, g)
                }
                1 => {
                    let g = planes[0][i];
                    (g, g, g)
                }
                2 => (planes[0][i], planes[1][i], planes[2][i]),
                3 => palette_rgb(info.color_map.as_deref(), planes[0][i]),
                5 => cmyk_tiff_to_rgb(planes[0][i], planes[1][i], planes[2][i], planes[3][i]),
                _ => (0, 0, 0),
            };
            if premul && a > 0 && a < 255 {
                r_ch = unpremul(r_ch, a);
                g_ch = unpremul(g_ch, a);
                b_ch = unpremul(b_ch, a);
            }
            let o = i * 4;
            rgba[o] = r_ch;
            rgba[o + 1] = g_ch;
            rgba[o + 2] = b_ch;
            rgba[o + 3] = a;
        }
    }

    // Guard against files whose extra alpha channel is completely zeroed out (common in print RIP
    // spot/mask exports mistakenly flagged as ExtraSamples=2).
    if alpha_info.is_some() && rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        for p in rgba.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }

    RgbaImage::from_raw(out_w, out_h, rgba).ok_or_else(|| "failed to assemble TIFF RGBA".to_owned())
}

fn write_chunky_row(
    row: &[u8],
    x_map: &[usize],
    spp: usize,
    bytes_per_sample: usize,
    little: bool,
    info: &TiffPageInfo,
    alpha_info: Option<(usize, bool)>,
    dst_rgba: &mut [u8],
) {
    let pixel_stride = spp * bytes_per_sample;
    for (ox, &sx) in x_map.iter().enumerate() {
        let base = sx * pixel_stride;
        let ch = |c: usize| -> u8 { sample_to_u8(&row[base..], c, bytes_per_sample, little) };
        let (mut r_ch, mut g_ch, mut b_ch) = match info.photometric {
            0 => {
                let g = 255 - ch(0);
                (g, g, g)
            }
            1 => {
                let g = ch(0);
                (g, g, g)
            }
            2 => (ch(0), ch(1), ch(2)),
            3 => palette_rgb(info.color_map.as_deref(), ch(0)),
            5 => cmyk_tiff_to_rgb(ch(0), ch(1), ch(2), ch(3)),
            _ => (0, 0, 0),
        };
        let a = if let Some((a_idx, premul)) = alpha_info {
            let av = ch(a_idx);
            if premul && av > 0 && av < 255 {
                r_ch = unpremul(r_ch, av);
                g_ch = unpremul(g_ch, av);
                b_ch = unpremul(b_ch, av);
            }
            av
        } else {
            255
        };
        let o = ox * 4;
        dst_rgba[o] = r_ch;
        dst_rgba[o + 1] = g_ch;
        dst_rgba[o + 2] = b_ch;
        dst_rgba[o + 3] = a;
    }
}

#[inline]
fn sample_to_u8(slice: &[u8], index: usize, bytes_per_sample: usize, little: bool) -> u8 {
    if bytes_per_sample == 1 {
        slice[index]
    } else {
        let o = index * 2;
        if little { slice[o + 1] } else { slice[o] }
    }
}

#[inline]
fn cmyk_tiff_to_rgb(c: u8, m: u8, y: u8, k: u8) -> (u8, u8, u8) {
    // Standard TIFF PhotometricInterpretation=5 (Separated CMYK): 0 = 0% ink, 255 = 100% ink.
    let inv_k = u32::from(255 - k);
    let r = (u32::from(255 - c) * inv_k / 255) as u8;
    let g = (u32::from(255 - m) * inv_k / 255) as u8;
    let b = (u32::from(255 - y) * inv_k / 255) as u8;
    (r, g, b)
}

#[inline]
fn unpremul(v: u8, a: u8) -> u8 {
    ((u16::from(v) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8
}

fn palette_rgb(color_map: Option<&[u16]>, idx: u8) -> (u8, u8, u8) {
    let Some(map) = color_map else {
        return (idx, idx, idx);
    };
    let i = usize::from(idx);
    let r = (map.get(i).copied().unwrap_or(0) >> 8) as u8;
    let g = (map.get(256 + i).copied().unwrap_or(0) >> 8) as u8;
    let b = (map.get(512 + i).copied().unwrap_or(0) >> 8) as u8;
    (r, g, b)
}

fn read_and_decode_strip(
    r: &mut (impl Read + Seek),
    info: &TiffPageInfo,
    strip_idx: usize,
    expected_len: usize,
    file_len: u64,
) -> Result<Vec<u8>, String> {
    let off = *info
        .strip_offsets
        .get(strip_idx)
        .ok_or_else(|| "strip offset out of range".to_owned())?;
    let byte_count = usize::try_from(
        *info
            .strip_byte_counts
            .get(strip_idx)
            .ok_or_else(|| "strip byte count out of range".to_owned())?,
    )
    .map_err(|e| format!("strip size overflow: {e}"))?;
    if byte_count > MAX_STRIP_BYTES || off.saturating_add(byte_count as u64) > file_len {
        return Err("TIFF strip exceeds bounds".to_owned());
    }
    r.seek(SeekFrom::Start(off))
        .map_err(|e| format!("strip seek failed: {e}"))?;
    let mut raw = vec![0u8; byte_count];
    r.read_exact(&mut raw)
        .map_err(|e| format!("strip read failed: {e}"))?;

    match info.compression {
        1 => Ok(raw),
        32_773 => {
            let mut out = vec![0u8; expected_len];
            decode_packbits(&raw, &mut out)?;
            Ok(out)
        }
        5 => decode_tiff_lzw(&raw, expected_len),
        other => Err(format!("unsupported streaming compression {other}")),
    }
}

fn decode_packbits(src: &[u8], dst: &mut [u8]) -> Result<(), String> {
    let mut si = 0usize;
    let mut di = 0usize;
    while si < src.len() && di < dst.len() {
        let header = src[si].cast_signed();
        si += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            if si + count > src.len() {
                return Err("TIFF PackBits literal overrun".to_owned());
            }
            let take = count.min(dst.len() - di);
            dst[di..di + take].copy_from_slice(&src[si..si + take]);
            si += count;
            di += take;
        } else if header != -128 {
            let count = (1 - i32::from(header)) as usize;
            if si >= src.len() {
                return Err("TIFF PackBits run missing value".to_owned());
            }
            let val = src[si];
            si += 1;
            let take = count.min(dst.len() - di);
            dst[di..di + take].fill(val);
            di += take;
        }
    }
    Ok(())
}

/// Decodes TIFF 6.0 MSB-first variable-bit-width LZW (early code-width bump at `511`, `1023`, `2047`).
#[expect(
    clippy::too_many_lines,
    reason = "self-contained MSB-first TIFF LZW decompressor with bit reader and bounds-checked table"
)]
fn decode_tiff_lzw(src: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    const CLEAR: u16 = 256;
    const EOI: u16 = 257;
    const FIRST_CODE: usize = 258;
    const MAX_TABLE: usize = 4096;

    struct BitReader<'a> {
        data: &'a [u8],
        byte_pos: usize,
        bit_buf: u64,
        bits_left: u32,
    }
    impl BitReader<'_> {
        fn read_bits(&mut self, width: u32) -> Option<u16> {
            while self.bits_left < width {
                let &b = self.data.get(self.byte_pos)?;
                self.byte_pos += 1;
                self.bit_buf = (self.bit_buf << 8) | u64::from(b);
                self.bits_left += 8;
            }
            self.bits_left -= width;
            let mask = (1u64 << width) - 1;
            Some(((self.bit_buf >> self.bits_left) & mask) as u16)
        }
    }

    let mut br = BitReader {
        data: src,
        byte_pos: 0,
        bit_buf: 0,
        bits_left: 0,
    };
    let mut prefix = vec![0u16; MAX_TABLE];
    let mut suffix = vec![0u8; MAX_TABLE];
    let mut next_code = FIRST_CODE;
    let mut code_width = 9u32;
    let mut old_code: Option<u16> = None;
    let mut stack = Vec::with_capacity(256);
    let mut out = Vec::with_capacity(expected_len.min(MAX_DECODED_STRIP_BYTES));

    let emit_code = |mut code: u16,
                     prefix: &[u16],
                     suffix: &[u8],
                     stack: &mut Vec<u8>,
                     out: &mut Vec<u8>|
     -> Result<u8, String> {
        stack.clear();
        let mut steps = 0usize;
        while code >= 256 {
            let idx = usize::from(code);
            if idx >= MAX_TABLE || steps > MAX_TABLE {
                return Err("corrupt TIFF LZW dictionary reference".to_owned());
            }
            stack.push(suffix[idx]);
            code = prefix[idx];
            steps += 1;
        }
        let first_byte = code as u8;
        stack.push(first_byte);
        for &b in stack.iter().rev() {
            if out.len() < expected_len {
                out.push(b);
            }
        }
        Ok(first_byte)
    };

    while out.len() < expected_len {
        let Some(code) = br.read_bits(code_width) else {
            break;
        };
        if code == EOI {
            break;
        }
        if code == CLEAR {
            next_code = FIRST_CODE;
            code_width = 9;
            old_code = None;
            continue;
        }
        let Some(prev) = old_code else {
            if code >= 256 {
                return Err("corrupt TIFF LZW initial code".to_owned());
            }
            out.push(code as u8);
            old_code = Some(code);
            continue;
        };
        let c_usize = usize::from(code);
        let first_byte = match c_usize.cmp(&next_code) {
            std::cmp::Ordering::Less => emit_code(code, &prefix, &suffix, &mut stack, &mut out)?,
            std::cmp::Ordering::Equal => {
                // KwKwK case.
                let first = emit_code(prev, &prefix, &suffix, &mut stack, &mut out)?;
                if out.len() < expected_len {
                    out.push(first);
                }
                first
            }
            std::cmp::Ordering::Greater => {
                return Err("corrupt TIFF LZW out-of-range code".to_owned());
            }
        };
        if next_code < MAX_TABLE {
            prefix[next_code] = prev;
            suffix[next_code] = first_byte;
            next_code += 1;
            // TIFF 6.0 early-change rule: bump bit width one code earlier than GIF.
            if (next_code == 511 || next_code == 1023 || next_code == 2047) && code_width < 12 {
                code_width += 1;
            }
        }
        old_code = Some(code);
    }

    if out.len() < expected_len {
        out.resize(expected_len, 0);
    }
    Ok(out)
}

fn undo_horizontal_predictor(
    buf: &mut [u8],
    width: usize,
    rows: usize,
    spp: usize,
    bytes_per_sample: usize,
    little: bool,
) {
    let row_bytes = width * spp * bytes_per_sample;
    for r in 0..rows {
        let start = r * row_bytes;
        if start + row_bytes > buf.len() {
            break;
        }
        let row = &mut buf[start..start + row_bytes];
        if bytes_per_sample == 1 {
            for x in 1..width {
                for c in 0..spp {
                    let i = x * spp + c;
                    let prev = row[i - spp];
                    row[i] = row[i].wrapping_add(prev);
                }
            }
        } else {
            for x in 1..width {
                for c in 0..spp {
                    let i = (x * spp + c) * 2;
                    let p = i - spp * 2;
                    let (cur_v, prev_v) = if little {
                        (
                            u16::from_le_bytes([row[i], row[i + 1]]),
                            u16::from_le_bytes([row[p], row[p + 1]]),
                        )
                    } else {
                        (
                            u16::from_be_bytes([row[i], row[i + 1]]),
                            u16::from_be_bytes([row[p], row[p + 1]]),
                        )
                    };
                    let sum = cur_v.wrapping_add(prev_v);
                    let bytes = if little {
                        sum.to_le_bytes()
                    } else {
                        sum.to_be_bytes()
                    };
                    row[i] = bytes[0];
                    row[i + 1] = bytes[1];
                }
            }
        }
    }
}

fn apply_orientation(img: RgbaImage, orientation: u16) -> RgbaImage {
    use image::imageops::{flip_horizontal, flip_vertical, rotate90, rotate180, rotate270};
    match orientation {
        2 => flip_horizontal(&img),
        3 => rotate180(&img),
        4 => flip_vertical(&img),
        5 => flip_horizontal(&rotate90(&img)),
        6 => rotate90(&img),
        7 => flip_horizontal(&rotate270(&img)),
        8 => rotate270(&img),
        _ => img,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn push_ifd_entry(buf: &mut Vec<u8>, tag: u16, typ: u16, count: u32, val: u32) {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&typ.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    }

    fn build_synthetic_print_tiff(
        photometric: u16,
        spp: u16,
        extra: &[u16],
        pixel: &[u8],
    ) -> Vec<u8> {
        let w = 4u32;
        let h = 4u32;
        let mut pixels = Vec::new();
        for _ in 0..(w * h) {
            pixels.extend_from_slice(pixel);
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42u16.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes()); // IFD at offset 8

        let num_tags = if extra.is_empty() { 9u16 } else { 10u16 };
        let ifd_size = 2 + usize::from(num_tags) * 12 + 4;
        let bps_off = (8 + ifd_size) as u32;
        let extra_off = bps_off + u32::from(spp) * 2;
        let data_off = extra_off + (extra.len() as u32) * 2;

        buf.extend_from_slice(&num_tags.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_IMAGE_WIDTH, 4, 1, w);
        push_ifd_entry(&mut buf, TAG_IMAGE_LENGTH, 4, 1, h);
        push_ifd_entry(&mut buf, TAG_BITS_PER_SAMPLE, 3, u32::from(spp), bps_off);
        push_ifd_entry(&mut buf, TAG_COMPRESSION, 3, 1, 1);
        push_ifd_entry(&mut buf, TAG_PHOTOMETRIC, 3, 1, u32::from(photometric));
        push_ifd_entry(&mut buf, TAG_STRIP_OFFSETS, 4, 1, data_off);
        push_ifd_entry(&mut buf, TAG_SAMPLES_PER_PIXEL, 3, 1, u32::from(spp));
        push_ifd_entry(&mut buf, TAG_ROWS_PER_STRIP, 4, 1, h);
        push_ifd_entry(&mut buf, TAG_STRIP_BYTE_COUNTS, 4, 1, pixels.len() as u32);
        if !extra.is_empty() {
            if extra.len() == 1 {
                push_ifd_entry(&mut buf, TAG_EXTRA_SAMPLES, 3, 1, u32::from(extra[0]));
            } else if extra.len() == 2 {
                let packed = u32::from(extra[0]) | (u32::from(extra[1]) << 16);
                push_ifd_entry(&mut buf, TAG_EXTRA_SAMPLES, 3, 2, packed);
            } else {
                push_ifd_entry(
                    &mut buf,
                    TAG_EXTRA_SAMPLES,
                    3,
                    extra.len() as u32,
                    extra_off,
                );
            }
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

        for _ in 0..spp {
            buf.extend_from_slice(&8u16.to_le_bytes());
        }
        for &ex in extra {
            buf.extend_from_slice(&ex.to_le_bytes());
        }
        buf.extend_from_slice(&pixels);
        buf
    }

    #[test]
    fn decodes_five_channel_rgb_plus_two_spot_print_tiff_opaque() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("uv_print.tif");
        // RGB=(200, 120, 40) + 2 unspecified spot ink channels=(0, 255) -> must stay opaque!
        let bytes = build_synthetic_print_tiff(2, 5, &[0, 0], &[200, 120, 40, 0, 255]);
        std::fs::write(&p, bytes).unwrap();

        let decoded = decode(&p, 0, 800, false).expect("5-ch RGB+spot TIFF should decode");
        assert_eq!(decoded.image.dimensions(), (4, 4));
        assert_eq!(decoded.image.get_pixel(1, 1).0, [200, 120, 40, 255]);
        assert!(
            decoded
                .meta
                .iter()
                .any(|(k, v)| k == "Color" && v.contains("+2 spot")),
            "meta: {:?}",
            decoded.meta
        );
    }

    #[test]
    fn decodes_five_channel_cmyk_plus_alpha_print_tiff() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cmyk_alpha.tif");
        // Pure cyan in TIFF CMYK polarity: C=255, M=0, Y=0, K=0 -> RGB=(0, 255, 255), alpha=255.
        let bytes = build_synthetic_print_tiff(5, 5, &[2], &[255, 0, 0, 0, 255]);
        std::fs::write(&p, bytes).unwrap();

        let decoded = decode(&p, 0, 800, false).expect("5-ch CMYK+alpha TIFF should decode");
        assert_eq!(decoded.image.get_pixel(2, 2).0, [0, 255, 255, 255]);
        assert!(
            decoded
                .meta
                .iter()
                .any(|(k, v)| k == "Color" && v.contains("CMYK") && v.contains("+alpha")),
            "meta: {:?}",
            decoded.meta
        );
    }

    #[test]
    fn rejects_cyclic_ifd_tiff_without_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cyclic.tif");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42u16.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // 0 entries
        buf.extend_from_slice(&8u32.to_le_bytes()); // points back to itself!
        std::fs::write(&p, buf).unwrap();

        let err = decode(&p, 0, 800, false).err().unwrap_or_default();
        assert!(err.contains("cyclic"), "unexpected err: {err}");
    }
}
