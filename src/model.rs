//! In-memory layers. Every geometry is WGS84 lon/lat, whatever the source CRS was,
//! so no operation can silently mix coordinate systems.

use std::collections::BTreeMap;

use geo::orient::Direction;
use geo::{
    BoundingRect, Coord, Geometry, InteriorPoint, LineString, MultiLineString, MultiPolygon,
    Orient, Point, Rect,
};
use serde_json::{Map, Value};

pub type Res<T> = Result<T, String>;
pub type Props = Map<String, Value>;

#[derive(Clone, Debug)]
pub struct Feature {
    pub geom: Option<Geometry<f64>>,
    pub props: Props,
}

#[derive(Clone, Debug, Default)]
pub struct Layer {
    pub features: Vec<Feature>,
}

impl Layer {
    /// Union of all property names, in first-seen order.
    pub fn field_names(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut names = Vec::new();
        for f in &self.features {
            for k in f.props.keys() {
                if !seen.contains(k.as_str()) {
                    seen.insert(k.clone());
                    names.push(k.clone());
                }
            }
        }
        names
    }

    pub fn bbox(&self) -> Option<Rect<f64>> {
        self.features
            .iter()
            .filter_map(|f| f.geom.as_ref()?.bounding_rect())
            .reduce(|a, b| {
                Rect::new(
                    Coord {
                        x: a.min().x.min(b.min().x),
                        y: a.min().y.min(b.min().y),
                    },
                    Coord {
                        x: a.max().x.max(b.max().x),
                        y: a.max().y.max(b.max().y),
                    },
                )
            })
    }

    pub fn kinds(&self) -> BTreeMap<&'static str, usize> {
        let mut kinds = BTreeMap::new();
        for g in self.features.iter().filter_map(|f| f.geom.as_ref()) {
            *kinds.entry(kind(g)).or_insert(0) += 1;
        }
        kinds
    }

    /// Fails with a hint when a field does not exist, instead of matching nothing.
    pub fn require_field(&self, name: &str) -> Res<()> {
        let names = self.field_names();
        if self.features.is_empty() || names.iter().any(|n| n == name) {
            return Ok(());
        }
        Err(unknown_field(name, &names))
    }
}

fn unknown_field(name: &str, names: &[String]) -> String {
    let needle = name.to_lowercase();
    let mut close: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| n.eq_ignore_ascii_case(name))
        .collect();
    if close.is_empty() {
        close = names
            .iter()
            .map(String::as_str)
            .filter(|n| n.to_lowercase().contains(&needle))
            .take(6)
            .collect();
    }
    if close.is_empty() {
        let shown: Vec<&str> = names.iter().map(String::as_str).take(20).collect();
        let more = names.len().saturating_sub(shown.len());
        let tail = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        format!("unknown field `{name}`; fields: {}{tail}", shown.join(", "))
    } else {
        format!("unknown field `{name}`; did you mean {}?", close.join(", "))
    }
}

pub fn kind(g: &Geometry<f64>) -> &'static str {
    match g {
        Geometry::Point(_) => "Point",
        Geometry::MultiPoint(_) => "MultiPoint",
        Geometry::Line(_) | Geometry::LineString(_) => "LineString",
        Geometry::MultiLineString(_) => "MultiLineString",
        Geometry::Polygon(_) | Geometry::Rect(_) | Geometry::Triangle(_) => "Polygon",
        Geometry::MultiPolygon(_) => "MultiPolygon",
        Geometry::GeometryCollection(_) => "GeometryCollection",
    }
}

/// Gives polygons the standard winding (outer ring counter-clockwise), which the
/// geodesic area and the union code rely on.
pub fn normalize(g: Geometry<f64>) -> Geometry<f64> {
    match g {
        Geometry::Polygon(p) => Geometry::Polygon(p.orient(Direction::Default)),
        Geometry::MultiPolygon(p) => Geometry::MultiPolygon(p.orient(Direction::Default)),
        other => other,
    }
}

pub fn as_polygons(g: &Geometry<f64>) -> Option<MultiPolygon<f64>> {
    match g {
        Geometry::Polygon(p) => Some(MultiPolygon::new(vec![p.clone()])),
        Geometry::MultiPolygon(p) => Some(p.clone()),
        Geometry::Rect(r) => Some(MultiPolygon::new(vec![r.to_polygon()])),
        Geometry::Triangle(t) => Some(MultiPolygon::new(vec![t.to_polygon()])),
        _ => None,
    }
}

pub fn as_lines(g: &Geometry<f64>) -> Option<MultiLineString<f64>> {
    match g {
        Geometry::Line(l) => Some(MultiLineString::new(vec![LineString::from(*l)])),
        Geometry::LineString(l) => Some(MultiLineString::new(vec![l.clone()])),
        Geometry::MultiLineString(l) => Some(l.clone()),
        _ => None,
    }
}

pub fn as_points(g: &Geometry<f64>) -> Option<Vec<Point<f64>>> {
    match g {
        Geometry::Point(p) => Some(vec![*p]),
        Geometry::MultiPoint(p) => Some(p.0.clone()),
        _ => None,
    }
}

/// A point guaranteed to lie on the geometry (a centroid may fall outside).
pub fn anchor(g: &Geometry<f64>) -> Option<Point<f64>> {
    match g {
        Geometry::Point(p) => Some(*p),
        other => other.interior_point(),
    }
}

/// Drops the `Multi` wrapper from single-part results and removes empty ones.
pub fn from_polygons(mut p: MultiPolygon<f64>) -> Option<Geometry<f64>> {
    match p.0.len() {
        0 => None,
        1 => Some(Geometry::Polygon(p.0.remove(0))),
        _ => Some(Geometry::MultiPolygon(p)),
    }
}

pub fn from_lines(mut l: MultiLineString<f64>) -> Option<Geometry<f64>> {
    match l.0.len() {
        0 => None,
        1 => Some(Geometry::LineString(l.0.remove(0))),
        _ => Some(Geometry::MultiLineString(l)),
    }
}
