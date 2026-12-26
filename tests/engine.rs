//! End-to-end checks against values that are known independently of this code.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use terrula::mcp;
use terrula::pipeline::Session;

/// A private folder, removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("terrula-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Dir(p.canonicalize().unwrap())
    }

    fn put(&self, name: &str, text: &str) -> &Self {
        std::fs::write(self.0.join(name), text).unwrap();
        self
    }

    fn run(&self, src: &str) -> Result<String, String> {
        Session::new(Some(&self.0)).unwrap().run(src)
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join(name)).unwrap()).unwrap()
    }

    /// Runs a pipeline and reads one computed number back from the saved file.
    fn number(&self, pipeline: &str, expr: &str) -> f64 {
        self.run(&format!("{pipeline} | set v = {expr} | save v.geojson"))
            .unwrap();
        self.json("v.geojson")["features"][0]["properties"]["v"]
            .as_f64()
            .unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn square(x: f64, y: f64, side: f64, name: &str) -> Value {
    json!({
        "type": "Feature",
        "properties": {"name": name, "pop": 10},
        "geometry": {"type": "Polygon", "coordinates": [[
            [x, y], [x + side, y], [x + side, y + side], [x, y + side], [x, y]
        ]]}
    })
}

fn collection(features: &[Value]) -> String {
    json!({"type": "FeatureCollection", "features": features}).to_string()
}

fn close(got: f64, want: f64, share: f64) {
    assert!(
        (got - want).abs() <= want.abs() * share,
        "got {got}, expected {want}"
    );
}

#[test]
fn area_and_length_are_ellipsoidal() {
    let d = Dir::new();
    d.put("cell.geojson", &collection(&[square(0.0, 0.0, 1.0, "a")]))
        .put(
            "line.geojson",
            r#"{"type":"LineString","coordinates":[[0,0],[1,0]]}"#,
        );
    // One-degree cell at the equator on WGS84.
    close(d.number("cell.geojson", "$area"), 12_308.778, 1e-5);
    // One degree of the equator: 6378.137 km * pi / 180.
    close(d.number("line.geojson", "$length"), 111.319_49, 1e-6);
}

#[test]
fn clockwise_rings_do_not_report_the_rest_of_the_planet() {
    let d = Dir::new();
    d.put(
        "cw.geojson",
        r#"{"type":"Polygon","coordinates":[[[0,0],[0,1],[1,1],[1,0],[0,0]]]}"#,
    );
    close(d.number("cw.geojson", "$area"), 12_308.778, 1e-5);
}

#[test]
fn buffers_are_metric_at_any_latitude() {
    let d = Dir::new();
    let circle = std::f64::consts::PI * 50.0 * 50.0;
    for lat in ["0", "42.87", "-60", "80"] {
        d.put("p.csv", &format!("name,lon,lat\na,74.6,{lat}\n"));
        close(d.number("p.csv | buffer 50km", "$area"), circle, 0.005);
    }
    // Steiner formula: area + perimeter * d + pi * d^2.
    d.put("cell.geojson", &collection(&[square(0.0, 0.0, 1.0, "a")]));
    let want = 12_308.778 + 443.771 * 10.0 + std::f64::consts::PI * 100.0;
    close(d.number("cell.geojson | buffer 10km", "$area"), want, 0.003);
}

#[test]
fn circles_lose_almost_no_area() {
    let d = Dir::new();
    d.put("p.csv", "lon,lat\n10,45\n");
    // A circle on a curved surface: pi r^2 (1 - K r^2 / 12), K = 1 / (6381 km)^2 at 45 degrees.
    let r = 500.0_f64;
    let want = std::f64::consts::PI * r * r * (1.0 - (r / 6381.0).powi(2) / 12.0);
    close(d.number("p.csv | buffer 500km", "$area"), want, 0.0005);
}

#[test]
fn buffer_across_the_antimeridian_stays_whole_and_warns() {
    let d = Dir::new();
    d.put("p.csv", "lon,lat\n179.9,0\n");
    let log = d.run("p.csv | buffer 50km | save b.geojson").unwrap();
    assert!(log.contains("antimeridian"), "{log}");
    close(
        d.number("p.csv | buffer 50km", "$area"),
        std::f64::consts::PI * 2500.0,
        0.005,
    );
}

#[test]
fn shapes_around_a_pole_are_reported_and_kept() {
    let d = Dir::new();
    d.put(
        "cap.geojson",
        r#"{"type":"Polygon","coordinates":[[[-180,-90],[180,-90],[180,-70],[-180,-70],[-180,-90]]]}"#,
    )
    .put("p.csv", "lon,lat\n10,89.9\n");
    let before = d.number("cap.geojson", "$area");
    for file in ["cap.geojson", "p.csv"] {
        let log = d.run(&format!("{file} | buffer 50km | show")).unwrap();
        assert!(log.contains("surround a pole"), "{log}");
    }
    close(d.number("cap.geojson | buffer 50km", "$area"), before, 1e-9);
    // Natural Earth draws Antarctica down to 119 m from the pole, not to the pole itself.
    d.put(
        "near.geojson",
        r#"{"type":"Polygon","coordinates":[[[-180,-89.998926],[180,-89.998926],[180,-70],[-180,-70],[-180,-89.998926]]]}"#,
    );
    let before = d.number("near.geojson", "$area");
    for size in ["10m", "100m", "50km", "-10m", "-100m", "-50km"] {
        let step = format!("near.geojson | buffer {size}");
        let log = d.run(&format!("{step} | show")).unwrap();
        assert!(log.contains("surround a pole"), "{size}: {log}");
        close(d.number(&step, "$area"), before, 1e-9);
    }
}

/// Area of a strip along an edge plus a full circle at its ends: no overlap, no bend.
fn stadium(length_km: f64, d: f64) -> f64 {
    2.0 * length_km * d + std::f64::consts::PI * d * d
}

#[test]
fn far_territories_get_the_same_offset_as_the_mainland() {
    let d = Dir::new();
    let (near, far) = (square(0.0, 45.0, 1.0, "a"), square(150.0, -10.0, 1.0, "a"));
    let parts = json!([
        near["geometry"]["coordinates"],
        far["geometry"]["coordinates"]
    ]);
    let both = json!({"type": "Feature", "properties": {},
        "geometry": {"type": "MultiPolygon", "coordinates": parts}});
    d.put("near.geojson", &collection(&[near]))
        .put("far.geojson", &collection(&[far]))
        .put("both.geojson", &collection(&[both]));
    for step in ["buffer 10km", "buffer -10km"] {
        let area = |f: &str| d.number(&format!("{f}.geojson | {step}"), "$area");
        close(area("both"), area("near") + area("far"), 1e-6);
    }
}

#[test]
fn wide_shapes_keep_their_offset_to_the_edge() {
    let d = Dir::new();
    // The equator and a meridian are geodesics, so the strips have a known area.
    d.put(
        "lines.geojson",
        r#"{"type":"LineString","coordinates":[[-70,0],[70,0]]}"#,
    )
    .put(
        "wide.geojson",
        &collection(&[square(-60.0, -60.0, 120.0, "a")]),
    );
    let equator = 140.0 * 111.319_491;
    close(
        d.number("lines.geojson | buffer 10km", "$area"),
        stadium(equator, 10.0),
        0.003,
    );
    let area = |p: &str| d.number(p, "$area");
    let (inner, outer) = (
        area("wide.geojson | buffer -10km"),
        area("wide.geojson | buffer 10km"),
    );
    // Two meridians of 13,309 km and two 60th parallels of 6,695 km bound the shape.
    let perimeter = 2.0 * (13_308.4 + 6_695.8);
    close(outer - inner, 2.0 * perimeter * 10.0, 0.003);
    // No gaps may open between the shape and the strip along its edge.
    d.run("wide.geojson | buffer 20m | save thin.geojson")
        .unwrap();
    let thin = &d.json("thin.geojson")["features"][0]["geometry"];
    assert_eq!(thin["type"], "Polygon");
    assert_eq!(thin["coordinates"].as_array().unwrap().len(), 1);
}

#[test]
fn a_country_split_at_the_antimeridian_is_offset_as_one() {
    let d = Dir::new();
    let (west, east) = (
        square(150.0, 50.0, 30.0, "a"),
        square(-180.0, 50.0, 30.0, "a"),
    );
    let parts = json!([
        west["geometry"]["coordinates"],
        east["geometry"]["coordinates"]
    ]);
    let split = json!({"type": "Feature", "properties": {},
        "geometry": {"type": "MultiPolygon", "coordinates": parts}});
    let mut whole = square(-30.0, 50.0, 30.0, "a");
    whole["geometry"]["coordinates"] =
        json!([[[-30, 50], [30, 50], [30, 80], [-30, 80], [-30, 50]]]);
    d.put("split.geojson", &collection(&[split]))
        .put("whole.geojson", &collection(&[whole]));
    for step in ["buffer 10km", "buffer -10km"] {
        let area = |f: &str| d.number(&format!("{f}.geojson | {step}"), "$area");
        // The ring starts elsewhere, so the pieces differ: the offset may move by 0.1% of
        // 10 km, which is 1e-5 of this area. A seam left in would cost 7e-3.
        close(area("split"), area("whole"), 1e-5);
    }
}

#[test]
fn known_projected_coordinates_come_back_as_degrees() {
    let d = Dir::new();
    // UTM 43N: central meridian 75E; the meridian arc to 40N is 4429529.03 m, times 0.9996.
    d.put("utm.csv", "x,y\n500000,4427757.22\n");
    close(d.number("utm.csv crs=EPSG:32643", "$lon"), 75.0, 1e-8);
    close(d.number("utm.csv crs=EPSG:32643", "$lat"), 40.0, 1e-6);
    // Web Mercator, declared inside the file the pre-RFC 7946 way.
    d.put(
        "merc.geojson",
        r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"urn:ogc:def:crs:EPSG::3857"}},
        "features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[10018754.171,5621521.486]}}]}"#,
    );
    close(d.number("merc.geojson", "$lon"), 90.0, 1e-8);
    close(d.number("merc.geojson", "$lat"), 45.0, 1e-8);
    // Undeclared metres must not be treated as degrees.
    let e = d.run("utm.csv | show").unwrap_err();
    assert!(e.contains("not lon/lat"), "{e}");
}

