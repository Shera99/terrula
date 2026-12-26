//! Readers and writers. Everything is converted to WGS84 lon/lat on the way in.

use std::fmt::Write as _;
use std::path::Path;

use dbase::FieldValue;
use geo::coordinate_position::{CoordPos, CoordinatePosition};
use geo::{
    Area, BoundingRect, Contains, Coord, CoordsIter, Geometry, MapCoords, MultiPolygon, Point,
    Polygon, Rect,
};
use geojson::GeoJson;
use proj4rs::Proj;
use serde_json::Value;

use crate::expr::num;
use crate::model::{Feature, Layer, Props, Res, anchor, from_polygons, normalize};

/// Larger inputs would not fit the in-memory model comfortably.
const MAX_BYTES: u64 = 512 * 1024 * 1024;

pub fn read(path: &Path, crs: Option<&str>) -> Res<Layer> {
    let shown = path.display();
    let size = std::fs::metadata(path)
        .map_err(|e| format!("cannot open {shown}: {e}"))?
        .len();
    if size > MAX_BYTES {
        return Err(format!(
            "{shown} is {} MB; the limit is 512 MB",
            size / 1_048_576
        ));
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let (mut layer, found) = match ext.as_str() {
        "geojson" | "json" => read_geojson(path)?,
        "csv" => (read_csv(path)?, None),
        "shp" => read_shapefile(path)?,
        _ => {
            return Err(format!(
                "{shown}: unsupported format; use .geojson, .json, .csv or .shp"
            ));
        }
    };
    let source = crs.map(str::to_string).or(found);
    if let Some(proj) = source.as_deref().map(proj_string).transpose()?.flatten() {
        reproject(&mut layer, &proj)?;
    }
    check_lonlat(&layer, &shown.to_string())?;
    for f in &mut layer.features {
        f.geom = f.geom.take().map(normalize);
    }
    Ok(layer)
}

fn check_lonlat(layer: &Layer, shown: &str) -> Res<()> {
    let Some(b) = layer.bbox() else { return Ok(()) };
    // A little slack: real files often run a hair past 180.
    if b.min().x < -361.0 || b.max().x > 361.0 || b.min().y < -90.01 || b.max().y > 90.01 {
        return Err(format!(
            "{shown}: coordinates are not lon/lat (x {:.0}..{:.0}, y {:.0}..{:.0}); pass the source CRS, e.g. crs=EPSG:3857",
            b.min().x,
            b.max().x,
            b.min().y,
            b.max().y
        ));
    }
    Ok(())
}

/// Turns `EPSG:32643`, an OGC URN or a `+proj=` string into a proj string.
/// `None` means the data is already lon/lat.
fn proj_string(crs: &str) -> Res<Option<String>> {
    if crs.trim_start().starts_with("+proj") {
        return Ok(Some(crs.to_string()));
    }
    if crs.to_uppercase().contains("CRS84") {
        return Ok(None);
    }
    let code: u32 = crs
        .rsplit(':')
        .next()
        .and_then(|c| c.trim().parse().ok())
        .ok_or_else(|| format!("cannot read CRS `{crs}`; use EPSG:<code> or a +proj string"))?;
    let utm = |zone: u32, south: bool, ellps: &str| {
        let s = if south { " +south" } else { "" };
        Some(format!(
            "+proj=utm +zone={zone}{s} {ellps} +units=m +no_defs"
        ))
    };
    Ok(match code {
        4326 | 4979 => None,
        3857 | 900_913 => Some(
            "+proj=merc +a=6378137 +b=6378137 +lat_ts=0 +lon_0=0 +x_0=0 +y_0=0 +k=1 +units=m +no_defs"
                .into(),
        ),
        32601..=32660 => utm(code - 32600, false, "+datum=WGS84"),
        32701..=32760 => utm(code - 32700, true, "+datum=WGS84"),
        25828..=25838 => utm(code - 25800, false, "+ellps=GRS80"),
        _ => {
            return Err(format!(
                "EPSG:{code} is not built in (4326, 3857, UTM 326xx/327xx/258xx are); pass its +proj string instead"
            ));
        }
    })
}

fn reproject(layer: &mut Layer, proj: &str) -> Res<()> {
    let src = Proj::from_proj_string(proj).map_err(|e| format!("bad CRS `{proj}`: {e}"))?;
    let dst =
        Proj::from_proj_string("+proj=longlat +datum=WGS84 +no_defs").map_err(|e| e.to_string())?;
    let in_degrees = src.is_latlong();
    for g in layer.features.iter_mut().filter_map(|f| f.geom.as_mut()) {
        *g = g.try_map_coords(|c| {
            let mut p = if in_degrees {
                (c.x.to_radians(), c.y.to_radians(), 0.0)
            } else {
                (c.x, c.y, 0.0)
            };
            proj4rs::transform::transform(&src, &dst, &mut p)
                .map_err(|e| format!("cannot reproject ({}, {}): {e}", c.x, c.y))?;
            Ok::<_, String>(geo::Coord {
                x: p.0.to_degrees(),
                y: p.1.to_degrees(),
            })
        })?;
    }
    Ok(())
}

fn read_geojson(path: &Path) -> Res<(Layer, Option<String>)> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let parsed: GeoJson = text
        .trim_start_matches('\u{feff}')
        .parse()
        .map_err(|e| format!("{shown} is not valid GeoJSON: {e}"))?;
    let (features, extra) = match parsed {
        GeoJson::FeatureCollection(c) => (c.features, c.foreign_members),
        GeoJson::Feature(f) => (vec![f], None),
        GeoJson::Geometry(g) => (vec![g.into()], None),
    };
    // Pre-RFC 7946 files still carry a `crs` member; ignoring it corrupts results.
    let crs = extra.and_then(|m| {
        Some(
            m.get("crs")?
                .get("properties")?
                .get("name")?
                .as_str()?
                .to_string(),
        )
    });
    let features = features
        .into_iter()
        .enumerate()
        .map(|(i, f)| {
            let geom = f
                .geometry
                .map(|g| Geometry::<f64>::try_from(g.value))
                .transpose()
                .map_err(|e| format!("{shown}: feature {i}: {e}"))?;
            Ok(Feature {
                geom: geom.filter(|g| g.coords_count() > 0),
                props: f.properties.unwrap_or_default(),
            })
        })
        .collect::<Res<_>>()?;
    Ok((Layer { features }, crs))
}

