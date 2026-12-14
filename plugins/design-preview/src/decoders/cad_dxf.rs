//! Pure-Rust dark-blueprint 2D/3D vector renderer for AutoCAD ASCII DXF (`.dxf`) drawings.
//!
//! Streams group-code pairs from the `ENTITIES` section (`LINE`, `LWPOLYLINE`, `POLYLINE`/`VERTEX`,
//! `CIRCLE`, `ARC`, `ELLIPSE`, `POINT`, `SPLINE`), respects AutoCAD Color Index colors,
//! preserves aspect ratio with subtle blueprint grid lines, and reports entity count, layer count,
//! and drawing extents.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use image::{Rgba, RgbaImage};

use super::{DecodedPreview, MAX_FULL_READ};

/// Maximum polyline segments generated per DXF file (protects against huge civil-CAD maps).
const MAX_SEGMENTS: usize = 350_000;
/// Maximum standalone `POINT` entities collected per DXF file.
const MAX_POINTS: usize = 100_000;
/// Maximum canvas edge for DXF blueprint rasterization.
const MAX_DXF_SIDE: u32 = 1400;

#[derive(Clone, Copy)]
struct Segment {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    color_idx: i32,
}

#[derive(Default)]
struct DxfScene {
    segments: Vec<Segment>,
    points: Vec<(f64, f64, i32)>,
    layers: BTreeSet<String>,
    entity_count: usize,
}

impl DxfScene {
    fn push_seg(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, color_idx: i32) {
        if self.segments.len() < MAX_SEGMENTS
            && x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
        {
            self.segments.push(Segment {
                x0,
                y0,
                x1,
                y1,
                color_idx,
            });
        }
    }

    fn push_circle_arc(
        &mut self,
        cx: f64,
        cy: f64,
        r: f64,
        start_deg: f64,
        end_deg: f64,
        full_circle: bool,
        color_idx: i32,
    ) {
        if !cx.is_finite()
            || !cy.is_finite()
            || !r.is_finite()
            || r <= 0.0
            || !start_deg.is_finite()
            || !end_deg.is_finite()
        {
            return;
        }
        let sweep_deg = if full_circle {
            360.0
        } else {
            let d = (end_deg - start_deg).rem_euclid(360.0);
            if d <= 1e-6 { 360.0 } else { d }
        };
        let steps = ((sweep_deg / 6.0).ceil() as usize).clamp(8, 72);
        let start_rad = start_deg.rem_euclid(360.0).to_radians();
        let sweep_rad = sweep_deg.to_radians();
        let mut prev_x = cx + r * start_rad.cos();
        let mut prev_y = cy + r * start_rad.sin();
        for i in 1..=steps {
            let a = start_rad + sweep_rad * (i as f64 / steps as f64);
            let nx = cx + r * a.cos();
            let ny = cy + r * a.sin();
            self.push_seg(prev_x, prev_y, nx, ny, color_idx);
            prev_x = nx;
            prev_y = ny;
        }
    }
}

/// Decodes and renders an AutoCAD ASCII DXF drawing into a dark-blueprint PNG preview.
pub(crate) fn decode(path: &Path, max_side: u32) -> Result<DecodedPreview, String> {
    let scene = parse_dxf(path)?;
    if scene.segments.is_empty() && scene.points.is_empty() {
        return Err("DXF contains no supported vector entities".to_owned());
    }

    let (min_x, min_y, max_x, max_y) = compute_extents(&scene)?;
    let dx = (max_x - min_x).max(1e-6);
    let dy = (max_y - min_y).max(1e-6);

    let side = max_side.clamp(320, MAX_DXF_SIDE);
    let aspect = (dx / dy).clamp(0.35, 2.8);
    let (width, height) = if aspect >= 1.0 {
        (side, ((f64::from(side) / aspect).round() as u32).max(240))
    } else {
        (((f64::from(side) * aspect).round() as u32).max(240), side)
    };

    let image = render_blueprint(&scene, min_x, min_y, max_x, max_y, width, height);
    let meta = vec![
        ("Format".to_owned(), "AutoCAD DXF".to_owned()),
        ("Entities".to_owned(), scene.entity_count.to_string()),
        ("Layers".to_owned(), scene.layers.len().max(1).to_string()),
        ("Extents".to_owned(), format!("{dx:.1} × {dy:.1}")),
    ];

    Ok(DecodedPreview {
        image,
        page: 0,
        pages: 1,
        meta,
    })
}

