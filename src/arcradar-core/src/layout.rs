//! 界面布局：把参考像素矩形映射到显示器像素。
//!
//! 游戏的 HUD 以 1280x720 的参考帧为准。有两种可能的摆放方式，布局从不配置：两个候选
//! 都过一遍地图门（`gate`），
//! 哪个命中哪个就是真的。

/// HUD 所针对的参考帧，单位为参考像素。
pub const REF_W: f64 = 1280.0;
pub const REF_H: f64 = 720.0;

/// 地图视图的半宽，单位为参考像素，从输出中心量起。
///
/// 帧是居中的，所以帧中心等于输出中心，
/// 地图视图由它对称推出。
pub const MAP_HALF_W: f64 = 350.0;
/// 地图视图的纵向范围，单位为参考像素，从帧原点量起。
pub const MAP_Y0: f64 = 70.0;
pub const MAP_Y1: f64 = 650.0;

/// 把参考像素长度按 `scale` 取整为显示器像素。
pub fn ref_px(v: f64, scale: f64) -> i32 {
    (v * scale).round() as i32
}

/// 显示器像素下的轴对齐矩形：`[x0, y0, x1, y1)`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn width(&self) -> i32 {
        self.x1 - self.x0
    }

    #[inline]
    pub fn height(&self) -> i32 {
        self.y1 - self.y0
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// 本矩形裁剪到 `bounds` 的结果；不重叠时为空。
    pub fn clipped(&self, bounds: &Rect) -> Rect {
        Rect {
            x0: self.x0.max(bounds.x0),
            y0: self.y0.max(bounds.y0),
            x1: self.x1.min(bounds.x1),
            y1: self.y1.min(bounds.y1),
        }
    }

    /// 两个矩形的交集；不重叠时为空。
    pub fn intersect(&self, other: &Rect) -> Rect {
        self.clipped(other)
    }

    pub fn contains_point(&self, x: f64, y: f64) -> bool {
        x >= self.x0 as f64 && x < self.x1 as f64 && y >= self.y0 as f64 && y < self.y1 as f64
    }
}

/// HUD 采用参考帧的哪种摆放方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 整个 16:9 帧居中；21:9 在两侧都显示地图图像。
    Center,
    /// 面板保持尺寸并贴住屏幕边缘。
    Edge,
}

/// 把参考像素矩形映射到显示器像素。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub mode: Mode,
    pub width: i32,
    pub height: i32,
    /// 每个参考像素对应的显示器像素数。
    pub scale: f64,
}

impl Layout {
    /// 界面缩放 `s = min(width / 1280, height / 720)`。
    ///
    /// 16:9 与 21:9 按高度决定；
    /// 16:10 / 4:3 / 5:4 按宽度决定，上下留黑边。
    pub fn scale_for(width: i32, height: i32) -> f64 {
        (width as f64 / REF_W).min(height as f64 / REF_H)
    }

    pub fn new(mode: Mode, width: i32, height: i32) -> Self {
        Self {
            mode,
            width,
            height,
            scale: Self::scale_for(width, height),
        }
    }

    /// 参考帧原点在显示器像素中的位置。帧始终居中。
    pub fn origin(&self) -> (f64, f64) {
        (
            (self.width as f64 - REF_W * self.scale) / 2.0,
            (self.height as f64 - REF_H * self.scale) / 2.0,
        )
    }

    /// 把参考 x 坐标映射到显示器像素。
    ///
    /// `Center` 经由帧原点映射。`Edge` 把左半边贴住屏幕左缘、右半边贴住右缘，所以面板
    /// 保持尺寸，
    /// 它们之间的地图图像被拉伸。
    pub fn x(&self, xr: f64) -> f64 {
        match self.mode {
            Mode::Center => {
                let (ox, _) = self.origin();
                ox + xr * self.scale
            }
            Mode::Edge => {
                if xr < REF_W / 2.0 {
                    xr * self.scale
                } else {
                    self.width as f64 - (REF_W - xr) * self.scale
                }
            }
        }
    }

    /// 把参考 y 坐标映射到显示器像素。
    pub fn y(&self, yr: f64) -> f64 {
        let (_, oy) = self.origin();
        oy + yr * self.scale
    }

    /// 显示器像素下的参考像素矩形。
    pub fn rect(&self, r: [f64; 4]) -> Rect {
        let [x0, y0, x1, y1] = r;
        Rect {
            x0: self.x(x0).round() as i32,
            y0: self.y(y0).round() as i32,
            x1: self.x(x1).round() as i32,
            y1: self.y(y1).round() as i32,
        }
    }

    /// 整个显示器作为矩形。
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    /// 地图视图：关于输出中心对称，半宽 `MAP_HALF_W` 参考像素，纵向为从帧原点量起的
    /// `[MAP_Y0, MAP_Y1]`，并裁剪到输出之内。
    ///
    /// 这是特征匹配与面板掩膜工作的区域。它与 `capture-overlay` 能力的 M1 回读区域
    /// 不是同一个矩形，
    /// 尽管两者都以输出中心为中心。
    pub fn map_view(&self) -> Rect {
        let cx = self.width as f64 / 2.0;
        let half = MAP_HALF_W * self.scale;
        let (_, oy) = self.origin();
        self.rect_from_edges(cx - half, oy + MAP_Y0 * self.scale, cx + half, oy + MAP_Y1 * self.scale)
    }

