"""配置，以及游戏地图界面使用的屏幕布局。

矩形以 `ref_size` 像素给出（1280x720，在一张 16:9 的地图界面截图上量得），
由 `Layout` 映射到显示器像素。

在非 16:9 的屏幕上存在两种界面布局：

``edge``    HUD 元素保持自身尺寸并贴齐屏幕边缘（游戏默认的 "Stretched" HUD 位置）：
            参考画面左半部分的 x 从左边缘量起，右半部分从右边缘量起。地图铺满整屏。
``center``  HUD 元素位于居中于显示器的 16:9 画面中它们本该在的位置
            （"对齐到固定水平边界"）。
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

from . import names

CONFIG_PATH = Path(__file__).resolve().parent.parent / "config.json"

DEFAULTS: dict = {
    # 从 1 起的 mss 显示器序号（1 = 主显示器）
    "monitor": 1,
    # auto | edge | center
    "hud": "auto",
    "ref_size": [1280, 720],
    # 地图底图绘制的位置（用来选取与参考图匹配的区域）
    "map_view": [343, 70, 1248, 650],
    # 盖在地图上的游戏面板：点位不画在它们上面
    "occluders": [[38, 85, 343, 640], [1005, 85, 1250, 470]],
    # 图例标题（地图名 + 突袭计时）：深色底框上的白字
    "legend_title": [1012, 92, 1240, 112],
    # 图例第一行里玩家箭头的字形：它的颜色用来识别地图上玩家自己的箭头
    "legend_glyph": [1012, 134, 1032, 156],
    # 最近资源面板 [x0, y0, x1, y1]，单位参考像素；null 表示关闭
    "panel": [1016, 480, 1250, 640],
    # 地图关闭时仍把面板盖在游戏上（用最后已知位置）
    "panel_when_closed": False,
    "nearest": 6,
    # 匹配区域的长边，单位像素
    "detect_size": 1280,
    "min_inliers": 24,
    # 地图关闭时的廉价探测：更低分辨率、更少特征
    "probe_size": 640,
    "probe_inliers": 12,
    # 地图关闭时每隔这么久对所有地图做一次完整扫掠
    "sweep_s": 4.0,
    # 点位圆环：按此尺寸（参考像素）的网格每格一个，优先级最高者胜出
    "cell": 26,
    "max_markers": 700,
    # 给优先级不低于此值的点位加标签（0 = 撤离类）
    "label_priority": 2,
    "show_datamined": True,
    "use_cn_schedule": True,
    # 拿不到排期时假定正在进行的事件名（MetaForge 名称）
    "events": [],
    # 种类 -> 开/关；未列出的种类用 names.KINDS 的默认值
    "kinds": {},
}


def load(path: Path | None = None) -> dict:
    cfg = json.loads(json.dumps(DEFAULTS))
    p = Path(path) if path else CONFIG_PATH
    if p.exists():
        user = json.loads(p.read_text(encoding="utf-8"))
        for k, v in user.items():
            if k == "kinds":
                cfg["kinds"].update(v)
            elif k in cfg:
                cfg[k] = v
    return cfg


def enabled_kinds(cfg: dict) -> set[str]:
    d = names.defaults()
    d.update(cfg.get("kinds") or {})
    return {k for k, on in d.items() if on}


@dataclass(frozen=True)
class Layout:
    """把参考像素矩形映射到显示器像素。"""
    mode: str          # "edge" | "center"
    width: int
    height: int
    scale: float       # 每个参考像素对应多少显示器像素

    def x(self, xr: float) -> float:
        rw = DEFAULTS["ref_size"][0]
        if self.mode == "center":
            return self.width / 2 + (xr - rw / 2) * self.scale
        return xr * self.scale if xr < rw / 2 else self.width - (rw - xr) * self.scale

    def rect(self, r) -> tuple[int, int, int, int]:
        x0, y0, x1, y1 = r
        return (round(self.x(x0)), round(y0 * self.scale), round(self.x(x1)), round(y1 * self.scale))

    def len(self, v: float) -> int:
        return max(1, round(v * self.scale))


def layouts(cfg: dict, width: int, height: int) -> list[Layout]:
    """一块显示器的候选界面布局，最可能者在前。"""
    s = height / cfg["ref_size"][1]
    mode = cfg.get("hud", "auto")
    if mode in ("edge", "center"):
        return [Layout(mode, width, height, s)]
    if abs(width - cfg["ref_size"][0] * s) < 2:
        return [Layout("center", width, height, s)]
    return [Layout("edge", width, height, s), Layout("center", width, height, s)]


def _largest_free(box, occ):
    """`box` 中不与 `occ` 相交的最大子矩形。"""
    x0, y0, x1, y1 = box
    a, b, c, d = occ
    if c <= x0 or a >= x1 or d <= y0 or b >= y1:
        return box
    cands = [(x0, y0, min(a, x1), y1), (max(c, x0), y0, x1, y1),
             (x0, y0, x1, min(b, y1)), (x0, max(d, y0), x1, y1)]
    cands = [r for r in cands if r[2] - r[0] >= 16 and r[3] - r[1] >= 16]
    return max(cands, key=lambda r: (r[2] - r[0]) * (r[3] - r[1])) if cands else box


def match_box(cfg: dict, width: int, height: int) -> tuple[int, int, int, int]:
    """与参考图匹配的区域：所有候选布局下都是地图底图的那块。

    取各候选布局地图视图的交集，再扣掉伸进其中的最大游戏面板。
    不管实际是哪种布局，这块区域都只有地图底图。
    """
    cands = layouts(cfg, width, height)
    boxes = [lay.rect(cfg["map_view"]) for lay in cands]
    box = (max(0, max(b[0] for b in boxes)), max(0, max(b[1] for b in boxes)),
           min(width, min(b[2] for b in boxes)), min(height, min(b[3] for b in boxes)))
    for lay in cands:
        for r in cfg["occluders"]:
            box = _largest_free(box, lay.rect(r))
    return box