fn read_csv(path: &Path) -> Res<Layer> {
    let shown = path.display();
    let mut reader = csv::Reader::from_path(path).map_err(|e| format!("{shown}: {e}"))?;
    let headers = reader
        .headers()
        .map_err(|e| format!("{shown}: {e}"))?
        .clone();
    let find = |names: &[&str]| {
        headers
            .iter()
            .position(|h| names.contains(&h.trim().to_lowercase().as_str()))
    };
    let (Some(lon), Some(lat)) = (
        find(&["lon", "lng", "long", "longitude", "x"]),
        find(&["lat", "latitude", "y"]),
    ) else {
        return Err(format!(
            "{shown}: no lon/lat columns; found: {}",
            headers.iter().collect::<Vec<_>>().join(", ")
        ));
    };
    let mut features = Vec::new();
    for (i, row) in reader.records().enumerate() {
        let row = row.map_err(|e| format!("{shown}: {e}"))?;
        let cell = |c: usize| row.get(c).unwrap_or("").trim();
        let geom = match (cell(lon), cell(lat)) {
            ("", _) | (_, "") => None,
            (x, y) => {
                let parse = |s: &str| {
                    s.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| format!("{shown}: row {}: bad coordinate `{s}`", i + 2))
                };
                Some(Geometry::Point(Point::new(parse(x)?, parse(y)?)))
            }
        };
        let props = headers
            .iter()
            .enumerate()
            .filter(|(c, _)| *c != lon && *c != lat)
            .map(|(c, h)| (h.trim().to_string(), csv_value(cell(c))))
            .collect::<Props>();
        features.push(Feature { geom, props });
    }
    Ok(Layer { features })
}

