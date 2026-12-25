---
name: terrula
description: Inspect, query and draw maps (GeoJSON, CSV with lon/lat, Shapefile) with the terrula CLI. Use for buffers, clipping, spatial joins, areas, distances and map images instead of reading map files into context.
---

1. Never read a map file directly. Run `terrula info FILE` first; add part of a field name to see hidden fields: `terrula info FILE pop`.
2. Do the whole task in one pipeline: `terrula run 'a.geojson | filter pop > 1e6 | buffer 50km | save out.geojson'`.
3. Distances need a unit (`m`, `km`, `mi`, `ft`). `$area` is km², `$length` is km.
4. Results are always WGS84. If a file is rejected as not lon/lat, add its CRS: `a.geojson crs=EPSG:32643`.
5. Add `assert` for facts that must hold (`assert $count == 12`), and read every `warning:` line.

`terrula help` prints all operations.