fn compute_extents(scene: &DxfScene) -> Result<(f64, f64, f64, f64), String> {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for s in &scene.segments {
        min_x = min_x.min(s.x0).min(s.x1);
        max_x = max_x.max(s.x0).max(s.x1);
        min_y = min_y.min(s.y0).min(s.y1);
        max_y = max_y.max(s.y0).max(s.y1);
    }
    for &(x, y, _) in &scene.points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    if !min_x.is_finite() || !max_x.is_finite() {
        return Err("DXF extents are empty".to_owned());
    }
    Ok((min_x, min_y, max_x, max_y))
}

#[derive(Default)]
struct EntityBuilder {
    kind: String,
    layer: String,
    color_idx: i32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    radius: f64,
    ratio: f64,
    start_ang: f64,
    end_ang: f64,
    flags: i32,
    pts: Vec<(f64, f64)>,
    pending_x: Option<f64>,
    in_polyline: bool,
    poly_closed: bool,
    poly_color_idx: i32,
    poly_pts: Vec<(f64, f64)>,
}

impl EntityBuilder {
    fn reset_entity(&mut self, kind: String) {
        self.kind = kind;
        self.layer.clear();
        self.color_idx = 7;
        self.x0 = 0.0;
        self.y0 = 0.0;
        self.x1 = 0.0;
        self.y1 = 0.0;
        self.radius = 0.0;
        self.ratio = 1.0;
        self.start_ang = 0.0;
        self.end_ang = std::f64::consts::TAU;
        self.flags = 0;
        self.pts.clear();
        self.pending_x = None;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles every supported DXF entity kind in one clear match"
    )]
    fn flush(&mut self, scene: &mut DxfScene) {
        if self.kind.is_empty() {
            return;
        }
        if !self.layer.is_empty() {
            scene.layers.insert(self.layer.clone());
        }
        match self.kind.as_str() {
            "LINE" => {
                scene.entity_count += 1;
                scene.push_seg(self.x0, self.y0, self.x1, self.y1, self.color_idx);
            }
            "LWPOLYLINE" | "SPLINE" => {
                if self.pts.len() >= 2 {
                    scene.entity_count += 1;
                    for pair in self.pts.windows(2) {
                        scene.push_seg(pair[0].0, pair[0].1, pair[1].0, pair[1].1, self.color_idx);
                    }
                    if (self.flags & 1) != 0
                        && let (Some(&first), Some(&last)) = (self.pts.first(), self.pts.last())
                    {
                        scene.push_seg(last.0, last.1, first.0, first.1, self.color_idx);
                    }
                }
            }
            "POLYLINE" => {
                self.in_polyline = true;
                self.poly_closed = (self.flags & 1) != 0;
                self.poly_color_idx = self.color_idx;
                self.poly_pts.clear();
            }
            "VERTEX" if self.in_polyline => {
                if self.poly_pts.len() < MAX_SEGMENTS && self.x0.is_finite() && self.y0.is_finite()
                {
                    self.poly_pts.push((self.x0, self.y0));
                }
            }
            "SEQEND" if self.in_polyline => {
                if self.poly_pts.len() >= 2 {
                    scene.entity_count += 1;
                    for pair in self.poly_pts.windows(2) {
                        scene.push_seg(
                            pair[0].0,
                            pair[0].1,
                            pair[1].0,
                            pair[1].1,
                            self.poly_color_idx,
                        );
                    }
                    if self.poly_closed
                        && let (Some(&first), Some(&last)) =
                            (self.poly_pts.first(), self.poly_pts.last())
                    {
                        scene.push_seg(last.0, last.1, first.0, first.1, self.poly_color_idx);
                    }
                }
                self.in_polyline = false;
                self.poly_pts.clear();
            }
            "CIRCLE" => {
                scene.entity_count += 1;
                scene.push_circle_arc(
                    self.x0,
                    self.y0,
                    self.radius,
                    0.0,
                    360.0,
                    true,
                    self.color_idx,
                );
            }
            "ARC" => {
                scene.entity_count += 1;
                scene.push_circle_arc(
                    self.x0,
                    self.y0,
                    self.radius,
                    self.start_ang,
                    self.end_ang,
                    false,
                    self.color_idx,
                );
            }
            "ELLIPSE" => {
                scene.entity_count += 1;
                let a = (self.x1 * self.x1 + self.y1 * self.y1).sqrt();
                if !a.is_finite()
                    || a <= 0.0
                    || !self.ratio.is_finite()
                    || !self.start_ang.is_finite()
                    || !self.end_ang.is_finite()
                {
                    self.kind.clear();
                    return;
                }
                let b = a * self.ratio.abs().clamp(0.01, 10.0);
                let rot = self.y1.atan2(self.x1);
                let (s_rot, c_rot) = rot.sin_cos();
                let steps = 48usize;
                let t0 = self.start_ang.rem_euclid(std::f64::consts::TAU);
                let span = (self.end_ang - self.start_ang).rem_euclid(std::f64::consts::TAU);
                let span = if span <= 1e-6 {
                    std::f64::consts::TAU
                } else {
                    span
                };
                let eval = |t: f64| -> (f64, f64) {
                    let lx = a * t.cos();
                    let ly = b * t.sin();
                    (
                        self.x0 + lx * c_rot - ly * s_rot,
                        self.y0 + lx * s_rot + ly * c_rot,
                    )
                };
                let (mut px, mut py) = eval(t0);
                for i in 1..=steps {
                    let t = t0 + span * (i as f64 / steps as f64);
                    let (nx, ny) = eval(t);
                    scene.push_seg(px, py, nx, ny, self.color_idx);
                    px = nx;
                    py = ny;
                }
            }
            "POINT" => {
                scene.entity_count += 1;
                if scene.points.len() < MAX_POINTS && self.x0.is_finite() && self.y0.is_finite() {
                    scene.points.push((self.x0, self.y0, self.color_idx));
                }
            }
            _ => {}
        }
        self.kind.clear();
    }
}

