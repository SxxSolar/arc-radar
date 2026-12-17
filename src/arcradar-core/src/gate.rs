//! 游戏的地图是否打开？对 HUD 图例做两项像素测试，无需任何配置。
//!
//! 国服客户端在对局中没有地图标签栏，图例里也没有玩家图标行，所以原型的三个判据在
//! 那里永远不成立。
//! 国服客户端无论在大厅还是对局中都会显示的是一块图例面板：深色面板上的一行白色标题，
//! 加一列等间距的筛选图标。
//! 两者从同一块裁剪区域读取，所以空闲探测无需截取整屏就能判定这道门。

use opencv::core::{Mat, Rect as CvRect};
use opencv::prelude::*;

use crate::layout::{Layout, Rect};

/// 两项判据都在其中测量的裁剪区域，参考像素。
pub const CROP: [f64; 4] = [1000.0, 60.0, 1180.0, 560.0];
/// 图例标题带，参考像素。
pub const TITLE_RECT: [f64; 4] = [1008.0, 84.0, 1180.0, 116.0];
/// 图例图标列，参考像素。故意取窄：
/// 宽条带会把图例的文字行读成图标行。
pub const ICON_X0: f64 = 1018.0;
pub const ICON_X1: f64 = 1028.0;
pub const ICON_Y0: f64 = 118.0;
pub const ICON_Y1: f64 = 560.0;

/// 标题：亮像素（最小通道 >= 此值）计入面积。
pub const TITLE_BRIGHT: u8 = 170;
/// 标题：亮面积下限，参考像素平方。地图帧上实测为 128-718。
pub const TITLE_MIN_AREA: f64 = 60.0;
/// 标题：带内暗像素（最大通道 < `DARK`）的占比。地图帧上实测 0.85-0.93；在两帧亮度
/// 足以通过面积判据的非地图帧上为 0.06-0.19。
pub const TITLE_MIN_DARK: f64 = 0.6;
pub const DARK: u8 = 60;

/// 图标行：列中某一行只要有像素达到此最大通道值，就算点亮。
pub const ROW_BRIGHT: u8 = 120;
/// 图标行：仍算作一行的最长点亮连续段，参考像素。
pub const ROW_MAX_LEN: f64 = 30.0;
/// 图标行：一个规则序列至少需要这么多行。
pub const ROWS_MIN: usize = 6;
/// 图标行：两个行中心之间的间隔落在此范围内算序列的一步，
/// 参考像素。
pub const PITCH_MIN: f64 = 19.5;
pub const PITCH_MAX: f64 = 23.0;
/// 合并被拆成两段的一行时假定的行距，参考像素。
pub const PITCH_GUESS: f64 = 21.0;
/// 两段的中心距离小于行距的这个比例时，算同一行。
pub const MERGE_FRACTION: f64 = 0.5;

/// 判定地图已关闭前需要连续失败多少次：
/// 打开时 30 Hz 约 0.07 秒，空闲时 5 Hz 约 0.4 秒。
pub const MISSES_TO_CLOSE: u32 = 2;

/// 这道门所依据的两项测量值，供诊断用。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Evidence {
    /// 图例标题带的亮面积，参考像素平方。
    pub title_area: f64,
    /// 标题带中暗像素的占比。
    pub title_dark: f64,
    /// 等间距图标行的最长连续段。
    pub rows: usize,
}

impl Evidence {
    /// 两项判据都成立。
    pub fn open(&self) -> bool {
        self.title_area >= TITLE_MIN_AREA
            && self.title_dark >= TITLE_MIN_DARK
            && self.rows >= ROWS_MIN
    }
}

/// 空闲探测为一个布局要读取的屏幕矩形。
pub fn crop_rect(lay: &Layout) -> Rect {
    lay.rect(CROP)
}

/// 覆盖 `width` x `height` 输出下每个候选布局裁剪区域的屏幕矩形。探测读它一次，
/// 再在各候选自己的那一部分上分别判定。
pub fn crop_union(layouts: &[Layout]) -> Option<Rect> {
    union_of(layouts, crop_rect)
}

/// 只含标题带的同一区域：两段式空闲探测的第一段读取。
pub fn title_union(layouts: &[Layout]) -> Option<Rect> {
    union_of(layouts, title_rect)
}

/// 只含图标列的同一区域：两段式空闲探测的第二段读取。
pub fn icon_union(layouts: &[Layout]) -> Option<Rect> {
    union_of(layouts, icon_rect)
}