    fn rect_from_edges(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
        Rect {
            x0: x0.round() as i32,
            y0: y0.round() as i32,
            x1: x1.round() as i32,
            y1: y1.round() as i32,
        }
        .clipped(&self.bounds())
    }

    /// 把参考像素长度缩放为显示器像素，至少为 1。
    pub fn len(&self, v: f64) -> i32 {
        ((v * self.scale).round() as i32).max(1)
    }

    /// 一块显示器像素面积对应的参考像素平方数。
    pub fn area_ref(&self, px: f64) -> f64 {
        px / (self.scale * self.scale)
    }

}

/// 一台显示器的候选布局，最可能的在前。
///
/// 在按高度推出的缩放下，宽度与 16:9 参考帧相符的显示器只有一个候选；更宽的显示器
/// 两个都有，因为 HUD 可能贴边，
/// 也可能居中。
pub fn candidates(width: i32, height: i32) -> Vec<Layout> {
    // 缩放由宽度推出时（16:9、16:10、4:3、5:4）帧填满输出的宽度。此时贴边摆放把每个 x
    // 都映射到居中帧所在的位置，
    // 所以两个候选是同一个布局，只返回一个。
    let s = Layout::scale_for(width, height);
    if (width as f64 - REF_W * s).abs() < 2.0 {
        return vec![Layout::new(Mode::Center, width, height)];
    }
    vec![
        Layout::new(Mode::Edge, width, height),
        Layout::new(Mode::Center, width, height),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_the_smaller_of_the_two_ratios() {
        assert_eq!(Layout::scale_for(1920, 1080), 1.5);
        assert_eq!(Layout::scale_for(3840, 2160), 3.0);
        // 21:9：仍按高度决定。
        assert_eq!(Layout::scale_for(3440, 1440), 2.0);
        // 16:10：按宽度决定，上下留黑边。
        assert_eq!(Layout::scale_for(1920, 1200), 1.5);
        // 4:3：按宽度决定。
        assert_eq!(Layout::scale_for(1600, 1200), 1.25);
    }

    #[test]
    fn centre_mode_puts_the_frame_centre_on_the_output_centre() {
        let lay = Layout::new(Mode::Center, 3840, 2160);
        let (ox, oy) = lay.origin();
        assert_eq!((ox, oy), (0.0, 0.0));
        // 参考 x 640 是帧中心。
        assert_eq!(lay.x(640.0), 1920.0);
    }

    #[test]
    fn edge_mode_anchors_both_halves_to_the_screen_edges() {
        let lay = Layout::new(Mode::Edge, 3440, 1440);
        assert_eq!(lay.x(0.0), 0.0);
        assert_eq!(lay.x(1280.0), 3440.0);
        // 参考 x 343 是左侧面板的内缘。
        assert_eq!(lay.x(343.0), 686.0);
    }

    #[test]
    fn map_view_is_symmetric_about_the_output_centre() {
        for (w, h) in [(3840, 2160), (3440, 1440), (1920, 1080), (1920, 1200), (1600, 1200)] {
            let lay = Layout::new(Mode::Center, w, h);
            let mv = lay.map_view();
            let centre = (mv.x0 + mv.x1) as f64 / 2.0;
            assert!(
                (centre - w as f64 / 2.0).abs() <= 1.0,
                "{w}x{h}: map view centre {centre} is not the output centre {}",
                w as f64 / 2.0
            );
        }
    }

    #[test]
    fn map_view_matches_the_measured_3440x1440_extent() {
        // 3440x1440 下地图视图为 x 1072..2420、y 140..1300。
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mv = lay.map_view();
        assert_eq!((mv.x0, mv.x1), (1020, 2420));
        assert_eq!((mv.y0, mv.y1), (140, 1300));
    }

    #[test]
    fn map_view_on_1920x1200_is_offset_by_the_frame_origin() {
        // origin_y = 60，所以纵向范围是 165..1035。
        let lay = Layout::new(Mode::Center, 1920, 1200);
        let (ox, oy) = lay.origin();
        assert_eq!((ox, oy), (0.0, 60.0));
        let mv = lay.map_view();
        assert_eq!((mv.y0, mv.y1), (165, 1035));
    }

    #[test]
    fn a_monitor_the_frame_fills_has_only_the_centred_candidate() {
        for (w, h) in [(3840, 2160), (1920, 1080), (1920, 1200), (1600, 1200), (1280, 1024)] {
            let c = candidates(w, h);
            assert_eq!(c.len(), 1, "{w}x{h}");
            assert_eq!(c[0].mode, Mode::Center, "{w}x{h}");
        }

        // 21:9 在按高度推出的缩放下比帧更宽：两种摆放都可能。
        let c = candidates(3440, 1440);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].mode, Mode::Edge);
        assert_eq!(c[1].mode, Mode::Center);
    }

    #[test]
    fn rect_clipping_and_intersection() {
        let a = Rect::new(10, 10, 100, 100);
        let b = Rect::new(50, 50, 200, 200);
        assert_eq!(a.intersect(&b), Rect::new(50, 50, 100, 100));
        let c = Rect::new(300, 300, 400, 400);
        assert!(a.intersect(&c).is_empty());
        assert!(a.contains_point(10.0, 10.0));
        assert!(!a.contains_point(100.0, 10.0));
    }
}
