"""地图定义：MetaForge 瓦片来源与世界坐标 -> 像素的变换。

瓦片 URL 与范围遵循 MetaForge 自己的 Leaflet 地图配置，如
dec0y1/arc-raiders-overlay-linux（MIT）中所记载。点位来自 MetaForge 的公开 API，
署名后即可使用：
https://metaforge.app/arc-raiders

坐标
-----------
``world``  (lat1, lng1, lat2, lng2)  可玩区域，单位 MetaForge 世界坐标（米）。
``tile``   (y1, x1, y2, x2)          同一区域在 zoom-0 下的瓦片像素。
缩放级别 z 下的像素：每个轴为 ``2**z * (scale * world + offset)``。
"""
from __future__ import annotations

import math
from dataclasses import dataclass

TILES = "https://static.metaforge.app"
API = "https://metaforge.app/api/game-map-data?tableID=arc_map_data&mapID="


@dataclass(frozen=True)
class Layer:
    name: str
    url: str  # 用 z、x、y 格式化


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

    def transform(self) -> tuple[float, float, float, float]:
        (wlat1, wlng1, wlat2, wlng2), (tlat1, tlng1, tlat2, tlng2) = self.world, self.tile
        sx = (tlng2 - tlng1) / (wlng2 - wlng1)
        sy = (tlat2 - tlat1) / (wlat2 - wlat1)
        return sx, tlng1 - sx * wlng1, sy, tlat1 - sy * wlat1

    def to_px(self, lat: float, lng: float, z: int) -> tuple[float, float]:
        sx, ox, sy, oy = self.transform()
        s = 2 ** z
        return (sx * lng + ox) * s, (sy * lat + oy) * s

    def to_world(self, x: float, y: float, z: int) -> tuple[float, float]:
        """缩放级别 z 下的像素 -> (lat, lng) 世界坐标。"""
        sx, ox, sy, oy = self.transform()
        s = 2 ** z
        return (y / s - oy) / sy, (x / s - ox) / sx

    def bounds_px(self, z: int) -> tuple[float, float, float, float]:
        """可玩区域在缩放级别 z 下的 (x0, y0, x1, y1) 像素。"""
        y1, x1, y2, x2 = self.tile
        s = 2 ** z
        return min(x1, x2) * s, min(y1, y2) * s, max(x1, x2) * s, max(y1, y2) * s

    def ref_zooms(self, target_width: float = 2400.0) -> tuple[int, int]:
        """参考图的 (hi, lo) 缩放级别：可玩区域约 target_width 像素，再减半。"""
        x0, _, x1, _ = self.bounds_px(0)
        hi = max(self.min_zoom, int(round(math.log2(target_width / max(1e-6, x1 - x0)))))
        hi = min(hi, self.max_zoom)
        return hi, max(self.min_zoom, hi - 1)


