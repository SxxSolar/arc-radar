"""国服官方事件排期，在后台刷新。

    https://arc-api.qq.com/arc-web-mp-server/mp/api/wiki/getMapEventList

这是官方工具页（arc.qq.com/act/a20261201tools）调用的接口。它列出的是每张地图的排期，
而不是某一次突袭实际抽到的事件，所以只在事件期间出现的点位可能差一个事件。
"""
from __future__ import annotations

import json
import threading
import time
import urllib.error
import urllib.request

from .maps import EVENT_BITS

URL = "https://arc-api.qq.com/arc-web-mp-server/mp/api/wiki/getMapEventList"
HEADERS = {
    "user-agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
                  "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "referer": "https://arc.qq.com/act/a20261201tools/index.html",
    "accept": "application/json, text/plain, */*",
}
REFRESH_S = 60.0

# 国服 mapId -> MetaForge 地图 id
CN_MAPS = {
    "TheDam": "dam", "Spaceport": "spaceport", "BuriedCity": "buried-city",
    "TheBlueGate": "blue-gate", "MountainCompound": "stella-montis",
    "RivenTides": "riven-tides", "UnknownDestination": "riven-tides",
}
# 国服 eventNameEn -> MetaForge 事件名（国服列表用的是自己的英文名）
CN_EVENTS = {
    "Wind Storm": "Hurricane", "Huskus Pocus": "Husk Graveyard",
    "Landing Probes": "Prospecting Probes", "Harvest Season": "Lush Blooms",
    "Spearmint": "Matriarch", "Cache Them All": "Uncovered Caches",
    "Extractor": "Close Scrutiny", "Tower Defence": "Launch Tower Loot",
    "Buried Treasure": "Beachcombing",
}

_lock = threading.Lock()
_state: dict = {"t": 0.0, "data": None, "busy": False}


def _fetch() -> dict | None:
    try:
        req = urllib.request.Request(URL, headers=HEADERS)
        with urllib.request.urlopen(req, timeout=10) as r:
            d = json.load(r)
        return d.get("data") if d.get("code") == 0 else None
    except (urllib.error.URLError, TimeoutError, OSError, ValueError):
        return None


def schedule() -> dict | None:
    """最近一次取到的 `data` 对象（首次成功前为 None）；绝不阻塞在网络上。"""
    with _lock:
        stale = time.time() - _state["t"] > REFRESH_S and not _state["busy"]
        if stale:
            _state["busy"] = True
    if stale:
        def work():
            data = _fetch()
            with _lock:
                _state["data"] = data
                _state["t"] = time.time()
                _state["busy"] = False
        threading.Thread(target=work, daemon=True, name="arc-radar-events").start()
    with _lock:
        return _state["data"]


def active(map_id: str, now_ms: float | None = None) -> tuple[set[str], list[str]]:
    """在 `map_id` 上正在进行的事件：(MetaForge 事件名, 没有 MetaForge 对应名的国服名)。"""
    d = schedule()
    if not d:
        return set(), []
    now = d.get("serverTime") if now_ms is None else now_ms
    known = EVENT_BITS.get(map_id, {})
    names, unknown = set(), []
    for e in list(d.get("ongoing") or []) + list(d.get("upcoming") or []):
        if CN_MAPS.get(e.get("mapId")) != map_id:
            continue
        if not (e.get("startTime", 0) <= now < e.get("endTime", 0)):
            continue
        en = e.get("eventNameEn") or ""
        if en in CN_EVENTS:
            names.add(CN_EVENTS[en])
        elif en in known:
            names.add(en)
        else:
            unknown.append(e.get("eventName") or en)
    return names, unknown
