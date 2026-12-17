"""下载并拼接参考地图图像。

每张地图的每一层构建两张参考图：

``hi``    可玩区域加一圈边距，取缩小后仍不超过 ``MAX_WIDTH`` 的最精细缩放级别。
          细节最高，覆盖中心区域。
``full``  瓦片金字塔里整幅图片，取整幅图不超过 ``MAX_WIDTH`` 的最精细缩放级别。
          较粗略，覆盖边缘。

拼接出的图像以*图像像素*为单位，它是点位所用的 zoom-z 世界像素的 ``scale`` 倍
（MetaForge 对部分地图提供双倍分辨率瓦片：256 像素的槽位给 512 像素的图）。
"""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

import cv2
import numpy as np

from .maps import MapDef

UA = "arc-radar/0.1 (screen-only overlay; +https://metaforge.app/arc-raiders)"
CACHE = Path(__file__).resolve().parent.parent / "cache"
MARGIN = 0.15          # `hi` 参考图每侧留出的边距，占可玩范围的比例
MAX_WIDTH = 4200       # 参考图宽度上限，限制内存与 SIFT 耗时
SEAM_LIMIT = 2.5       # 接缝/内部差异之比超过此值即认为拼接图不连贯
PICTURE_MIN = 16       # 暗到此程度的像素算作"没有图片"
PICTURE_COVER = 0.004  # 一张瓦片里图片像素占比达到此值才算有图片


class TileError(RuntimeError):
    pass


@dataclass
class Stitch:
    img: np.ndarray      # BGR
    ox: int              # 图像左上角在 zoom-z 世界像素中的位置
    oy: int
    scale: float         # 每个世界像素对应多少图像像素
    z: int               # 拼接所用的缩放级别
    seams: float         # 接缝不连续度之比；连贯的图像约为 1


def _get(url: str, timeout: float = 20.0, tries: int = 3) -> bytes | None:
    """取一张瓦片；服务器上没有这张瓦片时返回 None。临时性失败会重试。"""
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


def _assemble(tiles: dict, tx0: int, ty0: int, tx1: int, ty1: int) -> tuple[np.ndarray, float, int]:
    """拼接瓦片 tx0..tx1、ty0..ty1（含两端）-> (图像, 接缝比值, 瓦片尺寸)。"""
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


def _seam_ratio(gray: np.ndarray, present: np.ndarray, ts: int) -> float:
    """跨瓦片接缝的平均绝对差，相对于瓦片内部差异的比值。"""
    g = gray.astype(np.int16)
    inner = np.abs(g[:, 1:] - g[:, :-1])
    seams = np.arange(ts, gray.shape[1], ts) - 1       # 每张瓦片的最后一列
    mids = np.arange(ts // 2, gray.shape[1] - 1, ts)   # 每张瓦片内部的一列
    seams = seams[present[:, seams].mean(0) > 0.9]
    mids = mids[present[:, mids].mean(0) > 0.9]
    if not len(seams) or not len(mids):
        return 1.0
    return float(inner[:, seams].mean() / max(0.5, inner[:, mids].mean()))


def _picture(m: MapDef, layer: int, log=None) -> dict:
    """由低缩放级别算出 zoom-0 像素下的图片范围和实际提供的瓦片尺寸。结果缓存。"""
    CACHE.mkdir(exist_ok=True)
    f = CACHE / "pictures.json"
    key = f"{m.id}:{layer}:{m.layers[layer].url}"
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
    tiles = _fetch(m.layers[layer].url, zb, [(x, y) for y in range(n) for x in range(n)])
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
    if log:
        log(f"{m.id} {m.layers[layer].name}: 图片范围 z0 x {info['box'][0]:.0f}..{info['box'][2]:.0f} "
            f"y {info['box'][1]:.0f}..{info['box'][3]:.0f}")
    return info


def picture_box(m: MapDef, layer: int, log=None) -> tuple[float, float, float, float]:
    """地图某一层的图片范围 (x0, y0, x1, y1)，单位 zoom-0 像素。"""
    return tuple(_picture(m, layer, log)["box"])


def _stitch(m: MapDef, layer: int, z: int, tx0: int, ty0: int, tx1: int, ty1: int, log) -> Stitch:
    url = m.layers[layer].url
    tiles = _fetch(url, z, [(x, y) for y in range(ty0, ty1 + 1) for x in range(tx0, tx1 + 1)])
    if not tiles:
        raise TileError(f"no tiles for {m.id} layer {layer} z{z}: {url}")
    img, seams, size = _assemble(tiles, tx0, ty0, tx1, ty1)
    if seams > SEAM_LIMIT:
        raise TileError(f"{m.id} layer {layer} z{z}: tile seams are discontinuous ({seams:.1f}x); "
                        f"the tile geometry in maps.py is stale")
    slot = m.tile_size
    if log:
        log(f"{m.id} {m.layers[layer].name} z{z}: {img.shape[1]}x{img.shape[0]}px 参考图, 接缝 {seams:.2f}")
    return Stitch(img, tx0 * slot, ty0 * slot, size / slot, z, seams)


def hi_zoom(m: MapDef, layer: int, log=None) -> int:
    """`hi` 参考图的缩放级别：仍能撑满 MAX_WIDTH 的最粗一级。"""
    size = _picture(m, layer, log)["size"]
    x0, _, x1, _ = m.bounds_px(0)
    for z in range(m.min_zoom, m.max_zoom + 1):
        if (x1 - x0) * (1 + 2 * MARGIN) * 2 ** z * size / m.tile_size >= MAX_WIDTH:
            return z
    return m.max_zoom


def build_hi(m: MapDef, layer: int, log=None) -> Stitch:
    """可玩区域加边距，取放得下的最精细缩放级别。"""
    z = hi_zoom(m, layer, log)
    slot = m.tile_size
    x0, y0, x1, y1 = m.bounds_px(z)
    mx, my = (x1 - x0) * MARGIN, (y1 - y0) * MARGIN
    n = 2 ** z
    return _stitch(m, layer, z, max(0, int((x0 - mx) // slot)), max(0, int((y0 - my) // slot)),
                   min(n - 1, int((x1 + mx) // slot)), min(n - 1, int((y1 + my) // slot)), log)


def build_full(m: MapDef, layer: int, log=None) -> Stitch:
    """整幅图片，取宽度不超过 MAX_WIDTH 的最精细缩放级别。"""
    info = _picture(m, layer, log)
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
    return _stitch(m, layer, z, max(0, int(bx0 * k) - 1), max(0, int(by0 * k) - 1),
                   min(n - 1, int(bx1 * k) + 1), min(n - 1, int(by1 * k) + 1), log)
