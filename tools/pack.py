#!/usr/bin/env python3
"""构建 ArcRadar 数据包：参考图、预先算好的 SIFT 特征、点位、种类表。

    python tools/pack.py --out data

本工具复用原型的瓦片拼接与地图定义（`reference/python-prototype/arcradar/{maps,tiles,align}.py`）；
运行时从不下载参考图，只有本工具会下载。

输出全部位于 `--out` 下：

    manifest.json                       版本、署名、地图表、逐文件 SHA-256、接缝
    kinds.json                          docs/KINDS.md 中纳入范围的种类
    ref/<map>_<layer>_<spec>.json       参考图元数据
    ref/<map>_<layer>_<spec>.jpg        参考图灰度（JPEG q92），仅供跟踪使用
    ref/<map>_<layer>_<spec>.feat       ARF1：u32 N、N*2 个 f32 关键点、N*128 个 f32 描述子
    markers/<map>.json                  该图的点位，只保留程序会读的字段

`<spec>` 取 `detail`（可玩区域加边距，细节最高）或 `whole`（整幅图，覆盖边缘）。
特征在写 JPEG *之前* 的灰度图上计算，运行时缓存的特征必须与它一致。

地图数据 (c) MetaForge - https://metaforge.app/arc-raiders
"""
from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
import time
import urllib.request
from pathlib import Path

import cv2
import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "reference" / "python-prototype"))

from arcradar import tiles  # noqa: E402
from arcradar.align import REF_FEATURES, _sift  # noqa: E402
from arcradar.maps import MAPS  # noqa: E402

PACK_VERSION = 1
ATTRIBUTION = "Map data © MetaForge — https://metaforge.app/arc-raiders"
MARKERS_URL = "https://metaforge.app/api/game-map-data?tableID=arc_map_data&mapID="
UA = "arc-radar/0.1 (screen-only overlay; +https://metaforge.app/arc-raiders)"
SPECS = {"detail": "hi", "whole": "full"}
MARKER_FIELDS = ("id", "lat", "lng", "zlayers", "category", "subcategory", "instanceName",
                 "eventConditionMask", "lootAreas", "added_by")
IN_SCOPE = ("containers", "locations", "nature", "events")
MIN_FEATURES = 200
# 引擎的跟踪锚点：与 track.rs 里 `Anchor::new` 的调用和参数完全相同。
CORNER_COUNT = 3000
CORNER_QUALITY = 0.01
CORNER_MIN_DIST = 8.0


def log(*a: object) -> None:
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def build_reference(map_id: str, layer: int, spec: str, out: Path) -> dict:
    """拼接、提取特征、写出三类文件；返回 `seams` 在清单里的条目。"""
    m = MAPS[map_id]
    stitch = tiles.build_hi(m, layer, None) if spec == "detail" else tiles.build_full(m, layer, None)
    img, scale = stitch.img, stitch.scale
    if img.shape[1] > tiles.MAX_WIDTH:
        f = tiles.MAX_WIDTH / img.shape[1]
        img = cv2.resize(img, None, fx=f, fy=f, interpolation=cv2.INTER_AREA)
        scale *= f
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    kps, desc = _sift(REF_FEATURES).detectAndCompute(gray, None)
    if desc is None or len(kps) < MIN_FEATURES:
        raise RuntimeError(f"{map_id} L{layer} {spec}: only {0 if desc is None else len(kps)} features")
    pts = np.array([k.pt for k in kps], np.float32)
    desc = np.ascontiguousarray(desc, np.float32)

    bx0, by0, bx1, by1 = tiles.picture_box(m, layer)
    k = 2 ** stitch.z
    pic = [(bx0 * k - stitch.ox) * scale, (by0 * k - stitch.oy) * scale,
           (bx1 * k - stitch.ox) * scale, (by1 * k - stitch.oy) * scale]
    key = f"{map_id}_{layer}_{spec}"
    meta = {
        "map": map_id, "layer": layer, "layer_name": m.layers[layer].name, "spec": spec,
        "z": stitch.z, "ox": stitch.ox, "oy": stitch.oy, "scale": scale,
        "shape": [int(gray.shape[1]), int(gray.shape[0])],
        "pic": [float(v) for v in pic],
        "seams": float(stitch.seams), "features": int(len(pts)),
        "world": [float(v) for v in m.world], "tile": [float(v) for v in m.tile],
    }
    out.mkdir(parents=True, exist_ok=True)
    (out / f"{key}.json").write_text(json.dumps(meta, ensure_ascii=False, indent=1), encoding="utf-8")
    cv2.imwrite(str(out / f"{key}.jpg"), gray, [cv2.IMWRITE_JPEG_QUALITY, 92])
    # 预先算好的跟踪角点：引擎以前每次加载都对解码后的参考图跑 goodFeaturesToTrack
    # （4096 px 的图要 230–280 ms）。这里取的是运行时解码的那张 JPEG，而不是写文件之前的
    # `gray`，因为运行时本来就是在解码后的图上跑角点检测。
    back = cv2.imread(str(out / f"{key}.jpg"), cv2.IMREAD_GRAYSCALE)
    found = cv2.goodFeaturesToTrack(back, CORNER_COUNT, CORNER_QUALITY, CORNER_MIN_DIST)
    pts_c = np.empty((0, 2), np.float32) if found is None else found.reshape(-1, 2).astype(np.float32)
    with (out / f"{key}.corner").open("wb") as f:
        f.write(b"ARC1")
        f.write(struct.pack("<I", len(pts_c)))
        f.write(pts_c.astype("<f4").tobytes())
    with (out / f"{key}.feat").open("wb") as f:
        f.write(b"ARF1")
        f.write(struct.pack("<I", len(pts)))
        f.write(pts.astype("<f4").tobytes())
        f.write(desc.astype("<f4").tobytes())
    log(f"  {key}: {gray.shape[1]}x{gray.shape[0]} px, {len(pts)} features, seams {stitch.seams:.2f}")
    return {key: float(stitch.seams)}


