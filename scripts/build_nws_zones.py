#!/usr/bin/env python3
"""Build the compact NWS zone-geometry asset used by the map.

NWS zone-based alerts (winter storm warnings, winter weather advisories,
watches, wind advisories, fire weather, marine) have no storm polygon:
their GeoJSON `geometry` is null and `affectedZones` points at NWS zone
features. The app shades them from this bundled asset instead of making one
API request per zone.

Inputs are the public-domain NWS WSOM shapefiles (zipped ESRI shapefiles):

  * Public forecast zones  https://www.weather.gov/source/gis/Shapefiles/WSOM/z_16ap26.zip
  * Fire weather zones     https://www.weather.gov/source/gis/Shapefiles/WSOM/fz16ap26.zip
  * Marine zones           https://www.weather.gov/source/gis/Shapefiles/WSOM/mz16ap26.zip
  * Offshore zones         https://www.weather.gov/source/gis/Shapefiles/WSOM/oz16ap26.zip

Output (little-endian binary loaded by `src/geodata.rs`):

  assets/zones.bin  "SSZN" v1 + u32 zone_count + zones:
                    { u8 kind (0 = forecast/marine, 1 = fire),
                      [6] NWS zone code,
                      u32 ring_count,
                      rings of u32 point_count + delta/zigzag varint
                      fixed-point (1e-5 degree) lon,lat pairs }

Simplification uses Douglas-Peucker at `--tolerance` degrees (default
0.004, about 400 m) so the asset stays a few MB while keeping zone
outlines faithful at map zooms. Codes are stored exactly as the NWS API
uses them in `/zones/<type>/<code>` URLs.
"""

from __future__ import annotations

import argparse
import math
import struct
import urllib.request
import zipfile
from pathlib import Path

ZONE_MAGIC = b"SSZN"
VERSION = 1

KIND_FORECAST = 0
KIND_FIRE = 1

SOURCES = [
    ("z_16ap26.zip", "public", KIND_FORECAST),
    ("mz16ap26.zip", "marine", KIND_FORECAST),
    ("oz16ap26.zip", "offshore", KIND_FORECAST),
    ("fz16ap26.zip", "fire", KIND_FIRE),
]
BASE_URL = "https://www.weather.gov/source/gis/Shapefiles/WSOM/"
SCALE = 100_000.0  # fixed-point 1e-5 degree (~1 m)


def read_dbf(data: bytes):
    """Minimal DBF reader: returns a list of {field: text} records."""
    numrec, hdrlen, reclen = struct.unpack("<IHH", data[4:12])
    fields = []
    pos = 32
    while pos < hdrlen - 1 and data[pos] != 0x0D:
        name = data[pos : pos + 11].split(b"\0")[0].decode("ascii", "replace")
        size = data[pos + 16]
        fields.append((name, size))
        pos += 32
    records = []
    for i in range(numrec):
        start = hdrlen + i * reclen
        rec = data[start : start + reclen]
        if not rec or rec[:1] == b"*":
            continue
        out = {}
        p = 1
        for name, size in fields:
            out[name] = rec[p : p + size].decode("latin1").strip()
            p += size
        records.append(out)
    return records


def read_shp_polygons(data: bytes):
    """Minimal ESRI shapefile reader for Polygon records.

    Returns one entry per record: a list of rings, each a list of (x, y).
    """
    pos = 100  # skip the 100-byte header
    polygons = []
    while pos + 8 <= len(data):
        _recnum, content_words = struct.unpack(">II", data[pos : pos + 8])
        pos += 8
        content = data[pos : pos + content_words * 2]
        pos += content_words * 2
        if len(content) < 4:
            continue
        shape_type = struct.unpack_from("<I", content, 0)[0]
        if shape_type != 5:  # Polygon
            polygons.append([])
            continue
        num_parts, num_points = struct.unpack_from("<II", content, 36)
        parts = list(struct.unpack_from(f"<{num_parts}I", content, 44))
        point_offset = 44 + 4 * num_parts
        points = [
            struct.unpack_from("<dd", content, point_offset + i * 16)
            for i in range(num_points)
        ]
        rings = []
        for i, start in enumerate(parts):
            end = parts[i + 1] if i + 1 < num_parts else num_points
            rings.append(points[start:end])
        polygons.append(rings)
    return polygons


