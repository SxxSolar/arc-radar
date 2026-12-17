"""后台加载地图参考图：每张地图的每一层都有 "hi" 和 "full" 两种。"""
from __future__ import annotations

import queue
import threading

from .align import Reference
from .maps import MAPS

KINDS = ("hi", "full")


def plan(map_id: str) -> list[tuple[str, int, str]]:
    """一张地图的全部 (地图, 图层, 类型) 参考图，精细的那张在前。"""
    m = MAPS[map_id]
    return [(map_id, layer, kind) for kind in KINDS for layer in range(len(m.layers))]


class Refs:
    """参考图在主线程之外构建；跟踪器只看得到已就绪的那些。"""

    def __init__(self, log=print):
        self._log = log
        self._refs: dict[tuple[str, int, str], Reference] = {}
        self._lock = threading.Lock()
        self._queue: queue.Queue = queue.Queue()
        self._queued: set[tuple[str, int, str]] = set()
        self.failed: dict[tuple[str, int, str], str] = {}
        threading.Thread(target=self._work, daemon=True, name="arc-radar-refs").start()

    def want(self, *map_ids: str) -> None:
        for mid in map_ids or tuple(MAPS):
            for key in plan(mid):
                with self._lock:
                    if key in self._refs or key in self._queued:
                        continue
                    self._queued.add(key)
                self._queue.put(key)

    def preload(self, *map_ids: str) -> None:
        """同步加载（供工具和测试使用）。"""
        for mid in map_ids or tuple(MAPS):
            for key in plan(mid):
                self._load(key)

    def get(self, map_id: str, layer: int, kind: str) -> Reference | None:
        with self._lock:
            return self._refs.get((map_id, layer, kind))

    def count(self) -> tuple[int, int]:
        """(已就绪, 已请求)。"""
        with self._lock:
            return len(self._refs), len(self._refs) + len(self._queued)

    def _load(self, key: tuple[str, int, str]) -> None:
        mid, layer, kind = key
        try:
            ref = Reference.load(MAPS[mid], layer, kind, self._log)
        except Exception as e:                      # 网络、解码、特征提取
            self.failed[key] = str(e)
            self._log(f"参考图失败 {mid} L{layer} {kind}: {e}")
            return
        with self._lock:
            self._refs[key] = ref

    def _work(self) -> None:
        while True:
            key = self._queue.get()
            self._load(key)
            with self._lock:
                self._queued.discard(key)
