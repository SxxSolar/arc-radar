"""点位种类的中文标签、颜色与绘制优先级。

优先级：多个点位落在同一屏幕格时，数值小者胜出。
颜色为 RGB 十六进制。
"""
from __future__ import annotations

# subcategory -> (中文名, 优先级, 默认开启, 颜色)
KINDS: dict[str, tuple[str, int, bool, str]] = {
    # 撤离类
    "extraction":            ("撤离点",        0, True,  "#35e06a"),
    "hatch":                 ("奇袭者暗门",    0, True,  "#35e06a"),
    "mast_lift":             ("升降机",        0, True,  "#35e06a"),
    # 高价值
    "locked_room":           ("上锁的房间",    1, True,  "#ff4d4d"),
    "security_breach":       ("保险柜",        2, True,  "#ff7ad9"),
    "weapon_case":           ("武器箱",        3, True,  "#ffd23f"),
    "combat_supplies":       ("战斗补给",      4, True,  "#c0a0ff"),
    "utility_crate":         ("手雷筒",        4, True,  "#ff9f43"),
    "med_crate":             ("医疗箱",        4, True,  "#4dd2ff"),
    "ammo_crate":            ("弹药箱",        5, True,  "#ffa94d"),
    "raider_cache":          ("奇袭者箱",      6, True,  "#f1f3f5"),
    "frozen_raider_cache":   ("冰封的奇袭者箱", 6, True,  "#bfe9ff"),
    "hurricane_cache":       ("飓风物资箱",    6, False, "#9ad0ff"),
    # 实用设施
    "supply_station":        ("补给呼叫站",    7, True,  "#7cffb2"),
    "field_depot":           ("前线仓库",      7, True,  "#ffbc13"),
    "field_crate":           ("前线仓库箱子",  8, False, "#d9a441"),
    "fuel-cell":             ("能量电池",      8, False, "#ffe066"),
    "breach_room":           ("破拆房间",      8, False, "#ff8787"),
    "button":                ("按钮",          8, False, "#ffa8a8"),
    "breachable_container":  ("可破坏容器",    8, False, "#b197fc"),
    # 普通容器
    "locker":                ("储物柜",        9, False, "#ced4da"),
    "computer":              ("电脑",          9, False, "#74c0fc"),
    "car":                   ("车辆后备箱",    9, False, "#adb5bd"),
    "suitcase":              ("手提箱",        9, False, "#dee2e6"),
    "bag":                   ("背包",          9, False, "#dee2e6"),
    "basket":                ("果篮",          9, False, "#ffd8a8"),
    "kitchen_cabinet":       ("厨房橱柜",      9, False, "#e9ecef"),
    "drawers_cabinets":      ("抽屉柜",        9, False, "#adb5bd"),
    "base_container":        ("容器",          10, False, "#868e96"),
    # 移动 / 出生点
    "zipline":               ("滑索",          9, False, "#66d9e8"),
    "player_spawn":          ("出生点",        9, False, "#495057"),
    # 植物
    "mushroom":              ("蘑菇",          10, False, "#e599f7"),
    "prickly-pear":          ("仙人果",        10, False, "#69db7c"),
    "great-mullein":         ("大毛蕊花",      10, False, "#ffe066"),
    "agave":                 ("龙舌兰",        10, False, "#8ce99a"),
    "apricot":               ("杏子",          10, False, "#ffc078"),
    "lemon":                 ("柠檬",          10, False, "#fff3bf"),
    "olives":                ("橄榄",          10, False, "#a9e34b"),
    "candleberries":         ("烛莓",          10, False, "#ff8787"),
    "moss":                  ("苔藓",          10, False, "#94d82d"),
    "fertilizer":            ("肥料",          10, False, "#a68a64"),
    "roots":                 ("根茎",          10, False, "#c9a26b"),
    # 事件物件
    "dig_spot":              ("挖掘点",        10, False, "#fcc419"),
    "snow_pile":             ("雪堆",          10, False, "#e7f5ff"),
    "security_camera":       ("监控摄像头",    10, False, "#fa5252"),
    "ship_model":            ("船模",          10, False, "#4dabf7"),
    "assessor":              ("评估者",        10, False, "#ffa94d"),
    "frigate_cargo":         ("护卫舰货物",    10, False, "#74c0fc"),
}

# MetaForge 事件名 -> 中文（与国服客户端事件列表一致）
EVENTS_ZH: dict[str, str] = {
    "Night Raid": "夜间奇袭", "Electromagnetic Storm": "电磁风暴", "Cold Snap": "寒潮",
    "Hurricane": "飓风", "Close Scrutiny": "严密排查", "Harvester": "收割者",
    "Matriarch": "“族母”", "Hidden Bunker": "隐藏地堡", "Locked Gate": "上锁的大门",
    "Lush Blooms": "收获季节", "Prospecting Probes": "四处窥探的探测器",
    "Uncovered Caches": "暴露的奇袭者箱", "Husk Graveyard": "机械坟场",
    "Launch Tower Loot": "发射塔上的战利品", "ARC Frigate": "弧光护卫舰",
    "Beachcombing": "海滩拾荒点", "Redirection": "改道", "Bird City": "鸟城",
    "Secured Grounds": "安保协议", "Data Retrieval": "数据猎取",
}


def name(sub: str) -> str:
    return KINDS[sub][0] if sub in KINDS else sub.replace("_", " ").replace("-", " ").title()


def color(sub: str) -> str:
    return KINDS[sub][3] if sub in KINDS else "#adb5bd"


def priority(sub: str) -> int:
    return KINDS[sub][1] if sub in KINDS else 11


def defaults() -> dict[str, bool]:
    return {k: v[2] for k, v in KINDS.items()}