fn csv_value(s: &str) -> Value {
    // `007` is an identifier, not the number 7.
    let digits = s.strip_prefix('-').unwrap_or(s);
    let padded = digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.");
    match s {
        "" => Value::Null,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ if padded || !digits.starts_with(|c: char| c.is_ascii_digit()) => Value::from(s),
        _ => s
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or_else(|| Value::from(s), num),
    }
}

fn read_shapefile(path: &Path) -> Res<(Layer, Option<String>)> {
    let shown = path.display();
    let err = |e: shapefile::Error| format!("{shown}: {e}");
    let mut reader = shapefile::Reader::from_path(path).map_err(err)?;
    // The record is a hash map, so take the column order from the table header.
    let columns: Vec<String> = dbase::Reader::from_path(path.with_extension("dbf"))
        .map(|r| r.fields().iter().map(|f| f.name().to_string()).collect())
        .unwrap_or_default();
    let mut features = Vec::new();
    for item in reader.iter_shapes_and_records() {
        let (shape, record) = item.map_err(err)?;
        let geom = match shape {
            shapefile::Shape::NullShape => None,
            shapefile::Shape::Polygon(p) => from_polygons(nest_rings(p.rings())),
            shapefile::Shape::PolygonM(p) => from_polygons(nest_rings(p.rings())),
            shapefile::Shape::PolygonZ(p) => from_polygons(nest_rings(p.rings())),
            s => Some(Geometry::<f64>::try_from(s).map_err(err)?),
        };
        let props = columns
            .iter()
            .filter_map(|c| Some((c.clone(), dbf_value(record.get(c)?))))
            .collect();
        features.push(Feature { geom, props });
    }
    let crs =
        match std::fs::read_to_string(path.with_extension("prj")) {
            Ok(wkt) => Some(proj4wkt::wkt_to_projstring(&wkt).map_err(|e| {
                format!("{shown}: cannot read its .prj ({e}); pass crs=EPSG:<code>")
            })?),
            Err(_) => None,
        };
    Ok((Layer { features }, crs))
}

/// Tells outlines from holes by nesting. The format encodes this in the ring direction, but
/// files with reversed or unordered rings are common, and QGIS both writes and reads them.
fn nest_rings<P: Copy>(rings: &[shapefile::PolygonRing<P>]) -> MultiPolygon<f64>
where
    Coord<f64>: From<P>,
{
    let mut shapes: Vec<(f64, Rect<f64>, Polygon<f64>)> = rings
        .iter()
        .filter_map(|r| {
            let ring = r.points().iter().map(|p| Coord::from(*p)).collect();
            let shape = Polygon::new(ring, vec![]);
            Some((shape.unsigned_area(), shape.bounding_rect()?, shape))
        })
        .filter(|s| s.0 > 0.0)
        .collect();
    // Largest first, so that a ring always comes after the rings around it.
    shapes.sort_by(|a, b| b.0.total_cmp(&a.0));
    let contains = |outer: usize, inner: usize| {
        shapes[outer].1.contains(&shapes[inner].1)
            // Rings may touch, so the first point off the outline decides.
            && shapes[inner].2.exterior().coords().find_map(|c| {
                match shapes[outer].2.coordinate_position(c) {
                    CoordPos::Inside => Some(true),
                    CoordPos::Outside => Some(false),
                    CoordPos::OnBoundary => None,
                }
            }) == Some(true)
    };
    let mut out: Vec<Polygon<f64>> = Vec::new();
    // For each ring: the polygon it opened, or none if it is a hole.
    let mut opened: Vec<Option<usize>> = Vec::with_capacity(shapes.len());
    for (i, (_, _, shape)) in shapes.iter().enumerate() {
        // The nearest ring around this one is the last, hence smallest, that contains it.
        let parent = (0..i)
            .rev()
            .find(|&j| contains(j, i))
            .and_then(|j| opened[j]);
        if let Some(p) = parent {
            out[p].interiors_push(shape.exterior().clone());
            opened.push(None);
        } else {
            opened.push(Some(out.len()));
            out.push(shape.clone());
        }
    }
    MultiPolygon::new(out)
}