def fetch_markers(map_id: str) -> list[dict]:
    req = urllib.request.Request(MARKERS_URL + map_id, headers={"user-agent": UA})
    with urllib.request.urlopen(req, timeout=120) as r:
        rows = json.load(r)["allData"]
    if not rows:
        raise RuntimeError(f"{map_id}: the marker API returned no rows")
    return [{k: row.get(k) for k in MARKER_FIELDS} for row in rows]


def parse_kinds(path: Path) -> list[dict]:
    """docs/KINDS.md 的四张表：subcategory、中文名、优先级、默认、颜色。"""
    kinds: list[dict] = []
    category = None
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("## ") and line[3:].strip().split("（")[0] in IN_SCOPE:
            category = line[3:].strip().split("（")[0]
            continue
        if line.startswith("## "):
            category = None
            continue
        if category is None or not line.startswith("| `"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) < 5:
            continue
        sub = cells[0].strip("`")
        kinds.append({
            "category": category, "subcategory": sub, "zh": cells[1],
            "priority": int(cells[2]), "default": cells[3] == "开", "color": cells[4],
        })
    kinds.sort(key=lambda k: (k["category"], k["subcategory"]))
    return kinds


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", default="data", help="output directory (default: data)")
    ap.add_argument("--maps", default="", help="comma-separated map ids; default: every map")
    ap.add_argument("--skip-markers", action="store_true", help="reuse markers/<map>.json already in --out")
    ap.add_argument("--skip-refs", action="store_true", help="reuse ref/* already in --out")
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    wanted = [m for m in (args.maps.split(",") if args.maps else list(MAPS)) if m in MAPS]
    if not wanted:
        log("no known map selected")
        return 2

    kinds = parse_kinds(ROOT / "docs" / "KINDS.md")
    default_on = sum(1 for k in kinds if k["default"])
    if len(kinds) != 83 or default_on != 15:
        log(f"docs/KINDS.md parsed to {len(kinds)} kinds, {default_on} default-on; expected 83 / 15")
        return 2
    (out / "kinds.json").write_text(json.dumps(kinds, ensure_ascii=False, indent=1), encoding="utf-8")

    seams: dict[str, float] = {}
    for map_id in wanted:
        m = MAPS[map_id]
        for layer in range(len(m.layers)):
            for spec in SPECS:
                key = f"{map_id}_{layer}_{spec}"
                if args.skip_refs and (out / "ref" / f"{key}.feat").exists():
                    meta = json.loads((out / "ref" / f"{key}.json").read_text(encoding="utf-8"))
                    seams[key] = float(meta["seams"])
                    continue
                log(f"reference {key}")
                seams.update(build_reference(map_id, layer, spec, out / "ref"))

    (out / "markers").mkdir(parents=True, exist_ok=True)
    marker_counts: dict[str, int] = {}
    for map_id in wanted:
        dst = out / "markers" / f"{map_id}.json"
        if args.skip_markers and dst.exists():
            rows = json.loads(dst.read_text(encoding="utf-8"))["rows"]
        else:
            log(f"markers {map_id}")
            rows = fetch_markers(map_id)
            dst.write_text(json.dumps({"map": map_id, "fetched": time.time(), "pack_version": PACK_VERSION,
                                       "rows": rows}, ensure_ascii=False), encoding="utf-8")
        marker_counts[map_id] = len(rows)
        log(f"  {map_id}: {len(rows)} rows")

    files = []
    for p in sorted(out.rglob("*")):
        if p.is_file() and p.name != "manifest.json":
            files.append({"path": p.relative_to(out).as_posix(), "bytes": p.stat().st_size, "sha256": sha256(p)})
    manifest = {
        "version": PACK_VERSION,
        "generated": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "attribution": ATTRIBUTION,
        "maps": {mid: {"zh": MAPS[mid].zh, "en": MAPS[mid].en,
                       "layers": [{"index": i, "name": l.name} for i, l in enumerate(MAPS[mid].layers)],
                       "world": [float(v) for v in MAPS[mid].world], "tile": [float(v) for v in MAPS[mid].tile]}
                  for mid in wanted},
        "files": files,
        "seams": seams,
    }
    (out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=1), encoding="utf-8")
    total = sum(f["bytes"] for f in files)
    log(f"pack written: {len(files)} files, {total / 1e6:.1f} MB, "
        f"{sum(marker_counts.values())} markers over {len(wanted)} maps")
    return 0


if __name__ == "__main__":
    sys.exit(main())
