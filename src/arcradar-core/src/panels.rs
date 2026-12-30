//! 面板范围与地图窗口，每帧检测一次。
//!
//! 这里没有任何一个矩形是配置出来的。图例的图标列给出行距和纵向范围；图例的左边缘来自该列
//! 旁边的深色留白；任务面板来自其「任务」标题后面的深色列段；地图窗口则是四周平坦深色边距
//! 之外剩下的区域。
//!
//! `frame` 可能只覆盖输出的一部分：`origin` 是它左上角像素的屏幕位置。空闲探测传入的是图例
//! 大小的裁剪区；地图打开后的路径传入整个输出。

use opencv::core::{Mat, Rect as CvRect};
use opencv::imgproc::{INTER_AREA, resize};
use opencv::prelude::*;

use crate::layout::{Layout, Rect};

/// 叠加层在这一帧上画了什么。它自己的界面不是游戏的界面，所以地图窗口扫描不把它算进测量
/// 范围：画在边距里的工具栏仍然是边距，从地图里伸到边距上的徽标也不会把地图边缘往外拉。
#[derive(Clone, Copy, Default)]
pub struct Own<'a> {
    /// 面板、提示框和工具栏。
    pub filled: &'a [Rect],
    /// 点位的包围盒。
    pub sprites: &'a [Rect],
}

impl<'a> Own<'a> {
    fn rects(&self) -> impl Iterator<Item = &'a Rect> {
        self.filled.iter().chain(self.sprites)
    }
}

/// 图例内部的图标列，单位为参考像素。故意取得窄：更宽的带子会把图例的文字行读成图标行，
/// 把测得的下边界往下推。
pub const ICON_X0: f64 = 1018.0;
pub const ICON_X1: f64 = 1028.0;
pub const ICON_Y0: f64 = 118.0;
pub const ICON_Y1: f64 = 560.0;
/// 图标行的亮度阈值（取最大通道）。
pub const ROW_BRIGHT: u8 = 120;
/// 仍算作一行的最长亮段，单位为参考像素。
pub const ROW_MAX_LEN: f64 = 30.0;
/// 两个亮段中心相距小于行距的这个比例时算作同一行。
pub const MERGE_FRACTION: f64 = 0.5;
/// 合并时假定的行距，单位为参考像素。
pub const PITCH_GUESS: f64 = 21.0;
/// 间隔超过行距中位数的这个倍数时，行到此为止。
///
/// 取 2.4 而不是 2.2：蓝门的实机帧（2026-12-13）里，图例开头有一个事件行（「收获季节」），
/// 位于第一个类别行上方 2.22 个行距处，2.2 的上限会让链条止于那一行——掩膜于是只盖住一行，
/// 另外十二行上则直接画了点位。回归集里下一个最接近的间隔是 dam 图例下方 2.43 个行距处的
/// 地图自身 POI 行，这个上限仍然把它排除在外。
pub const GAP_LIMIT: f64 = 2.4;
/// 图例旁的留白，单位为参考像素：左边缘就在这片留白不再深色的地方。
pub const PAD_X0: f64 = 1000.0;
pub const PAD_X1: f64 = 1018.0;
/// 深色占比低于此值的留白列不再算面板。
pub const PAD_MIN_DARK: f64 = 0.7;
/// 图例掩膜在首行上方与末行下方的留白，单位为参考像素。
pub const LEGEND_PAD_Y: f64 = 12.0;

/// 任务标题（「任务」），单位为参考像素。
pub const TASK_HEADER: [f64; 4] = [44.0, 92.0, 120.0, 124.0];
/// 任务面板可能占据的列范围，单位为参考像素。
pub const TASK_X0: f64 = 20.0;
pub const TASK_X1: f64 = 420.0;
pub const TASK_Y0: f64 = 118.0;
pub const TASK_Y1: f64 = 560.0;
/// 一列中深色部分（最大通道 < `DARK`）达到这个占比时算作面板。
pub const TASK_MIN_DARK: f64 = 0.7;
/// 相距小于此值的列段算作同一个面板，单位为参考像素。
pub const TASK_MERGE: f64 = 8.0;
/// 算作任务面板的最窄列段，单位为参考像素。
pub const TASK_MIN_WIDTH: f64 = 120.0;
/// 任务标题：亮色面积下限，单位为参考像素的平方。实测 123-128。
pub const TASK_HEADER_MIN_AREA: f64 = 40.0;
/// 任务标题：这条带子必须大部分是面板的深色。
pub const TASK_HEADER_MIN_DARK: f64 = 0.6;
/// 地图打开期间多久重新测量一次地图窗口，单位为秒。窗口是不会随地图移动的界面几何；慢速的
/// 心跳能捕捉到布局变化，又不必每帧都付出整帧扫描的代价。
pub const WINDOW_PERIOD_S: f64 = 2.0;
pub const DARK: u8 = 60;

/// 地图窗口：一个像素的最大通道低于 `FLAT_DARK`、且与它右侧和下方邻居的差值小于 `FLAT_GRAD`
/// 时，它是「平坦深色」。
pub const FLAT_DARK: u8 = 60;
pub const FLAT_GRAD: u8 = 6;
/// 平坦深色像素占比超过此值的行或列属于边距。
pub const FLAT_SHARE: f64 = 0.8;
/// 窄于此值的边距不算边距，单位为参考像素。
pub const MARGIN_MIN: f64 = 20.0;
/// 测量列占比与行占比所用的带子，单位为参考像素。
pub const WIN_COL_Y0: f64 = 120.0;
pub const WIN_COL_Y1: f64 = 600.0;
pub const WIN_ROW_X0: f64 = 360.0;
pub const WIN_ROW_X1: f64 = 990.0;
/// 上下边缘在全分辨率帧上细化：从粗边缘数起，`WIN_ROW_X0..X1` 范围内的平均绝对纵向梯度
/// 连续 `TEX_RUN` 个参考像素保持在 `TEX_GRAD` 或以上的第一行。
pub const TEX_GRAD: f64 = 4.0;
pub const TEX_RUN: f64 = 20.0;
/// 地图面板自身的上下边框线，单位为参考像素。画面每一帧上实测为 148 和 1290（即 74.0 和
/// 645.0 个参考像素），PS5 上为 223 和 1935。先验值只说明到哪里去找这条线；线本身必须在
/// 画面上。
pub const PANEL_TOP: f64 = 74.0;
pub const PANEL_BOTTOM: f64 = 645.0;
/// 一条线离这些位置多远仍算边框，单位为参考像素。
pub const BORDER_SLACK: f64 = 10.0;
/// 边框线：这一行对的平均绝对纵向梯度，以及它必须达到其外侧 `BORDER_OUTER` 个参考像素内最大
/// 梯度的多少倍。回归集上实测线处为 8.2–63.3，外侧为 0.1–4.9。
pub const BORDER_GRAD: f64 = 6.0;
pub const BORDER_RATIO: f64 = 3.0;
pub const BORDER_OUTER: f64 = 8.0;
/// 一行对必须在带子的多大占比上可测量，它的梯度才算数。
pub const BORDER_MEASURED: f64 = 0.5;

