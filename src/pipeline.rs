//! The one-line language: `cities.geojson | filter pop > 1e6 | buffer 50km | save out.geojson`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::expr;
use crate::model::{Feature, Layer, Res, anchor};
use crate::ops::{self, Where};
use crate::render::{self, Options};
use crate::{io, report};

pub const OPS: &str = "load filter set select drop sort limit buffer simplify centroid dissolve clip erase within intersects outside near join count assert show info save render";

pub struct Session {
    /// When set (MCP), nothing outside this folder can be read or written.
    root: Option<PathBuf>,
    layers: HashMap<String, Layer>,
    inputs: HashSet<PathBuf>,
    out: String,
}

impl Session {
    pub fn new(root: Option<&Path>) -> Res<Self> {
        let root = root
            .map(|r| {
                r.canonicalize()
                    .map_err(|e| format!("root {}: {e}", r.display()))
            })
            .transpose()?;
        Ok(Session {
            root,
            layers: HashMap::new(),
            inputs: HashSet::new(),
            out: String::new(),
        })
    }

    pub fn info(mut self, path: &str, only: &[String], crs: Option<&str>) -> Res<String> {
        let layer = self.load(path, crs)?;
        Ok(report::info(path, &layer, only))
    }

    /// Runs every statement and returns the step log.
    pub fn run(mut self, src: &str) -> Res<String> {
        let statements = split(src, &[';', '\n'])?;
        let mut ran = false;
        for st in statements.iter().map(|s| s.trim()) {
            if st.is_empty() || st.starts_with('#') {
                continue;
            }
            ran = true;
            // Keep the finished steps: they tell the agent where the chain broke.
            if let Err(e) = self.statement(st) {
                return Err(format!("{}error: {e}", self.out));
            }
        }
        if !ran {
            return Err("error: the pipeline is empty".into());
        }
        Ok(self.out)
    }

    fn statement(&mut self, src: &str) -> Res<()> {
        let (name, body) = match assignment(src) {
            Some((n, b)) => (Some(n), b),
            None => (None, src),
        };
        let stages = split(body, &['|'])?;
        let mut layer = Layer::default();
        for (i, stage) in stages.iter().map(|s| s.trim()).enumerate() {
            if stage.is_empty() {
                return Err(format!("step {} is empty", i + 1));
            }
            layer = if i == 0 {
                self.first(stage)
            } else {
                self.stage(stage, layer)
            }
            .map_err(|e| format!("step {} `{stage}`: {e}", i + 1))?;
        }
        if let Some(n) = name {
            let _ = writeln!(self.out, "{n} = {} features", layer.features.len());
            self.layers.insert(n.to_string(), layer);
        }
        Ok(())
    }

    fn first(&mut self, stage: &str) -> Res<Layer> {
        let args = words(stage)?;
        let args = match args.first().map(String::as_str) {
            Some("load") => &args[1..],
            _ => &args[..],
        };
        let (options, rest) = options(args);
        let [source] = rest.as_slice() else {
            return Err("start with one file or layer name, e.g. `roads.geojson | ...`".into());
        };
        only_options(&options, &["crs"])?;
        let layer = self.source(source, options.get("crs").map(String::as_str))?;
        let _ = writeln!(self.out, "load {source}: {} features", layer.features.len());
        Ok(layer)
    }

    fn source(&mut self, name: &str, crs: Option<&str>) -> Res<Layer> {
        match self.layers.get(name) {
            Some(l) => Ok(l.clone()),
            None => self.load(name, crs),
        }
    }

    fn load(&mut self, name: &str, crs: Option<&str>) -> Res<Layer> {
        let path = self.input_path(name)?;
        let layer = io::read(&path, crs)?;
        self.inputs.insert(path);
        Ok(layer)
    }

    fn input_path(&self, name: &str) -> Res<PathBuf> {
        let joined = self
            .root
            .as_ref()
            .map_or(PathBuf::from(name), |r| r.join(name));
        let full = joined
            .canonicalize()
            .map_err(|e| format!("cannot open {name}: {e}"))?;
        self.inside(&full, name)?;
        Ok(full)
    }

