//! Spatial operations. Distances and areas are measured on the WGS84 ellipsoid,
//! never in degrees.

use std::collections::HashMap;

use geo::buffer::{BufferStyle, LineCap, LineJoin};
use geo::{
    Bearing, BooleanOps, Buffer, Coord, Destination, Distance, Euclidean, Geodesic, GeodesicArea,
    Geometry, Intersects, Length, LineString, MapCoords, MultiLineString, MultiPoint, MultiPolygon,
    Point, Polygon, Relate, Simplify, unary_union,
};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{AABB, RTree};
use serde_json::Value;

use crate::expr::{num, to_num};
use crate::model::{
    Feature, Layer, Props, Res, anchor, as_lines, as_points, as_polygons, from_lines,
    from_polygons, normalize,
};

const METERS_PER_DEGREE: f64 = 111_320.0;

pub fn area_km2(g: &Geometry<f64>) -> f64 {
    as_polygons(g).map_or(0.0, |p| p.geodesic_area_signed().abs() / 1e6)
}

pub fn length_km(g: &Geometry<f64>) -> f64 {
    as_lines(g).map_or(0.0, |l| Geodesic.length(&l) / 1e3)
}

/// `50km`, `200m`, `3mi`, `100ft`. A bare number is rejected: guessing units is how
/// 50-degree buffers happen.
pub fn parse_distance(s: &str) -> Res<f64> {
    let split = s
        .find(|c: char| c.is_ascii_alphabetic())
        .ok_or_else(|| format!("distance `{s}` needs a unit: m, km, mi or ft"))?;
    let (n, unit) = s.split_at(split);
    let n: f64 = n
        .trim()
        .parse()
        .map_err(|_| format!("bad distance `{s}`"))?;
    let factor = match unit {
        "m" => 1.0,
        "km" => 1e3,
        "mi" => 1609.344,
        "ft" => 0.3048,
        _ => return Err(format!("unknown unit `{unit}`; use m, km, mi or ft")),
    };
    Ok(n * factor)
}

/// Azimuthal equidistant plane around one feature: true distances from its centre.
struct LocalPlane {
    center: Point<f64>,
}

impl LocalPlane {
    fn forward(&self, c: Coord<f64>) -> Coord<f64> {
        let p = Point::from(c);
        let d = Geodesic.distance(self.center, p);
        if d == 0.0 {
            return Coord { x: 0.0, y: 0.0 };
        }
        let b = Geodesic.bearing(self.center, p).to_radians();
        Coord {
            x: d * b.sin(),
            y: d * b.cos(),
        }
    }

    fn inverse(&self, c: Coord<f64>) -> Coord<f64> {
        let p = Geodesic.destination(self.center, c.x.atan2(c.y).to_degrees(), c.x.hypot(c.y));
        // Keep the ring continuous across the antimeridian.
        let mut x = p.x();
        while x - self.center.x() > 180.0 {
            x -= 360.0;
        }
        while x - self.center.x() < -180.0 {
            x += 360.0;
        }
        Coord { x, y: p.y() }
    }
}

/// Projects a ring or line. Long edges are split so that a border drawn along a parallel
/// stays there; points that fall together (edges along a pole) are dropped, because
/// thousands of zero-length segments make the offset quadratic.
fn project(plane: &LocalPlane, line: &LineString<f64>) -> LineString<f64> {
    const STEP: f64 = 0.5;
    const SAME_POINT_M: f64 = 0.01;
    let mut out: Vec<Coord<f64>> = Vec::with_capacity(line.0.len());
    let mut push = |c: Coord<f64>| {
        let p = plane.forward(c);
        if out
            .last()
            .is_none_or(|q| (p.x - q.x).hypot(p.y - q.y) > SAME_POINT_M)
        {
            out.push(p);
        }
    };
    for w in line.0.windows(2) {
        let (dx, dy) = (w[1].x - w[0].x, w[1].y - w[0].y);
        let n = (dx.abs().max(dy.abs()) / STEP).ceil().max(1.0) as usize;
        for i in 0..n {
            let t = i as f64 / n as f64;
            push(Coord {
                x: w[0].x + dx * t,
                y: w[0].y + dy * t,
            });
        }
    }
    if let Some(c) = line.0.last() {
        push(*c);
    }
    LineString::new(out)
}