/// 图标列上的一个亮段，单位为屏幕像素（首尾两行都包含）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconRun {
    pub top: i32,
    pub bottom: i32,
}

impl IconRun {
    pub fn centre(&self) -> f64 {
        (self.top + self.bottom) as f64 / 2.0
    }
}

/// 在一帧上测得的图例。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Legend {
    /// 第一个图标行的顶部，单位为屏幕像素。
    pub top: i32,
    /// 最后一个图标行的底部，单位为屏幕像素（不含该行）。
    pub bottom: i32,
    /// 行距中位数，单位为参考像素。
    pub pitch: f64,
    /// 找到的行数。不是稳定的量；仅用于诊断输出。
    pub rows: usize,
    /// 图例面板的左边缘，单位为屏幕像素。
    pub left: i32,
}

/// 一帧上检测到的面板范围。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panels {
    pub legend: Option<Legend>,
    /// 任务面板，单位为屏幕像素。
    pub task: Option<Rect>,
    /// 地图图像可见的区域，单位为屏幕像素。
    pub window: Rect,
}

impl Panels {
    /// 要从特征匹配、光流、箭头搜索和点位绘制中掩掉的矩形。叠加层自己的面板由调用方根据
    /// `self-capture` 报告补上。
    pub fn masks(&self, scale: f64) -> Vec<Rect> {
        let mut out = Vec::new();
        if let Some(l) = &self.legend {
            out.push(l.mask(&self.window, crate::layout::ref_px(LEGEND_PAD_Y, scale)));
        }
        if let Some(t) = &self.task {
            out.push(*t);
        }
        out
    }
}

/// 屏幕上读取图例像素、不得被遮盖的矩形：地图判定器测量的标题带、它数行用的图标列，以及
/// 沿其寻找图例左边缘的那条留白。
///
/// 叠加层画在下一帧截取自的同一块屏幕上。落在标题带里的点位会让判定器看到一条更亮、更不
/// 深的带子，落在图标列里的会多出一行或弄断一行，所以精灵会碰到其中任何一处点位都不绘制。
///
/// 这不是实测出来的效应：在夹具屏幕上，叠加层隐藏时判定器 18 秒内失锁 16 次，而当夹具不再
/// 用第二次位块传输绘制图例后这些失锁就消失了。禁绘区是依据判定器的读取方式采取的预防
/// 措施，不是对那次运行的修复。
pub fn keepout(lay: &Layout) -> Vec<Rect> {
    vec![
        lay.rect([PAD_X0, crate::gate::TITLE_RECT[1], crate::gate::TITLE_RECT[2], crate::gate::TITLE_RECT[3]]),
        lay.rect([PAD_X0, ICON_Y0, ICON_X1, ICON_Y1]),
    ]
}

impl Legend {
    /// 图例掩膜：从图例左边缘到窗口右边缘，从第一个图标行上方 12 个参考像素到最后一行下方
    /// 12 个参考像素，并裁剪到窗口内。
    pub fn mask(&self, window: &Rect, pad: i32) -> Rect {
        Rect::new(self.left, self.top - pad, window.x1, self.bottom + pad).clipped(window)
    }
}

/// 原型里写死的面板矩形，单位为参考像素（`config.py` 的 `occluders`）。
///
/// 这是 `initial-lock` 的回归入口：内点数取决于确切的数值（右边缘 +8 个界面像素 → 517，
/// 四边都 ±8 → 517），所以内点数只针对这些矩形断言，从不针对逐帧检测出的范围。运行时入口
/// 是 [`detect`]；两者是故意分开的。
pub const PROTOTYPE_OCCLUDERS: [[f64; 4]; 2] = [[38.0, 85.0, 343.0, 640.0], [1005.0, 85.0, 1250.0, 470.0]];

/// 回归入口：原型的固定面板矩形，单位为屏幕像素。
pub fn prototype_masks(lay: &Layout) -> Vec<Rect> {
    PROTOTYPE_OCCLUDERS.iter().map(|r| lay.rect(*r)).collect()
}

/// 逐帧检测器，带有静态部分所需的缓存。
///
/// 地图窗口和任务面板是静态的界面几何：每帧都从头重算要花掉几毫秒，而结果并不会变。检测器
/// 每帧扫描便宜的部分，只有当便宜部分的输入动了，才重算昂贵的部分。
#[derive(Debug, Default)]
pub struct Detector {
    /// 下面这些缓存所属的布局。
    key: Option<(i32, i32, crate::layout::Mode)>,
    window: Option<Rect>,
    window_at: f64,
    task: Option<Option<Rect>>,
}

impl Detector {
    pub fn new() -> Self {
        Self::default()
    }

    /// 地图窗口：布局变化时、还没有窗口时，或按调用方的时钟上一次测量已早于 `WINDOW_PERIOD_S`
    /// 时重新测量。
    ///
    /// `own` 是叠加层在这一帧上画了什么：它自己的界面不是游戏的界面。
    pub fn window(
        &mut self,
        frame: &Mat,
        origin: (i32, i32),
        lay: &Layout,
        now: f64,
        own: Own<'_>,
    ) -> opencv::Result<Rect> {
        let key = (lay.width, lay.height, lay.mode);
        if self.key != Some(key) {
            self.key = Some(key);
            self.window = None;
            self.task = None;
        }
        let stale = self.window.is_none() || now - self.window_at >= WINDOW_PERIOD_S || now < self.window_at;
        if stale {
            self.window = Some(map_window(frame, origin, lay, own)?);
            self.window_at = now;
            self.task = None;
        }
        Ok(self.window.expect("window computed above"))
    }

    /// 在 `frame` 上检测图例、任务面板和地图窗口；`now` 是调用方以秒为单位的时钟，`own` 是
    /// 叠加层在这一帧上画了什么。
    pub fn detect(
        &mut self,
        frame: &Mat,
        origin: (i32, i32),
        lay: &Layout,
        now: f64,
        own: Own<'_>,
    ) -> opencv::Result<Panels> {
        let bottom = origin.1 + frame.rows();
        let runs = icon_runs(frame, origin, lay, bottom)?;
        self.detect_with_rows(frame, origin, lay, &runs, now, own)
    }

    /// 同样的检测，但图标列的亮段已经算好。
    pub fn detect_with_rows(
        &mut self,
        frame: &Mat,
        origin: (i32, i32),
        lay: &Layout,
        runs: &[IconRun],
        now: f64,
        own: Own<'_>,
    ) -> opencv::Result<Panels> {
        let window = self.window(frame, origin, lay, now, own)?;
        let legend = legend_from_runs(frame, origin, lay, &window, runs)?;
        let task = match task_header_present(frame, origin, lay)? {
            false => None,
            true => match self.task {
                Some(t) => t,
                None => {
                    let t = detect_task(frame, origin, lay, &window)?;
                    self.task = Some(t);
                    t
                }
            },
        };
        Ok(Panels {
            legend,
            task,
            window,
        })
    }
}