#[expect(clippy::too_many_lines, reason = "streaming DXF group-code parser")]
fn parse_dxf(path: &Path) -> Result<DxfScene, String> {
    let file = File::open(path).map_err(|e| format!("open DXF failed: {e}"))?;
    let mut reader = BufReader::new(file.take(MAX_FULL_READ));
    let mut scene = DxfScene::default();
    let mut builder = EntityBuilder::default();
    let mut in_entities = false;
    let mut expect_section_name = false;

    let mut code_line = String::new();
    let mut val_line = String::new();

    for _ in 0..4_000_000 {
        code_line.clear();
        val_line.clear();
        if (&mut reader)
            .take(8 * 1024)
            .read_line(&mut code_line)
            .unwrap_or(0)
            == 0
        {
            break;
        }
        if (&mut reader)
            .take(8 * 1024)
            .read_line(&mut val_line)
            .unwrap_or(0)
            == 0
        {
            break;
        }
        let Ok(code) = code_line.trim().parse::<i32>() else {
            continue;
        };
        let val = val_line.trim();

        if code == 0 {
            if in_entities {
                builder.flush(&mut scene);
            }
            if val.eq_ignore_ascii_case("SECTION") {
                expect_section_name = true;
            } else if val.eq_ignore_ascii_case("ENDSEC") {
                in_entities = false;
                expect_section_name = false;
            } else if val.eq_ignore_ascii_case("EOF") {
                break;
            } else if in_entities {
                builder.reset_entity(val.to_ascii_uppercase());
            }
            continue;
        }

        if expect_section_name && code == 2 {
            expect_section_name = false;
            in_entities = val.eq_ignore_ascii_case("ENTITIES");
            continue;
        }

        if !in_entities || builder.kind.is_empty() {
            continue;
        }

        match code {
            8 => val.clone_into(&mut builder.layer),
            62 => {
                if let Ok(c) = val.parse::<i32>() {
                    builder.color_idx = c;
                }
            }
            70 => {
                if let Ok(f) = val.parse::<i32>() {
                    builder.flags = f;
                }
            }
            10 => {
                if let Ok(x) = val.parse::<f64>()
                    && x.is_finite()
                {
                    if matches!(builder.kind.as_str(), "LWPOLYLINE" | "SPLINE") {
                        builder.pending_x = Some(x);
                    } else {
                        builder.x0 = x;
                    }
                }
            }
            20 => {
                if let Ok(y) = val.parse::<f64>()
                    && y.is_finite()
                {
                    if matches!(builder.kind.as_str(), "LWPOLYLINE" | "SPLINE") {
                        if let Some(px) = builder.pending_x.take()
                            && builder.pts.len() < MAX_SEGMENTS
                        {
                            builder.pts.push((px, y));
                        }
                    } else {
                        builder.y0 = y;
                    }
                }
            }
            11 => {
                if let Ok(x) = val.parse::<f64>()
                    && x.is_finite()
                {
                    builder.x1 = x;
                }
            }
            21 => {
                if let Ok(y) = val.parse::<f64>()
                    && y.is_finite()
                {
                    builder.y1 = y;
                }
            }
            40 => {
                if let Ok(r) = val.parse::<f64>()
                    && r.is_finite()
                {
                    if builder.kind == "ELLIPSE" {
                        builder.ratio = r;
                    } else {
                        builder.radius = r;
                    }
                }
            }
            41 if builder.kind == "ELLIPSE" => {
                if let Ok(v) = val.parse::<f64>()
                    && v.is_finite()
                {
                    builder.start_ang = v;
                }
            }
            42 if builder.kind == "ELLIPSE" => {
                if let Ok(v) = val.parse::<f64>()
                    && v.is_finite()
                {
                    builder.end_ang = v;
                }
            }
            50 => {
                if let Ok(a) = val.parse::<f64>()
                    && a.is_finite()
                {
                    builder.start_ang = a;
                }
            }
            51 => {
                if let Ok(a) = val.parse::<f64>()
                    && a.is_finite()
                {
                    builder.end_ang = a;
                }
            }
            _ => {}
        }
    }

    if in_entities {
        builder.flush(&mut scene);
    }
    Ok(scene)
}

