# Terrula

**A 2 MB GIS engine for AI agents.** One binary, one-line pipelines, short answers.

![Two one-line commands in a terminal: Terrula corrects a misspelled field and draws population density by country, then draws the land more than 500 km from every city in a file](assets/demo.gif)

```bash
terrula run 'countries.geojson | set density = POP_EST / $area | render density.png color=density'
```

Buffers, overlays, spatial joins, areas and map images from the command line or over MCP. It runs
on its own: no Python and no libraries.

| | Size |
|---|---:|
| QGIS installer (macOS) | 1,814 MB |
| **Terrula binary (macOS, Apple silicon)** | **2.0 MB** |

This is not a QGIS replacement: no rasters, no interactive maps, no plugins.
We have not benchmarked speed against QGIS.

## Checked against QGIS

Same maps, both programs (QGIS 4.4.1, Natural Earth: 242 countries, 243 cities, 13 rivers):

| | Largest difference |
|---|---:|
| Areas and lengths | under 0.000001% |
| Clip and erase, area of each result | 0.0002% |
| Dissolve, area of each result | 0.000005% |

Buffers are checked against geometry instead: every point on the edge of a 10 km buffer should
lie 10 km from the country, measured on the ellipsoid.

| Countries, 10 km buffer | Typical error | Worst error |
|---|---:|---:|
| **Terrula** | **0.001%** | **0.2%** |
| QGIS, one local projection per country | 0.004% | 31% |
| QGIS, layer in Web Mercator | 7% | 91% |

QGIS can match this too if you split wide countries and pick a projection for each piece;
Terrula does that by itself. Antarctica is left out: shapes around a pole are reported and
not buffered. `scripts/compare-qgis.py` repeats the whole comparison in about a minute.

## Measured with an agent

Eight map questions, answered by Claude Sonnet 5.6 with Terrula alone and with GeoPandas alone:

| | Terrula | GeoPandas |
|---|---:|---:|
| Correct answers | 8 of 8 | 8 of 8 |
| Tokens the model wrote | **7,570** | 10,936 |
| Tokens processed in total | 1,973,594 | **1,731,441** |
| Time | **79 s** | 190 s |

The model writes about a third less, but the total does not go down: it made 17 calls instead of
14, and each call reads the whole conversation again. Of the 111 seconds saved, 95 come from one
task. With both tools installed there was no gain: the agent went to Python every time. This is
one run per task, so a rough picture. [Questions, answers and limits](bench/2026-12-26-agent.md).

## Install

Download one file. There is nothing else to set up.

| System | File |
|---|---|
| macOS, Apple silicon | `terrula-0.1.0-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `terrula-0.1.0-x86_64-apple-darwin.tar.gz` |
| Linux, x86-64 | `terrula-0.1.0-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 | `terrula-0.1.0-aarch64-unknown-linux-musl.tar.gz` |
| Windows, x86-64 | `terrula-0.1.0-x86_64-pc-windows-gnu.zip` |

macOS and Linux, with the name for your system:

```bash
NAME=terrula-0.1.0-aarch64-apple-darwin
curl -fsSL https://github.com/Shera99/terrula/releases/download/v0.1.0/$NAME.tar.gz | tar -xz
./$NAME/terrula --version
```

Windows, in PowerShell:

```powershell
$name = "terrula-0.1.0-x86_64-pc-windows-gnu"
Invoke-WebRequest "https://github.com/Shera99/terrula/releases/download/v0.1.0/$name.zip" -OutFile "$name.zip"
Expand-Archive "$name.zip" .
& ".\$name\terrula.exe" --version
```

Then move the program to a folder on your `PATH`. Checksums are in `SHA256SUMS` on the
[release page](https://github.com/Shera99/terrula/releases).

The files are not signed by Apple or Microsoft. On a Mac the `curl` command above works as is; a
copy downloaded in a browser is blocked until you run `xattr -d com.apple.quarantine terrula`.

### In Claude Desktop

1. Download [`terrula-0.1.0.mcpb`](https://github.com/Shera99/terrula/releases/download/v0.1.0/terrula-0.1.0.mcpb)
   and open it. One file covers macOS, Windows and Linux.
2. In Settings, Extensions, Terrula, choose the folder with your maps and switch Terrula on. It
   sees nothing outside that folder.
3. Ask in a new chat: "How many cities in cities.geojson are within 25 km of a river in
   rivers.geojson?"

The file is not signed, so the app may warn you. Tried in Claude Desktop on a Mac.

### From source

With Rust installed you can build it yourself:

```bash
cargo install --git https://github.com/Shera99/terrula
```

## Use

```bash
# What is in this file?
terrula info cities.geojson

# Cities within 25 km of a river, with their country, as a map and a file
terrula run 'cities.geojson | near rivers.geojson 25km | join countries.geojson NAME,CONTINENT | render near.png base=countries.geojson color=CONTINENT | save near.geojson'

# Two statements: name a result, then use it
terrula run 'big = cities.geojson | filter pop_max > 5e6 | buffer 300km
countries.geojson | intersects big | dissolve by CONTINENT sum POP_EST | show'
```

As an MCP server, limited to one folder:

```bash
claude mcp add terrula -- terrula mcp /path/to/maps
```

It exposes two tools, `gis_info` and `gis_run`. For agents that work in a shell, copy
[`skills/terrula`](skills/terrula) to `~/.claude/skills/` instead.

## Operations

| Goal | Steps |
|---|---|
| Rows | `filter` `sort` `limit` `assert` |
| Fields | `set` `select` `drop` `show` `info` |
| Shapes | `buffer 50km` `simplify 500m` `centroid` `dissolve by f sum a,b` |
| Two layers | `clip` `erase` `within` `intersects` `outside` `near f 10km` `join` `count` |
| Output | `save out.geojson` `save out.csv` `render map.png` |

Reads GeoJSON, CSV with lon/lat columns and Shapefile. `terrula help` prints the full syntax.

## Built to be hard to misuse

- **One coordinate system.** Every file becomes WGS84 on load, so layers cannot be mixed up. Metres that pretend to be degrees are rejected.
- **Real units.** Areas, lengths and buffers are computed on the ellipsoid. `buffer 50` is an error; `buffer 50km` is not.
- **Errors that help.** ``unknown field `pop_est`; did you mean POP_EST?``
- **Safe files.** An input is never overwritten, and the MCP server cannot leave its folder.

## Limits

- Files up to 512 MB, held in memory.
- EPSG 4326, 3857 and UTM are built in; other systems need a `+proj` string.
- Overlays use straight edges in lon/lat, like most GIS defaults.
- `simplify` treats each shape alone, so shared borders can separate.
- Shapes around a pole are not buffered; you get a warning.
- A circle around a point has 128 sides, so its area is 0.04% below a true circle.

## License

MIT. The maps above use public-domain [Natural Earth](https://www.naturalearthdata.com/) data.