/// 不带缓存的检测；回归测试用它，这样每次调用都是一次冷测量。
pub fn detect(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<Panels> {
    detect_with(frame, origin, lay, Own::default())
}

/// 在叠加层画过的帧上执行 [`detect`]。
pub fn detect_with(frame: &Mat, origin: (i32, i32), lay: &Layout, own: Own<'_>) -> opencv::Result<Panels> {
    Detector::new().detect(frame, origin, lay, f64::INFINITY, own)
}

/// 图标列在参考坐标 y `ICON_Y0` 与 `min(y1, y_limit)` 之间的亮段。
pub fn icon_runs(frame: &Mat, origin: (i32, i32), lay: &Layout, y_limit: i32) -> opencv::Result<Vec<IconRun>> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let col = lay.rect([ICON_X0, ICON_Y0, ICON_X1, ICON_Y1]);
    let col = Rect::new(col.x0, col.y0, col.x1, col.y1.min(y_limit)).clipped(&bounds);
    if col.is_empty() {
        return Ok(Vec::new());
    }
    let roi = crate::frame::bgr(frame, CvRect::new(col.x0 - origin.0, col.y0 - origin.1, col.width(), col.height()))?;
    let mut lit = Vec::with_capacity(roi.rows() as usize);
    for y in 0..roi.rows() {
        let row = roi.at_row::<opencv::core::Vec3b>(y)?;
        lit.push(row.iter().any(|p| p[0].max(p[1]).max(p[2]) >= ROW_BRIGHT));
    }
    let max_len = lay.len(ROW_MAX_LEN).max(1);
    let mut out = Vec::new();
    let mut start: Option<i32> = None;
    for (i, &v) in lit.iter().enumerate() {
        let i = i as i32;
        match (v, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if i - s <= max_len {
                    out.push(IconRun {
                        top: col.y0 + s,
                        bottom: col.y0 + i - 1,
                    });
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if lit.len() as i32 - s <= max_len {
            out.push(IconRun {
                top: col.y0 + s,
                bottom: col.y0 + lit.len() as i32 - 1,
            });
        }
    }
    Ok(out)
}

/// 合并相距不到半个行距的亮段，返回间隔全部落在 `[PITCH_MIN, PITCH_MAX]` 个参考像素内的最长
/// 序列。其长度是判定器断言的对象；行距由 [`legend_rows`] 给出。
pub fn regular_rows(runs: &[IconRun], scale: f64) -> usize {
    let merged = merge_runs(runs, scale);
    let gaps: Vec<f64> = merged.windows(2).map(|w| (w[1].centre() - w[0].centre()) / scale).collect();
    let mut best = if merged.is_empty() { 0 } else { 1 };
    let mut cur = 1;
    for g in gaps {
        if (crate::gate::PITCH_MIN..=crate::gate::PITCH_MAX).contains(&g) {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 1;
        }
    }
    best
}

fn merge_runs(runs: &[IconRun], scale: f64) -> Vec<IconRun> {
    let mut out: Vec<IconRun> = Vec::new();
    let limit = MERGE_FRACTION * PITCH_GUESS * scale;
    for r in runs {
        match out.last_mut() {
            Some(last) if r.centre() - last.centre() < limit => {
                last.top = last.top.min(r.top);
                last.bottom = last.bottom.max(r.bottom);
            }
            _ => out.push(*r),
        }
    }
    out
}

/// 图例的行：合并后的亮段、行距中位数，以及一直延续到某个间隔超过行距的 `GAP_LIMIT` 倍
/// 为止的那一段。
fn legend_rows(runs: &[IconRun], scale: f64) -> Option<(i32, i32, f64, usize)> {
    let merged = merge_runs(runs, scale);
    if merged.is_empty() {
        return None;
    }
    let gaps: Vec<f64> = merged.windows(2).map(|w| (w[1].centre() - w[0].centre()) / scale).collect();
    let pitch = median(&gaps);
    let mut keep = 1;
    if pitch > 0.0 {
        for g in &gaps {
            if *g > GAP_LIMIT * pitch {
                break;
            }
            keep += 1;
        }
    }
    Some((merged[0].top, merged[keep - 1].bottom + 1, pitch, keep))
}

fn legend_from_runs(
    frame: &Mat,
    origin: (i32, i32),
    lay: &Layout,
    _window: &Rect,
    runs: &[IconRun],
) -> opencv::Result<Option<Legend>> {
    let Some((top, bottom, pitch, rows)) = legend_rows(runs, lay.scale) else {
        return Ok(None);
    };
    // 左边缘：从图标列出发，在各行自己的 y 范围内向左走，直到留白列不再深色。各行带有图标和
    // 文字，所以只检查留白带。
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let pad = lay.rect([PAD_X0, 0.0, PAD_X1, 0.0]);
    let x0 = pad.x0.max(bounds.x0);
    let x1 = pad.x1.min(bounds.x1);
    let y0 = top.max(bounds.y0);
    let y1 = bottom.min(bounds.y1);
    let mut left = lay.rect([ICON_X0, 0.0, ICON_X1, 0.0]).x0;
    if x1 > x0 && y1 > y0 {
        let roi = crate::frame::bgr(frame, CvRect::new(x0 - origin.0, y0 - origin.1, x1 - x0, y1 - y0))?;
        let mut dark = vec![0usize; roi.cols() as usize];
        for y in 0..roi.rows() {
            let row = roi.at_row::<opencv::core::Vec3b>(y)?;
            for (x, p) in row.iter().enumerate() {
                if p[0].max(p[1]).max(p[2]) < DARK {
                    dark[x] += 1;
                }
            }
        }
        let need = (roi.rows() as f64 * PAD_MIN_DARK) as usize;
        let mut x = x1 - 1;
        while x >= x0 && dark[(x - x0) as usize] >= need {
            left = x;
            x -= 1;
        }
    }
    Ok(Some(Legend {
        top,
        bottom,
        pitch,
        rows,
        left,
    }))
}

/// 「任务」标题在不在？没有它的一列暗色像素不算任务面板。
fn task_header_present(frame: &Mat, origin: (i32, i32), lay: &Layout) -> opencv::Result<bool> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let header = lay.rect(TASK_HEADER).clipped(&bounds);
    if header.is_empty() {
        return Ok(false);
    }
    // 面板上的白色「任务」：与图例标题使用同样的亮色叠深色统计。
    let (area, dark) = crate::gate::band_stats(frame, origin, &header, lay.scale)?;
    Ok(area >= TASK_HEADER_MIN_AREA && dark >= TASK_HEADER_MIN_DARK)
}

fn detect_task(frame: &Mat, origin: (i32, i32), lay: &Layout, window: &Rect) -> opencv::Result<Option<Rect>> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    if !task_header_present(frame, origin, lay)? {
        return Ok(None);
    }
    let header = lay.rect(TASK_HEADER).clipped(&bounds);
    let hx0 = lay.rect([44.0, 0.0, 120.0, 0.0]).x0;
    let hx1 = lay.rect([44.0, 0.0, 120.0, 0.0]).x1;

    let band = lay.rect([TASK_X0, TASK_Y0, TASK_X1, TASK_Y1]).clipped(&bounds);
    if band.is_empty() {
        return Ok(None);
    }
    let roi = crate::frame::bgr(frame, CvRect::new(band.x0 - origin.0, band.y0 - origin.1, band.width(), band.height()))?;
    let mut dark = vec![0usize; roi.cols() as usize];
    for y in 0..roi.rows() {
        let row = roi.at_row::<opencv::core::Vec3b>(y)?;
        for (x, p) in row.iter().enumerate() {
            if p[0].max(p[1]).max(p[2]) < DARK {
                dark[x] += 1;
            }
        }
    }
    let need = (roi.rows() as f64 * TASK_MIN_DARK) as usize;
    let merge = lay.len(TASK_MERGE).max(1);
    let mut segs: Vec<(i32, i32)> = Vec::new();
    let mut start: Option<i32> = None;
    for x in 0..=roi.cols() {
        let lit = x < roi.cols() && dark[x as usize] >= need;
        match (lit, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                let (mut a, mut b) = (s, x - 1);
                if let Some(last) = segs.last_mut() {
                    if a - last.1 <= merge {
                        last.1 = b;
                        a = last.0;
                        b = last.1;
                        let _ = (a, b);
                    } else {
                        segs.push((a, b));
                    }
                } else {
                    segs.push((a, b));
                }
                start = None;
            }
            _ => {}
        }
    }
    let min_w = lay.len(TASK_MIN_WIDTH);
    let seg = segs
        .into_iter()
        .map(|(a, b)| (band.x0 + a, band.x0 + b + 1))
        .find(|(a, b)| b - a >= min_w && *a <= hx0 && *b >= hx1);
    let Some((x0, x1)) = seg else {
        return Ok(None);
    };
    let bottom = if window.is_empty() {
        lay.y(crate::layout::REF_H).round() as i32
    } else {
        window.y1
    };
    Ok(Some(Rect::new(x0, header.y0, x1, bottom)))
}

