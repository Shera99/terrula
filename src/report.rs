//! Short text answers about a layer: what an agent needs instead of the raw file.

use std::collections::HashMap;
use std::fmt::Write as _;

use geo::{CoordsIter, Validation};
use serde_json::Value;

use crate::expr::to_num;
use crate::io::cell;
use crate::model::Layer;

/// Fields described in full; the rest are only named, to keep wide tables short.
const DETAILED_FIELDS: usize = 20;

/// Validity checks compare every pair of segments, so huge outlines are skipped.
const VALIDATE_UP_TO: usize = 2000;

/// `only`: describe just the fields whose name contains one of these.
pub fn info(name: &str, layer: &Layer, only: &[String]) -> String {
    let mut out = String::new();
    let kinds: Vec<String> = layer
        .kinds()
        .iter()
        .map(|(k, n)| format!("{n} {k}"))
        .collect();
    let empty = layer.features.iter().filter(|f| f.geom.is_none()).count();
    let _ = write!(out, "{name}: {} features", layer.features.len());
    if !kinds.is_empty() {
        let _ = write!(out, " ({})", kinds.join(", "));
    }
    if empty > 0 {
        let _ = write!(out, ", {empty} without geometry");
    }
    out.push('\n');
    if let Some(b) = layer.bbox() {
        let _ = writeln!(
            out,
            "bbox {} {} {} {} (lon/lat)",
            short(b.min().x),
            short(b.min().y),
            short(b.max().x),
            short(b.max().y)
        );
    }
    let (mut invalid, mut skipped) = (0, 0);
    for g in layer.features.iter().filter_map(|f| f.geom.as_ref()) {
        if g.coords_count() > VALIDATE_UP_TO {
            skipped += 1;
        } else if !g.is_valid() {
            invalid += 1;
        }
    }
    if invalid > 0 {
        let _ = writeln!(out, "warning: {invalid} invalid geometries");
    }
    if skipped > 0 {
        let _ = writeln!(
            out,
            "note: {skipped} geometries over {VALIDATE_UP_TO} vertices were not checked for validity"
        );
    }

    let names = layer.field_names();
    let picked: Vec<&String> = names
        .iter()
        .filter(|n| {
            only.is_empty()
                || only
                    .iter()
                    .any(|o| n.to_lowercase().contains(&o.to_lowercase()))
        })
        .collect();
    let _ = writeln!(out, "fields {}:", names.len());
    let limit = if only.is_empty() {
        DETAILED_FIELDS
    } else {
        usize::MAX
    };
    for n in picked.iter().take(limit) {
        let _ = writeln!(out, "  {n} {}", describe(layer, n));
    }
    if picked.len() > limit {
        let rest: Vec<&str> = picked[limit..].iter().map(|n| n.as_str()).collect();
        let _ = writeln!(out, "  also: {}", rest.join(" "));
    }
    out
}

fn describe(layer: &Layer, field: &str) -> String {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let (mut nulls, mut numeric, mut total) = (0, 0, 0);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for f in &layer.features {
        let v = f.props.get(field).unwrap_or(&Value::Null);
        if v.is_null() {
            nulls += 1;
            continue;
        }
        total += 1;
        if let (Value::Number(_), Some(n)) = (v, to_num(v)) {
            numeric += 1;
            lo = lo.min(n);
            hi = hi.max(n);
        }
        let text = cell(v);
        let n = counts.entry(text.clone()).or_insert(0);
        if *n == 0 {
            order.push(text);
        }
        *n += 1;
    }
    let mut s = if total == 0 {
        "all null".to_string()
    } else if numeric == total {
        if order.len() == 1 {
            format!("num, always {}", short(lo))
        } else {
            format!("num {}..{}", short(lo), short(hi))
        }
    } else if order.len() == 1 {
        format!("text, always \"{}\"", clip(&order[0]))
    } else {
        // Most common first, so categories show up before one-off values.
        order.sort_by_key(|t| std::cmp::Reverse(counts[t]));
        let sample: Vec<String> = order.iter().take(3).map(|t| clip(t)).collect();
        format!("text, {} unique: {}", order.len(), sample.join(", "))
    };
    if nulls > 0 && total > 0 {
        let _ = write!(s, ", {nulls} null");
    }
    s
}

fn clip(s: &str) -> String {
    if s.chars().count() <= 24 {
        s.to_string()
    } else {
        let cut: String = s.chars().take(23).collect();
        format!("{cut}…")
    }
}

/// Up to four decimals, without trailing zeros.
pub fn short(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

/// Attribute rows as tab-separated text.
pub fn table(layer: &Layer, limit: usize, fields: &[String]) -> String {
    let names = if fields.is_empty() {
        layer.field_names()
    } else {
        fields.to_vec()
    };
    let mut out = names.join("\t");
    for f in layer.features.iter().take(limit) {
        out.push('\n');
        let row: Vec<String> = names
            .iter()
            .map(|n| match f.props.get(n) {
                Some(Value::Number(x)) if x.is_f64() => x.as_f64().map(short).unwrap_or_default(),
                Some(v) => cell(v).replace(['\t', '\n', '\r'], " "),
                None => String::new(),
            })
            .collect();
        out.push_str(&row.join("\t"));
    }
    if layer.features.len() > limit {
        let _ = write!(out, "\n(+{} more rows)", layer.features.len() - limit);
    }
    out
}
