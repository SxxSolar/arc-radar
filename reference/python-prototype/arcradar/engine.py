"""跟踪器的状态机：输入一帧截屏，输出一个 Result。

这里不碰游戏进程。输入只有帧的像素和缓存的公开地图数据。
"""
from __future__ import annotations

import math
import time
from dataclasses import dataclass, field

import cv2
import numpy as np

from . import detect, events, markers
from .align import Match, Reference
from .config import Layout, enabled_kinds, layouts, match_box
from .maps import MAPS
from .refs import Refs, plan

PROBE_FEATURES = 1500
FULL_FEATURES = 4000
POSITION_MAX_AGE_S = 20 * 60      # 比这更旧的位置来自另一场突袭
STILL_DIFF = 0.6                  # 探测图平均绝对变化低于此值即认为地图静止


@dataclass
class Result:
    open: bool = False
    map_id: str | None = None
    map_zh: str = ""
    layer_name: str = ""
    ref: Reference | None = None
    match: Match | None = None
    lay: Layout | None = None
    inliers: int = 0
    # 玩家在地图上的位置，世界坐标单位 (lat, lng)
    pos: tuple[float, float] | None = None
    pos_age: float = 0.0
    pos_live: bool = False
    # 要绘制的点位：显示器像素、种类（顺序一致）
    xy: np.ndarray | None = None
    kinds: list[str] = field(default_factory=list)
    # 最近的点位：(xy/kinds 中的下标, 种类, 米, 罗盘方位角)
    nearest: list[tuple[int, str, float, float]] = field(default_factory=list)
    events: set[str] = field(default_factory=set)
    unknown_events: list[str] = field(default_factory=list)
    note: str = ""


def bearing(dlat: float, dlng: float) -> float:
    """罗盘方位角，单位度（0 = 正北，90 = 正东）。+lat 是南，+lng 是东。"""
    return math.degrees(math.atan2(dlng, -dlat)) % 360