    fn output_path(&self, name: &str) -> Res<PathBuf> {
        let joined = self
            .root
            .as_ref()
            .map_or(PathBuf::from(name), |r| r.join(name));
        let file = joined
            .file_name()
            .ok_or_else(|| format!("`{name}` is not a file name"))?;
        let dir = match joined.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let dir = dir
            .canonicalize()
            .map_err(|e| format!("folder for {name}: {e}"))?;
        let mut full = dir.join(file);
        // An existing link could point outside the folder; judge its real target.
        if full.is_symlink() {
            full = full
                .canonicalize()
                .map_err(|e| format!("{name}: broken link: {e}"))?;
        }
        self.inside(&full, name)?;
        if self.inputs.contains(&full) {
            return Err(format!(
                "{name} is an input of this run; save to another file"
            ));
        }
        Ok(full)
    }

    fn inside(&self, full: &Path, name: &str) -> Res<()> {
        match &self.root {
            Some(r) if !full.starts_with(r) => Err(format!("{name} is outside the allowed folder")),
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_lines)] // One arm per operation reads better than a table.
    fn stage(&mut self, stage: &str, mut layer: Layer) -> Res<Layer> {
        let (op, rest) = stage
            .split_once(char::is_whitespace)
            .map_or((stage, ""), |(a, b)| (a, b.trim()));
        let before = layer.features.len();
        // Expressions keep their own syntax, so they are not split into words.
        match op {
            "filter" => {
                let e = expr::parse(rest)?;
                e.check(&layer)?;
                layer.features.retain(|f| expr::truthy(&e.eval(f, before)));
                self.step(op, before, &layer);
                return Ok(layer);
            }
            "set" => {
                let (name, body) = assignment(rest).ok_or("use `set name = expression`")?;
                let e = expr::parse(body)?;
                e.check(&layer)?;
                for f in &mut layer.features {
                    let v = e.eval(f, before);
                    f.props.insert(name.to_string(), v);
                }
                return Ok(layer);
            }
            "assert" => {
                let e = expr::parse(rest)?;
                e.check(&layer)?;
                let blank = Feature {
                    geom: None,
                    props: crate::model::Props::new(),
                };
                let rows = if rest.contains("$count") {
                    std::slice::from_ref(&blank)
                } else {
                    &layer.features[..]
                };
                let failed = rows
                    .iter()
                    .filter(|f| !expr::truthy(&e.eval(f, before)))
                    .count();
                if failed > 0 {
                    return Err(if rest.contains("$count") {
                        format!("assertion failed ($count is {before})")
                    } else {
                        format!("assertion failed for {failed} of {before} features")
                    });
                }
                let _ = writeln!(self.out, "assert ok: {rest}");
                return Ok(layer);
            }
            _ => {}
        }

        let args = words(rest)?;
        let (options, args) = options(&args);
        let allowed: &[&str] = match op {
            "render" => &["base", "color", "width", "size"],
            "clip" | "erase" | "within" | "intersects" | "outside" | "near" | "join" | "count" => {
                &["crs"]
            }
            _ => &[],
        };
        only_options(&options, allowed)?;
        let crs = options.get("crs").map(String::as_str);
        let one = |what: &str| -> Res<&str> {
            match args.as_slice() {
                [a] => Ok(a.as_str()),
                _ => Err(format!("use `{op} {what}`")),
            }
        };
        match op {
            "select" | "drop" => {
                let fields = list(&args);
                if fields.is_empty() {
                    return Err(format!("use `{op} field1,field2`"));
                }
                fields.iter().try_for_each(|f| layer.require_field(f))?;
                for f in &mut layer.features {
                    let keep = |k: &String| fields.contains(k) == (op == "select");
                    f.props.retain(|k, _| keep(k));
                }
            }
            "sort" => {
                let (field, desc) = match args.as_slice() {
                    [f] => (f, false),
                    [f, d] if d == "desc" || d == "asc" => (f, d == "desc"),
                    _ => return Err("use `sort field` or `sort field desc`".into()),
                };
                layer.require_field(field)?;
                sort(&mut layer, field, desc);
            }
            "limit" => {
                let n = one("N")?;
                let n = n.parse().map_err(|_| format!("bad number `{n}`"))?;
                layer.features.truncate(n);
                self.step(op, before, &layer);
            }
            "buffer" => {
                let mut notes = Vec::new();
                ops::buffer(&mut layer, ops::parse_distance(one("50km")?)?, &mut notes);
                let _ = writeln!(self.out, "buffer {}: {before} features", args[0]);
                for n in notes {
                    let _ = writeln!(self.out, "warning: {n}");
                }
            }
            "simplify" => {
                let meters = ops::parse_distance(one("500m")?)?;
                let count = |l: &Layer| -> usize {
                    use geo::CoordsIter;
                    let geoms = l.features.iter().filter_map(|f| f.geom.as_ref());
                    geoms.map(CoordsIter::coords_count).sum()
                };
                let points = count(&layer);
                ops::simplify(&mut layer, meters);
                let _ = writeln!(self.out, "simplify {points} -> {} vertices", count(&layer));
            }
            "centroid" => {
                for f in &mut layer.features {
                    f.geom = f.geom.as_ref().and_then(anchor).map(Into::into);
                }
            }
            "dissolve" => {
                let (by, sum) = dissolve_args(&args)?;
                by.iter()
                    .chain(&sum)
                    .try_for_each(|f| layer.require_field(f))?;
                layer = ops::dissolve(&layer, by.as_deref(), &sum);
                self.step(op, before, &layer);
            }
            "clip" | "erase" => {
                let mask = self.source(one("polygons.geojson")?, crs)?;
                ops::require_polygons(&mask, op)?;
                layer = ops::overlay(layer, &mask, op == "clip");
                self.step(op, before, &layer);
            }
            "within" | "intersects" | "outside" => {
                let other = self.source(one("other.geojson")?, crs)?;
                let rule = match op {
                    "within" => {
                        ops::require_polygons(&other, op)?;
                        Where::Within
                    }
                    "intersects" => Where::Intersects,
                    _ => Where::Outside,
                };
                layer = ops::select_by_location(layer, &other, rule);
                self.step(op, before, &layer);
            }
            "near" => {
                let [name, distance] = args.as_slice() else {
                    return Err("use `near other.geojson 10km`".into());
                };
                let mut zone = self.source(name, crs)?;
                let mut notes = Vec::new();
                ops::buffer(&mut zone, ops::parse_distance(distance)?, &mut notes);
                layer = ops::select_by_location(layer, &zone, Where::Intersects);
                self.step(op, before, &layer);
                for n in notes {
                    let _ = writeln!(self.out, "warning: {n}");
                }
            }
            "join" => {
                let (name, fields) = args
                    .split_first()
                    .ok_or("use `join polygons.geojson field1,field2`")?;
                let other = self.source(name, crs)?;
                ops::require_polygons(&other, op)?;
                let fields = list(fields);
                fields.iter().try_for_each(|f| other.require_field(f))?;
                let s = ops::join(&mut layer, &other, &fields);
                let _ = writeln!(self.out, "join {name}: {} of {before} matched", s.matched);
                if s.ambiguous > 0 {
                    let _ = writeln!(
                        self.out,
                        "warning: {} feature(s) fall into several polygons; the first one was used",
                        s.ambiguous
                    );
                }
            }
            "count" => {
                let (name, target) = match args.as_slice() {
                    [n] => (n, "count"),
                    [n, a, t] if a == "as" => (n, t.as_str()),
                    _ => return Err("use `count points.geojson as name`".into()),
                };
                let other = self.source(name, crs)?;
                ops::count_into(&mut layer, &other, target);
            }
            "show" => {
                let (n, fields) = match args.split_first() {
                    Some((a, rest)) if a.parse::<usize>().is_ok() => {
                        (a.parse().unwrap_or(10), list(rest))
                    }
                    _ => (10, list(&args)),
                };
                fields.iter().try_for_each(|f| layer.require_field(f))?;
                let _ = writeln!(self.out, "{}", report::table(&layer, n, &fields));
            }
            "info" => self
                .out
                .push_str(&report::info("layer", &layer, &list(&args))),
            "save" => {
                let name = one("out.geojson")?;
                let path = self.output_path(name)?;
                let bytes = io::write(&layer, &path)?;
                let _ = writeln!(
                    self.out,
                    "saved {name}: {before} features, {} KB",
                    bytes.div_ceil(1024)
                );
            }
            "render" => {
                let name = one("map.png")?;
                if !name.to_lowercase().ends_with(".png") {
                    return Err("render writes .png files".into());
                }
                let opt = Options {
                    width: ranged(&options, "width", 1200.0, 64.0, 8192.0)? as u32,
                    size: ranged(&options, "size", 4.0, 0.5, 100.0)? as f32,
                    color: options.get("color").cloned(),
                };
                let base = options
                    .get("base")
                    .map(|b| self.source(b, None))
                    .transpose()?;
                let path = self.output_path(name)?;
                let note = render::render(&layer, base.as_ref(), &opt, &path)?;
                let _ = writeln!(self.out, "rendered {name}: {note}");
            }
            _ => return Err(format!("unknown operation `{op}`; available: {OPS}")),
        }
        Ok(layer)
    }

