"""Compares Terrula with QGIS on real maps and prints one line per check.

Run it with the Python that ships with QGIS; nothing is installed or changed:

    Q=/Applications/QGIS.app/Contents    # macOS, QGIS 4.4
    R=$Q/Resources
    env PYTHONHOME=$Q/Frameworks PROJ_DATA=$R/qgis/proj QT_QPA_PLATFORM=offscreen \\
        PYTHONPATH=$R/python3.12/site-packages:$R/python3.12:$R/python3.12/lib-dynload:$R/qgis/python:$R/qgis/python/plugins \\
        $Q/MacOS/python3.12 scripts/compare-qgis.py $Q/MacOS target/release/terrula MAPS

MAPS holds countries.geojson, cities.geojson and rivers.geojson, for example Natural Earth
admin_0_countries (1:50m), populated_places_simple and rivers_lake_centerlines (1:110m).

Buffers are judged by a rule that needs neither program: every point on the outline of a
10 km buffer lies 10 km from the shape, measured along the ellipsoid.
"""

import json
import math
import os
import subprocess
import sys
import tempfile

import numpy as np
from pyproj import Geod
from qgis.core import *

PREFIX, TERRULA, MAPS = sys.argv[1:4]
GEOD = Geod(ellps="WGS84")
SAMPLES = 60


# ---- distance from a point to a shape along the ellipsoid


def rings(g):
    out = []
    for part in g.constParts():
        lines = [part]
        if hasattr(part, "exteriorRing"):
            holes = range(part.numInteriorRings())
            lines = [part.exteriorRing()] + [part.interiorRing(i) for i in holes]
        out += [np.array([(p.x(), p.y()) for p in line.points()]) for line in lines]
    return out


def densify(ring, step=0.02):
    out = []
    for a, b in zip(ring[:-1], ring[1:]):
        n = max(1, math.ceil(np.abs(b - a).max() / step))
        out.append(a + (b - a) * (np.arange(n)[:, None] / n))
    return np.vstack(out + [ring[-1:]])


def on_sphere(p):
    lon, lat = np.radians(p[:, 0]), np.radians(p[:, 1])
    return np.stack([np.cos(lat) * np.cos(lon), np.cos(lat) * np.sin(lon), np.sin(lat)], 1)


class Source:
    def __init__(self, g):
        self.point = g.asPoint() if g.type() == QgsWkbTypes.PointGeometry else None
        if self.point is None:
            lines = [densify(r) for r in rings(g)]
            self.a = np.vstack([r[:-1] for r in lines])
            self.b = np.vstack([r[1:] for r in lines])
            self.unit = on_sphere(self.a)

    def distance(self, p):
        if self.point is not None:
            return GEOD.inv(self.point.x(), self.point.y(), *p)[2]
        # A rough pass on the sphere picks the nearby edges, the exact one measures them.
        rough = np.linalg.norm(self.unit - on_sphere(p[None])[0], axis=1) * 6371
        near = np.nonzero(rough <= rough.min() * 1.012 + 5)[0]

        def local(q):
            n = len(q)
            az, _, d = GEOD.inv(np.full(n, p[0]), np.full(n, p[1]), q[:, 0], q[:, 1])
            return np.stack([d * np.sin(np.radians(az)), d * np.cos(np.radians(az))], 1)

        a, b = local(self.a[near]), local(self.b[near])
        d = b - a
        t = np.clip(-(a * d).sum(1) / np.maximum((d * d).sum(1), 1e-9), 0, 1)[:, None]
        return np.hypot(*(a + d * t).T).min()


def offset_errors(pairs, meters):
    """Percent error of the offset, at random outline points of every buffer."""
    rng = np.random.default_rng(1)
    out = []
    for source, buffer in pairs:
        points = np.vstack(rings(buffer))
        picked = rng.choice(len(points), min(SAMPLES, len(points)), replace=False)
        s = Source(source)
        out += [abs(s.distance(p) / meters - 1) * 100 for p in points[picked]]
    return f"median {np.median(out):.3f}%, 99% within {np.percentile(out, 99):.2f}%, worst {max(out):.2f}%"


# ---- the two programs