fn dbf_value(v: &FieldValue) -> Value {
    match v {
        FieldValue::Character(Some(s)) => Value::from(s.trim_end()),
        FieldValue::Memo(s) => Value::from(s.as_str()),
        FieldValue::Numeric(Some(n)) | FieldValue::Double(n) | FieldValue::Currency(n) => num(*n),
        FieldValue::Float(Some(n)) => num(f64::from(*n)),
        FieldValue::Integer(n) => Value::from(*n),
        FieldValue::Logical(Some(b)) => Value::Bool(*b),
        FieldValue::Date(Some(d)) => iso_date(*d),
        FieldValue::DateTime(d) => iso_date(d.date()),
        _ => Value::Null,
    }
}

fn iso_date(d: dbase::Date) -> Value {
    Value::from(format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day()))
}

/// Seven decimals are about a centimetre; more only wastes bytes and tokens.
fn round7(v: f64) -> f64 {
    (v * 1e7).round() / 1e7
}

pub fn write(layer: &Layer, path: &Path) -> Res<u64> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let text = match ext.as_str() {
        "geojson" | "json" => to_geojson(layer),
        "csv" => to_csv(layer)?,
        _ => return Err("save supports .geojson, .json and .csv".into()),
    };
    std::fs::write(path, &text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(text.len() as u64)
}

fn to_geojson(layer: &Layer) -> String {
    let mut out = String::from("{\"type\":\"FeatureCollection\",\"features\":[");
    for (i, f) in layer.features.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let geom = f.geom.as_ref().map(|g| {
            let g = g.map_coords(|c| geo::Coord {
                x: round7(c.x),
                y: round7(c.y),
            });
            geojson::Geometry::new(geojson::GeometryValue::from(&g)).to_string()
        });
        let props = Value::Object(f.props.clone());
        let _ = write!(
            out,
            "\n{{\"type\":\"Feature\",\"properties\":{props},\"geometry\":{}}}",
            geom.as_deref().unwrap_or("null")
        );
    }
    out.push_str("\n]}\n");
    out
}

/// Attributes plus the lon/lat of a point on each feature.
fn to_csv(layer: &Layer) -> Res<String> {
    let fields = layer.field_names();
    let mut w = csv::Writer::from_writer(Vec::new());
    let err = |e: csv::Error| e.to_string();
    w.write_record(fields.iter().map(String::as_str).chain(["lon", "lat"]))
        .map_err(err)?;
    for f in &layer.features {
        let at = f.geom.as_ref().and_then(anchor);
        let coord = |v: Option<f64>| v.map(|v| round7(v).to_string()).unwrap_or_default();
        w.write_record(
            fields
                .iter()
                .map(|n| f.props.get(n).map(cell).unwrap_or_default())
                .chain([coord(at.map(Point::x)), coord(at.map(Point::y))]),
        )
        .map_err(err)?;
    }
    let bytes = w.into_inner().map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// Plain text of a value, without JSON quotes.
pub fn cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_types() {
        assert_eq!(csv_value("007"), Value::from("007"));
        assert_eq!(csv_value("0.5"), num(0.5));
        assert_eq!(csv_value("-12"), Value::from(-12));
        assert_eq!(csv_value("inf"), Value::from("inf"));
        assert_eq!(csv_value(""), Value::Null);
    }

    #[test]
    fn crs_names() {
        assert_eq!(proj_string("urn:ogc:def:crs:OGC:1.3:CRS84").unwrap(), None);
        assert_eq!(proj_string("EPSG:4326").unwrap(), None);
        assert!(
            proj_string("urn:ogc:def:crs:EPSG::32643")
                .unwrap()
                .unwrap()
                .contains("+zone=43")
        );
        assert!(proj_string("EPSG:2056").is_err());
    }
}