/// 地图窗口：四周平坦深色边距之外剩下的区域。
///
/// 这是便宜的扫描，在四分之一分辨率的副本上进行。副本是面积平均，而不是每四个像素取一个
/// 样本：底部提示条（「ESC 返回 · 平移 · 放大」）位于边距之内，取样会保留它足够的对比度，
/// 让这些行读起来像有纹理，从而让边距扫描停在地图真正的下边缘之上。
///
/// `own` 是叠加层在这一帧上画了什么。那不是游戏的画面，所以它碰到的四分之一分辨率格子
/// 不计入占比，而一条没有任何可测内容的带子由它最近的已测邻居来判定：叠加层画在地图上方的
/// 工具栏延续边距，盖在地图上的提示框延续地图。
pub fn coarse_window(frame: &Mat, origin: (i32, i32), lay: &Layout, own: Own<'_>) -> opencv::Result<Rect> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let (w, h) = (frame.cols(), frame.rows());
    const STEP: i32 = 4;
    let qw = (w / STEP).max(1);
    let qh = (h / STEP).max(1);
    let mut q = Mat::default();
    resize(frame, &mut q, opencv::core::Size::new(qw, qh), 0.0, 0.0, INTER_AREA)?;
    let mut chans = opencv::core::Vector::<Mat>::new();
    opencv::core::split(&q, &mut chans)?;
    let mut maxc = Mat::default();
    // BGRA 帧有第四个通道；桌面的 alpha 不是颜色。
    if chans.len() >= 3 {
        let mut a = Mat::default();
        opencv::core::max(&chans.get(0)?, &chans.get(1)?, &mut a)?;
        opencv::core::max(&a, &chans.get(2)?, &mut maxc)?;
    } else {
        maxc = q.clone();
    }
    let g = maxc.data_bytes()?;
    let idx = |x: i32, y: i32| (y as usize) * (qw as usize) + (x as usize);
    // 0 = 有纹理，1 = 平坦深色，2 = 叠加层自己画的内容。
    let mut flat = vec![0u8; (qw as usize) * (qh as usize)];
    for y in 0..qh {
        for x in 0..qw {
            let v = g[idx(x, y)];
            if v >= FLAT_DARK {
                continue;
            }
            let xr = if x + 1 < qw { g[idx(x + 1, y)] } else { v };
            let yd = if y + 1 < qh { g[idx(x, y + 1)] } else { v };
            if v.abs_diff(xr) < FLAT_GRAD && v.abs_diff(yd) < FLAT_GRAD {
                flat[idx(x, y)] = 1;
            }
        }
    }
    // 一个格子是一个 4x4 块的平均值，所以矩形碰到的每个格子都归它自己。
    for r in own.rects() {
        let c = r.clipped(&bounds);
        if c.is_empty() {
            continue;
        }
        let x0 = ((c.x0 - origin.0) / STEP).max(0);
        let x1 = ((c.x1 - origin.0 + STEP - 1) / STEP).min(qw);
        let y0 = ((c.y0 - origin.1) / STEP).max(0);
        let y1 = ((c.y1 - origin.1 + STEP - 1) / STEP).min(qh);
        for y in y0..y1 {
            for x in x0..x1 {
                flat[idx(x, y)] = 2;
            }
        }
    }
    let to_qx = |x: f64| ((x - origin.0 as f64) / STEP as f64).floor().clamp(0.0, qw as f64) as i32;
    let to_qy = |y: f64| ((y - origin.1 as f64) / STEP as f64).floor().clamp(0.0, qh as f64) as i32;
    let cb0 = to_qy(lay.y(WIN_COL_Y0));
    let cb1 = to_qy(lay.y(WIN_COL_Y1)).max(cb0 + 1).min(qh);
    let rb0 = to_qx(lay.x(WIN_ROW_X0));
    let rb1 = to_qx(lay.x(WIN_ROW_X1)).max(rb0 + 1).min(qw);
    // 已测内容中平坦深色的占比；叠加层盖住整条带子的地方为 `None`。
    let mut col_share: Vec<Option<f64>> = vec![None; qw as usize];
    for x in 0..qw {
        let (mut n, mut d) = (0usize, 0usize);
        for y in cb0..cb1 {
            match flat[idx(x, y)] {
                1 => {
                    n += 1;
                    d += 1;
                }
                0 => d += 1,
                _ => {}
            }
        }
        col_share[x as usize] = (d > 0).then(|| n as f64 / d as f64);
    }
    let mut row_share: Vec<Option<f64>> = vec![None; qh as usize];
    for y in 0..qh {
        let (mut n, mut d) = (0usize, 0usize);
        for x in rb0..rb1 {
            match flat[idx(x, y)] {
                1 => {
                    n += 1;
                    d += 1;
                }
                0 => d += 1,
                _ => {}
            }
        }
        row_share[y as usize] = (d > 0).then(|| n as f64 / d as f64);
    }
    // 被叠加层完全盖住的带子由它最近的已测邻居来判定：它画在上边距里的工具栏延续边距，
    // 盖在地图上的提示框延续地图。
    fn fill(share: &mut [Option<f64>]) {
        let mut last = None;
        for s in share.iter_mut() {
            if s.is_some() {
                last = *s;
            } else if last.is_some() {
                *s = last;
            }
        }
        let mut next = None;
        for s in share.iter_mut().rev() {
            if s.is_some() {
                next = *s;
            } else if next.is_some() {
                *s = next;
            }
        }
    }
    fill(&mut col_share);
    fill(&mut row_share);
    // 什么都没测到时，没有任何证据表明有地图图像：算作边距。
    let col_share: Vec<f64> = col_share.into_iter().map(|s| s.unwrap_or(1.0)).collect();
    let row_share: Vec<f64> = row_share.into_iter().map(|s| s.unwrap_or(1.0)).collect();
    let mut left = 0;
    while left < qw && col_share[left as usize] >= FLAT_SHARE {
        left += 1;
    }
    let mut right = qw;
    while right > 0 && col_share[(right - 1) as usize] >= FLAT_SHARE {
        right -= 1;
    }
    let mut top = 0;
    while top < qh && row_share[top as usize] >= FLAT_SHARE {
        top += 1;
    }
    let mut bottom = qh;
    while bottom > 0 && row_share[(bottom - 1) as usize] >= FLAT_SHARE {
        bottom -= 1;
    }
    if left >= right || top >= bottom {
        // 边距吞掉了整帧：上面根本没有地图图像。
        return Ok(Rect::new(bounds.x0, bounds.y0, bounds.x0, bounds.y0));
    }
    let min_margin = MARGIN_MIN * lay.scale / STEP as f64;
    let mut win = Rect::new(
        origin.0 + left * STEP,
        origin.1 + top * STEP,
        origin.0 + (right * STEP).min(w),
        origin.1 + (bottom * STEP).min(h),
    );
    if (left as f64) < min_margin {
        win.x0 = bounds.x0;
    }
    if ((qw - right) as f64) < min_margin {
        win.x1 = bounds.x1;
    }
    if (top as f64) < min_margin {
        win.y0 = bounds.y0;
    }
    if ((qh - bottom) as f64) < min_margin {
        win.y1 = bounds.y1;
    }
    Ok(win.clipped(&bounds))
}