def simplify_polyline(points, tolerance: float):
    """Douglas-Peucker simplification of an open polyline."""
    if len(points) < 3:
        return list(points)
    keep = [False] * len(points)
    keep[0] = keep[-1] = True
    stack = [(0, len(points) - 1)]
    tol2 = tolerance * tolerance
    while stack:
        a, b = stack.pop()
        if b <= a + 1:
            continue
        ax, ay = points[a]
        bx, by = points[b]
        dx, dy = bx - ax, by - ay
        den = dx * dx + dy * dy
        max_d = -1.0
        max_i = -1
        for i in range(a + 1, b):
            px, py = points[i]
            if den == 0.0:
                d = (px - ax) ** 2 + (py - ay) ** 2
            else:
                t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / den))
                qx, qy = ax + t * dx, ay + t * dy
                d = (px - qx) ** 2 + (py - qy) ** 2
            if d > max_d:
                max_d = d
                max_i = i
        if max_d > tol2:
            keep[max_i] = True
            stack.append((a, max_i))
            stack.append((max_i, b))
    return [p for p, k in zip(points, keep) if k]


def simplify_ring(ring, tolerance: float):
    """Simplify a closed (or unclosed) polygon ring."""
    pts = list(ring)
    if len(pts) > 1 and pts[0] == pts[-1]:
        pts = pts[:-1]
    if len(pts) <= 3:
        return pts
    x0, y0 = pts[0]
    far = max(
        range(len(pts)),
        key=lambda i: (pts[i][0] - x0) ** 2 + (pts[i][1] - y0) ** 2,
    )
    if far == 0:
        return pts[:3]
    first = simplify_polyline(pts[: far + 1], tolerance)
    second = simplify_polyline(pts[far:] + [pts[0]], tolerance)
    out = first[:-1] + second[:-1]
    return out if len(out) >= 3 else pts[:3]


def unwrap_ring(ring):
    """Unwrap longitudes so a ring crossing the antimeridian stays continuous.

    Shapefile rings crossing +/-180 otherwise produce one vertex at -179 and
    the next at +179, which projects as a chord across the entire world map
    (the white lines across CONUS when zoomed out).
    """
    if not ring:
        return ring
    out = [ring[0]]
    prev = ring[0][0]
    for x, y in ring[1:]:
        while x - prev > 180.0:
            x -= 360.0
        while x - prev < -180.0:
            x += 360.0
        out.append((x, y))
        prev = x
    return out


def ring_area(points):
    area = 0.0
    n = len(points)
    for i in range(n):
        x1, y1 = points[i]
        x2, y2 = points[(i + 1) % n]
        area += x1 * y2 - x2 * y1
    return abs(area) / 2.0


def dest_for(base: str, mode: str) -> str:
    if mode in ("public", "fire"):
        # DBF carries the 5-char state+zone code (e.g. KS032, WA658); the
        # NWS API zone id inserts a 'Z' after the 2-letter state.
        stz = base
        return f"{stz[:2]}Z{stz[2:]}"
    return base