/// Maps AutoCAD Color Index color to bright dark-blueprint RGB colors.
const fn cad_color(color_idx: i32) -> [u8; 3] {
    match color_idx.abs() {
        1 => [255, 92, 92],   // Red
        2 => [255, 224, 92],  // Yellow
        3 => [98, 232, 132],  // Green
        4 => [86, 224, 245],  // Cyan
        5 => [110, 168, 255], // Blue
        6 => [236, 128, 255], // Magenta
        8 | 9 => [150, 164, 184],
        30 => [255, 164, 84], // Orange
        _ => [226, 236, 250], // Crisp blueprint white-blue
    }
}

fn render_blueprint(
    scene: &DxfScene,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    width: u32,
    height: u32,
) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(width, height, Rgba([15, 21, 32, 255]));

    // Subtle CAD blueprint grid lines.
    let grid_step = (width.min(height) / 14).max(24);
    for x in (grid_step..width).step_by(grid_step as usize) {
        for y in 0..height {
            img.put_pixel(x, y, Rgba([22, 31, 48, 255]));
        }
    }
    for y in (grid_step..height).step_by(grid_step as usize) {
        for x in 0..width {
            img.put_pixel(x, y, Rgba([22, 31, 48, 255]));
        }
    }

    let pad = 28.0;
    let draw_w = (f64::from(width) - pad * 2.0).max(1.0);
    let draw_h = (f64::from(height) - pad * 2.0).max(1.0);
    let dx = (max_x - min_x).max(1e-6);
    let dy = (max_y - min_y).max(1e-6);
    let scale = (draw_w / dx).min(draw_h / dy);
    let off_x = (f64::from(width) - dx * scale) * 0.5;
    let off_y = (f64::from(height) - dy * scale) * 0.5;

    let to_px = |wx: f64, wy: f64| -> (f64, f64) {
        let px = off_x + (wx - min_x) * scale;
        let py = f64::from(height) - (off_y + (wy - min_y) * scale);
        (px, py)
    };

    for seg in &scene.segments {
        let (x0, y0) = to_px(seg.x0, seg.y0);
        let (x1, y1) = to_px(seg.x1, seg.y1);
        let col = cad_color(seg.color_idx);
        draw_aa_line(&mut img, x0, y0, x1, y1, col);
    }

    for &(wx, wy, color_idx) in &scene.points {
        let (px, py) = to_px(wx, wy);
        let col = cad_color(color_idx);
        let ix = px.round() as i32;
        let py_i = py.round() as i32;
        for dy_i in -1..=1 {
            for dx_i in -1..=1 {
                blend_pixel(&mut img, ix + dx_i, py_i + dy_i, col, 1.0);
            }
        }
    }

    img
}

