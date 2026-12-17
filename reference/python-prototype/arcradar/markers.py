"""点位数据：MetaForge 的公开地图点位，缓存在磁盘上。

API: https://metaforge.app/api/game-map-data?tableID=arc_map_data&mapID=<id>
使用条款：只要署名 https://metaforge.app/arc-raiders 即可在项目中使用。
"""
from __future__ import annotations

import json
import time
import urllib.request
from pathlib import Path

import numpy as np

from .align import CACHE, Reference
from .maps import API, EVENT_BITS, EVENT_ONLY, MAPS, visible_in
from .tiles import UA

TTL_S = 7 * 24 * 3600


class MarkerSet:
    """一张地图的原始点位，以及按参考图算好、可直接上屏的位置。"""

    def __init__(self, map_id: str, rows: list[dict], fetched: float):
        self.map_id, self.rows, self.fetched = map_id, rows, fetched
        self._pos: dict[str, np.ndarray] = {}

    def positions(self, ref: Reference) -> np.ndarray:
        """(n, 2) 点位位置，单位 `ref` 图像像素。"""
        key = ref.key
        if key not in self._pos:
            m = MAPS[self.map_id]
            sx, ox, sy, oy = m.transform()
            s = 2 ** ref.z
            lat = np.array([r["lat"] for r in self.rows], np.float64)
            lng = np.array([r["lng"] for r in self.rows], np.float64)
            wx, wy = (sx * lng + ox) * s, (sy * lat + oy) * s
            self._pos[key] = np.stack([(wx - ref.ox) * ref.scale, (wy - ref.oy) * ref.scale], 1)
        return self._pos[key]

    def world(self) -> np.ndarray:
        """(n, 2) 点位位置，(lat, lng) 世界坐标（米）。"""
        return np.array([[r["lat"], r["lng"]] for r in self.rows], np.float64)


def load(map_id: str, ttl: float = TTL_S, log=None) -> MarkerSet:
    if map_id not in MAPS:
        raise KeyError(f"unknown map {map_id!r}; known: {', '.join(MAPS)}")
    CACHE.mkdir(exist_ok=True)
    f = CACHE / f"markers_{map_id}.json"
    if f.exists():
        try:
            d = json.loads(f.read_text(encoding="utf-8"))
            if time.time() - d["fetched"] < ttl and d["rows"]:
                return MarkerSet(map_id, d["rows"], d["fetched"])
        except (OSError, ValueError, KeyError):
            pass
    if log:
        log(f"下载点位数据 {MAPS[map_id].zh} ...")
    req = urllib.request.Request(API + map_id, headers={"user-agent": UA})
    with urllib.request.urlopen(req, timeout=60) as r:
        rows = json.load(r)["allData"]
    if not rows:
        raise RuntimeError(f"MetaForge returned no markers for {map_id}")
    tmp = f.with_suffix(".tmp")
    tmp.write_text(json.dumps({"fetched": time.time(), "rows": rows}, ensure_ascii=False), encoding="utf-8")
    tmp.replace(f)
    if log:
        log(f"点位数据 {MAPS[map_id].zh}: {len(rows)} 条")
    return MarkerSet(map_id, rows, time.time())


def mask_of(m: dict, map_id: str) -> int | None:
    """点位的事件掩码；只在某一个事件期间出现的类型取该事件的位。"""
    ev = EVENT_ONLY.get(m.get("subcategory"))
    bit = EVENT_BITS.get(map_id, {}).get(ev) if ev else None
    return m.get("eventConditionMask") if bit is None else 1 << bit


def active_bits(map_id: str, events: set[str]) -> set[int]:
    bits = EVENT_BITS.get(map_id, {})
    return {bits[e] for e in events if e in bits}


def on_layer(m: dict, layer: int) -> bool:
    z = m.get("zlayers")
    return True if z is None else bool(z & (1 << layer))


def select(ms: MarkerSet, ref: Reference, enabled: set[str], events: set[str],
           show_datamined: bool = True) -> np.ndarray:
    """对 `ref`（它的图层、当前事件、已启用的种类）要绘制的点位下标。"""
    bits = active_bits(ms.map_id, events)
    keep = []
    for i, m in enumerate(ms.rows):
        sub = m.get("subcategory") or ""
        if sub not in enabled or not on_layer(m, ref.layer):
            continue
        if not show_datamined and m.get("added_by") == "MetaForge":
            continue
        if not visible_in(mask_of(m, ms.map_id), bits):
            continue
        keep.append(i)
    return np.array(keep, np.int64)