def main():
    QgsApplication.setPrefixPath(PREFIX, True)
    app = QgsApplication([], False)
    app.initQgis()
    import processing
    from processing.core.Processing import Processing

    Processing.initialize()
    wgs = QgsCoordinateReferenceSystem("EPSG:4326")
    transforms = QgsProject.instance().transformContext()
    ruler = QgsDistanceArea()
    ruler.setSourceCrs(wgs, transforms)
    ruler.setEllipsoid("WGS84")
    tmp = tempfile.TemporaryDirectory()

    def layer(path):
        found = QgsVectorLayer(path, "x", "ogr")
        assert found.isValid(), path
        return found

    # Numbered copies, so that features can be paired up afterwards.
    maps = {}
    for name in ("countries", "cities", "rivers"):
        with open(f"{MAPS}/{name}.geojson", encoding="utf-8") as f:
            features = json.load(f)["features"]
        for i, f in enumerate(features):
            cont = f["properties"].get("CONTINENT", "")
            f["properties"] = {"id": i, "cont": cont}
        maps[name] = f"{tmp.name}/{name}.geojson"
        with open(maps[name], "w", encoding="utf-8") as f:
            json.dump({"type": "FeatureCollection", "features": features}, f)

    def terrula(pipeline, out="out"):
        path = f"{tmp.name}/{out}.geojson"
        run = [os.path.abspath(TERRULA), "run", f"{pipeline} | save {out}.geojson"]
        subprocess.run(run, cwd=tmp.name, check=True, capture_output=True)
        return layer(path)

    def qgis(algorithm, **args):
        context = QgsProcessingContext()
        context.setInvalidGeometryCheck(QgsFeatureRequest.GeometryNoCheck)
        return processing.run(algorithm, {"OUTPUT": "memory:", **args}, context=context)["OUTPUT"]

    def shapes(source, key="id"):
        found = {f[key]: QgsGeometry(f.geometry()) for f in source.getFeatures()}
        return {k: g for k, g in found.items() if not g.isEmpty()}

    def size(g):
        flat = g.type() == QgsWkbTypes.PolygonGeometry
        return ruler.measureArea(g) if flat else ruler.measureLength(g)

    def report(name, mine, theirs):
        same = mine.keys() == theirs.keys()
        worst = max(abs(size(mine[k]) / size(theirs[k]) - 1) for k in mine.keys() & theirs.keys())
        print(f"{name}: {len(mine)} features, same set: {same}, largest difference {worst:.1e}")

    print("QGIS", Qgis.QGIS_VERSION, "| GEOS", Qgis.geosVersion())
    for name, unit in (("countries", "$area * 1e6"), ("rivers", "$length * 1e3")):
        rows = terrula(f"{name}.geojson | set v = {unit}").getFeatures()
        worst = max(abs(f["v"] / size(f.geometry()) - 1) for f in rows)
        print(f"{unit.split()[0][1:]} of {name}: largest difference {worst:.1e}")

    terrula("cities.geojson | buffer 300km", "circles")
    circles = layer(f"{tmp.name}/circles.geojson")
    for step, algorithm in (("clip", "native:clip"), ("erase", "native:difference")):
        for name in ("countries", "rivers"):
            mine = shapes(terrula(f"{name}.geojson | {step} circles.geojson"))
            theirs = shapes(qgis(algorithm, INPUT=layer(maps[name]), OVERLAY=circles))
            report(f"{step} {name}", mine, theirs)
    mine = shapes(terrula("countries.geojson | dissolve by cont"), "cont")
    report("dissolve", mine, shapes(qgis("native:dissolve", INPUT=layer(maps["countries"]), FIELD=["cont"]), "cont"))

    def one_plane(g, meters):
        """The careful way by hand: a plane centred on the feature."""
        c = g.pointOnSurface().asPoint()
        plane = QgsCoordinateReferenceSystem.fromProj(
            f"+proj=aeqd +lat_0={c.y()} +lon_0={c.x()} +datum=WGS84 +units=m"
        )
        flat = g if g.type() == QgsWkbTypes.PointGeometry else g.densifyByDistance(0.5)
        flat.transform(QgsCoordinateTransform(wgs, plane, transforms))
        out = flat.makeValid().buffer(meters, 16)
        out.transform(QgsCoordinateTransform(plane, wgs, transforms))
        return out

    def mercator(name, meters):
        web = QgsCoordinateReferenceSystem("EPSG:3857")
        flat = qgis("native:reprojectlayer", INPUT=layer(maps[name]), TARGET_CRS=web)
        wide = qgis("native:buffer", INPUT=flat, DISTANCE=meters, SEGMENTS=16)
        return shapes(qgis("native:reprojectlayer", INPUT=wide, TARGET_CRS=wgs))

    # Antarctica is left out: Terrula reports shapes around a pole and does not buffer them.
    for name, km in (("countries", 0.1), ("countries", 10), ("countries", 100), ("rivers", 20), ("cities", 500)):
        source = {k: g for k, g in shapes(layer(maps[name])).items() if g.boundingBox().yMinimum() > -89}
        for who, found in (
            ("Terrula", shapes(terrula(f"{name}.geojson | buffer {km}km"))),
            ("QGIS, one plane per feature", {k: one_plane(QgsGeometry(g), km * 1e3) for k, g in source.items()}),
            ("QGIS, Web Mercator", mercator(name, km * 1e3)),
        ):
            pairs = [(g, found[k]) for k, g in source.items() if k in found and not found[k].isEmpty()]
            print(f"buffer {name} {km} km, {who}: {offset_errors(pairs, km * 1e3)}", flush=True)
    tmp.cleanup()
    app.exitQgis()


main()
