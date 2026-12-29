#!/usr/bin/env python3
"""构建 ArcRadar 参考图与种类表数据包：参考图、预先算好的 SIFT 特征与种类表。

    python tools/pack.py --out data --tile-base https://<你的瓦片服务域名>

本工具自带地图几何与瓦片拼接逻辑；运行时从不下载参考图，只有本工具会下载。
瓦片服务的域名通过 `--tile-base` 传入（默认空字符串，表示使用路径模板本身）。

输出全部位于 `--out` 下：

    manifest.json                       版本、署名、地图表、逐文件 SHA-256、接缝
    kinds.json                          docs/KINDS.md 中纳入范围的种类
    ref/<map>_<layer>_<spec>.json       参考图元数据
    ref/<map>_<layer>_<spec>.jpg        参考图灰度（JPEG q92），仅供跟踪使用
    ref/<map>_<layer>_<spec>.feat       ARF1：u32 N、N*2 个 f32 关键点、N*128 个 f32 描述子
    ref/<map>_<layer>_<spec>.corner     ARC1：预计算的跟踪角点（可选缓存加速文件）

`<spec>` 取 `detail`（可玩区域加边距，细节最高）或 `whole`（整幅图，覆盖边缘）。
特征在写 JPEG *之前* 的灰度图上计算，运行时缓存的特征必须与它一致。

瓦片路径模板与世界坐标范围参考公开的 Leaflet 地图配置
dec0y1/arc-raiders-overlay-linux（MIT）。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

try:
    import cv2
    import numpy as np
except ModuleNotFoundError:  # --help 与清单白名单工具不需要 OpenCV
    cv2 = None  # type: ignore[assignment]
    np = None  # type: ignore[assignment]

ROOT = Path(__file__).resolve().parent.parent

PACK_VERSION = 1
ATTRIBUTION = "离线参考图与离线点位数据"
SPECS = {"detail": "hi", "whole": "full"}
IN_SCOPE = ("containers", "locations", "nature", "events")
MIN_FEATURES = 200
REF_FEATURES = 6000
UA = "arc-radar/0.3 (reference tile builder)"
CACHE = ROOT / "cache"
MARGIN = 0.15
MAX_WIDTH = 4200
SEAM_LIMIT = 2.5
PICTURE_MIN = 16
PICTURE_COVER = 0.004
# 引擎的跟踪锚点：与 track.rs 里 `Anchor::new` 的调用和参数完全相同。
CORNER_COUNT = 3000
CORNER_QUALITY = 0.01
CORNER_MIN_DIST = 8.0


@dataclass(frozen=True)
class Layer:
    name: str
    path: str  # 瓦片路径模板（不含域名），用 z、x、y 格式化

    def url(self, tile_base: str = "") -> str:
        if not tile_base:
            return self.path
        return tile_base.rstrip("/") + "/" + self.path.lstrip("/")


@dataclass(frozen=True)
class MapDef:
    id: str
    zh: str
    en: str
    layers: tuple[Layer, ...]
    base_layer: int
    tile_size: int
    min_zoom: int
    max_zoom: int
    world: tuple[float, float, float, float]
    tile: tuple[float, float, float, float]

    def bounds_px(self, z: int) -> tuple[float, float, float, float]:
        """可玩区域在缩放级别 z 下的 (x0, y0, x1, y1) 像素。"""
        y1, x1, y2, x2 = self.tile
        s = 2 ** z
        return min(x1, x2) * s, min(y1, y2) * s, max(x1, x2) * s, max(y1, y2) * s


MAPS: dict[str, MapDef] = {m.id: m for m in [
    MapDef("dam", "大坝战场", "Dam Battlegrounds",
           (Layer("地表", "/arc-raiders/maps/dam/20260112-q85/{z}/{x}/{y}.webp"),),
           0, 256, 0, 5,
           (1634.8691424096007, 5260.799310066582, 3292.914501442535, 2848.1510404315172),
           (1509.4971770749603 / 32, 4864.125 / 32, 3048.3572746351233 / 32, 2625.3233572578824 / 32)),
    MapDef("spaceport", "太空港", "The Spaceport",
           (Layer("地下", "/arc-raiders/maps/spaceport/20260114-q85/underground/{z}/{x}/{y}.webp"),
            Layer("地表", "/arc-raiders/maps/spaceport/20260114-q85/{z}/{x}/{y}.webp")),
           1, 512, 1, 5,
           (1781.4843302764823, 2424.75, 3421.448788892414, 5104.75),
           (3416.484711417113 / 32, 4478.25 / 32, 6437.712566726013 / 32, 9413.25 / 32)),
    MapDef("buried-city", "掩埋废城", "Buried City",
           (Layer("地表", "/arc-raiders/maps/buried-city/20260112-q85/{z}/{x}/{y}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
    MapDef("blue-gate", "蓝门", "The Blue Gate",
           (Layer("地下", "/arc-raiders/maps/blue-gate/20260112-q85/underground/{z}/{x}/{y}.webp"),
            Layer("地表", "/arc-raiders/maps/blue-gate/20260112-q85/{z}/{x}/{y}.webp")),
           1, 512, 1, 5,
           (7416, 6553.450942288329, 3439.2663383876925, 9597.991683705897),
           (7456.756734878541 / 32, 6538.616405632005 / 32, 3438.0041235046288 / 32, 9613.10436501387 / 32)),
    MapDef("stella-montis", "星辰山", "Stella Montis",
           (Layer("下层", "/arc-raiders/maps/stella-montis/v3/b1/{z}/{x}_{y}.webp"),
            Layer("上层", "/arc-raiders/maps/stella-montis/v3/default/{z}/{x}_{y}.webp")),
           1, 256, 1, 5,
           (3412, 2206, 1362, 4874),
           (3599 / 32, 2071 / 32, 1288 / 32, 5081 / 32)),
    MapDef("riven-tides", "裂潮镇", "Riven Tides",
           (Layer("地表", "/arc-raiders/maps/riven-tides/20260428-q85/{z}/{x}/{y}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
    MapDef("pendola-pass", "彭多拉山口", "Pendola Pass",
           (Layer("地表", "/arc-raiders/maps/pendola-pass/20261005b-satellite/{z}/{x}/{y}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
]}


@dataclass
class Stitch:
    img: np.ndarray
    ox: int
    oy: int
    scale: float
    z: int
    seams: float


class TileError(RuntimeError):
    pass


def log(*a: object) -> None:
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def allowed_data_relpath(rel: str) -> bool:
    """发行包允许携带的数据文件相对路径（POSIX 分隔符）。"""
    if not rel or "\\" in rel or rel.startswith("/"):
        return False
    parts = rel.split("/")
    if any(p in ("", ".", "..") or p.startswith(".") for p in parts):
        return False
    if rel in ("manifest.json", "kinds.json"):
        return True
    if len(parts) != 2:
        return False
    name = parts[1]
    if parts[0] == "cn":
        return name.endswith(".cn") and len(name) > len(".cn")
    if parts[0] == "ref":
        return name.endswith((".json", ".jpg", ".feat", ".corner"))
    return False


def _sift(nfeatures: int):
    return cv2.SIFT_create(nfeatures=nfeatures, contrastThreshold=0.03)


def _get(url: str, timeout: float = 20.0, tries: int = 3) -> bytes | None:
    last: Exception | None = None
    for attempt in range(tries):
        req = urllib.request.Request(url, headers={"user-agent": UA})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read()
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return None
            last = e
        except (urllib.error.URLError, TimeoutError, OSError) as e:
            last = e
        if attempt + 1 < tries:
            time.sleep(0.5 * (attempt + 1))
    raise TileError(f"{url}: {last}")


def _fetch(url: str, z: int, coords: list[tuple[int, int]]) -> dict[tuple[int, int], np.ndarray]:
    out: dict[tuple[int, int], np.ndarray] = {}
    with ThreadPoolExecutor(12) as ex:
        for xy, data in ex.map(lambda xy: (xy, _get(url.format(z=z, x=xy[0], y=xy[1]))), coords):
            if not data:
                continue
            t = cv2.imdecode(np.frombuffer(data, np.uint8), cv2.IMREAD_COLOR)
            if t is not None and t.shape[0] == t.shape[1]:
                out[xy] = t
    return out


def _seam_ratio(gray: np.ndarray, present: np.ndarray, ts: int) -> float:
    g = gray.astype(np.int16)
    inner = np.abs(g[:, 1:] - g[:, :-1])
    seams = np.arange(ts, gray.shape[1], ts) - 1
    mids = np.arange(ts // 2, gray.shape[1] - 1, ts)
    seams = seams[present[:, seams].mean(0) > 0.9]
    mids = mids[present[:, mids].mean(0) > 0.9]
    if not len(seams) or not len(mids):
        return 1.0
    return float(inner[:, seams].mean() / max(0.5, inner[:, mids].mean()))


def _assemble(tiles: dict, tx0: int, ty0: int, tx1: int, ty1: int) -> tuple[np.ndarray, float, int]:
    size = next(iter(tiles.values())).shape[0]
    w, h = (tx1 - tx0 + 1) * size, (ty1 - ty0 + 1) * size
    img = np.zeros((h, w, 3), np.uint8)
    present = np.zeros((h, w), bool)
    for (x, y), t in tiles.items():
        if tx0 <= x <= tx1 and ty0 <= y <= ty1:
            oy, ox = (y - ty0) * size, (x - tx0) * size
            img[oy:oy + size, ox:ox + size] = t
            present[oy:oy + size, ox:ox + size] = True
    return img, _seam_ratio(cv2.cvtColor(img, cv2.COLOR_BGR2GRAY), present, size), size


def _picture(m: MapDef, layer: int, tile_base: str) -> dict:
    CACHE.mkdir(parents=True, exist_ok=True)
    f = CACHE / "pictures.json"
    url = m.layers[layer].url(tile_base)
    key = f"{m.id}:{layer}:{url}"
    cache: dict = {}
    if f.exists():
        try:
            cache = json.loads(f.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            cache = {}
    if key in cache:
        return cache[key]
    zb = min(2, m.max_zoom)
    n = 2 ** zb
    tiles = _fetch(url, zb, [(x, y) for y in range(n) for x in range(n)])
    lit = [xy for xy, t in tiles.items() if (t.max(axis=2) > PICTURE_MIN).mean() > PICTURE_COVER]
    if not lit:
        raise TileError(f"{m.id} layer {layer}: no picture tiles at z{zb}")
    k = m.tile_size / 2 ** zb
    xs, ys = [x for x, _ in lit], [y for _, y in lit]
    info = {"box": [min(xs) * k, min(ys) * k, (max(xs) + 1) * k, (max(ys) + 1) * k],
            "size": next(iter(tiles.values())).shape[0]}
    cache[key] = info
    tmp = f.with_suffix(".tmp")
    tmp.write_text(json.dumps(cache, indent=1), encoding="utf-8")
    tmp.replace(f)
    return info


def picture_box(m: MapDef, layer: int, tile_base: str = "") -> tuple[float, float, float, float]:
    return tuple(_picture(m, layer, tile_base)["box"])


def _stitch(m: MapDef, layer: int, tile_base: str, z: int,
            tx0: int, ty0: int, tx1: int, ty1: int) -> Stitch:
    url = m.layers[layer].url(tile_base)
    tiles = _fetch(url, z, [(x, y) for y in range(ty0, ty1 + 1) for x in range(tx0, tx1 + 1)])
    if not tiles:
        raise TileError(f"no tiles for {m.id} layer {layer} z{z}: {url}")
    img, seams, size = _assemble(tiles, tx0, ty0, tx1, ty1)
    if seams > SEAM_LIMIT:
        raise TileError(f"{m.id} layer {layer} z{z}: tile seams are discontinuous ({seams:.1f}x); "
                        f"the tile geometry is stale")
    slot = m.tile_size
    return Stitch(img, tx0 * slot, ty0 * slot, size / slot, z, seams)


def build_hi(m: MapDef, layer: int, tile_base: str = "") -> Stitch:
    size = _picture(m, layer, tile_base)["size"]
    x0, _, x1, _ = m.bounds_px(0)
    z = m.max_zoom
    for cand in range(m.min_zoom, m.max_zoom + 1):
        if (x1 - x0) * (1 + 2 * MARGIN) * 2 ** cand * size / m.tile_size >= MAX_WIDTH:
            z = cand
            break
    slot = m.tile_size
    x0, y0, x1, y1 = m.bounds_px(z)
    mx, my = (x1 - x0) * MARGIN, (y1 - y0) * MARGIN
    n = 2 ** z
    return _stitch(m, layer, tile_base, z, max(0, int((x0 - mx) // slot)), max(0, int((y0 - my) // slot)),
                   min(n - 1, int((x1 + mx) // slot)), min(n - 1, int((y1 + my) // slot)))


def build_full(m: MapDef, layer: int, tile_base: str = "") -> Stitch:
    info = _picture(m, layer, tile_base)
    bx0, by0, bx1, by1 = info["box"]
    slot, size = m.tile_size, info["size"]
    z = m.min_zoom
    for cand in range(m.max_zoom, m.min_zoom - 1, -1):
        nx = int((bx1 * 2 ** cand - 1e-6) // slot) - int(bx0 * 2 ** cand // slot) + 1
        if nx * size <= MAX_WIDTH:
            z = cand
            break
    n = 2 ** z
    k = 2 ** z / slot
    return _stitch(m, layer, tile_base, z, max(0, int(bx0 * k) - 1), max(0, int(by0 * k) - 1),
                   min(n - 1, int(bx1 * k) + 1), min(n - 1, int(by1 * k) + 1))


def build_reference(map_id: str, layer: int, spec: str, out: Path, tile_base: str = "") -> dict:
    """拼接、提取特征、写出参考图文件；返回 `seams` 在清单里的条目。"""
    m = MAPS[map_id]
    stitch = build_hi(m, layer, tile_base) if spec == "detail" else build_full(m, layer, tile_base)
    img, scale = stitch.img, stitch.scale
    if img.shape[1] > MAX_WIDTH:
        f = MAX_WIDTH / img.shape[1]
        img = cv2.resize(img, None, fx=f, fy=f, interpolation=cv2.INTER_AREA)
        scale *= f
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    kps, desc = _sift(REF_FEATURES).detectAndCompute(gray, None)
    if desc is None or len(kps) < MIN_FEATURES:
        raise RuntimeError(f"{map_id} L{layer} {spec}: only {0 if desc is None else len(kps)} features")
    pts = np.array([k.pt for k in kps], np.float32)
    desc = np.ascontiguousarray(desc, np.float32)

    bx0, by0, bx1, by1 = picture_box(m, layer, tile_base)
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


def manifest_entries(out: Path) -> list[dict]:
    """清单只列白名单内的文件（不含清单自身）。"""
    files = []
    for p in sorted(out.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(out).as_posix()
        if rel == "manifest.json" or not allowed_data_relpath(rel):
            continue
        files.append({"path": rel, "bytes": p.stat().st_size, "sha256": sha256(p)})
    return files


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    if cv2 is None or np is None:
        ap.add_argument("--out", default="data")
        ap.add_argument("--maps", default="")
        ap.add_argument("--skip-refs", action="store_true")
        ap.add_argument("--tile-base", default="")
        args, _ = ap.parse_known_args()
        if any(a in sys.argv for a in ("-h", "--help")):
            ap.print_help()
            return 0
        raise SystemExit("pack.py 需要 opencv-python 与 numpy（请使用项目的 Python 虚拟环境运行）")
    ap.add_argument("--out", default="data", help="output directory (default: data)")
    ap.add_argument("--maps", default="", help="comma-separated map ids; default: every map")
    ap.add_argument("--skip-refs", action="store_true", help="reuse ref/* already in --out")
    ap.add_argument("--tile-base", default="", help="base URL of the tile server (default: empty)")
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
                seams.update(build_reference(map_id, layer, spec, out / "ref", args.tile_base))

    files = manifest_entries(out)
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
    log(f"pack written: {len(files)} files, {total / 1e6:.1f} MB, {len(wanted)} maps")
    return 0


if __name__ == "__main__":
    sys.exit(main())
