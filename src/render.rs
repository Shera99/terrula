//! CPU map renderer: one optional base layer, one data layer, PNG out.
//! The legend is returned as text, so no fonts are bundled and agents can read it.

use std::collections::HashMap;
use std::path::Path;

use geo::{Coord, Geometry, LineString, Polygon};
use serde_json::Value;
use tiny_skia::{Color, FillRule, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

use crate::expr::to_num;
use crate::io::cell;
use crate::model::{Feature, Layer, Res, as_lines, as_points, as_polygons};
use crate::report::short;

type Rgb = (u8, u8, u8);

const WATER: Rgb = (222, 235, 242);
const LAND: Rgb = (246, 243, 236);
const BORDER: Rgb = (176, 170, 156);
const ACCENT: Rgb = (214, 84, 58);
const NO_DATA: Rgb = (205, 205, 205);
/// Light-to-dark sequence that also reads correctly in greyscale.
const SEQUENTIAL: [Rgb; 5] = [
    (253, 231, 188),
    (249, 187, 118),
    (236, 125, 78),
    (190, 62, 73),
    (104, 24, 66),
];
const CATEGORIES: [Rgb; 8] = [
    (68, 119, 170),
    (238, 102, 119),
    (34, 136, 51),
    (204, 187, 68),
    (102, 204, 238),
    (170, 51, 119),
    (221, 132, 82),
    (120, 120, 160),
];

pub struct Options {
    pub width: u32,
    pub color: Option<String>,
    pub size: f32,
}

#[derive(Clone, Copy)]
enum Projection {
    /// Equal-area world map: polygons keep honest relative sizes.
    EqualEarth,
    /// Plain lon/lat with longitudes narrowed for the map's middle latitude.
    Local { k: f64 },
}

impl Projection {
    fn apply(self, c: Coord<f64>) -> Coord<f64> {
        match self {
            Projection::Local { k } => Coord {
                x: c.x.to_radians() * k,
                y: c.y.to_radians(),
            },
            Projection::EqualEarth => {
                const A: [f64; 4] = [1.340_264, -0.081_106, 0.000_893, 0.003_796];
                let root3 = 3f64.sqrt();
                let t = (root3 / 2.0 * c.y.to_radians().sin()).asin();
                let (t2, t6) = (t * t, t.powi(6));
                let d = 9.0 * A[3] * t6 * t2 + 7.0 * A[2] * t6 + 3.0 * A[1] * t2 + A[0];
                Coord {
                    x: 2.0 * root3 * c.x.to_radians() * t.cos() / (3.0 * d),
                    y: t * (A[3] * t6 * t2 + A[2] * t6 + A[1] * t2 + A[0]),
                }
            }
        }
    }
}

struct Canvas {
    map: Pixmap,
    proj: Projection,
    scale: f64,
    left: f64,
    top: f64,
}

impl Canvas {
    fn at(&self, c: Coord<f64>) -> (f32, f32) {
        let p = self.proj.apply(c);
        (
            ((p.x - self.left) * self.scale) as f32,
            ((self.top - p.y) * self.scale) as f32,
        )
    }

    fn ring(&self, pb: &mut PathBuilder, line: &LineString<f64>, close: bool) {
        for (i, c) in line.0.iter().enumerate() {
            let (x, y) = self.at(*c);
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if close && !line.0.is_empty() {
            pb.close();
        }
    }

    fn polygon(&mut self, p: &Polygon<f64>, fill: Rgb, edge: Option<(Rgb, f32)>) {
        let mut pb = PathBuilder::new();
        self.ring(&mut pb, p.exterior(), true);
        for hole in p.interiors() {
            self.ring(&mut pb, hole, true);
        }
        let Some(path) = pb.finish() else { return };
        self.map.fill_path(
            &path,
            &paint(fill, 255),
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
        if let Some((color, width)) = edge {
            self.map.stroke_path(
                &path,
                &paint(color, 255),
                &stroke(width),
                Transform::identity(),
                None,
            );
        }
    }

    fn line(&mut self, l: &LineString<f64>, color: Rgb, alpha: u8, width: f32) {
        let mut pb = PathBuilder::new();
        self.ring(&mut pb, l, false);
        if let Some(path) = pb.finish() {
            self.map.stroke_path(
                &path,
                &paint(color, alpha),
                &stroke(width),
                Transform::identity(),
                None,
            );
        }
    }

    fn dot(&mut self, c: Coord<f64>, color: Rgb, radius: f32) {
        let (x, y) = self.at(c);
        for (r, fill) in [(radius + 1.2, (255, 255, 255)), (radius, color)] {
            if let Some(path) = PathBuilder::from_circle(x, y, r) {
                self.map.fill_path(
                    &path,
                    &paint(fill, 255),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
    }

    fn feature(&mut self, g: &Geometry<f64>, color: Rgb, edge: Rgb, size: f32) {
        let hair = (self.map.width() as f32 / 1600.0).max(0.6);
        if let Some(polys) = as_polygons(g) {
            for p in &polys {
                self.polygon(p, color, Some((edge, hair)));
            }
        } else if let Some(lines) = as_lines(g) {
            for l in &lines {
                self.line(l, color, 255, size * 0.5);
            }
        } else {
            for p in as_points(g).unwrap_or_default() {
                self.dot(p.0, color, size);
            }
        }
    }
}

fn paint(c: Rgb, alpha: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c.0, c.1, c.2, alpha);
    p.anti_alias = true;
    p
}

fn stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

/// Draws the map and returns the legend.
#[allow(clippy::many_single_char_names)] // w, s, e, n are the compass sides.
pub fn render(layer: &Layer, base: Option<&Layer>, opt: &Options, path: &Path) -> Res<String> {
    let data = layer.bbox();
    let frame = data
        .or_else(|| base.and_then(Layer::bbox))
        .ok_or("nothing to draw: the layer has no geometry")?;
    let (mut w, mut s, mut e, mut n) = (frame.min().x, frame.min().y, frame.max().x, frame.max().y);
    let world = e - w > 200.0;
    if world {
        (w, s, e, n) = (-180.0, -90.0, 180.0, 90.0);
    } else {
        // Padding, and a minimum span so a single point still gets a visible area.
        let pad = ((e - w).max(n - s) * 0.05).max(0.02);
        (w, e) = (w - pad, e + pad);
        (s, n) = ((s - pad).max(-90.0), (n + pad).min(90.0));
    }
    let proj = if world {
        Projection::EqualEarth
    } else {
        Projection::Local {
            k: f64::midpoint(s, n).to_radians().cos().max(0.05),
        }
    };
    let mid = f64::midpoint(s, n);
    let (left, right) = if world {
        (
            proj.apply(Coord { x: w, y: 0.0 }).x,
            proj.apply(Coord { x: e, y: 0.0 }).x,
        )
    } else {
        (
            proj.apply(Coord { x: w, y: mid }).x,
            proj.apply(Coord { x: e, y: mid }).x,
        )
    };
    let top = proj.apply(Coord { x: 0.0, y: n }).y;
    let bottom = proj.apply(Coord { x: 0.0, y: s }).y;
    let scale = f64::from(opt.width) / (right - left);
    let height = ((top - bottom) * scale).round().clamp(16.0, 8192.0) as u32;
    let mut canvas = Canvas {
        map: Pixmap::new(opt.width, height).ok_or("image size is out of range")?,
        proj,
        scale,
        left,
        top,
    };

    if world {
        canvas.map.fill(Color::WHITE);
        let globe = globe_outline();
        canvas.polygon(&globe, WATER, None);
        for d in (-150_i32..=150).step_by(30) {
            let x = f64::from(d);
            canvas.line(&meridian(x), (255, 255, 255), 150, 1.0);
            if d.abs() <= 60 {
                let row = LineString::from(vec![(-180.0, x), (180.0, x)]);
                canvas.line(&row, (255, 255, 255), 150, 1.0);
            }
        }
    } else {
        canvas
            .map
            .fill(Color::from_rgba8(WATER.0, WATER.1, WATER.2, 255));
    }
    for g in base
        .iter()
        .flat_map(|b| &b.features)
        .filter_map(|f| f.geom.as_ref())
    {
        canvas.feature(g, LAND, BORDER, opt.size);
    }
    let (colors, legend) = colorize(layer, opt.color.as_deref())?;
    for (f, color) in layer.features.iter().zip(&colors) {
        if let Some(g) = &f.geom {
            canvas.feature(g, *color, (255, 255, 255), opt.size);
        }
    }
    canvas
        .map
        .save_png(path)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(format!("{}x{height}{legend}", opt.width))
}

fn meridian(lon: f64) -> LineString<f64> {
    (-90..=90).step_by(3).map(|y| (lon, f64::from(y))).collect()
}

fn globe_outline() -> Polygon<f64> {
    let mut ring = meridian(-180.0).0;
    ring.extend(meridian(180.0).0.into_iter().rev());
    Polygon::new(LineString::new(ring), vec![])
}

fn colorize(layer: &Layer, field: Option<&str>) -> Res<(Vec<Rgb>, String)> {
    let Some(field) = field else {
        return Ok((vec![ACCENT; layer.features.len()], String::new()));
    };
    layer.require_field(field)?;
    let value = |f: &Feature| f.props.get(field).cloned().unwrap_or(Value::Null);
    let values: Vec<Value> = layer.features.iter().map(value).collect();
    let mut nums: Vec<f64> = values
        .iter()
        .filter(|v| v.is_number())
        .filter_map(to_num)
        .collect();
    let filled = values.iter().filter(|v| !v.is_null()).count();
    if !nums.is_empty() && nums.len() == filled {
        nums.sort_by(f64::total_cmp);
        let breaks = quantile_breaks(&nums);
        let class = |n: f64| breaks.iter().take_while(|b| n > **b).count();
        let ramp = |i: usize| {
            // Few classes still span the whole ramp.
            let last = breaks.len().max(1);
            SEQUENTIAL[i * (SEQUENTIAL.len() - 1) / last]
        };
        let colors = values
            .iter()
            .map(|v| to_num(v).map_or(NO_DATA, |n| ramp(class(n))))
            .collect();
        let mut parts: Vec<String> = breaks
            .iter()
            .enumerate()
            .map(|(i, b)| format!("{} <={}", hex(ramp(i)), short(*b)))
            .collect();
        parts.push(format!(
            "{} <={}",
            hex(ramp(breaks.len())),
            short(nums[nums.len() - 1])
        ));
        return Ok((colors, legend(field, parts, filled < values.len())));
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for v in values.iter().filter(|v| !v.is_null()) {
        let t = cell(v);
        let n = counts.entry(t.clone()).or_insert(0);
        if *n == 0 {
            order.push(t);
        }
        *n += 1;
    }
    order.sort_by_key(|t| std::cmp::Reverse(counts[t]));
    let shown = order.len().min(CATEGORIES.len());
    let palette: HashMap<&str, Rgb> = order
        .iter()
        .take(shown)
        .zip(CATEGORIES)
        .map(|(t, c)| (t.as_str(), c))
        .collect();
    let colors = values
        .iter()
        .map(|v| palette.get(cell(v).as_str()).copied().unwrap_or(NO_DATA))
        .collect();
    let parts = order
        .iter()
        .take(shown)
        .zip(CATEGORIES)
        .map(|(t, c)| format!("{} {t}", hex(c)))
        .collect();
    let rest = filled < values.len() || order.len() > shown;
    Ok((colors, legend(field, parts, rest)))
}

/// Upper bounds of all classes but the last; repeated values collapse into one class.
fn quantile_breaks(sorted: &[f64]) -> Vec<f64> {
    let max = sorted[sorted.len() - 1];
    let classes = SEQUENTIAL.len();
    let mut breaks: Vec<f64> = (1..classes)
        .map(|i| sorted[(sorted.len() * i / classes).saturating_sub(1)])
        .filter(|b| *b < max)
        .collect();
    breaks.dedup();
    breaks
}

fn legend(field: &str, mut parts: Vec<String>, other: bool) -> String {
    if other {
        parts.push(format!("{} other/no data", hex(NO_DATA)));
    }
    format!("\nlegend {field}: {}", parts.join(" | "))
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaks_cover_skewed_and_constant_data() {
        assert_eq!(quantile_breaks(&[5.0]), Vec::<f64>::new());
        assert_eq!(quantile_breaks(&[1.0; 10]), Vec::<f64>::new());
        let v: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(quantile_breaks(&v), vec![2.0, 4.0, 6.0, 8.0]);
        assert_eq!(quantile_breaks(&[0.0, 0.0, 0.0, 0.0, 9.0]), vec![0.0]);
    }

    #[test]
    fn equal_earth_matches_reference_width() {
        // Published half-width of the Equal Earth projection on a unit sphere.
        let p = Projection::EqualEarth.apply(Coord { x: 180.0, y: 0.0 });
        assert!((p.x - 2.706_63).abs() < 1e-4, "{}", p.x);
        assert!(p.y.abs() < 1e-12);
    }
}