#[test]
fn clip_and_erase_split_a_layer_without_loss() {
    let d = Dir::new();
    d.put("a.geojson", &collection(&[square(0.0, 0.0, 2.0, "a")]))
        .put("m.geojson", &collection(&[square(1.0, 1.0, 2.0, "m")]));
    let whole = d.number("a.geojson", "$area");
    let inside = d.number("a.geojson | clip m.geojson", "$area");
    let outside = d.number("a.geojson | erase m.geojson", "$area");
    close(inside + outside, whole, 1e-4);
    close(
        inside,
        d.number("m.geojson | clip a.geojson", "$area"),
        1e-9,
    );
}

/// A border along a parallel is drawn in short steps; losing them moves the edge.
#[test]
fn cutting_a_shape_keeps_the_points_of_its_straight_edges() {
    let d = Dir::new();
    let mut ring: Vec<[f64; 2]> = (0..=20).map(|x| [f64::from(x), 49.0]).collect();
    ring.extend((0..=20).rev().map(|x| [f64::from(x), 55.0]));
    ring.push([0.0, 49.0]);
    let shape = json!({"type": "Feature", "properties": {"name": "a"},
        "geometry": {"type": "Polygon", "coordinates": [ring]}});
    // The masks touch only the northern part, or nothing but the outside.
    d.put("a.geojson", &collection(&[shape]))
        .put(
            "north.geojson",
            &collection(&[square(-5.0, 52.0, 30.0, "b")]),
        )
        .put("all.geojson", &collection(&[square(-5.0, 40.0, 30.0, "b")]))
        .put("away.geojson", &collection(&[square(19.0, 54.0, 5.0, "b")]));
    let area = |p: &str| d.number(p, "$area");
    let whole = area("a.geojson");
    close(area("a.geojson | clip all.geojson"), whole, 1e-6);
    close(area("a.geojson | dissolve"), whole, 1e-6);
    let corner = area("a.geojson | clip away.geojson");
    close(area("a.geojson | erase away.geojson") + corner, whole, 2e-4);
    d.run("a.geojson | erase north.geojson | save s.geojson")
        .unwrap();
    let south = &d.json("s.geojson")["features"][0]["geometry"]["coordinates"][0];
    assert_eq!(south.as_array().unwrap().len(), 24, "{south}");
}