def load_source(zip_path: Path, mode: str, tolerance: float):
    with zipfile.ZipFile(zip_path) as zf:
        names = {n.lower(): n for n in zf.namelist()}
        stem = zip_path.stem.lower()
        dbf_name = names.get(f"{stem}.dbf")
        shp_name = names.get(f"{stem}.shp")
        if not dbf_name or not shp_name:
            raise SystemExit(f"{zip_path}: missing .dbf/.shp")
        records = read_dbf(zf.read(dbf_name))
        polygons = read_shp_polygons(zf.read(shp_name))
    if len(records) != len(polygons):
        raise SystemExit(
            f"{zip_path}: dbf has {len(records)} records, shp has {len(polygons)}"
        )
    zones: dict[str, list] = {}
    order: list[str] = []
    for rec, rings in zip(records, polygons):
        if mode in ("public", "fire"):
            raw = rec.get("STATE_ZONE", "")
            if len(raw) != 5:
                continue
            code = dest_for(raw, mode)
        else:
            code = rec.get("ID", "")
        if len(code) != 6:
            continue
        simplified = []
        for ring in rings:
            if len(ring) < 3:
                continue
            pts = simplify_ring(ring, tolerance)
            if len(pts) >= 3:
                pts = unwrap_ring(pts)
            if len(pts) >= 3 and ring_area(pts) >= 1e-8:
                simplified.append(pts)
        if not simplified:
            continue
        if code not in zones:
            zones[code] = []
            order.append(code)
        # Duplicate zone codes are split geometry parts (e.g. a county
        # split by water); keep every part as its own ring group.
        zones[code].extend(simplified)
    return code_kind(mode), [(code, zones[code]) for code in order]


def code_kind(mode: str) -> int:
    return KIND_FIRE if mode == "fire" else KIND_FORECAST


def put_varint(out: bytearray, value: int) -> None:
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            break


def zigzag(value: int) -> int:
    return (value << 1) ^ (value >> 31)


def encode_zones(entries, out_path: Path) -> None:
    # Merge same (kind, code) entries in first-seen order (Python dicts
    # preserve insertion order); public and marine share the forecast kind
    # and do not collide by code.
    merged: dict[tuple[int, str], list] = {}
    for kind, code, rings in entries:
        merged.setdefault((kind, code), []).extend(rings)
    buf = bytearray(ZONE_MAGIC)
    buf += struct.pack("<II", VERSION, len(merged))
    total_points = 0
    for (kind, code), rings in merged.items():
        if len(code) != 6:
            raise SystemExit(f"bad zone code {code!r}")
        buf += struct.pack("<B6sI", kind, code.encode("ascii"), len(rings))
        for ring in rings:
            buf += struct.pack("<I", len(ring))
            px = py = 0
            for x, y in ring:
                ix = round(x * SCALE)
                iy = round(y * SCALE)
                put_varint(buf, zigzag(ix - px))
                put_varint(buf, zigzag(iy - py))
                px, py = ix, iy
                total_points += 1
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(buf)
    print(
        f"zones: {len(merged)} zones, {total_points} points, "
        f"{len(buf) / 1e6:.2f} MB -> {out_path}"
    )


def fetch_if_missing(cache_dir: Path, name: str) -> Path:
    path = cache_dir / name
    if not path.exists():
        cache_dir.mkdir(parents=True, exist_ok=True)
        url = BASE_URL + name
        print(f"downloading {url}")
        req = urllib.request.Request(url, headers={"User-Agent": "stormscope-assets/1.0"})
        with urllib.request.urlopen(req, timeout=120) as resp:
            path.write_bytes(resp.read())
    return path


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--cache-dir",
        type=Path,
        default=Path("/tmp/stormscope-nws-zones"),
        help="where the source zips are cached/downloaded",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("crates/stormscope-app/assets/zones.bin"),
    )
    parser.add_argument("--tolerance", type=float, default=0.004)
    args = parser.parse_args()

    entries = []
    for name, mode, kind in SOURCES:
        zip_path = fetch_if_missing(args.cache_dir, name)
        got_kind, zones = load_source(zip_path, mode, args.tolerance)
        assert got_kind == kind
        entries.extend((kind, code, rings) for code, rings in zones)
        print(f"{name}: {len(zones)} {mode} zones")
    encode_zones(entries, args.out)


if __name__ == "__main__":
    main()