fn union_of(layouts: &[Layout], rect: impl Fn(&Layout) -> Rect) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    for lay in layouts {
        let r = rect(lay);
        out = Some(match out {
            None => r,
            Some(o) => Rect::new(o.x0.min(r.x0), o.y0.min(r.y0), o.x1.max(r.x1), o.y1.max(r.y1)),
        });
    }
    out
}

/// 在 `lay` 下测量 `frame` 上的这道门。
///
/// `frame` 可以只覆盖输出的一部分：`origin` 是它左上角像素的屏幕位置。空闲探测传的是
/// 图例裁剪区域；地图已打开的路径传的是整个输出。
pub fn evidence(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<Evidence> {
    let bottom = origin.1 + frame.rows();
    let runs = crate::panels::icon_runs(frame, origin, lay, bottom)?;
    evidence_with_rows(frame, origin, lay, &runs)
}

/// 图标列的点亮连续段已经算好时的同一测量，这样引擎只需扫一次图标列，并把结果共享给
/// 面板检测。
pub fn evidence_with_rows(
    frame: &Mat,
    origin: (i32, i32),
    lay: &Layout,
    runs: &[crate::panels::IconRun],
) -> opencv::Result<Evidence> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let title = lay.rect(TITLE_RECT).clipped(&bounds);
    let (area, dark) = if title.is_empty() {
        (0.0, 0.0)
    } else {
        band_stats(frame, origin, &title, lay.scale)?
    };
    Ok(Evidence {
        title_area: area,
        title_dark: dark,
        rows: crate::panels::regular_rows(runs, lay.scale),
    })
}

/// 图例标题带的屏幕矩形：空闲探测最先读取的部分。
///
/// 3440x1440 下标题带有 22 000 个像素，单靠它就能排除所有非地图帧，
/// 所以空闲路径只读它，只有它通过时才去看图标列：
/// 整块裁剪区域的像素数是它的十六倍，
/// 而游戏运行时桌面每一帧都在变。
pub fn title_rect(lay: &Layout) -> Rect {
    lay.rect(TITLE_RECT)
}

/// 图标列的屏幕矩形：标题带通过后空闲探测读取的部分。
pub fn icon_rect(lay: &Layout) -> Rect {
    lay.rect([ICON_X0, ICON_Y0, ICON_X1, ICON_Y1])
}

/// 局部帧的标题带是否成立？`frame` 必须覆盖 `title_rect(lay)`；它的左上角像素在屏幕
/// 位置 `origin`。
pub fn title_holds(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<bool> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let title = lay.rect(TITLE_RECT).clipped(&bounds);
    if title.is_empty() {
        return Ok(false);
    }
    let (area, dark) = band_stats(frame, origin, &title, lay.scale)?;
    Ok(area >= TITLE_MIN_AREA && dark >= TITLE_MIN_DARK)
}