#[test]
fn dissolve_merges_neighbours_and_sums() {
    let d = Dir::new();
    d.put(
        "a.geojson",
        &collection(&[square(0.0, 0.0, 1.0, "x"), square(1.0, 0.0, 1.0, "x")]),
    );
    d.run("a.geojson | dissolve by name sum pop | save out.geojson")
        .unwrap();
    let f = &d.json("out.geojson")["features"];
    assert_eq!(f.as_array().unwrap().len(), 1);
    assert_eq!(
        f[0]["properties"],
        json!({"name": "x", "count": 2, "pop": 20})
    );
    assert_eq!(f[0]["geometry"]["type"], "Polygon");
}

#[test]
fn location_queries_agree_with_each_other() {
    let d = Dir::new();
    d.put(
        "zones.geojson",
        &collection(&[square(0.0, 0.0, 1.0, "west"), square(2.0, 0.0, 1.0, "east")]),
    )
    .put(
        "pts.csv",
        "id,lon,lat\n1,0.5,0.5\n2,2.5,0.5\n3,2.6,0.5\n4,9,9\n",
    );
    let log = d
        .run("pts.csv | join zones.geojson name | show id,name")
        .unwrap();
    assert!(log.contains("3 of 4 matched"), "{log}");
    assert!(log.contains("1\twest\n2\teast\n3\teast\n4\t"), "{log}");
    let log = d
        .run("zones.geojson | count pts.csv as n | show name,n")
        .unwrap();
    assert!(log.contains("west\t1\neast\t2"), "{log}");
    for (op, n) in [("within", 3), ("intersects", 3), ("outside", 1)] {
        d.run(&format!(
            "pts.csv | {op} zones.geojson | assert $count == {n}"
        ))
        .unwrap();
    }
    // From point 1, points 2 and 3 are 222.6 km and 233.8 km away.
    for (radius, n) in [("100km", 1), ("220km", 1), ("225km", 2), ("236km", 3)] {
        d.run(&format!(
            "one = pts.csv | filter id == 1; pts.csv | near one {radius} | assert $count == {n}"
        ))
        .unwrap();
    }
}

