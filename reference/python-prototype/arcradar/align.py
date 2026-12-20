"""用 SIFT 特征匹配把屏幕画面对齐到参考地图。

游戏内地图与 MetaForge 提供的是同一份底图的正北向上渲染，所以变换是相似变换
（缩放 + 平移）。同时在内点上拟合一个完整仿射变换，仅在地图沿某一轴明显被拉伸时使用。
每张参考图的特征只计算一次并缓存。

坐标
-----------
reference image px  = (world px at the reference zoom - origin) * scale
world px            = MapDef.to_px(lat, lng, z)
screen px           = Match.to_screen(reference image px)
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import cv2
import numpy as np

from . import tiles
from .maps import MapDef

CACHE = Path(__file__).resolve().parent.parent / "cache"
MAX_WIDTH = tiles.MAX_WIDTH
REF_FEATURES = 6000
MAX_ROTATION = 3.0        # 度；地图是正北向上
STRETCH_LIMIT = 0.02      # |sx/sy - 1| 超过该值就认为拟合结果被拉伸
CACHE_REV = 2             # 参考图几何发生变化时递增


@dataclass
class Match:
    """2x3 仿射变换：参考图像素 -> 全分辨率屏幕像素。"""
    M: np.ndarray
    inliers: int
    ref: "Reference"

    @property
    def a(self) -> float:
        """平均缩放：每个参考图像素对应多少屏幕像素。"""
        return float(np.hypot(self.M[0, 0], self.M[1, 0]) + np.hypot(self.M[0, 1], self.M[1, 1])) / 2

    @property
    def stretch(self) -> float:
        """x 方向缩放除以 y 方向缩放；地图未被拉伸时为 1.0。"""
        sx = float(np.hypot(self.M[0, 0], self.M[1, 0]))
        sy = float(np.hypot(self.M[0, 1], self.M[1, 1]))
        return sx / sy if sy else 0.0

    @property
    def rotation(self) -> float:
        return float(np.degrees(np.arctan2(self.M[1, 0], self.M[0, 0])))

    def to_screen(self, x: float, y: float) -> tuple[float, float]:
        M = self.M
        return M[0, 0] * x + M[0, 1] * y + M[0, 2], M[1, 0] * x + M[1, 1] * y + M[1, 2]

    def to_screen_many(self, xy: np.ndarray) -> np.ndarray:
        return xy @ self.M[:, :2].T + self.M[:, 2]

    def to_ref(self, sx: float, sy: float) -> tuple[float, float]:
        A = self.M[:, :2]
        x, y = np.linalg.solve(A, np.array([sx - self.M[0, 2], sy - self.M[1, 2]]))
        return float(x), float(y)

    def shifted(self, dx: float, dy: float) -> "Match":
        M = self.M.copy()
        M[0, 2] += dx
        M[1, 2] += dy
        return Match(M, self.inliers, self.ref)


def _sift(nfeatures: int):
    return cv2.SIFT_create(nfeatures=nfeatures, contrastThreshold=0.03)


class Reference:
    """一张地图的一层、一种类型（"hi" 或 "full"）：灰度图像加缓存的 SIFT 特征。"""

    def __init__(self, m: MapDef, layer: int, kind: str, gray: np.ndarray, ox: int, oy: int,
                 scale: float, z: int, pic: tuple[float, float, float, float],
                 kps: np.ndarray, desc: np.ndarray):
        self.map, self.layer, self.kind = m, layer, kind
        self.gray, self.ox, self.oy, self.scale, self.z = gray, ox, oy, scale, z
        self.pic = pic                 # 图片范围，单位图像像素 (x0, y0, x1, y1)
        self.kps, self.desc = kps, desc

    @property
    def key(self) -> str:
        return f"{self.map.id}_{self.layer}_{self.kind}"

    def world_to_img(self, wx: float, wy: float) -> tuple[float, float]:
        return (wx - self.ox) * self.scale, (wy - self.oy) * self.scale

    def img_to_world(self, ix: float, iy: float) -> tuple[float, float]:
        return ix / self.scale + self.ox, iy / self.scale + self.oy

    def marker_px(self, lat: float, lng: float) -> tuple[float, float]:
        """MetaForge 世界坐标 -> 参考图像素。"""
        return self.world_to_img(*self.map.to_px(lat, lng, self.z))

    def inside(self, ix: float, iy: float, pad: float = 4.0) -> bool:
        x0, y0, x1, y1 = self.pic
        return x0 - pad <= ix <= x1 + pad and y0 - pad <= iy <= y1 + pad

    @classmethod
    def load(cls, m: MapDef, layer: int, kind: str, log=None) -> "Reference":
        CACHE.mkdir(exist_ok=True)
        fimg = CACHE / f"{m.id}_{layer}_{kind}.jpg"
        ffeat = CACHE / f"{m.id}_{layer}_{kind}.npz"
        if fimg.exists() and ffeat.exists():
            gray = cv2.imread(str(fimg), cv2.IMREAD_GRAYSCALE)
            d = np.load(ffeat)
            if gray is not None and gray.shape == tuple(d["shape"]) and int(d["rev"]) == CACHE_REV:
                return cls(m, layer, kind, gray, int(d["ox"]), int(d["oy"]), float(d["scale"]),
                           int(d["z"]), tuple(float(v) for v in d["pic"]), d["kps"], d["desc"])
        if log:
            log(f"下载参考图 {m.zh} {m.layers[layer].name} ({'中心区' if kind == 'hi' else '全图'}) ...")
        s = tiles.build_hi(m, layer, log) if kind == "hi" else tiles.build_full(m, layer, log)
        img, scale = s.img, s.scale
        if img.shape[1] > MAX_WIDTH:
            f = MAX_WIDTH / img.shape[1]
            img = cv2.resize(img, None, fx=f, fy=f, interpolation=cv2.INTER_AREA)
            scale *= f
        gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
        kps, desc = _sift(REF_FEATURES).detectAndCompute(gray, None)
        if desc is None or len(kps) < 200:
            raise RuntimeError(f"reference {m.id} {kind}: too few features")
        kps = np.array([k.pt for k in kps], np.float32)
        bx0, by0, bx1, by1 = tiles.picture_box(m, layer)
        k = 2 ** s.z
        pic = ((bx0 * k - s.ox) * scale, (by0 * k - s.oy) * scale,
               (bx1 * k - s.ox) * scale, (by1 * k - s.oy) * scale)
        cv2.imwrite(str(fimg), gray, [cv2.IMWRITE_JPEG_QUALITY, 92])
        np.savez_compressed(ffeat, kps=kps, desc=desc, ox=s.ox, oy=s.oy, scale=scale, z=s.z,
                            pic=np.array(pic), shape=np.array(gray.shape), rev=CACHE_REV)
        if log:
            log(f"参考图 {m.zh} {kind}: {gray.shape[1]}x{gray.shape[0]}px, {len(kps)} 特征点")
        return cls(m, layer, kind, gray, s.ox, s.oy, scale, s.z, pic, kps, desc)

    def match(self, screen_bgr: np.ndarray, scale: float, min_inliers: int = 24,
              ratio: float = 0.78, nfeatures: int = 4000) -> Match | None:
        """`screen_bgr` 是按 `scale` 缩小后的截屏（屏幕像素 = 图像像素 / scale）。"""
        gray = cv2.cvtColor(screen_bgr, cv2.COLOR_BGR2GRAY)
        kps, desc = _sift(nfeatures).detectAndCompute(gray, None)
        if desc is None or len(kps) < 30:
            return None
        pts = np.array([k.pt for k in kps], np.float32)
        knn = cv2.BFMatcher(cv2.NORM_L2).knnMatch(desc, self.desc, k=2)
        good = [a for a, b in (p for p in knn if len(p) == 2) if a.distance < ratio * b.distance]
        if len(good) < min_inliers:
            return None
        src = np.float32([self.kps[g.trainIdx] for g in good])       # 参考图像素
        dst = np.float32([pts[g.queryIdx] for g in good]) / scale      # 全分辨率屏幕像素
        S, mask = cv2.estimateAffinePartial2D(src, dst, method=cv2.RANSAC,
                                              ransacReprojThreshold=3.0 / max(scale, 1e-3))
        if S is None or int(mask.sum()) < min_inliers:
            return None
        rot = float(np.degrees(np.arctan2(S[1, 0], S[0, 0])))
        if float(np.hypot(S[0, 0], S[1, 0])) <= 0 or abs(rot) > MAX_ROTATION:
            return None                 # 正北向上：出现旋转说明匹配错误
        inl = mask.ravel().astype(bool)
        A = _affine_lsq(src[inl], dst[inl])
        sx = float(np.hypot(A[0, 0], A[1, 0]))
        sy = float(np.hypot(A[0, 1], A[1, 1]))
        if sx <= 0 or sy <= 0:
            return None
        if abs(sx / sy - 1) > STRETCH_LIMIT:
            # 地图被拉伸：只有当仿射变换对内点的解释明显更好时才接受它
            if _rms(A, src[inl], dst[inl]) < 0.7 * _rms(S, src[inl], dst[inl]) \
                    and abs(np.degrees(np.arctan2(A[1, 0], A[0, 0]))) <= MAX_ROTATION:
                return Match(A, int(inl.sum()), self)
            return None
        return Match(S, int(inl.sum()), self)


def _affine_lsq(src: np.ndarray, dst: np.ndarray) -> np.ndarray:
    X = np.hstack([src, np.ones((len(src), 1), np.float32)])
    M, *_ = np.linalg.lstsq(X, dst, rcond=None)
    return M.T.astype(np.float64)


def _rms(M: np.ndarray, src: np.ndarray, dst: np.ndarray) -> float:
    X = np.hstack([src, np.ones((len(src), 1), np.float32)])
    err = X @ M.T - dst
    return float(np.sqrt((err ** 2).sum(1).mean()))