MAPS: dict[str, MapDef] = {m.id: m for m in [
    MapDef("dam", "大坝战场", "Dam Battlegrounds",
           (Layer("地表", f"{TILES}/arc-raiders/maps/dam/20260112-q85/{{z}}/{{x}}/{{y}}.webp"),),
           0, 256, 0, 5,
           (1634.8691424096007, 5260.799310066582, 3292.914501442535, 2848.1510404315172),
           (1509.4971770749603 / 32, 4864.125 / 32, 3048.3572746351233 / 32, 2625.3233572578824 / 32)),
    MapDef("spaceport", "太空港", "The Spaceport",
           (Layer("地下", f"{TILES}/arc-raiders/maps/spaceport/20260114-q85/underground/{{z}}/{{x}}/{{y}}.webp"),
            Layer("地表", f"{TILES}/arc-raiders/maps/spaceport/20260114-q85/{{z}}/{{x}}/{{y}}.webp")),
           1, 512, 1, 5,
           (1781.4843302764823, 2424.75, 3421.448788892414, 5104.75),
           (3416.484711417113 / 32, 4478.25 / 32, 6437.712566726013 / 32, 9413.25 / 32)),
    MapDef("buried-city", "掩埋废城", "Buried City",
           (Layer("地表", f"{TILES}/arc-raiders/maps/buried-city/20260112-q85/{{z}}/{{x}}/{{y}}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
    MapDef("blue-gate", "蓝门", "The Blue Gate",
           (Layer("地下", f"{TILES}/arc-raiders/maps/blue-gate/20260112-q85/underground/{{z}}/{{x}}/{{y}}.webp"),
            Layer("地表", f"{TILES}/arc-raiders/maps/blue-gate/20260112-q85/{{z}}/{{x}}/{{y}}.webp")),
           1, 512, 1, 5,
           (7416, 6553.450942288329, 3439.2663383876925, 9597.991683705897),
           (7456.756734878541 / 32, 6538.616405632005 / 32, 3438.0041235046288 / 32, 9613.10436501387 / 32)),
    MapDef("stella-montis", "星辰山", "Stella Montis",
           (Layer("下层", f"{TILES}/arc-raiders/maps/stella-montis/v3/b1/{{z}}/{{x}}_{{y}}.webp"),
            Layer("上层", f"{TILES}/arc-raiders/maps/stella-montis/v3/default/{{z}}/{{x}}_{{y}}.webp")),
           1, 256, 1, 5,
           (3412, 2206, 1362, 4874),
           (3599 / 32, 2071 / 32, 1288 / 32, 5081 / 32)),
    MapDef("riven-tides", "裂潮镇", "Riven Tides",
           (Layer("地表", f"{TILES}/arc-raiders/maps/riven-tides/20260428-q85/{{z}}/{{x}}/{{y}}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
    MapDef("pendola-pass", "彭多拉山口", "Pendola Pass",
           (Layer("地表", f"{TILES}/arc-raiders/maps/pendola-pass/20261005b-satellite/{{z}}/{{x}}/{{y}}.webp"),),
           0, 512, 1, 5, (0, 0, 512 * 32, 512 * 32), (0, 0, 512, 512)),
]}

# MetaForge 的 `eventConditions`：每张地图上，事件名 -> 点位
# `eventConditionMask` 中的位下标。第 0 位是 "No Event"；没有掩码的点位始终存在。
EVENT_BITS: dict[str, dict[str, int]] = {
    "dam": {"ARC Frigate": 16, "Prospecting Probes": 1, "Harvester": 2, "Uncovered Caches": 3,
            "Husk Graveyard": 4, "Electromagnetic Storm": 5, "Lush Blooms": 6, "Night Raid": 7,
            "Matriarch": 8, "Cold Snap": 9, "Hurricane": 12, "Close Scrutiny": 14},
    "spaceport": {"ARC Frigate": 16, "Prospecting Probes": 1, "Harvester": 2, "Uncovered Caches": 3,
                  "Husk Graveyard": 4, "Launch Tower Loot": 5, "Lush Blooms": 6, "Night Raid": 7,
                  "Electromagnetic Storm": 8, "Hidden Bunker": 9, "Matriarch": 10, "Cold Snap": 11,
                  "Hurricane": 12, "Close Scrutiny": 14},
    "buried-city": {"ARC Frigate": 16, "Prospecting Probes": 1, "Uncovered Caches": 3,
                    "Husk Graveyard": 4, "Lush Blooms": 6, "Night Raid": 7, "Cold Snap": 8,
                    "Hurricane": 12, "Close Scrutiny": 14},
    "blue-gate": {"ARC Frigate": 16, "Harvester": 2, "Uncovered Caches": 3, "Husk Graveyard": 4,
                  "Lush Blooms": 6, "Night Raid": 7, "Electromagnetic Storm": 8, "Cold Snap": 9,
                  "Matriarch": 10, "Hurricane": 12, "Locked Gate": 13, "Close Scrutiny": 14},
    "stella-montis": {"Night Raid": 7},
    "riven-tides": {"Night Raid": 7, "Beachcombing": 15},
    "pendola-pass": {"Night Raid": 7, "ARC Frigate": 16, "Redirection": 17},
}

# 无论掩码如何，都只在某一个事件期间出现的点位类型。
EVENT_ONLY = {"snow_pile": "Cold Snap"}


def visible_in(mask: int | None, active_bits: set[int]) -> bool:
    if mask is None:
        return True
    return bool(mask & 1) or any(mask & (1 << b) for b in active_bits)
