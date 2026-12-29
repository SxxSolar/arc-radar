//! 世界坐标 ↔ 参考图像几何。
//!
//! 公开标记数据用的是世界单位（x 向东，y 向南，大致是米）。
//! 参考图像是某一缩放级别下公开瓦片的拼接，所以链条是
//! `世界 → zoom-z 世界像素 → 参考图像像素`。
//! 两步都是仿射，所以一张参考图的几何就是该地图的世界 / 瓦片矩形加四个数。
//!
//! 标记的每一次投影都经过当前锁定的那张参考图的 [`Geo`]：在一张参考图像素上拟合出的
//! 变换在另一张上毫无意义。

/// 一张地图的可玩区域，世界单位，以及同一区域在 zoom-0 瓦片像素下的范围。
///
/// 两个矩形都按 `(y1, x1, y2, x2)` 排列，与参考图元数据（`lat1, lng1, lat2, lng2`）一致：
/// x 向东，y 向南，而且任意一对的先后顺序都可能颠倒，
/// 因为有些地图存的时候轴是反的。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapRect {
    /// 世界单位。
    pub world: [f64; 4],
    /// zoom-0 瓦片像素。
    pub tile: [f64; 4],
}

impl MapRect {
    /// 仿射 `世界 → zoom-0 瓦片像素`，记为 `(sx, ox, sy, oy)`，x 取自世界 x（lng），
    /// y 取自世界 y（lat）。
    pub fn transform(&self) -> (f64, f64, f64, f64) {
        let (wy1, wx1, wy2, wx2) = (self.world[0], self.world[1], self.world[2], self.world[3]);
        let (ty1, tx1, ty2, tx2) = (self.tile[0], self.tile[1], self.tile[2], self.tile[3]);
        let sx = (tx2 - tx1) / (wx2 - wx1);
        let sy = (ty2 - ty1) / (wy2 - wy1);
        (sx, tx1 - sx * wx1, sy, ty1 - sy * wy1)
    }

    /// 一个世界点是否落在可玩区域内。
    pub fn contains(&self, lat: f64, lng: f64) -> bool {
        let (y1, x1, y2, x2) = (self.world[0], self.world[1], self.world[2], self.world[3]);
        lat >= y1.min(y2) && lat <= y1.max(y2) && lng >= x1.min(x2) && lng <= x1.max(x2)
    }
}

/// 一张参考图像的几何。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub map: MapRect,
    /// 拼接该图像所用的瓦片缩放级别。
    pub z: i32,
    /// 图像原点在 zoom-`z` 世界像素中的位置。
    pub ox: f64,
    pub oy: f64,
    /// 每个 zoom-`z` 世界像素对应的图像像素数。
    pub scale: f64,
}

impl Geo {
    /// 世界坐标 `(lat, lng)` → 参考图像像素。
    pub fn world_to_image(&self, lat: f64, lng: f64) -> (f64, f64) {
        let (sx, ox, sy, oy) = self.map.transform();
        let k = (2f64).powi(self.z);
        let wx = (sx * lng + ox) * k;
        let wy = (sy * lat + oy) * k;
        ((wx - self.ox) * self.scale, (wy - self.oy) * self.scale)
    }

    /// 参考图像像素 → 世界坐标 `(lat, lng)`。
    pub fn image_to_world(&self, x: f64, y: f64) -> (f64, f64) {
        let (sx, ox, sy, oy) = self.map.transform();
        let k = (2f64).powi(self.z);
        let wx = x / self.scale + self.ox;
        let wy = y / self.scale + self.oy;
        ((wy / k - oy) / sy, (wx / k - ox) / sx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 大坝战场，按公开地图配置给出的值（原型的 `maps.py`）。
    fn dam() -> Geo {
        Geo {
            map: MapRect {
                world: [1634.8691424096007, 5260.799310066582, 3292.914501442535, 2848.1510404315172],
                tile: [
                    1509.4971770749603 / 32.0,
                    4864.125 / 32.0,
                    3048.3572746351233 / 32.0,
                    2625.3233572578824 / 32.0,
                ],
            },
            z: 3,
            ox: 0.0,
            oy: 0.0,
            scale: 2.0,
        }
    }

    #[test]
    fn world_and_image_round_trip() {
        let g = dam();
        for (lat, lng) in [(1634.87, 5260.80), (3292.91, 2848.15), (2400.0, 4000.0)] {
            let (x, y) = g.world_to_image(lat, lng);
            let (lat2, lng2) = g.image_to_world(x, y);
            assert!((lat - lat2).abs() < 1e-6, "lat {lat} -> {lat2}");
            assert!((lng - lng2).abs() < 1e-6, "lng {lng} -> {lng2}");
        }
    }

    #[test]
    fn the_playable_area_corners_land_where_the_tile_rectangle_says() {
        // 变换由两个矩形确定：世界矩形的角点映射到 zoom 0 下的瓦片矩形角点，
        // 即 zoom z 下的 `tile * 2^z`。
        let g = dam();
        let k = (2f64).powi(g.z);
        let (lat1, lng1) = (g.map.world[0], g.map.world[1]);
        let (x, y) = g.world_to_image(lat1, lng1);
        assert!((x - (g.map.tile[1] * k - g.ox) * g.scale).abs() < 1e-6, "x {x}");
        assert!((y - (g.map.tile[0] * k - g.oy) * g.scale).abs() < 1e-6, "y {y}");
    }

    #[test]
    fn a_flipped_axis_is_handled() {
        // 蓝门的两个矩形都把第二个角点放在前面。
        let g = Geo {
            map: MapRect {
                world: [7416.0, 6553.450942288329, 3439.2663383876925, 9597.991683705897],
                tile: [
                    7456.756734878541 / 32.0,
                    6538.616405632005 / 32.0,
                    3438.0041235046288 / 32.0,
                    9613.10436501387 / 32.0,
                ],
            },
            z: 3,
            ox: 0.0,
            oy: 0.0,
            scale: 1.0,
        };
        let (x, y) = g.world_to_image(7416.0, 6553.450942288329);
        let k = (2f64).powi(g.z);
        assert!((x - g.map.tile[1] * k).abs() < 1e-6, "x {x}");
        assert!((y - g.map.tile[0] * k).abs() < 1e-6, "y {y}");
        assert!(g.map.contains(5000.0, 8000.0));
        assert!(!g.map.contains(1000.0, 8000.0));
    }

}