/// 把粗窗口的上下边缘移到地图面板的边框线上。
///
/// 面板的上下边缘是固定的界面几何：参考坐标 y `PANEL_TOP` 与 `PANEL_BOTTOM` 处各有一个
/// 通栏的台阶，外面是平坦的边距。粗边缘落在平坦占比降到 0.8 以下的地方，那是 HUD 或底部
/// 提示条而不是面板，而被它取代的纹理扫描会停在第一批有纹理的行上——那是地图图像，不是
/// 面板。在地图图像从面板内部很远才开始（Stella Montis：383..936，在 148..1291 之内）
/// 或缩得很小（dam，缩放 0.40：263..1154）的地图上，这会把窗口收缩到图像本身，丢掉外面
/// 的所有点位。
///
/// 没有边框线的一侧——被遮挡窗口盖住，比如下半部分被遮住的大厅帧——仍用纹理扫描：从粗边缘
/// 数起，`WIN_ROW_X0..X1` 范围内与下一行的平均绝对差值连续 `TEX_RUN` 个参考像素保持在
/// `TEX_GRAD` 或以上的第一批行。
pub fn refine_window(frame: &Mat, origin: (i32, i32), lay: &Layout, coarse: Rect, own: Own<'_>) -> opencv::Result<Rect> {
    let bounds = Rect::new(origin.0, origin.1, origin.0 + frame.cols(), origin.1 + frame.rows());
    let mut win = coarse;
    let x0 = lay.rect([WIN_ROW_X0, 0.0, WIN_ROW_X1, 0.0]);
    let (tx0, tx1) = (x0.x0.clamp(bounds.x0, bounds.x1), x0.x1.clamp(bounds.x0, bounds.x1));
    let run = lay.len(TEX_RUN).max(2) as usize;
    if tx1 - tx0 < 16 || (win.y1 - win.y0) < 2 * run as i32 {
        return Ok(win);
    }
    let (top_prior, bottom_prior) = (lay.y(PANEL_TOP).round() as i32, lay.y(PANEL_BOTTOM).round() as i32);
    let slack = lay.len(BORDER_SLACK);
    let outer = lay.len(BORDER_OUTER).max(2) as usize;
    // 这条带子是加宽后的粗窗口，要容下两条边框线以及它们外侧的那些行。每个梯度是相邻两行
    // 之间的差，所以帧的最后一行没有梯度。
    let y0 = win.y0.min(top_prior - slack - outer as i32).max(bounds.y0);
    let y1 = win.y1.max(bottom_prior + slack + outer as i32 + 1).min(bounds.y1);
    let (width, rows) = (tx1 - tx0, (y1 - y0) as usize);
    let strip = rows;
    let gray = crate::frame::gray(frame, CvRect::new(tx0 - origin.0, y0 - origin.1, width, strip as i32))?;
    // 叠加层在这条带子上画过的地方。那些像素不是游戏的画面，所以不计入梯度，而没有任何可测
    // 内容的行对不算有纹理。
    let mut drawn = vec![false; width as usize * strip];
    for r in own.rects() {
        let c = r.clipped(&Rect::new(tx0, y0, tx1, y0 + strip as i32));
        for y in c.y0..c.y1 {
            let row = &mut drawn[(y - y0) as usize * width as usize..][..width as usize];
            for x in c.x0..c.x1 {
                row[(x - tx0) as usize] = true;
            }
        }
    }
    // `grad[i]`：第 `y0 + i` 行与下一行之间的平均绝对差；`meas[i]`：这一行对在带子中能测量
    // 的占比。
    let mut grad = vec![0f64; rows];
    let mut meas = vec![0f64; rows];
    for i in 0..rows {
        let y = y0 + i as i32;
        if y <= bounds.y0 || y >= bounds.y1 - 1 || i + 1 >= strip {
            continue;
        }
        let (da, db) = (i * width as usize, (i + 1) * width as usize);
        let (drawn_a, drawn_b) = (&drawn[da..da + width as usize], &drawn[db..db + width as usize]);
        if drawn_a.iter().chain(drawn_b).any(|d| *d) {
            let a = gray.at_row::<u8>(i as i32)?;
            let b = gray.at_row::<u8>(i as i32 + 1)?;
            let (mut sum, mut n) = (0u64, 0u64);
            for x in 0..width as usize {
                if drawn_a[x] || drawn_b[x] {
                    continue;
                }
                sum += a[x].abs_diff(b[x]) as u64;
                n += 1;
            }
            grad[i] = if n == 0 { 0.0 } else { sum as f64 / n as f64 };
            meas[i] = n as f64 / width as f64;
            continue;
        }
        let a = Mat::roi(&gray, CvRect::new(0, i as i32, width, 1))?;
        let b = Mat::roi(&gray, CvRect::new(0, i as i32 + 1, width, 1))?;
        let mut d = Mat::default();
        opencv::core::absdiff(&a, &b, &mut d)?;
        grad[i] = opencv::core::mean(&d, &opencv::core::no_array())?[0];
        meas[i] = 1.0;
    }
    // 先找边框线。纹理扫描是没有边框线那一侧的兜底，并且留在它出发的粗窗口之内：`grad` 从
    // 带子的第一行开始索引，而顶部扫描会移动底部扫描出发的那条边。
    let (c0, c1) = ((win.y0 - y0) as usize, (win.y1 - y0) as usize);
    match border_line(&grad, &meas, y0, top_prior - slack, top_prior + slack, top_prior, outer, false) {
        // 台阶位于边距的最后一行与面板的第一行之间。
        Some(y) => win.y0 = y + 1,
        None if win.y0 > bounds.y0 => {
            if win.y0 < top_prior {
                // 粗窗口上边缘落在面板先验上边缘之上（把顶部工具栏边距一起框了进来）时，
                // 若边框线受工具栏台阶干扰未被识别，不能退化成找「第一批建筑纹理」——暗色
                // 地表会把上边缘推到面板内部两三百像素处，切掉地图上方的点位。固定面板
                // 上边框仍应取先验值（HUD 顶栏在其上方，已被排除在窗口外）。
                win.y0 = top_prior.min(bounds.y1 - run as i32);
            } else {
                let mut i = c0;
                while i + run <= c1 {
                    if grad[i..i + run].iter().all(|g| *g >= TEX_GRAD) {
                        win.y0 = y0 + i as i32;
                        break;
                    }
                    i += 1;
                }
            }
        }
        None => {}
    }
    match border_line(&grad, &meas, y0, bottom_prior - slack, bottom_prior + slack, bottom_prior, outer, true) {
        Some(y) => win.y1 = y + 1,
        None if win.y1 < bounds.y1 => {
            let mut j = c1;
            while j >= c0 + run {
                if grad[j - run..j].iter().all(|g| *g >= TEX_GRAD) {
                    win.y1 = y0 + j as i32;
                    break;
                }
                j -= 1;
            }
        }
        None => {}
    }
    Ok(win.clipped(&bounds))
}