#[test]
fn shapefiles_use_their_prj_and_column_order() {
    use dbase::{FieldName, FieldValue, Record, TableWriterBuilder};
    let d = Dir::new();
    let path = d.0.join("p.shp");
    let table = TableWriterBuilder::new()
        .add_character_field(FieldName::try_from("NAME").unwrap(), 20)
        .add_numeric_field(FieldName::try_from("POP").unwrap(), 10, 0);
    {
        let mut w = shapefile::Writer::from_path(&path, table).unwrap();
        let mut r = Record::default();
        r.insert("NAME".into(), FieldValue::Character(Some("Osh".into())));
        r.insert("POP".into(), FieldValue::Numeric(Some(322_000.0)));
        w.write_shape_and_record(&shapefile::Point::new(500_000.0, 4_427_757.22), &r)
            .unwrap();
    }
    d.put("p.prj", r#"PROJCS["WGS_1984_UTM_Zone_43N",GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Transverse_Mercator"],PARAMETER["False_Easting",500000.0],PARAMETER["False_Northing",0.0],PARAMETER["Central_Meridian",75.0],PARAMETER["Scale_Factor",0.9996],PARAMETER["Latitude_Of_Origin",0.0],UNIT["Meter",1.0]]"#);
    close(d.number("p.shp", "$lon"), 75.0, 1e-7);
    close(d.number("p.shp", "$lat"), 40.0, 1e-6);
    let log = d.run("p.shp | show").unwrap();
    assert!(log.contains("NAME\tPOP\nOsh\t322000"), "{log}");
}

#[test]
fn shapefile_rings_are_sorted_out_by_nesting() {
    use shapefile::{Point, PolygonRing};
    let d = Dir::new();
    let ring = |x: f64, y: f64, side: f64| {
        [
            (0.0, 0.0),
            (0.0, side),
            (side, side),
            (side, 0.0),
            (0.0, 0.0),
        ]
        .map(|(a, b)| Point::new(x + a, y + b))
        .to_vec()
    };
    // A hole listed first, its outline, an island in the hole, and a separate outline.
    let shape = shapefile::Polygon::with_rings(vec![
        PolygonRing::Inner(ring(2.0, 2.0, 6.0)),
        PolygonRing::Outer(ring(0.0, 0.0, 10.0)),
        PolygonRing::Outer(ring(4.0, 4.0, 2.0)),
        PolygonRing::Outer(ring(20.0, 0.0, 1.0)),
    ]);
    // QGIS writes a lone outline in the "hole" direction for some countries.
    let reversed = shapefile::Polygon::new(PolygonRing::Inner(ring(40.0, 0.0, 1.0)));
    let table = dbase::TableWriterBuilder::new().add_numeric_field(
        dbase::FieldName::try_from("ID").unwrap(),
        4,
        0,
    );
    {
        let mut w = shapefile::Writer::from_path(d.0.join("r.shp"), table).unwrap();
        for (i, s) in [shape, reversed].iter().enumerate() {
            let mut r = dbase::Record::default();
            r.insert("ID".into(), dbase::FieldValue::Numeric(Some(i as f64)));
            w.write_shape_and_record(s, &r).unwrap();
        }
    }
    d.run("r.shp | save r.geojson").unwrap();
    let out = d.json("r.geojson");
    let parts = out["features"][0]["geometry"]["coordinates"]
        .as_array()
        .unwrap();
    let holes: Vec<usize> = parts
        .iter()
        .map(|p| p.as_array().unwrap().len() - 1)
        .collect();
    assert_eq!(holes, [1, 0, 0]);
    assert_eq!(out["features"][1]["geometry"]["type"], "Polygon");
}

#[test]
fn render_writes_a_png_of_the_requested_width() {
    let d = Dir::new();
    d.put(
        "a.geojson",
        &collection(&[square(0.0, 0.0, 1.0, "x"), square(1.0, 0.0, 1.0, "y")]),
    );
    let log = d
        .run("a.geojson | render m.png color=name width=300")
        .unwrap();
    assert!(log.contains("legend name: #4477aa x | #ee6677 y"), "{log}");
    let png = std::fs::read(d.0.join("m.png")).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 300);
}