/// Cohen–Sutherland 2D line segment clipping against `[0, max_x] × [0, max_y]`.
fn clip_segment(
    mut x0: f64,
    mut y0: f64,
    mut x1: f64,
    mut y1: f64,
    max_x: f64,
    max_y: f64,
) -> Option<(f64, f64, f64, f64)> {
    const LEFT: u8 = 1;
    const RIGHT: u8 = 2;
    const BOTTOM: u8 = 4;
    const TOP: u8 = 8;

    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let outcode = |x: f64, y: f64| -> u8 {
        let mut c = 0u8;
        if x < 0.0 {
            c |= LEFT;
        } else if x > max_x {
            c |= RIGHT;
        }
        if y < 0.0 {
            c |= BOTTOM;
        } else if y > max_y {
            c |= TOP;
        }
        c
    };

    let mut c0 = outcode(x0, y0);
    let mut c1 = outcode(x1, y1);
    for _ in 0..8 {
        if (c0 | c1) == 0 {
            return Some((x0, y0, x1, y1));
        }
        if (c0 & c1) != 0 {
            return None;
        }
        let out = if c0 != 0 { c0 } else { c1 };
        let (x, y) = if (out & TOP) != 0 {
            (x0 + (x1 - x0) * (max_y - y0) / (y1 - y0), max_y)
        } else if (out & BOTTOM) != 0 {
            (x0 + (x1 - x0) * (0.0 - y0) / (y1 - y0), 0.0)
        } else if (out & RIGHT) != 0 {
            (max_x, y0 + (y1 - y0) * (max_x - x0) / (x1 - x0))
        } else {
            (0.0, y0 + (y1 - y0) * (0.0 - x0) / (x1 - x0))
        };
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if out == c0 {
            x0 = x;
            y0 = y;
            c0 = outcode(x0, y0);
        } else {
            x1 = x;
            y1 = y;
            c1 = outcode(x1, y1);
        }
    }
    None
}

