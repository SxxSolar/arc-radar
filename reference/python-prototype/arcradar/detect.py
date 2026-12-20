"""仅凭像素在游戏地图界面上找出界面布局和玩家箭头。"""
from __future__ import annotations

from dataclasses import dataclass

import cv2
import numpy as np

from .config import Layout

HUE_TOL = 9            # OpenCV 色相单位（0-180）
MIN_SAT, MIN_VAL = 90, 110
TITLE_WHITE = (0.03, 0.45)   # 图例标题中近白像素的占比（实测 13%）
GLYPH_AREA = (4, 140)  # 图例字形中高饱和颜色的面积，单位参考像素²
GLYPH_BOX = 20         # 参考像素：字形是紧凑的
ARROW_AREA = (20, 400)  # 地图上箭头的面积，单位参考像素²
ARROW_SOLIDITY = 0.5   # 面积 / 凸包面积；空心的路径点圆环约为 0.3


@dataclass(frozen=True)
class Arrow:
    x: float            # 显示器像素
    y: float
    area: float         # 参考像素²


def _crop(frame: np.ndarray, r) -> np.ndarray:
    x0, y0, x1, y1 = r
    h, w = frame.shape[:2]
    return frame[max(0, y0):min(h, y1), max(0, x0):min(w, x1)]


def player_colour(frame: np.ndarray, lay: Layout, glyph_rect) -> tuple[int, int, int] | None:
    """图例中玩家字形里高饱和像素的中位数 (H, S, V)。

    图例第一行显示的是玩家自己的箭头字形，所以无论玩家选了哪种颜色，
    它的颜色就是地图上玩家箭头的颜色。
    裁剪区域内没有紧凑的彩色字形时返回 None。
    """
    crop = _crop(frame, lay.rect(glyph_rect))
    if crop.size == 0:
        return None
    hsv = cv2.cvtColor(crop, cv2.COLOR_BGR2HSV)
    m = ((hsv[..., 1] >= MIN_SAT) & (hsv[..., 2] >= MIN_VAL)).astype(np.uint8)
    n, lab, stats, _ = cv2.connectedComponentsWithStats(m, 8)
    if n < 2:
        return None
    big = 1 + int(np.argmax(stats[1:, cv2.CC_STAT_AREA]))
    area = stats[big, cv2.CC_STAT_AREA] / lay.scale ** 2
    if not GLYPH_AREA[0] <= area <= GLYPH_AREA[1]:
        return None
    if max(stats[big, cv2.CC_STAT_WIDTH], stats[big, cv2.CC_STAT_HEIGHT]) / lay.scale > GLYPH_BOX:
        return None
    sel = lab == big
    ang = hsv[..., 0][sel].astype(np.float32) * (np.pi / 90)
    hue = (np.degrees(np.arctan2(np.sin(ang).mean(), np.cos(ang).mean())) % 360) / 2
    return int(round(hue)) % 180, int(np.median(hsv[..., 1][sel])), int(np.median(hsv[..., 2][sel]))


def ui_present(frame: np.ndarray, lay: Layout, cfg: dict) -> bool:
    """游戏的地图图例是否位于 `lay` 所说的位置？

    布局成立的证据：图例标题是深色底框上的白字，且图例第一行里有玩家的彩色字形。
    """
    crop = _crop(frame, lay.rect(cfg["legend_title"]))
    if crop.size == 0:
        return False
    white = float((crop.min(axis=2) >= 200).mean())
    if not TITLE_WHITE[0] <= white <= TITLE_WHITE[1]:
        return False
    return player_colour(frame, lay, cfg["legend_glyph"]) is not None


def find_arrow(frame: np.ndarray, region, occluders, colour, scale: float) -> Arrow | None:
    """`region` 内、`occluders`（显示器像素矩形）外最大的 `colour` 实心连通块。"""
    x0, y0, x1, y1 = region
    h, w = frame.shape[:2]
    x0, y0, x1, y1 = max(0, x0), max(0, y0), min(w, x1), min(h, y1)
    if x1 - x0 < 8 or y1 - y0 < 8:
        return None
    hsv = cv2.cvtColor(frame[y0:y1, x0:x1], cv2.COLOR_BGR2HSV)
    hue, sat, val = colour
    lo = np.array([max(0, hue - HUE_TOL), max(60, sat - 90), max(70, val - 90)], np.uint8)
    hi = np.array([min(179, hue + HUE_TOL), 255, 255], np.uint8)
    mask = cv2.inRange(hsv, lo, hi)
    if hue < HUE_TOL or hue > 179 - HUE_TOL:          # 红色在 0/180 处回绕
        alt = cv2.inRange(hsv, np.array([(hue + 90) % 180 - HUE_TOL, lo[1], lo[2]], np.uint8),
                          np.array([(hue + 90) % 180 + HUE_TOL, 255, 255], np.uint8))
        mask = cv2.bitwise_or(mask, alt)
    for a, b, c, d in occluders:
        mask[max(0, b - y0):max(0, d - y0), max(0, a - x0):max(0, c - x0)] = 0
    n, lab, stats, cent = cv2.connectedComponentsWithStats(mask, 8)
    best: Arrow | None = None
    for i in range(1, n):
        px = int(stats[i, cv2.CC_STAT_AREA])
        area = px / scale ** 2
        if not ARROW_AREA[0] <= area <= ARROW_AREA[1]:
            continue
        l, t = stats[i, cv2.CC_STAT_LEFT], stats[i, cv2.CC_STAT_TOP]
        bw, bh = stats[i, cv2.CC_STAT_WIDTH], stats[i, cv2.CC_STAT_HEIGHT]
        ys, xs = np.nonzero(lab[t:t + bh, l:l + bw] == i)
        hull = cv2.convexHull(np.stack([xs, ys], 1).astype(np.int32))
        if cv2.contourArea(hull) <= 0 or px / cv2.contourArea(hull) < ARROW_SOLIDITY:
            continue
        # 路径点图钉与玩家同色，但它是空心圆环：
        # 真正的箭头没有封闭的孔洞（0.00），圆环测得 >= 0.20
        inv = (lab[t:t + bh, l:l + bw] != i).astype(np.uint8)
        nh, _, hs, _ = cv2.connectedComponentsWithStats(inv, 4)
        holes = sum(int(hs[j, cv2.CC_STAT_AREA]) for j in range(1, nh)
                    if hs[j, cv2.CC_STAT_LEFT] > 0 and hs[j, cv2.CC_STAT_TOP] > 0
                    and hs[j, cv2.CC_STAT_LEFT] + hs[j, cv2.CC_STAT_WIDTH] < bw
                    and hs[j, cv2.CC_STAT_TOP] + hs[j, cv2.CC_STAT_HEIGHT] < bh)
        if holes / px > 0.12:
            continue
        if best is None or area > best.area:
            best = Arrow(x0 + float(cent[i][0]), y0 + float(cent[i][1]), area)
    return best