fn circle(plane: &LocalPlane, meters: f64) -> Polygon<f64> {
    let ring = (0..64)
        .map(|i| {
            let a = std::f64::consts::TAU * f64::from(i) / 64.0;
            plane.inverse(Coord {
                x: meters * a.cos(),
                y: meters * a.sin(),
            })
        })
        .collect();
    Polygon::new(ring, vec![])
}

/// A shape around a pole has no simple lon/lat outline, so it is not attempted.
struct AroundPole;

fn buffer_one(g: &Geometry<f64>, meters: f64) -> Result<Option<Geometry<f64>>, AroundPole> {
    let poles = [Point::new(0.0, 90.0), Point::new(0.0, -90.0)];
    if let Some(points) = as_points(g) {
        if meters <= 0.0 {
            return Ok(None);
        }
        let mut circles = Vec::with_capacity(points.len());
        for center in points {
            if poles
                .iter()
                .any(|p| Geodesic.distance(center, *p) <= meters)
            {
                return Err(AroundPole);
            }
            circles.push(circle(&LocalPlane { center }, meters));
        }
        let merged = match circles.len() {
            1 => MultiPolygon::new(circles),
            _ => unary_union(&circles),
        };
        return Ok(from_polygons(merged).map(normalize));
    }
    let Some(center) = anchor(g) else {
        return Ok(None);
    };
    let plane = LocalPlane { center };
    let style = BufferStyle::new(meters)
        .line_join(LineJoin::Round(0.1))
        .line_cap(LineCap::Round(0.1));
    // Detail far below the offset does not show in the result but costs a lot of time.
    let detail = meters.abs() * 0.001;
    let reaches_pole = |gap: &dyn Fn(Point<f64>) -> f64| {
        poles
            .iter()
            .any(|p| gap(Point::from(plane.forward(p.0))) <= meters.max(0.0))
    };
    // The pole is checked first: a slit running to it would stall the offset itself.
    let flat = if let Some(p) = as_polygons(g) {
        let p: MultiPolygon<f64> = p
            .iter()
            .map(|p| {
                Polygon::new(
                    project(&plane, p.exterior()),
                    p.interiors().iter().map(|r| project(&plane, r)).collect(),
                )
            })
            .collect();
        if reaches_pole(&|pole| Euclidean.distance(&pole, &p)) {
            return Err(AroundPole);
        }
        p.simplify(detail).buffer_with_style(style)
    } else if let Some(l) = as_lines(g) {
        let l = MultiLineString::new(l.iter().map(|l| project(&plane, l)).collect());
        if reaches_pole(&|pole| Euclidean.distance(&pole, &l)) {
            return Err(AroundPole);
        }
        l.simplify(detail).buffer_with_style(style)
    } else {
        return Ok(None);
    };
    Ok(from_polygons(flat.map_coords(|c| plane.inverse(c))).map(normalize))
}

pub fn buffer(layer: &mut Layer, meters: f64, warnings: &mut Vec<String>) {
    let (mut far, mut polar) = (0, 0);
    for f in &mut layer.features {
        let Some(g) = f.geom.take() else { continue };
        f.geom = if let Ok(b) = buffer_one(&g, meters) {
            far += usize::from(as_points(&g).is_none() && radius_km(&g) > 1000.0);
            b
        } else {
            polar += 1;
            Some(g)
        };
    }
    if polar > 0 {
        warnings.push(format!(
            "buffer: {polar} feature(s) surround a pole and were left unchanged"
        ));
    }
    if far > 0 {
        warnings.push(format!(
            "buffer: {far} feature(s) reach over 1000 km from their centre; the offset there is approximate"
        ));
    }
    if layer
        .bbox()
        .is_some_and(|b| b.max().x > 180.0 || b.min().x < -180.0)
    {
        warnings.push("buffer: result crosses the antimeridian; longitudes run past 180".into());
    }
}

fn radius_km(g: &Geometry<f64>) -> f64 {
    use geo::{BoundingRect, CoordsIter};
    let (Some(c), Some(r)) = (anchor(g), g.bounding_rect()) else {
        return 0.0;
    };
    r.to_polygon()
        .exterior_coords_iter()
        .map(|p| Geodesic.distance(c, Point::from(p)))
        .fold(0.0, f64::max)
        / 1e3
}