#[test]
fn mistakes_are_explained() {
    let d = Dir::new();
    d.put("a.geojson", &collection(&[square(0.0, 0.0, 1.0, "x")]));
    for (src, hint) in [
        ("a.geojson | filter Pop > 1", "did you mean pop?"),
        ("a.geojson | buffer 5", "needs a unit"),
        ("a.geojson | bufer 5km", "available: load filter"),
        ("a.geojson | save a.geojson", "input of this run"),
        ("a.geojson | render m.png colour=pop", "available: base"),
        ("a.geojson | assert $count > 5", "$count is 1"),
        ("missing.geojson | show", "cannot open"),
        ("a.geojson |  | show", "step 2 is empty"),
        ("", "empty"),
    ] {
        let e = d.run(src).unwrap_err();
        assert!(e.contains(hint), "`{src}` gave: {e}");
    }
}

#[test]
fn a_rooted_session_cannot_leave_its_folder() {
    let (inside, outside) = (Dir::new(), Dir::new());
    inside.put("a.geojson", &collection(&[square(0.0, 0.0, 1.0, "x")]));
    outside.put("secret.csv", "lon,lat\n1,1\n");
    let secret = outside.0.join("secret.csv");
    let up = Path::new("..")
        .join(outside.0.file_name().unwrap())
        .join("secret.csv");
    for p in [secret.as_path(), up.as_path()] {
        let e = inside
            .run(&format!("\"{}\" | show", p.display()))
            .unwrap_err();
        assert!(e.contains("outside the allowed folder"), "{e}");
        let e = inside
            .run(&format!("a.geojson | save \"{}\"", p.display()))
            .unwrap_err();
        assert!(e.contains("outside the allowed folder"), "{e}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, inside.0.join("link.csv")).unwrap();
        for src in ["link.csv | show", "a.geojson | save link.csv"] {
            let e = inside.run(src).unwrap_err();
            assert!(e.contains("outside the allowed folder"), "{e}");
        }
    }
    let kept = std::fs::read_to_string(secret).unwrap();
    assert_eq!(kept, "lon,lat\n1,1\n");
}

#[test]
fn mcp_serves_old_and_new_clients() {
    let d = Dir::new();
    d.put("a.geojson", &collection(&[square(0.0, 0.0, 1.0, "x")]));
    let ask = |m: Value| mcp::handle(&m, &d.0);

    let r = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18"}}))
    .unwrap();
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
        None
    );

    let modern = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    let r = ask(
        json!({"jsonrpc": "2.0", "id": 2, "method": "server/discover",
        "params": {"_meta": modern}}),
    )
    .unwrap();
    assert_eq!(r["result"]["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(r["result"]["resultType"], "complete");
    let r = ask(
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {"_meta":
        {"io.modelcontextprotocol/protocolVersion": "1900-01-01"}}}),
    )
    .unwrap();
    assert_eq!(r["error"]["code"], -32022);

    let call = |name: &str, args: Value| {
        ask(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": name, "arguments": args}}))
        .unwrap()
    };
    let r = call("gis_info", json!({"path": "a.geojson"}));
    assert_eq!(r["result"]["isError"], false);
    let r = call(
        "gis_run",
        json!({"pipeline": "a.geojson | filter nope > 1"}),
    );
    assert_eq!(r["result"]["isError"], true);
    let r = call("gis_run", json!({}));
    assert_eq!(r["error"]["code"], -32602);
}

#[test]
fn random_text_never_panics() {
    let d = Dir::new();
    d.put("a.geojson", &collection(&[square(0.0, 0.0, 1.0, "x")]));
    let parts = [
        "a.geojson",
        "|",
        "filter",
        "pop",
        ">",
        "1",
        "\"",
        "(",
        ")",
        "buffer",
        "5km",
        "-3km",
        "=",
        ";",
        "set",
        "é",
        "$area",
        "in",
        ",",
        "sort",
        "simplify",
        "1e999",
        "show",
        "clip",
        "~",
        "``",
        "0m",
        "dissolve",
        "by",
        "name",
        "limit",
        "centroid",
        "x",
        "\n",
        "/",
        "0",
    ];
    // A small fixed-seed generator keeps failures reproducible.
    let mut seed = 42_u64;
    for _ in 0..4000 {
        let mut src = String::from("a.geojson | ");
        for _ in 0..9 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            src.push_str(parts[(seed >> 33) as usize % parts.len()]);
            src.push(' ');
        }
        let _ = d.run(&src);
    }
}