/// 地图面板在某一侧的边框线，前提是这一帧上有。
///
/// `lo..=hi` 是这条线可能所在的屏幕行，`prior` 是预期它所在的行，`y0` 是 `grad` 的第一行。
/// 当一行对的梯度达到 `BORDER_GRAD`，并且达到其外侧 `outer` 个行对中最大梯度的
/// `BORDER_RATIO` 倍时，它就是这条线：面板边缘是一个通栏台阶，旁边的边距是平坦的。外侧在
/// 上边框线的上方、下边框线的下方（`below`）。在符合条件的行中，离先验值最近的那一行就是
/// 这条线。
///
/// 被叠加层画过的线无法测量。面板是固定几何，所以用先验值顶替，而不是把那一侧交给纹理
/// 扫描——正是后者让窗口在点位越过边缘时跳动。
fn border_line(grad: &[f64], meas: &[f64], y0: i32, lo: i32, hi: i32, prior: i32, outer: usize, below: bool) -> Option<i32> {
    let (lo, hi) = (lo.max(y0), hi.min(y0 + grad.len() as i32 - 2));
    let mut covered = false;
    let mut best: Option<i32> = None;
    for y in lo..=hi {
        let i = (y - y0) as usize;
        if meas[i] < BORDER_MEASURED {
            covered |= y == prior;
            continue;
        }
        let (a, b) = if below {
            (i + 1, (i + 1 + outer).min(grad.len()))
        } else {
            (i.saturating_sub(outer), i)
        };
        let quiet = grad[a..b].iter().copied().fold(0.0f64, f64::max);
        if grad[i] >= BORDER_GRAD && grad[i] >= BORDER_RATIO * quiet && best.map_or(true, |b| (y - prior).abs() < (b - prior).abs()) {
            best = Some(y);
        }
    }
    best.or_else(|| covered.then_some(prior))
}

/// 完整的地图窗口：粗扫描加细化。`own` 是叠加层在这一帧上画了什么。
pub fn map_window(frame: &Mat, origin: (i32, i32), lay: &Layout, own: Own<'_>) -> opencv::Result<Rect> {
    let coarse = coarse_window(frame, origin, lay, own)?;
    refine_window(frame, origin, lay, coarse, own)
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    s[s.len() / 2]
}

/// 把 `frame` 内的 `rects` 置零；用于在特征匹配前掩掉面板。
pub fn zero(frame: &mut Mat, rects: &[Rect]) -> opencv::Result<()> {
    let bounds = Rect::new(0, 0, frame.cols(), frame.rows());
    for r in rects {
        let c = r.clipped(&bounds);
        if c.is_empty() {
            continue;
        }
        let mut roi = Mat::roi_mut(frame, CvRect::new(c.x0, c.y0, c.width(), c.height()))?;
        roi.set_to(&opencv::core::Scalar::all(0.0), &opencv::core::no_array())?;
    }
    Ok(())
}