pub fn simplify(layer: &mut Layer, meters: f64) {
    let eps = meters / METERS_PER_DEGREE;
    for f in &mut layer.features {
        f.geom = f.geom.take().map(|g| match g {
            Geometry::LineString(l) => Geometry::LineString(l.simplify(eps)),
            Geometry::MultiLineString(l) => Geometry::MultiLineString(l.simplify(eps)),
            Geometry::Polygon(p) => Geometry::Polygon(p.simplify(eps)),
            Geometry::MultiPolygon(p) => Geometry::MultiPolygon(p.simplify(eps)),
            other => other,
        });
    }
}

/// Merges features, optionally one result per value of `by`, summing the `sum` fields.
pub fn dissolve(layer: &Layer, by: Option<&str>, sum: &[String]) -> Layer {
    let mut order: Vec<(Value, Vec<&Feature>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for f in &layer.features {
        let key = by.map_or(Value::Null, |b| {
            f.props.get(b).cloned().unwrap_or(Value::Null)
        });
        let i = *index.entry(key.to_string()).or_insert_with(|| {
            order.push((key, Vec::new()));
            order.len() - 1
        });
        order[i].1.push(f);
    }
    let features = order
        .into_iter()
        .map(|(key, members)| {
            let mut props = Props::new();
            if let Some(b) = by {
                props.insert(b.to_string(), key);
            }
            props.insert("count".into(), Value::from(members.len()));
            for field in sum {
                let total: f64 = members
                    .iter()
                    .filter_map(|m| to_num(m.props.get(field)?))
                    .sum();
                props.insert(field.clone(), num(total));
            }
            Feature {
                geom: merge(members.iter().filter_map(|m| m.geom.as_ref())),
                props,
            }
        })
        .collect();
    Layer { features }
}

/// Union of polygons, or a collected multi-geometry for lines and points.
fn merge<'a>(geoms: impl Iterator<Item = &'a Geometry<f64>>) -> Option<Geometry<f64>> {
    let (mut polys, mut lines, mut points) = (Vec::new(), Vec::new(), Vec::new());
    for g in geoms {
        if let Some(p) = as_polygons(g) {
            polys.push(p);
        } else if let Some(l) = as_lines(g) {
            lines.extend(l.0);
        } else if let Some(p) = as_points(g) {
            points.extend(p);
        }
    }
    if !polys.is_empty() {
        from_polygons(unary_union(&polys)).map(normalize)
    } else if !lines.is_empty() {
        from_lines(MultiLineString::new(lines))
    } else if !points.is_empty() {
        Some(Geometry::MultiPoint(MultiPoint::new(points)))
    } else {
        None
    }
}

type Entry = GeomWithData<Rectangle<[f64; 2]>, usize>;

/// Bounding-box index over another layer.
pub struct Index<'a> {
    layer: &'a Layer,
    tree: RTree<Entry>,
}

impl<'a> Index<'a> {
    pub fn new(layer: &'a Layer) -> Self {
        let entries = layer
            .features
            .iter()
            .enumerate()
            .filter_map(|(i, f)| Some(Entry::new(rect(f.geom.as_ref()?)?, i)))
            .collect();
        Index {
            layer,
            tree: RTree::bulk_load(entries),
        }
    }

    /// Features whose box touches `g`, in layer order so results are reproducible.
    fn candidates(&self, g: &Geometry<f64>) -> Vec<&'a Feature> {
        use geo::BoundingRect;
        let Some(r) = g.bounding_rect() else {
            return Vec::new();
        };
        let window = AABB::from_corners([r.min().x, r.min().y], [r.max().x, r.max().y]);
        let mut ids: Vec<usize> = self
            .tree
            .locate_in_envelope_intersecting(window)
            .map(|e| e.data)
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|i| &self.layer.features[i]).collect()
    }

    fn hits(&self, g: &Geometry<f64>) -> impl Iterator<Item = &'a Feature> {
        self.candidates(g)
            .into_iter()
            .filter(move |f| f.geom.as_ref().is_some_and(|o| o.intersects(g)))
    }

    fn mask(&self, g: &Geometry<f64>) -> MultiPolygon<f64> {
        let polys: Vec<_> = self
            .candidates(g)
            .into_iter()
            .filter_map(|f| as_polygons(f.geom.as_ref()?))
            .collect();
        match polys.len() {
            1 => polys.into_iter().next().expect("one polygon"),
            _ => unary_union(&polys),
        }
    }
}

