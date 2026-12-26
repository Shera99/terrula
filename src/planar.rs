//! Boolean operations that keep every vertex.
//!
//! `geo` drops points in the middle of a straight edge. In the plane that changes nothing, but
//! areas are measured on the ellipsoid, where one long edge along the 49th parallel takes
//! 10,900 km2 from Canada compared with the same edge drawn in short steps.

use geo::orient::Direction;
use geo::{Coord, LineString, MultiPolygon, Orient, Polygon};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::core::solver::Solver;
use i_overlay::float::overlay::{FloatOverlay, OverlayOptions};

type Contour = Vec<[f64; 2]>;

pub fn union(shapes: &[MultiPolygon<f64>]) -> MultiPolygon<f64> {
    run(&contours(shapes), &[], OverlayRule::Subject)
}

pub fn intersection(a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) -> MultiPolygon<f64> {
    run(&contours([a]), &contours([b]), OverlayRule::Intersect)
}

pub fn difference(a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) -> MultiPolygon<f64> {
    run(&contours([a]), &contours([b]), OverlayRule::Difference)
}

/// Rings without the repeated last point; outlines one way round and holes the other.
fn contours<'a>(shapes: impl IntoIterator<Item = &'a MultiPolygon<f64>>) -> Vec<Contour> {
    let open = |r: &LineString<f64>| -> Contour {
        let n = r.0.len().saturating_sub(1);
        r.0[..n].iter().map(|c| [c.x, c.y]).collect()
    };
    let mut out = Vec::new();
    for p in shapes.into_iter().flatten() {
        let p = p.orient(Direction::Default);
        out.push(open(p.exterior()));
        out.extend(p.interiors().iter().map(open));
    }
    out
}

fn run(subject: &[Contour], clip: &[Contour], rule: OverlayRule) -> MultiPolygon<f64> {
    let mut options = OverlayOptions::ogc();
    options.preserve_input_collinear = true;
    options.preserve_output_collinear = true;
    let ring =
        |c: Contour| -> LineString<f64> { c.into_iter().map(|[x, y]| Coord { x, y }).collect() };
    FloatOverlay::with_subj_and_clip_custom(subject, clip, options, Solver::default())
        .overlay(rule, FillRule::NonZero)
        .into_iter()
        .filter_map(|shape| {
            let mut rings = shape.into_iter().map(ring);
            Some(Polygon::new(rings.next()?, rings.collect()))
        })
        .collect()
}