/// 用周围的像素填充 `rects`，而不是把它们置零。
///
/// 叠加层会出现在它自己的截屏里。置零会留下硬边，被光流当作真正的角点跟踪；拷贝邻域则让
/// 这块区域看起来合理。区域内的点仍由调用方排除在拟合之外。
///
/// 填充值是矩形外侧紧邻像素的均值。`opencv::photo::inpaint` 才是教科书式的做法，但静态
/// 构建的 `BUILD_LIST` 里没有 `photo` 模块。
pub fn inpaint(frame: &mut Mat, rects: &[Rect]) -> opencv::Result<()> {
    let bounds = Rect::new(0, 0, frame.cols(), frame.rows());
    // 引擎填充的是它的工作图，是灰度的；回归辅助函数填充的是 BGR 帧。按错误的通道数读像素
    // 会让整个步骤失败。
    let single = frame.typ() == opencv::core::CV_8UC1;
    for r in rects {
        let c = r.clipped(&bounds);
        if c.is_empty() {
            continue;
        }
        // 矩形外围一圈一像素宽的环。
        let ring = Rect::new(c.x0 - 1, c.y0 - 1, c.x1 + 1, c.y1 + 1).clipped(&bounds);
        let mut sum = [0f64; 3];
        let mut n = 0f64;
        for y in ring.y0..ring.y1 {
            for x in ring.x0..ring.x1 {
                let inside = x >= c.x0 && x < c.x1 && y >= c.y0 && y < c.y1;
                if inside {
                    continue;
                }
                if single {
                    sum[0] += *frame.at_2d::<u8>(y, x)? as f64;
                } else {
                    let p = frame.at_2d::<opencv::core::Vec3b>(y, x)?;
                    sum[0] += p[0] as f64;
                    sum[1] += p[1] as f64;
                    sum[2] += p[2] as f64;
                }
                n += 1.0;
            }
        }
        if n == 0.0 {
            continue;
        }
        let fill = if single {
            opencv::core::Scalar::all(sum[0] / n)
        } else {
            opencv::core::Scalar::new(sum[0] / n, sum[1] / n, sum[2] / n, 0.0)
        };
        let mut roi = Mat::roi_mut(frame, CvRect::new(c.x0, c.y0, c.width(), c.height()))?;
        roi.set_to(&fill, &opencv::core::no_array())?;
    }
    Ok(())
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

    /// 一帧深色画面，里面有一个带噪声的地图窗口：边距平坦而深，窗口有纹理。
    fn windowed(lay: &Layout, win: &Rect) -> Mat {
        let mut frame = blank(lay.width, lay.height);
        for y in win.y0..win.y1 {
            for x in win.x0..win.x1 {
                let v = ((x * 37 + y * 17) % 130 + 30) as u8;
                *frame.at_2d_mut::<opencv::core::Vec3b>(y, x).unwrap() =
                    opencv::core::Vec3b::from([v, v, v]);
            }
        }
        frame
    }

    #[test]
    fn runs_of_alternating_flags() {
        let r = icon_runs_of(&[false, true, true, false, true]);
        assert_eq!(r, vec![(1, 2), (4, 4)]);
    }

    fn icon_runs_of(flags: &[bool]) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        let mut start: Option<i32> = None;
        for (i, &v) in flags.iter().enumerate() {
            let i = i as i32;
            match (v, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    out.push((s, i - 1));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((s, flags.len() as i32 - 1));
        }
        out
    }

    #[test]
    fn median_of_gaps() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[]), 0.0);
    }

    #[test]
    fn a_split_row_is_merged_when_closer_than_half_a_pitch() {
        // 行距 42 px 时相距 5 px 的两半算一行。
        let runs = vec![
            IconRun { top: 100, bottom: 110 },
            IconRun { top: 115, bottom: 125 },
            IconRun { top: 142, bottom: 152 },
        ];
        let merged = merge_runs(&runs, 2.0);
        assert_eq!(merged.len(), 2);
        assert_eq!((merged[0].top, merged[0].bottom), (100, 125));
    }

    #[test]
    fn regular_rows_counts_the_longest_evenly_spaced_run() {
        // 缩放 2 下相距 21 个参考像素即 42 个屏幕像素；三行，接着一个 90 个参考像素的间隔，
        // 再两行。
        let runs: Vec<IconRun> = [150, 192, 234, 414, 456].iter().map(|t| IconRun { top: *t, bottom: *t + 16 }).collect();
        assert_eq!(regular_rows(&runs, 2.0), 3);
    }

    #[test]
    fn the_row_pitch_window_matches_the_measurement() {
        // PS5 实测为 21.33 个参考像素。
        assert!(crate::gate::PITCH_MIN < 21.33 && 21.33 < crate::gate::PITCH_MAX);
    }

    #[test]
    fn a_blank_frame_has_no_legend() {
        let frame = blank(3840, 2160);
        let lay = Layout::new(Mode::Center, 3840, 2160);
        let p = detect(&frame, (0, 0), &lay).unwrap();
        assert!(p.legend.is_none());
        assert!(p.task.is_none());
    }

    #[test]
    fn the_map_window_is_the_textured_area_inside_flat_margins() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let want = Rect::new(504, 149, 2948, 1292);
        let frame = windowed(&lay, &want);
        let got = map_window(&frame, (0, 0), &lay, Own::default()).unwrap();
        assert!(
            (got.x0 - want.x0).abs() <= 8 && (got.x1 - want.x1).abs() <= 8,
            "x {got:?} vs {want:?}"
        );
        assert!(
            (got.y0 - want.y0).abs() <= 8 && (got.y1 - want.y1).abs() <= 8,
            "y {got:?} vs {want:?}"
        );
    }

    #[test]
    fn the_overlays_own_bar_in_the_top_margin_does_not_move_the_window() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let want = Rect::new(504, 149, 2948, 1292);
        let mut frame = windowed(&lay, &want);
        // 画在 HUD 与地图之间空隙里的工具栏：很亮，上面有文字。
        let bar = lay.rect([290.0, 40.0, 990.0, 70.0]);
        for y in bar.y0..bar.y1 {
            for x in bar.x0..bar.x1 {
                let v = ((x * 37 + y * 17) % 130 + 120) as u8;
                *frame.at_2d_mut::<opencv::core::Vec3b>(y, x).unwrap() = opencv::core::Vec3b::from([v, v, v]);
            }
        }
        // 报告为叠加层自己的内容后，它就不是游戏的画面：窗口不动。
        let got = map_window(&frame, (0, 0), &lay, Own { filled: &[bar], sprites: &[] }).unwrap();
        assert!(
            (got.y0 - want.y0).abs() <= 8 && (got.y1 - want.y1).abs() <= 8,
            "y {got:?} vs {want:?}"
        );
        // 不报告时，工具栏自己的行落在用来分辨边框线的外侧带子里，于是它底部的台阶被当成了
        // 边框线：窗口从工具栏脚下开始。这在面板自身边缘上方十像素以内——被它取代的纹理扫描
        // 会把工具栏顶部（面板上方 70 像素）当成地图边缘。
        let blind = map_window(&frame, (0, 0), &lay, Own::default()).unwrap();
        assert!(blind.y0 >= bar.y1 - 8 && blind.y0 <= want.y0, "blind window {blind:?}, bar {bar:?}");

        // 盖住地图自身整行的面板延续的是地图，而不是边距。
        let wide = lay.rect([360.0, 300.0, 990.0, 380.0]);
        for y in wide.y0..wide.y1 {
            for x in wide.x0..wide.x1 {
                *frame.at_2d_mut::<opencv::core::Vec3b>(y, x).unwrap() = opencv::core::Vec3b::from([10, 10, 10]);
            }
        }
        let covered = map_window(&frame, (0, 0), &lay, Own { filled: &[bar, wide], sprites: &[] }).unwrap();
        assert!(
            (covered.y0 - want.y0).abs() <= 8 && (covered.y1 - want.y1).abs() <= 8,
            "y {covered:?} vs {want:?}"
        );
    }

    #[test]
    fn badges_sticking_out_of_the_map_over_the_margin_do_not_move_the_window() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let want = Rect::new(504, 149, 2948, 1292);
        let mut frame = windowed(&lay, &want);
        // 沿地图上边缘排开的点位，每个徽标有一半伸到边缘之上，位于工具栏下方的空隙里：每
        // 40 px 一个 36 px 的徽标，像密集的一行。徽标是带白色图标和深色描边的彩色圆片，所以
        // 相邻两行不同。
        let mut sprites = Vec::new();
        for i in 0..40 {
            let cx = want.x0 + 60 + i * 40;
            let sprite = Rect::new(cx - 18, want.y0 - 18, cx + 18, want.y0 + 18);
            for y in sprite.y0..sprite.y1 {
                for x in sprite.x0..sprite.x1 {
                    let v = if (x + y) % 2 == 0 { 235 } else { 30 };
                    *frame.at_2d_mut::<opencv::core::Vec3b>(y, x).unwrap() = opencv::core::Vec3b::from([v, v, v]);
                }
            }
            sprites.push(sprite);
        }
        // 报告为叠加层自己的内容后，它们就不是游戏的画面：边缘留在原处。
        let got = map_window(&frame, (0, 0), &lay, Own { filled: &[], sprites: &sprites }).unwrap();
        assert!(
            (got.y0 - want.y0).abs() <= 8 && (got.y1 - want.y1).abs() <= 8,
            "y {got:?} vs {want:?}"
        );
        // 不报告时，这一排徽标会被读成真实边缘上方的地图纹理。
        let blind = map_window(&frame, (0, 0), &lay, Own::default()).unwrap();
        assert!(blind.y0 < want.y0 - 12, "the badges would have pulled the top edge up: {blind:?}");
    }

    #[test]
    fn a_frame_without_margins_is_all_window() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let frame = windowed(&lay, &Rect::new(0, 0, 3440, 1440));
        let got = map_window(&frame, (0, 0), &lay, Own::default()).unwrap();
        assert_eq!(got, Rect::new(0, 0, 3440, 1440));
    }

    #[test]
    fn the_legend_is_found_from_its_icon_rows() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let mut frame = windowed(&lay, &Rect::new(504, 149, 2448, 1292));
        // 一个深色图例面板，带十一个图标行，行距 21.5 个参考像素。
        let panel = lay.rect([1004.0, 74.0, 1250.0, 400.0]);
        fill(&mut frame, &panel, [20, 20, 20]);
        for i in 0..11 {
            let top = 148.5 + i as f64 * 21.5;
            fill(&mut frame, &lay.rect([1019.0, top, 1027.0, top + 9.0]), [220, 220, 220]);
        }
        let p = detect(&frame, (0, 0), &lay).unwrap();
        let legend = p.legend.expect("legend");
        assert_eq!(legend.rows, 11);
        assert!((legend.pitch - 21.5).abs() < 0.6, "pitch {}", legend.pitch);
        assert_eq!(legend.left, panel.x0, "the left edge is the panel's left edge");
        let mask = legend.mask(&p.window, crate::layout::ref_px(LEGEND_PAD_Y, lay.scale));
        assert!(mask.x0 <= panel.x0 + 2 && mask.y1 >= legend.bottom, "{mask:?}");
    }

    #[test]
    fn the_keepout_is_inside_the_gate_crop_and_holds_the_icon_column() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let crop = crate::gate::crop_rect(&lay);
        let icon = lay.rect([ICON_X0, ICON_Y0, ICON_X1, ICON_Y1]);
        let title = lay.rect(crate::gate::TITLE_RECT);
        let keep = keepout(&lay);
        assert_eq!(keep.len(), 2);
        for r in &keep {
            assert_eq!(r.clipped(&crop), *r, "{r:?} leaves the crop {crop:?}");
        }
        assert_eq!(keep[0].intersect(&title), title, "the title band is kept");
        assert_eq!(keep[1].intersect(&icon), icon, "the icon column is kept");
        // 保留的带子止于图例文字列的左侧。
        assert!(keep[1].x1 < lay.x(1040.0) as i32);
    }

    #[test]
    fn a_task_panel_needs_its_header() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let window = Rect::new(504, 149, 2948, 1292);
        // 没有标题文字的深色面板不是任务面板。
        let mut frame = windowed(&lay, &window);
        fill(&mut frame, &lay.rect([42.0, 100.0, 342.0, 700.0]), [20, 20, 20]);
        assert!(detect(&frame, (0, 0), &lay).unwrap().task.is_none());
        // 有了白色的「任务」才是。
        fill(&mut frame, &lay.rect([54.0, 100.0, 80.0, 112.0]), [255, 255, 255]);
        let p = detect(&frame, (0, 0), &lay).unwrap();
        let task = p.task.expect("task panel");
        assert!(task.x0 <= lay.rect([54.0, 0.0, 80.0, 0.0]).x0, "{task:?}");
        assert!(task.x1 >= lay.rect([54.0, 0.0, 80.0, 0.0]).x1, "{task:?}");
        assert_eq!(task.y1, p.window.y1, "the task panel extends to the map window's bottom");
    }

    #[test]
    fn a_frame_that_is_all_margin_has_no_window() {
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let frame = blank(3440, 1440);
        let win = map_window(&frame, (0, 0), &lay, Own::default()).unwrap();
        assert!(win.is_empty(), "{win:?}");
    }

    #[test]
    fn zeroing_a_rectangle_clears_only_that_rectangle() {
        let mut frame = Mat::new_rows_cols_with_default(
            40,
            40,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(200.0),
        )
        .unwrap();
        zero(&mut frame, &[Rect::new(10, 10, 20, 20)]).unwrap();
        let inside = frame.at_2d::<opencv::core::Vec3b>(15, 15).unwrap();
        let outside = frame.at_2d::<opencv::core::Vec3b>(5, 5).unwrap();
        assert_eq!(inside, &opencv::core::Vec3b::from([0, 0, 0]));
        assert_eq!(outside, &opencv::core::Vec3b::from([200, 200, 200]));
    }

    #[test]
    fn inpainting_replaces_the_rectangle_with_its_surroundings() {
        // 一帧平坦的灰色画面，上面有一条白条；填充这条白条后它又变回灰色。
        let mut frame = Mat::new_rows_cols_with_default(
            40,
            40,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(128.0),
        )
        .unwrap();
        zero(&mut frame, &[Rect::new(10, 10, 30, 30)]).unwrap();
        assert_eq!(
            frame.at_2d::<opencv::core::Vec3b>(20, 20).unwrap(),
            &opencv::core::Vec3b::from([0, 0, 0])
        );
        inpaint(&mut frame, &[Rect::new(10, 10, 30, 30)]).unwrap();
        let p = frame.at_2d::<opencv::core::Vec3b>(20, 20).unwrap();
        assert!(
            p[0] > 100 && p[1] > 100 && p[2] > 100,
            "the hole should be filled from its surroundings, got {p:?}"
        );
    }

    #[test]
    fn inpainting_a_grayscale_working_image() {
        // 引擎填充的是它的灰度工作图：灰底上的白条变成灰色。
        let mut frame = Mat::new_rows_cols_with_default(20, 20, opencv::core::CV_8UC1, opencv::core::Scalar::all(128.0)).unwrap();
        fill(&mut frame, &Rect::new(10, 10, 14, 14), [255, 255, 255]);
        inpaint(&mut frame, &[Rect::new(10, 10, 14, 14)]).unwrap();
        let p = *frame.at_2d::<u8>(12, 12).unwrap();
        assert!((120..=136).contains(&p), "the hole should be filled from its surroundings, got {p}");
    }

    #[test]
    fn inpainting_clips_to_the_frame() {
        let mut frame = Mat::new_rows_cols_with_default(
            20,
            20,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(128.0),
        )
        .unwrap();
        // 部分在画面外：不 panic。
        inpaint(&mut frame, &[Rect::new(-10, -10, 10, 10)]).unwrap();
        assert_eq!(frame.cols(), 20);
    }

    #[test]
    fn zeroing_clips_to_the_frame() {
        let mut frame = Mat::new_rows_cols_with_default(
            20,
            20,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(200.0),
        )
        .unwrap();
        // 部分在画面外、部分在画面内：不 panic，画面外的东西不受影响。
        zero(&mut frame, &[Rect::new(-10, -10, 10, 10)]).unwrap();
        assert_eq!(
            frame.at_2d::<opencv::core::Vec3b>(15, 15).unwrap(),
            &opencv::core::Vec3b::from([200, 200, 200])
        );
    }
}