    fn step(&mut self, op: &str, before: usize, layer: &Layer) {
        let _ = writeln!(self.out, "{op} {before} -> {}", layer.features.len());
    }
}

fn sort(layer: &mut Layer, field: &str, desc: bool) {
    let null = serde_json::Value::Null;
    layer.features.sort_by(|a, b| {
        let x = a.props.get(field).unwrap_or(&null);
        let y = b.props.get(field).unwrap_or(&null);
        // Missing values go last in both directions.
        match (x.is_null(), y.is_null()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => {
                let o = expr::compare(x, y).unwrap_or(std::cmp::Ordering::Equal);
                if desc { o.reverse() } else { o }
            }
        }
    });
}

fn dissolve_args(args: &[String]) -> Res<(Option<String>, Vec<String>)> {
    let usage = "use `dissolve`, `dissolve by field` or `dissolve by field sum a,b`";
    let (by, rest) = match args {
        [k, f, rest @ ..] if k == "by" => (Some(f.clone()), rest),
        rest => (None, rest),
    };
    match rest {
        [] => Ok((by, Vec::new())),
        [k, fields @ ..] if k == "sum" && !fields.is_empty() => Ok((by, list(fields))),
        _ => Err(usage.into()),
    }
}

/// `name = rest`, but not a comparison such as `a == b`.
fn assignment(s: &str) -> Option<(&str, &str)> {
    let (name, rest) = s.split_once('=')?;
    let name = name.trim();
    let plain = !name.is_empty()
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    (plain && !rest.starts_with('=')).then(|| (name, rest.trim()))
}