class Engine:
    def __init__(self, cfg: dict, log=print):
        self.cfg, self.log = cfg, log
        self.refs = Refs(log)
        self._order = list(MAPS)
        self._last_map: str | None = None
        self._last_ref: tuple[str, int, str] | None = None
        self._last_hit: tuple[Reference, Match] | None = None
        self._last_small: np.ndarray | None = None
        self._lay: Layout | None = None
        self._size: tuple[int, int] | None = None
        self._pos: tuple[float, float, float, str] | None = None   # lat, lng, 时间, 地图 id
        self._misses = 0
        self._open = False
        self._sweep_t = 0.0
        self._cursor = 0
        self._sel: tuple = (None, None)
        self._sets: dict[str, markers.MarkerSet] = {}

    def start(self) -> None:
        self.refs.want()

    # ---- 匹配 -------------------------------------------------------------------
    def _crop(self, frame: np.ndarray):
        h, w = frame.shape[:2]
        x0, y0, x1, y1 = match_box(self.cfg, w, h)
        return frame[y0:y1, x0:x1], x0, y0

    def _small(self, crop: np.ndarray, size: int) -> tuple[np.ndarray, float]:
        scale = size / max(crop.shape[:2])
        return cv2.resize(crop, (max(1, round(crop.shape[1] * scale)), max(1, round(crop.shape[0] * scale))),
                          interpolation=cv2.INTER_AREA), scale

    def _match(self, frame: np.ndarray, refs, full: bool):
        """`frame` 的地图底图区域最佳的 (参考图, 匹配)，没有则为 None。"""
        c = self.cfg
        crop, x0, y0 = self._crop(frame)
        if crop.size == 0:
            return None
        small, scale = self._small(crop, c["detect_size"] if full else c["probe_size"])
        need = c["min_inliers"] if full else c["probe_inliers"]
        nfeat = FULL_FEATURES if full else PROBE_FEATURES
        best = None
        for ref in refs:
            m = ref.match(small, scale, need, nfeatures=nfeat)
            if m and (best is None or m.inliers > best[1].inliers):
                best = (ref, m)
                if not full:
                    break
        if best is None:
            return None
        return best[0], best[1].shifted(x0, y0)

    def _candidates(self, map_ids):
        """`map_ids` 中已就绪的参考图，上次匹配中的那张排在最前。"""
        seen = set()
        if self._last_ref:
            ref = self.refs.get(*self._last_ref)
            if ref is not None and ref.map.id in map_ids:
                seen.add(self._last_ref)
                yield ref
        for mid in map_ids:
            for key in plan(mid):
                if key not in seen:
                    seen.add(key)
                    ref = self.refs.get(*key)
                    if ref is not None:
                        yield ref

    def _next_ref(self):
        """每个节拍取一张参考图、轮流轮转，这样一次扫掠的代价永远不超过一次匹配。"""
        keys = [k for mid in self._order for k in plan(mid)]
        if not keys:
            return None
        for _ in keys:
            key = keys[self._cursor % len(keys)]
            self._cursor += 1
            ref = self.refs.get(*key)
            if ref is not None:
                return ref
        return None

    def _still(self, frame: np.ndarray) -> bool:
        """自上次匹配以来地图底图是否没有变化？"""
        crop, _, _ = self._crop(frame)
        if crop.size == 0 or self._last_small is None:
            return False
        small, _ = self._small(crop, self.cfg["probe_size"])
        if small.shape != self._last_small.shape:
            return False
        return float(cv2.absdiff(small, self._last_small).mean()) < STILL_DIFF

    def _remember(self, frame: np.ndarray, hit) -> None:
        crop, _, _ = self._crop(frame)
        self._last_small = self._small(crop, self.cfg["probe_size"])[0] if crop.size else None
        self._last_hit = hit

    def _find(self, frame: np.ndarray, now: float):
        if self._open:
            if self._last_hit is not None and self._still(frame):
                self._misses = 0
                return self._last_hit
            hit = self._match(frame, self._candidates([self._last_map]), full=True)
            if hit:
                self._misses = 0
                self._remember(frame, hit)
                return hit
            self._misses += 1
            if self._misses < 2:
                return None
            hit = self._match(frame, self._candidates(self._order), full=True)
            if hit:
                self._misses = 0
                self._remember(frame, hit)
                return hit
            self._open = False
            self._last_hit = self._last_small = None
            self.log("游戏地图已关闭")
            return None
        # 地图关闭：探测上一张地图，外加每节拍轮流取一张参考图
        probe = [ref for ref in self._candidates([self._last_map])] if self._last_map else []
        if now - self._sweep_t >= self.cfg["sweep_s"] / max(1, len(probe) + 1):
            nxt = self._next_ref()
            if nxt is not None and nxt.key not in {r.key for r in probe}:
                probe.append(nxt)
        hit = self._match(frame, probe, full=False)
        if not hit:
            return None
        confirm = self._match(frame, self._candidates([hit[0].map.id]), full=True)
        if not confirm:
            return None
        self._open = True
        self._misses = 0
        self._last_map = confirm[0].map.id
        self._remember(frame, confirm)
        self.log(f"游戏地图已打开：{confirm[0].map.zh} · {confirm[0].map.layers[confirm[0].layer].name} "
                 f"({confirm[0].kind})")
        return confirm

    # ---- 界面布局与玩家箭头 ----------------------------------------------------
    def _locate(self, frame: np.ndarray, res: Result, ref: Reference, m: Match) -> None:
        """找出界面布局和玩家箭头。"""
        h, w = frame.shape[:2]
        cands = layouts(self.cfg, w, h)
        if self._lay is None:
            lay = next((c for c in cands if detect.ui_present(frame, c, self.cfg)), None)
            if lay is None:
                res.note = "未识别到地图图例（界面缩放或布局与默认不同）"
                return
            self._lay = lay
            if len(cands) > 1:
                self.log(f"界面布局：{'贴边' if lay.mode == 'edge' else '居中 16:9'}")
        lay = self._lay
        col = detect.player_colour(frame, lay, self.cfg["legend_glyph"])
        if col is None:
            res.note = "未读到玩家图例颜色"
            return
        # 图例在所有候选布局下都被排除在外，所以布局误判也不可能把
        # 图例自己的字形当成玩家箭头
        occ = [c.rect(r) for c in cands for r in self.cfg["occluders"]]
        _, y0, _, y1 = lay.rect(self.cfg["map_view"])
        arrow = detect.find_arrow(frame, (0, y0, w, y1), occ, col, lay.scale)
        if arrow is None:
            res.note = "未找到玩家箭头"
            return
        rx, ry = m.to_ref(arrow.x, arrow.y)
        if not ref.inside(rx, ry):
            res.note = "箭头位置超出地图范围，已忽略"
            return
        wx, wy = ref.img_to_world(rx, ry)
        lat, lng = ref.map.to_world(wx, wy, ref.z)
        self._pos = (lat, lng, time.time(), ref.map.id)

    # ---- 一帧 ---------------------------------------------------------------------
    def step(self, frame: np.ndarray, now: float | None = None) -> Result:
        now = time.time() if now is None else now
        h, w = frame.shape[:2]
        if (w, h) != self._size:
            self._size = (w, h)
            self._lay = None
            self._last_hit = self._last_small = None
        res = Result()
        found = self._find(frame, now)
        if found:
            ref, m = found
            self._last_ref = (ref.map.id, ref.layer, ref.kind)
            res.open, res.map_id, res.ref, res.match = True, ref.map.id, ref, m
            res.layer_name = ref.map.layers[ref.layer].name
            res.inliers = m.inliers
            self._locate(frame, res, ref, m)
            res.lay = self._lay
            self._fill(res, ref, m, now)
        elif self._pos and now - self._pos[2] <= POSITION_MAX_AGE_S:
            res.lay = self._lay
            self._fill(res, None, None, now)
        elif self._pos:
            self._pos = None
        ready, total = self.refs.count()
        if ready < total and not res.note:
            res.note = f"正在准备参考图 {ready}/{total}"
        return res

    def _events_for(self, map_id: str) -> tuple[set[str], list[str]]:
        names = set(self.cfg.get("events") or ())
        unknown: list[str] = []
        if self.cfg.get("use_cn_schedule", True):
            live, unknown = events.active(map_id)
            names |= live
        return names, unknown

    def _markers(self, map_id: str) -> markers.MarkerSet:
        if map_id not in self._sets:
            self._sets[map_id] = markers.load(map_id, log=self.log)
        return self._sets[map_id]

    def _select(self, ms: markers.MarkerSet, r: Reference, ev: set[str]) -> np.ndarray:
        enabled = enabled_kinds(self.cfg)
        key = (r.key, frozenset(ev), frozenset(enabled), bool(self.cfg["show_datamined"]))
        if self._sel[0] != key:
            self._sel = (key, markers.select(ms, r, enabled, ev, self.cfg["show_datamined"]))
        return self._sel[1]

    def _fill(self, res: Result, ref: Reference | None, m: Match | None, now: float) -> None:
        map_id = ref.map.id if ref else self._pos[3]
        res.map_id, res.map_zh = map_id, MAPS[map_id].zh
        ms = self._markers(map_id)
        ev, unknown = self._events_for(map_id)
        res.events, res.unknown_events = ev, unknown
        r = ref or self._best_ref(map_id)
        if r is None:
            return
        idx = self._select(ms, r, ev)
        res.kinds = [ms.rows[i].get("subcategory") or "" for i in idx]
        if m is not None:
            res.xy = m.to_screen_many(ms.positions(r)[idx])
        if self._pos is None:
            return
        lat, lng, t, _ = self._pos
        res.pos, res.pos_age, res.pos_live = (lat, lng), now - t, ref is not None
        world = ms.world()[idx]
        dlat, dlng = world[:, 0] - lat, world[:, 1] - lng
        dist = np.hypot(dlat, dlng)
        per_kind: dict[str, int] = {}
        for j in np.argsort(dist):
            sub = res.kinds[j]
            if per_kind.get(sub, 0) >= 2:
                continue
            per_kind[sub] = per_kind.get(sub, 0) + 1
            res.nearest.append((int(j), sub, float(dist[j]), bearing(float(dlat[j]), float(dlng[j]))))
            if len(res.nearest) == int(self.cfg["nearest"]):
                break

    def _best_ref(self, map_id: str) -> Reference | None:
        for key in plan(map_id):
            ref = self.refs.get(*key)
            if ref is not None:
                return ref
        return None