fn rect(g: &Geometry<f64>) -> Option<Rectangle<[f64; 2]>> {
    use geo::BoundingRect;
    let r = g.bounding_rect()?;
    Some(Rectangle::from_corners(
        [r.min().x, r.min().y],
        [r.max().x, r.max().y],
    ))
}

pub fn require_polygons(layer: &Layer, op: &str) -> Res<()> {
    let ok = layer
        .features
        .iter()
        .filter_map(|f| f.geom.as_ref())
        .all(|g| as_polygons(g).is_some());
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{op}` needs a polygon layer; buffer points or lines first"
        ))
    }
}

/// `keep_inside`: clip to the mask. Otherwise erase the mask from the layer.
pub fn overlay(layer: Layer, mask: &Layer, keep_inside: bool) -> Layer {
    let index = Index::new(mask);
    let cut = |g: &Geometry<f64>| -> Option<Geometry<f64>> {
        let m = index.mask(g);
        if m.0.is_empty() {
            return (!keep_inside).then(|| g.clone());
        }
        if let Some(p) = as_polygons(g) {
            let r = if keep_inside {
                p.intersection(&m)
            } else {
                p.difference(&m)
            };
            from_polygons(r).map(normalize)
        } else if let Some(l) = as_lines(g) {
            from_lines(m.clip(&l, !keep_inside))
        } else {
            let kept: Vec<_> = as_points(g)?
                .into_iter()
                .filter(|p| m.intersects(p) == keep_inside)
                .collect();
            match kept.len() {
                0 => None,
                1 => Some(Geometry::Point(kept[0])),
                _ => Some(Geometry::MultiPoint(MultiPoint::new(kept))),
            }
        }
    };
    let features = layer
        .features
        .into_iter()
        .filter_map(|f| {
            let geom = cut(f.geom.as_ref()?)?;
            Some(Feature {
                geom: Some(geom),
                props: f.props,
            })
        })
        .collect();
    Layer { features }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Where {
    Intersects,
    Within,
    Outside,
}

pub fn select_by_location(layer: Layer, other: &Layer, rule: Where) -> Layer {
    let index = Index::new(other);
    let keep = |g: &Geometry<f64>| match rule {
        Where::Intersects => index.hits(g).next().is_some(),
        Where::Outside => index.hits(g).next().is_none(),
        Where::Within => {
            let m = index.mask(g);
            !m.0.is_empty() && m.relate(g).is_covers()
        }
    };
    let features = layer
        .features
        .into_iter()
        .filter(|f| f.geom.as_ref().is_some_and(keep))
        .collect();
    Layer { features }
}

pub struct JoinStats {
    pub matched: usize,
    pub ambiguous: usize,
}

/// Copies attributes from the polygon that contains each feature's anchor point.
pub fn join(layer: &mut Layer, other: &Layer, fields: &[String]) -> JoinStats {
    let index = Index::new(other);
    let taken: std::collections::HashSet<String> = layer.field_names().into_iter().collect();
    let names: Vec<(String, String)> = if fields.is_empty() {
        other.field_names()
    } else {
        fields.to_vec()
    }
    .into_iter()
    .map(|n| {
        let mut target = n.clone();
        while taken.contains(&target) {
            target.push_str("_2");
        }
        (n, target)
    })
    .collect();
    let mut stats = JoinStats {
        matched: 0,
        ambiguous: 0,
    };
    for f in &mut layer.features {
        let point = f.geom.as_ref().and_then(anchor).map(Geometry::Point);
        let hits: Vec<&Feature> = point.iter().flat_map(|p| index.hits(p)).collect();
        stats.matched += usize::from(!hits.is_empty());
        stats.ambiguous += usize::from(hits.len() > 1);
        for (source, target) in &names {
            let value = hits
                .first()
                .and_then(|h| h.props.get(source))
                .cloned()
                .unwrap_or(Value::Null);
            f.props.insert(target.clone(), value);
        }
    }
    stats
}

pub fn count_into(layer: &mut Layer, other: &Layer, name: &str) {
    let index = Index::new(other);
    for f in &mut layer.features {
        let n = f.geom.as_ref().map_or(0, |g| index.hits(g).count());
        f.props.insert(name.to_string(), Value::from(n));
    }
}