/// Splits on separators that are outside quotes; `||` stays an operator.
fn split(src: &str, seps: &[char]) -> Res<Vec<String>> {
    let mut parts = vec![String::new()];
    let mut quote = None;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        let last = parts.last_mut().expect("never empty");
        match quote {
            Some(q) => {
                last.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' || c == '`' => {
                quote = Some(c);
                last.push(c);
            }
            None if c == '|' && chars.peek() == Some(&'|') => {
                chars.next();
                last.push_str("||");
            }
            None if seps.contains(&c) => parts.push(String::new()),
            None => last.push(c),
        }
    }
    match quote {
        Some(q) => Err(format!("error: unclosed {q}")),
        None => Ok(parts),
    }
}

/// Whitespace-separated words; quotes keep spaces and are removed.
fn words(s: &str) -> Res<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '"' || c == '\'' || c == '`' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!("unclosed {q}"));
    }
    out.extend(word);
    Ok(out)
}

/// Separates `key=value` options from positional words.
fn options(args: &[String]) -> (HashMap<String, String>, Vec<String>) {
    let mut opts = HashMap::new();
    let mut rest = Vec::new();
    for a in args {
        match a.split_once('=') {
            Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphabetic()) => {
                opts.insert(k.to_string(), v.to_string());
            }
            _ => rest.push(a.clone()),
        }
    }
    (opts, rest)
}

fn only_options(given: &HashMap<String, String>, allowed: &[&str]) -> Res<()> {
    match given.keys().find(|k| !allowed.contains(&k.as_str())) {
        None => Ok(()),
        Some(k) if allowed.is_empty() => Err(format!("unknown option `{k}=`")),
        Some(k) => Err(format!(
            "unknown option `{k}=`; available: {}",
            allowed.join(", ")
        )),
    }
}

fn list(args: &[String]) -> Vec<String> {
    args.iter()
        .flat_map(|a| a.split(','))
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect()
}

fn ranged(
    options: &HashMap<String, String>,
    key: &str,
    default: f64,
    min: f64,
    max: f64,
) -> Res<f64> {
    let Some(raw) = options.get(key) else {
        return Ok(default);
    };
    raw.parse()
        .ok()
        .filter(|v| (min..=max).contains(v))
        .ok_or_else(|| format!("{key}={raw} must be a number from {min} to {max}"))
}