/// 局部帧里有多少个等间距图标行。`frame` 必须覆盖 `icon_rect(lay)`。
pub fn icon_rows(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<usize> {
    let bottom = origin.1 + frame.rows();
    Ok(crate::panels::regular_rows(&crate::panels::icon_runs(frame, origin, lay, bottom)?, lay.scale))
}

/// 地图图例是否就在 `lay` 所说的位置？
pub fn ui_present(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<bool> {
    Ok(evidence(frame, origin, lay)?.open())
}

/// 一块屏幕矩形的亮面积（参考像素平方，最小通道 >= `TITLE_BRIGHT`）与暗像素占比
/// （最大通道 < `DARK`）。
pub(crate) fn band_stats(frame: &Mat, origin: (i32, i32), r: &Rect, scale: f64) -> opencv::Result<(f64, f64)> {
    let roi = crate::frame::bgr(frame, CvRect::new(r.x0 - origin.0, r.y0 - origin.1, r.width(), r.height()))?;
    let mut hist = [0u32; 256];
    let mut dark = 0usize;
    let mut total = 0usize;
    for y in 0..roi.rows() {
        let row = roi.at_row::<opencv::core::Vec3b>(y)?;
        for p in row {
            hist[p[0].min(p[1]).min(p[2]) as usize] += 1;
            total += 1;
            if p[0].max(p[1]).max(p[2]) < DARK {
                dark += 1;
            }
        }
    }
    if total == 0 {
        return Ok((0.0, 0.0));
    }
    let bright: usize = hist[TITLE_BRIGHT as usize..].iter().map(|n| *n as usize).sum();
    Ok((bright as f64 / (scale * scale), dark as f64 / total as f64))
}

/// 跟踪连续失败次数，这样只有连续 `MISSES_TO_CLOSE` 次失败后才判定地图已关闭。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    misses: u32,
    open: bool,
}

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn misses(&self) -> u32 {
        self.misses
    }

    /// 送入一帧的判定结果；返回送入后的状态。
    pub fn update(&mut self, present: bool) -> bool {
        if present {
            self.misses = 0;
            self.open = true;
        } else if self.open {
            self.misses += 1;
            if self.misses >= MISSES_TO_CLOSE {
                self.open = false;
                self.misses = 0;
            }
        }
        self.open
    }

    /// 忘掉一切；分辨率或显示器变化时使用。
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Mode;

    fn blank(w: i32, h: i32) -> Mat {
        Mat::new_rows_cols_with_default(h, w, opencv::core::CV_8UC3, opencv::core::Scalar::all(0.0)).unwrap()
    }

    fn fill(frame: &mut Mat, r: &Rect, bgr: [u8; 3]) {
        let cv = CvRect::new(r.x0, r.y0, r.width(), r.height());
        let mut roi = Mat::roi_mut(frame, cv).unwrap();
        let s = opencv::core::Scalar::new(bgr[0] as f64, bgr[1] as f64, bgr[2] as f64, 0.0);
        roi.set_to(&s, &opencv::core::no_array()).unwrap();
    }

    /// 一块这道门接受的图例：白色标题文字，八个等间距图标行。
    fn legend(frame: &mut Mat, lay: &Layout) {
        fill(frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
        for i in 0..8 {
            let top = 124.0 + i as f64 * 21.0;
            fill(frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
        }
    }

    #[test]
    fn a_blank_frame_is_not_a_map() {
        let frame = blank(3840, 2160);
        let lay = Layout::new(Mode::Center, 3840, 2160);
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert_eq!(ev.title_area, 0.0);
        assert_eq!(ev.rows, 0);
        assert!(!ev.open());
        assert!(!ui_present(&frame, (0, 0), &lay).unwrap());
    }

    #[test]
    fn a_title_and_eight_icon_rows_open_the_gate() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        legend(&mut frame, &lay);
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert!(ev.title_area >= TITLE_MIN_AREA, "{ev:?}");
        assert!(ev.title_dark >= TITLE_MIN_DARK, "{ev:?}");
        assert_eq!(ev.rows, 8, "{ev:?}");
        assert!(ev.open(), "{ev:?}");
    }

    #[test]
    fn bright_scenery_without_icon_rows_is_not_a_map() {
        // 标题带很亮的两帧非地图帧：
        // 明亮且有纹理的画面，没有等间距的图标列。
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        fill(&mut frame, &lay.rect(TITLE_RECT), [235, 235, 235]);
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert!(ev.title_area > TITLE_MIN_AREA, "{ev:?}");
        assert!(ev.title_dark < TITLE_MIN_DARK, "{ev:?}");
        assert!(ev.rows < ROWS_MIN, "{ev:?}");
        assert!(!ev.open(), "{ev:?}");
    }

    #[test]
    fn a_title_on_a_bright_background_is_not_a_map() {
        // 明亮场景上的文字：面积判据成立，暗像素判据不成立。
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        fill(&mut frame, &lay.rect(TITLE_RECT), [150, 150, 150]);
        fill(&mut frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
        for i in 0..8 {
            let top = 124.0 + i as f64 * 21.0;
            fill(&mut frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
        }
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert!(ev.title_area >= TITLE_MIN_AREA, "{ev:?}");
        assert!(ev.title_dark < TITLE_MIN_DARK, "{ev:?}");
        assert!(!ev.open(), "{ev:?}");
    }

    #[test]
    fn too_few_icon_rows_do_not_open_the_gate() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        fill(&mut frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
        for i in 0..3 {
            let top = 124.0 + i as f64 * 21.0;
            fill(&mut frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
        }
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert_eq!(ev.rows, 3, "{ev:?}");
        assert!(!ev.open(), "{ev:?}");
    }

    #[test]
    fn unevenly_spaced_rows_do_not_form_a_sequence() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        fill(&mut frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
        // 八行，但每个间隔都远在行距范围之外。
        for i in 0..8 {
            let top = 124.0 + i as f64 * 31.0;
            fill(&mut frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
        }
        let ev = evidence(&frame, (0, 0), &lay).unwrap();
        assert_eq!(ev.rows, 1, "{ev:?}");
        assert!(!ev.open(), "{ev:?}");
    }

    #[test]
    fn the_gate_reads_a_partial_frame_at_its_screen_origin() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        legend(&mut frame, &lay);
        let crop = crop_rect(&lay);
        let part = Mat::roi(&frame, CvRect::new(crop.x0, crop.y0, crop.width(), crop.height()))
            .unwrap()
            .clone_pointee();
        let whole = evidence(&frame, (0, 0), &lay).unwrap();
        let part_ev = evidence(&part, (crop.x0, crop.y0), &lay).unwrap();
        assert_eq!(whole, part_ev, "the crop must give the same verdict as the whole frame");
    }

    #[test]
    fn the_two_stage_probe_gives_the_one_shot_verdict() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        for rows in [8usize, 3] {
            let mut frame = blank(3440, 1440);
            fill(&mut frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
            for i in 0..rows {
                let top = 124.0 + i as f64 * 21.0;
                fill(&mut frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
            }
            let whole = evidence(&frame, (0, 0), &lay).unwrap();
            let t = title_rect(&lay);
            let title = Mat::roi(&frame, CvRect::new(t.x0, t.y0, t.width(), t.height()))
                .unwrap()
                .clone_pointee();
            let c = icon_rect(&lay);
            let icons = Mat::roi(&frame, CvRect::new(c.x0, c.y0, c.width(), c.height()))
                .unwrap()
                .clone_pointee();
            let staged = title_holds(&title, (t.x0, t.y0), &lay).unwrap()
                && icon_rows(&icons, (c.x0, c.y0), &lay).unwrap() >= ROWS_MIN;
            assert_eq!(staged, whole.open(), "rows {rows}: {whole:?}");
        }
    }

    #[test]
    fn a_partial_frame_without_the_title_band_does_not_hold() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = blank(3440, 1440);
        fill(&mut frame, &lay.rect([1012.0, 96.0, 1100.0, 110.0]), [255, 255, 255]);
        let c = icon_rect(&lay);
        let icons = Mat::roi(&frame, CvRect::new(c.x0, c.y0, c.width(), c.height()))
            .unwrap()
            .clone_pointee();
        assert!(!title_holds(&icons, (c.x0, c.y0), &lay).unwrap());
    }

    #[test]
    fn the_staged_rects_lie_inside_the_crop() {
        let cands = crate::layout::candidates(3440, 1440);
        let crop = crop_union(&cands).unwrap();
        for lay in &cands {
            for r in [title_rect(lay), icon_rect(lay)] {
                assert_eq!(r.clipped(&crop), r, "{r:?} leaves the crop {crop:?}");
            }
        }
        assert!(title_union(&[]).is_none());
        assert!(icon_union(&[]).is_none());
    }

    #[test]
    fn the_crop_union_covers_both_layouts() {
        let cands = crate::layout::candidates(3440, 1440);
        assert_eq!(cands.len(), 2);
        let u = crop_union(&cands).unwrap();
        for lay in &cands {
            let r = crop_rect(lay);
            assert!(u.x0 <= r.x0 && u.y0 <= r.y0 && u.x1 >= r.x1 && u.y1 >= r.y1, "{u:?} misses {r:?}");
        }
        assert!(crop_union(&[]).is_none());
    }

    #[test]
    fn closing_needs_two_consecutive_failures() {
        let mut gate = Gate::new();
        assert!(!gate.is_open());
        assert!(gate.update(true));
        assert!(gate.is_open());
        // 失败一次仍保持打开。
        assert!(gate.update(false));
        assert_eq!(gate.misses(), 1);
        // 第二次失败后关闭。
        assert!(!gate.update(false));
        assert!(!gate.is_open());
    }

    #[test]
    fn a_hit_between_failures_resets_the_count() {
        let mut gate = Gate::new();
        gate.update(true);
        gate.update(false);
        assert_eq!(gate.misses(), 1);
        gate.update(true);
        assert_eq!(gate.misses(), 0);
        gate.update(false);
        assert!(gate.is_open(), "one failure after a hit must not close the gate");
    }

    #[test]
    fn a_closed_gate_stays_closed_on_failures() {
        let mut gate = Gate::new();
        for _ in 0..5 {
            assert!(!gate.update(false));
        }
        assert!(!gate.is_open());
    }

    #[test]
    fn reset_forgets_everything() {
        let mut gate = Gate::new();
        gate.update(true);
        gate.reset();
        assert!(!gate.is_open());
        assert_eq!(gate.misses(), 0);
    }
}
