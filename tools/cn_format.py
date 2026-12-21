#!/usr/bin/env python3
"""国服点位文件 `cn/<map>.cn` 的格式定义。

程序（`src/arcradar-core/src/markers.rs`）读的就是这里定义的格式；写出这种文件的工具
是一次性的离线转换，不入库。改这里的任何一个常量都必须同步改 `markers.rs`：

| 这里 | `markers.rs` |
|---|---|
| `FORMAT` | `CN_FORMAT` |
| `QUANT` | `CN_QUANT` |
| `KEY` | `CN_KEY` |
| `id_fingerprint` | `KindTable::id_fingerprint` |

文件布局：

    头（明文，16 字节）  格式版本 u32、行数 u32、体积数 u32、种类表指纹 u32
    行（每条 20 字节）    lat、lng、种类下标、事件掩码、图层掩码，各 u32，全部与 KEY 异或
    体积（每条 16 字节）  lat、lng、半径、种类下标，各 u32，全部与 KEY 异或

坐标按 `QUANT` 量化后存整数；种类是种类表里的下标，所以没有 `kinds.json` 就解释不了
文件里的任何一行。指纹让程序在种类表增删或换序之后读入时报错，而不是画错。
"""
from __future__ import annotations

# 输出格式版本与混淆参数。改任何一个都会让旧文件失效。
FORMAT = 7
QUANT = 0.25      # 坐标量化格（世界单位）
KEY = 0x5A3C9E71  # 异或键

# 图层位掩码：第 0 层 = 1，第 1 层 = 2，两层都画 = 全部位。
ALL_LAYERS = 0xFFFFFFFF

# 各图事件表的位集合，与 `src/arcradar-core/src/events.rs` 的各图事件表一致；
# 改一边必须改另一边。位号**按图查**：`Matriarch` 在 dam 是 8、在 spaceport 与 blue-gate
# 是 10，而 spaceport 的 8 是 `Electromagnetic Storm`。
EVENT_BITS: dict[str, dict[str, int]] = {
    "dam": {"ARC Frigate": 16, "Prospecting Probes": 1, "Harvester": 2,
            "Uncovered Caches": 3, "Husk Graveyard": 4, "Electromagnetic Storm": 5,
            "Lush Blooms": 6, "Night Raid": 7, "Matriarch": 8, "Cold Snap": 9,
            "Hurricane": 12, "Close Scrutiny": 14},
    "spaceport": {"ARC Frigate": 16, "Prospecting Probes": 1, "Harvester": 2,
                  "Uncovered Caches": 3, "Husk Graveyard": 4, "Launch Tower Loot": 5,
                  "Lush Blooms": 6, "Night Raid": 7, "Electromagnetic Storm": 8,
                  "Hidden Bunker": 9, "Matriarch": 10, "Cold Snap": 11,
                  "Hurricane": 12, "Close Scrutiny": 14},
    "buried-city": {"ARC Frigate": 16, "Prospecting Probes": 1, "Uncovered Caches": 3,
                    "Husk Graveyard": 4, "Lush Blooms": 6, "Night Raid": 7,
                    "Cold Snap": 8, "Hurricane": 12, "Close Scrutiny": 14},
    "blue-gate": {"ARC Frigate": 16, "Harvester": 2, "Uncovered Caches": 3,
                  "Husk Graveyard": 4, "Lush Blooms": 6, "Night Raid": 7,
                  "Electromagnetic Storm": 8, "Cold Snap": 9, "Matriarch": 10,
                  "Hurricane": 12, "Locked Gate": 13, "Close Scrutiny": 14},
    "stella-montis": {"Night Raid": 7},
    "riven-tides": {"Night Raid": 7, "Beachcombing": 15},
}


def id_fingerprint(kinds: list[dict]) -> int:
    """种类 id 的指纹：按表序的 `(category, subcategory)` 序列的 FNV-1a 32 位哈希。

    与 `KindTable::id_fingerprint` 逐字节相同 —— 改一边必须改另一边。中文名、优先级、
    默认开关与颜色不参与：只有这个序列决定种类下标的含义。
    """
    h = 0x811C9DC5
    for k in kinds:
        for b in k["category"].encode() + b"\0" + k["subcategory"].encode() + b"\0":
            h = ((h ^ b) * 0x01000193) & 0xFFFFFFFF
    return h
