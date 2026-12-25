//! MCP server over stdio. Speaks the stateless 2026-07-28 protocol and still answers
//! the older `initialize` handshake, because many clients have not moved yet.

use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::pipeline::Session;

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

pub const GUIDE: &str = "Pipeline: `file | step | step`. Several statements: separate with `;`, name one with `x = ...`.\n\
Files: .geojson .csv(lon,lat) .shp. Results are always WGS84 lon/lat; for projected files without a CRS add crs=EPSG:n after the name.\n\
filter EXPR | set f = EXPR | assert EXPR | select a,b | drop a,b | sort f [desc] | limit N\n\
buffer 50km | simplify 500m | centroid | dissolve [by f] [sum a,b]\n\
clip F | erase F | within F | intersects F | outside F | near F 10km | join F [fields] | count F as n\n\
show [N] [fields] | info [name part] | save out.geojson|out.csv | render map.png [color=f] [base=F] [width=1200] [size=4]\n\
EXPR: and or not == != < <= > >= ~(contains) in (\"a\",\"b\") + - * / null; $area(km2) $length(km) $lon $lat $type $count(rows). Odd field names in `backticks`.";

pub fn serve(root: &Path) -> Result<(), String> {
    let stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            // A panic on some broken geometry must not take the whole server down.
            Ok(msg) => std::panic::catch_unwind(|| handle(&msg, root)).unwrap_or_else(|_| {
                let id = msg.get("id").unwrap_or(&Value::Null);
                Some(error(
                    id,
                    -32603,
                    "internal error: this input crashed the engine",
                    None,
                ))
            }),
            Err(e) => Some(error(
                &Value::Null,
                -32700,
                &format!("parse error: {e}"),
                None,
            )),
        };
        if let Some(r) = reply {
            writeln!(stdout, "{r}")
                .and_then(|()| stdout.flush())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Returns `None` for notifications, which must not be answered.
pub fn handle(msg: &Value, root: &Path) -> Option<Value> {
    let id = msg.get("id")?;
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return Some(error(id, -32600, "invalid request", None));
    };
    let params = msg.get("params").unwrap_or(&Value::Null);
    let asked = params
        .get("_meta")
        .and_then(|m| m.get(VERSION_KEY))
        .and_then(Value::as_str);
    if let Some(v) = asked
        && v != MODERN
    {
        return Some(error(
            id,
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported": [MODERN], "requested": v})),
        ));
    }
    let mut result = match method {
        "server/discover" => json!({
            "supportedVersions": [MODERN],
            "capabilities": {"tools": {}},
            "ttlMs": 3_600_000,
            "cacheScope": "public",
        }),
        "initialize" => {
            let wanted = params.get("protocolVersion").and_then(Value::as_str);
            let version = wanted.filter(|v| LEGACY.contains(v)).unwrap_or(LEGACY[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": server_info(),
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => match call(params, root) {
            Ok(r) => r,
            Err(e) => return Some(error(id, -32602, &e, None)),
        },
        _ => return Some(error(id, -32601, &format!("unknown method {method}"), None)),
    };
    if asked.is_some() || method == "server/discover" {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
        if method == "tools/list" {
            result["ttlMs"] = json!(3_600_000);
            result["cacheScope"] = json!("public");
        }
    }
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn server_info() -> Value {
    json!({"name": "terrula", "version": env!("CARGO_PKG_VERSION")})
}

fn error(id: &Value, code: i32, message: &str, data: Option<Value>) -> Value {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data {
        e["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": e})
}

pub fn tools() -> Value {
    json!([
        {
            "name": "gis_info",
            "description": "Summarise a map file (features, bbox, fields, value ranges) without reading it into context. Use before gis_run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "fields": {"type": "string", "description": "Only fields containing these words, comma separated"}
                },
                "required": ["path"]
            }
        },
        {
            "name": "gis_run",
            "description": GUIDE,
            "inputSchema": {
                "type": "object",
                "properties": {"pipeline": {"type": "string"}},
                "required": ["pipeline"]
            }
        }
    ])
}

/// Tool failures are results the model can read and fix, not protocol errors.
fn call(params: &Value, root: &Path) -> Result<Value, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").unwrap_or(&Value::Null);
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{name}: missing argument `{key}`"))
    };
    let session = Session::new(Some(root))?;
    let outcome = match name {
        "gis_info" => {
            let only: Vec<String> = args
                .get("fields")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            session.info(text("path")?, &only, None)
        }
        "gis_run" => session.run(text("pipeline")?),
        _ => return Err(format!("unknown tool `{name}`")),
    };
    let (body, failed) = match outcome {
        Ok(t) => (t, false),
        Err(e) => (e, true),
    };
    Ok(json!({
        "content": [{"type": "text", "text": body.trim_end()}],
        "isError": failed,
    }))
}