/// Crisp anti-aliased Xiaolin Wu line rasterizer with viewport clipping.
fn draw_aa_line(img: &mut RgbaImage, x0: f64, y0: f64, x1: f64, y1: f64, col: [u8; 3]) {
    let max_x = f64::from(img.width().saturating_sub(1));
    let max_y = f64::from(img.height().saturating_sub(1));
    let Some((mut x0, mut y0, mut x1, mut y1)) = clip_segment(x0, y0, x1, y1, max_x, max_y) else {
        return;
    };
    let steep = (y1 - y0).abs() > (x1 - x0).abs();
    if steep {
        std::mem::swap(&mut x0, &mut y0);
        std::mem::swap(&mut x1, &mut y1);
    }
    if x0 > x1 {
        std::mem::swap(&mut x0, &mut x1);
        std::mem::swap(&mut y0, &mut y1);
    }
    let dx = x1 - x0;
    let dy = y1 - y0;
    let gradient = if dx.abs() < 1e-6 { 0.0 } else { dy / dx };

    let x_start = x0.floor() as i32;
    let x_end = x1.ceil() as i32;
    let mut inter_y = y0 + gradient * (f64::from(x_start) - x0);

    for x in x_start..=x_end {
        let y_int = inter_y.floor() as i32;
        let frac = inter_y - f64::from(y_int);
        let a0 = (1.0 - frac) as f32;
        let a1 = frac as f32;
        if steep {
            blend_pixel(img, y_int, x, col, a0);
            blend_pixel(img, y_int + 1, x, col, a1);
        } else {
            blend_pixel(img, x, y_int, col, a0);
            blend_pixel(img, x, y_int + 1, col, a1);
        }
        inter_y += gradient;
    }
}

#[inline]
fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, col: [u8; 3], alpha: f32) {
    let w = img.width().cast_signed();
    let h = img.height().cast_signed();
    if x < 0 || y < 0 || x >= w || y >= h || alpha <= 0.01 {
        return;
    }
    let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
    let raw: &mut [u8] = img.as_mut();
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    raw[o] = (f32::from(col[0]) * a + f32::from(raw[o]) * inv) as u8;
    raw[o + 1] = (f32::from(col[1]) * a + f32::from(raw[o + 1]) * inv) as u8;
    raw[o + 2] = (f32::from(col[2]) * a + f32::from(raw[o + 2]) * inv) as u8;
    raw[o + 3] = 255;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_synthetic_dxf_drawing_with_layers_and_entities() {
        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("part.dxf");
        let content = "\
0
SECTION
2
ENTITIES
0
LINE
8
OUTLINE
62
4
10
0.0
20
0.0
11
100.0
21
0.0
0
CIRCLE
8
HOLES
62
1
10
50.0
20
50.0
40
20.0
0
LWPOLYLINE
8
OUTLINE
70
1
10
0.0
20
0.0
10
100.0
20
0.0
10
100.0
20
100.0
10
0.0
20
100.0
0
ENDSEC
0
EOF
";
        std::fs::write(&dxf, content).unwrap();
        let res = decode(&dxf, 400).expect("DXF renders");
        assert!(res.meta.iter().any(|(k, v)| k == "Entities" && v == "3"));
        assert!(res.meta.iter().any(|(k, v)| k == "Layers" && v == "2"));
        // Verify bright colored vector pixels were drawn onto the dark blueprint canvas!
        let lit = res
            .image
            .pixels()
            .filter(|p| p.0[0] > 120 || p.0[1] > 120 || p.0[2] > 120)
            .count();
        assert!(
            lit > 100,
            "expected rendered DXF vectors, only {lit} lit pixels"
        );
    }

    #[test]
    fn handles_extreme_arc_angles_and_non_finite_values_without_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("extreme_arc.dxf");
        let content = "\
0
SECTION
2
ENTITIES
0
ARC
10
0.0
20
0.0
40
50.0
50
1e20
51
0.0
0
LINE
10
NaN
20
0.0
11
10.0
21
10.0
0
ENDSEC
0
EOF
";
        std::fs::write(&dxf, content).unwrap();
        let res = decode(&dxf, 320).expect("extreme arc should render cleanly without hanging");
        assert!(res.image.width() >= 240);
    }
}
