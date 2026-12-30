//! 拖动 / 缩放跟踪：以参考图为锚点的光流。
//!
//! 逐帧光流会漂移，在 1280 px 下要花 15.2 ms。这里改为用上一次的变换把参考图扭曲到
//! 工作图上，再从那里跟踪它的角点：这些点锚定在参考图上，所以拟合不会漂移。
//!
//! 原型仓库没有光流代码，没有可移植的东西。阈值都是实测值；精度相关的阈值有断言，
//! 耗时只做记录（性能属于 M5）。

use std::time::Instant;

use opencv::core::{BORDER_CONSTANT, BORDER_REFLECT_101, Mat, Point2f, Size, TermCriteria, TermCriteria_Type, Vector, add_weighted_def};
use opencv::imgproc::{COLOR_BGR2GRAY, INTER_AREA, blur_def, build_pyramid, cvt_color, good_features_to_track_def, resize, warp_affine};
use opencv::prelude::*;
use opencv::video::{build_optical_flow_pyramid, calc_optical_flow_pyr_lk};

use crate::layout::Rect;
use crate::lock::Similarity;

/// 参考金字塔层数。
pub const PYRAMID_LEVELS: i32 = 4;
/// 在参考图上只提取一次角点，这样不必每帧付 11.3 ms 的检测开销。
pub const REF_CORNERS: i32 = 3000;
/// 工作图的长边，像素。
pub const WORK_SIZE: i32 = 1280;
/// Lucas-Kanade 的窗口与层数。
///
/// 两层能覆盖每帧 60 屏幕像素，这是正常拖动的幅度。快速甩动时两帧之间的位移会超过这个值，
/// 该步返回 `None`；随后这一步会再用 `LK_DEEP_LEVELS` 跑一次，可达 130 px。跟丢时已经没有
/// 可被破坏的变换，所以更深的起点不会让本来正常的跟踪变差 —— 它只在那些否则要退回到完整
/// SIFT 重新锁定的帧上多花一遍。不用五层：最粗的一层只有 40 px 宽，比窗口还窄。
pub const LK_WIN: i32 = 21;
pub const LK_LEVELS: i32 = 2;
pub const LK_DEEP_LEVELS: i32 = 4;
/// 正反误差低于此值的点才算有效，像素。
pub const FB_MAX: f64 = 0.8;
/// 相似变换拟合的 RANSAC 重投影阈值，像素。
pub const RANSAC_PX: f64 = 1.0;
/// 接受条件：内点数与残差。
pub const MIN_INLIERS: i32 = 40;
pub const MAX_RESIDUAL: f64 = 1.5;
/// 残差超过此值时再迭代一次。
pub const RETRY_RESIDUAL: f64 = 1.0;
/// 除上一次校验通过的角点外，每隔这么多个角点就在一帧上重试一个，并且这个切片的偏移
/// 每步移动一位。所有角点都会在这多步之内被重试到。
pub const ROTATION: usize = 8;
/// 去掉局部均值后的兜底重试，只在一个参考像素占用少于这么多个工作像素时运行，
/// 也就是参考图正在被缩小时。
///
/// 地图缩小时参考图也被缩小，游戏对它的渲染与双线性扭曲在低频上（亮度与明暗）并不一致。
/// 真实截屏上实测：每个参考像素对应 1.185 个工作像素时 71 % 的角点存活，0.73 时 34 %，
/// 0.40 时 3 %。去掉局部均值后分别是 88 %、79 % 和 40 %。在 1.185 时普通光流已经够好，
/// 去掉局部均值反而让应用更常跟丢（10 秒内 6 次对 0 次），所以它只是其它手段都失败之后的
/// 重试，绝不能取代正常流程。
pub const FLAT_RATIO: f64 = 1.0;
/// 重试前去除局部均值的窗口，工作像素。
pub const FLAT_WINDOW: i32 = 11;
/// 一帧可以离「当前变换所依据的那一帧」多远而仍算同一视图，按 [`Change::ratio`] 计 ——
/// 每像素位移约 0.93，所以 0.04 约等于 0.04 px。
///
/// 在地图静止的 728 帧实机画面里，该比值 95 分位为 0.001，最大 0.017，只有一帧到了 0.32 ——
/// 屏幕上某个东西变了三分之一像素的量 —— 这条规则会把它跟踪一次而不是跳过。被它取代的
/// 绝对值判据会漏掉默认缩放下每帧低于 0.78 px、最广缩放下低于 1.15 px 的所有移动 ——
/// 而且因为是逐帧比较，从不累计：慢速拖动和甩动后的减速段完全跟不住。
pub const STILL_RATIO: f64 = 0.04;
/// 在已定位的一帧之后的那一帧上，该帧可以离已定位的那一帧多远而仍被当作新的参考图、
/// 而不是重新定位，按 [`Change::ratio`] 计。
///
/// 叠加层会用已定位帧产生的变换重绘它的标记，所以下一帧与它的差异就是叠加层自己的绘制：
/// 在压着 169 个标记的实机地图上是 0.034，而不动地图上是 0.007。把那一帧当作参考图，
/// 就能让叠加层的绘制不进入之后任何一次比较。0.45 在真实地图上约等于半个像素 ——
/// 一步细化的量级，远高于重绘自身的偏移。
pub const REDRAW_RATIO: f64 = 0.45;
/// 两个地图视图的探测图之间的平均绝对差低于此值时，认为该视图自上次探测以来没有变化，
/// 按 8 位灰阶计。
///
/// 这是搜索用的判据 —— 「这是不是我上次探测过的视图？」—— 它故意做得很粗：比较的是视图
/// 本身。跟踪器问的是更细的问题：地图自上次定位以来移动了多远，为此用的是 [`Change`]。
pub const PROBE_UNCHANGED_DIFF: f64 = 3.6;
/// 图层校验的块边长，工作像素 —— 同时也是两幅图的采样步长，所以一个块是 8 × 8 个采样。
pub const APPEARANCE_BLOCK: i32 = 16;
/// 一帧中某个块要被评判所需的最小方差，按 8 位灰阶的平方计：约等于三分之一灰阶的噪声。
pub const APPEARANCE_VARIANCE: f64 = 9.0;
/// 比较块之前，两幅采样图各自去除局部均值所用的窗口，按采样点计。
///
/// 游戏的地图越靠边越暗，而参考图不是；最广缩放下这种明暗差占了块均值差异的大部分，
/// 正在显示的图层测出的不匹配度达到 0.81 到 0.91，而上限是 0.605 —— 引擎因此拒绝了
/// 自己的锁定，什么都不显示（蓝门，2026-12-14）。去掉局部均值后同样的帧测得 0.14 到 0.39，
/// 而另一图层仍在 0.69 以上。
pub const APPEARANCE_WINDOW: i32 = 16;
/// 一帧中有细节的块可以离参考图的块多远（按 [`Appearance::mismatch`] 的度量），超过它就认为
/// 这一帧没有显示参考图。
///
/// 光流只说明参考图的角点在哪里，并不说明这一帧显示的就是参考图。建筑的不同楼层画在同一个
/// 轮廓上，所以轮廓的角点会从某一图层的参考图跟踪到另一图层的视图上，拟合照样被接受：
/// 在 609 帧实机 stella-montis 画面上（2026-12-14），用另一图层的参考图从正确变换出发的一步
/// 有 607 帧被接受。区分两者的是有纹理的块之间的比较。在六张地图的八帧真实画面上、覆盖它们
/// 各自的每个缩放档，用 [`APPEARANCE_WINDOW`] 实测：正在显示的图层为 0.08 到 0.39，
/// 另一图层为 0.69 到 1.51。0.54 是这个间隙的中点。
pub const MAX_MISMATCH: f64 = 0.54;
/// 这些块上帧与参考图的块均值之间相关系数的下限，[`Appearance::correlation`]。
///
/// 正在显示的图层为 0.38 到 0.92，另一图层为 −0.01 到 0.27；0.325 是间隙的中点。
pub const MIN_CORRELATION: f64 = 0.325;
/// [`appearance`] 评判所需的最少块数。
pub const APPEARANCE_MIN_BLOCKS: usize = 64;
/// 图层比较所需的最少参考图纹理块数。
///
/// 比 [`APPEARANCE_MIN_BLOCKS`] 低：最广缩放下参考图有纹理的块本来就少，叠加层自己的标记
/// 掩膜又盖住了其中大部分（蓝门地下：没有面板遮挡的有 105 块，掩掉 14 个标记及其徽标后
/// 剩 26 块；2026-12-15）。靠剩下的这 26 块来评判图层，才保住了正确的锁定；
/// 在未加掩膜的帧上，同样的度量是 0.69，而另一图层是 0.30。
pub const REFERENCE_MIN_BLOCKS: usize = 24;
/// [`appearance`] 愿意评判的最小帧尺寸，工作像素。
pub const APPEARANCE_MIN_SIDE: i32 = 64;

/// 两幅工作图之间相隔多远。
///
/// `diff` 是它们之间的平均绝对差。`gradient` 是当前那幅图相邻像素之间的平均绝对差，
/// 大约就是移动一个像素所产生的量；两者之比就是以像素计的距离，与地图的对比度无关。
/// 真实截屏上实测（2026-12-12，三个缩放档）：位移 0.1 / 0.25 / 0.5 / 1.0 px 对应比值
/// 0.08 / 0.23 / 0.47 / 0.93；静止的地图在 728 帧实机画面里 95 分位为 0.001 或更低。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Change {
    pub diff: f64,
    pub gradient: f64,
}

impl Change {
    /// 两幅图尺寸不同，或小到无法采样时返回 `None`。
    ///
    /// 两个均值都只在每第四行、每行每第四个像素上取，对百万像素级的图足够，
    /// 工作量只有对整幅图求差的四分之一。
    pub fn between(current: &Mat, previous: &Mat) -> opencv::Result<Option<Change>> {
        const STEP: i32 = 4;
        if current.size()? != previous.size()? {
            return Ok(None);
        }
        let (w, h) = (current.cols(), current.rows());
        let (mut diff, mut gradient, mut n) = (0u64, 0u64, 0u64);
        let mut y = 0;
        while y + 1 < h {
            let row = current.at_row::<u8>(y)?;
            let next = current.at_row::<u8>(y + 1)?;
            let before = previous.at_row::<u8>(y)?;
            let mut x = 0;
            while x + 1 < w {
                let i = x as usize;
                let p = i32::from(row[i]);
                diff += u64::from((p - i32::from(before[i])).unsigned_abs());
                gradient += u64::from(
                    (i32::from(row[i + 1]) - p).unsigned_abs() + (i32::from(next[i]) - p).unsigned_abs(),
                );
                n += 1;
                x += STEP;
            }
            y += STEP;
        }
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(Change {
            diff: diff as f64 / n as f64,
            gradient: gradient as f64 / (2.0 * n as f64),
        }))
    }

    /// 以移动像素计的两幅图之间的距离，就平均差所能说明的而言：完全相同的图为 0，
    /// 小位移下每像素约 0.93。
    pub fn ratio(&self) -> f64 {
        if self.diff == 0.0 {
            return 0.0;
        }
        if self.gradient <= 0.0 {
            return f64::INFINITY;
        }
        self.diff / self.gradient
    }
}

/// 一步的结果由哪种尝试产生。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// 这一帧是静止的：什么都没跑。
    Still,
    /// 上一步记住的角点，加上其余角点中轮换的一个切片。
    Remembered,
    /// 视野内的全部角点，常规深度。
    All,
    /// 视野内的全部角点，更深的金字塔。
    Deep,
    /// 视野内的全部角点，常规深度，去掉了局部均值。
    Flat,
    /// 已定位帧之后的那一帧，不定位地图就直接当作新的参考图：叠加层已在它上面重绘了标记。
    Reference,
}

/// 一步跟踪的结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    /// 参考图像素到全分辨率屏幕像素的变换。
    pub transform: Similarity,
    pub inliers: i32,
    /// 内点的均方根残差，像素。
    pub residual: f64,
    /// 迭代次数。
    pub iterations: u32,
    /// 投影到这一帧的地图视图内、且不在掩膜里的参考图角点数。
    pub points: i32,
    /// 其中回到了起点的数量。`inliers` 统计的是相似变换拟合认可的那部分。
    pub pairs: i32,
    /// 这一步的实际耗时，毫秒。只记录，不做断言。
    pub millis: f64,
    /// 这一步是否因为帧静止而被跳过。
    pub still: bool,
    /// 从工作图像素到屏幕像素的缩放。`transform.scale * work_scale` 是一个参考像素占用多少
    /// 工作像素：小于 1 时参考图正在被缩小。
    pub work_scale: f64,
    /// 地图视图中心点自上一个变换以来在屏幕上移动了多远，像素。
    pub shift: f64,
    /// 变换由哪种尝试产生。
    pub attempt: Attempt,
    /// 这一帧与「用 `transform` 扭曲后的参考图」相差多远，按 [`Appearance`]：不匹配度与
    /// 相关系数。没有定位到任何东西，或这一帧没有任何可评判的内容时为零。
    pub appearance: Appearance,
    /// 这一帧与上一个变换所依据的那一帧相差多远。
    pub change: Change,
    /// 这一步的时间花在哪里，毫秒，按其各次迭代累加：扭曲参考图、构建光流金字塔、正向光流、
    /// 反向光流、拟合、静止检查、投影并筛选角点。被跳过的一步只有静止检查一项非零。
    pub stages: [f64; 7],
}

impl Track {
    /// 被当作静止检查新参考图的一帧：什么都没定位，变换沿用上一个。
    pub fn reference(transform: Similarity, work_scale: f64, millis: f64) -> Track {
        Track {
            transform,
            inliers: 0,
            residual: 0.0,
            iterations: 0,
            points: 0,
            pairs: 0,
            millis,
            still: true,
            work_scale,
            shift: 0.0,
            attempt: Attempt::Reference,
            appearance: Appearance::default(),
            change: Change::default(),
            stages: [0.0; 7],
        }
    }
}

/// 已定位的一帧与「用定位它的变换扭曲后的参考图」相比如何。
///
/// [`mismatch`] 是在帧有纹理的那些块上、帧与参考图的块均值之间的平均距离，以参考图自身的
/// 离散度为单位；[`correlation`] 是两幅块图像同步变化的程度。两者都只在没有掩膜碰到的块上
/// 评判。
///
/// [`reference_correlation`] 是同样的相关系数，但取在*参考图*有纹理的块上。一张地图的两个
/// 图层共用轮廓，所以帧自己有纹理的块可能被另一图层主导（蓝门地下最广缩放下的暗色地表
/// 地形），说明不了正在显示的是哪张参考图。被检验的那张参考图自己的块，才是这个问题的
/// 关键；在两个图层之间比较这个度量，就能在上面的绝对阈值分不开的地方把它们区分开。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Appearance {
    pub mismatch: f64,
    pub correlation: f64,
    pub reference_correlation: f64,
    /// 参与 [`reference_correlation`] 的参考图纹理块数；少到无法评判时为 0。
    pub reference_blocks: usize,
}

impl Appearance {
    /// 这一帧是否显示参考图：两个度量都在各自阈值之内。
    pub fn agrees(&self) -> bool {
        self.mismatch <= MAX_MISMATCH && self.correlation >= MIN_CORRELATION
    }
}

/// 参考图上的角点，只提取一次。
pub struct Anchor {
    corners: Vector<Point2f>,
    gray: Mat,
    /// 从参考图像素到 `WORK_SIZE` 下工作图的缩放。
    pic: Rect,
}

impl Anchor {
    /// 在参考图上提取角点。`pic` 是实际含有图像的区域；落在它之外的角点会被丢弃，
    /// 以免锚定在空白瓦片上。
    pub fn new(reference_gray: &Mat, pic: Rect) -> opencv::Result<Self> {
        let mut corners = Vector::<Point2f>::new();
        good_features_to_track_def(reference_gray, &mut corners, REF_CORNERS, 0.01, 8.0)?;
        let mut kept = Vector::<Point2f>::new();
        for c in corners.iter() {
            if pic.contains_point(c.x as f64, c.y as f64) {
                kept.push(c);
            }
        }
        Ok(Self {
            corners: kept,
            gray: reference_gray.clone(),
            pic,
        })
    }

    /// 从资源包的预计算列表（`.corner`，见 `tools/pack.py`）读出的角点。
    ///
    /// 检测是确定性的，所以这些点与 [`Anchor::new`] 会找到的完全相同 —— 但在 4096×4096 的
    /// 参考图上找它们要花 230–280 ms，而锁定每次加载未缓存的参考图都要付这笔开销。
    /// 落在 `pic` 之外的角点在这里同样会被丢弃，所以列表也不会锚定在空白瓦片上。
    pub fn from_corners(reference_gray: &Mat, pic: Rect, corners: &[(f32, f32)]) -> Self {
        let mut kept = Vector::<Point2f>::new();
        for &(x, y) in corners {
            if pic.contains_point(x as f64, y as f64) {
                kept.push(Point2f::new(x, y));
            }
        }
        Self {
            corners: kept,
            gray: reference_gray.clone(),
            pic,
        }
    }

    pub fn corners(&self) -> usize {
        self.corners.len()
    }

    /// 参考图的图像范围。
    pub fn pic(&self) -> Rect {
        self.pic
    }
}

/// 跟踪步骤从锚点角点上学到了什么。
///
/// 一个角点能否通过正反校验，是该角点在特定地图上的属性，而不是帧的属性：在真实的蓝门
/// 地图上实测，上一帧存活的角点在平移 4 px 后下一帧 100 % 仍存活，40 px 后 96 %，
/// 缩放 2 % 后 98 %。所以一步只尝试上一次校验通过的角点加上其余角点的 [`ROTATION`] 分之一，
/// 而不是视野内的全部角点：在那张地图上点数减半、光流少三分之一，内点数不变。
#[derive(Clone, Debug, Default)]
pub struct Memory {
    /// 通过上一次校验的角点在锚点角点表中的下标。
    verified: Vec<u32>,
    /// 下一步重试其余角点中的哪一个切片。
    rotation: usize,
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 全部忘掉：下一步尝试视野内的全部角点。
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 通过上一次校验的角点数。
    pub fn verified(&self) -> usize {
        self.verified.len()
    }

    /// 一步校验出了 `verified`。没有跑光流的一步 —— 静止帧 —— 什么都不校验，也不改动记忆。
    fn learn(&mut self, verified: &[u32]) {
        if verified.is_empty() {
            return;
        }
        self.verified.clear();
        self.verified.extend_from_slice(verified);
        self.rotation = (self.rotation + 1) % ROTATION.max(1);
    }

    /// 下一步尝试哪些锚点角点，按下标给出：已校验的那些，加上其余角点中每隔 [`ROTATION`]
    /// 取一个。没有已校验的角点时没什么可省的，所以全部角点都试。
    fn candidates(&self, corners: usize) -> Vec<bool> {
        let mut keep = vec![false; corners];
        if self.verified.is_empty() {
            return vec![true; corners];
        }
        for &i in &self.verified {
            if let Some(k) = keep.get_mut(i as usize) {
                *k = true;
            }
        }
        for (i, k) in keep.iter_mut().enumerate() {
            if i % ROTATION.max(1) == self.rotation {
                *k = true;
            }
        }
        keep
    }
}

/// 针对参考图跟踪一帧。
///
/// `frame_gray` 是缩放到长边为 `WORK_SIZE` 的地图视图；`work_scale` 把它的像素换算回
/// 全分辨率屏幕像素。`masks` 是工作图像素下的面板矩形，不参与拟合。`prev` 是上一个变换，
/// 与返回的变换在同一空间。`memory` 把上一次校验通过的角点带进这一步，并接收这一步通过的
/// 那些。
#[allow(clippy::too_many_arguments)]
pub fn step(
    anchor: &Anchor,
    frame_gray: &Mat,
    work_scale: f64,
    masks: &[Rect],
    prev: Similarity,
    last_frame: Option<&Mat>,
    memory: &mut Memory,
) -> opencv::Result<Option<Track>> {
    let mut verified = Vec::new();
    // 先用记住的角点。没有记住的角点时、投影到帧内可用来拟合变换的角点太少时、
    // 或者它们拟合不出变换时，改用视野内的全部角点。
    if memory.verified.len() >= MIN_INLIERS as usize {
        let keep = memory.candidates(anchor.corners.len());
        let tried = step_at(anchor, frame_gray, work_scale, masks, prev, last_frame, LK_LEVELS, Some(&keep), false, &mut verified)?;
        if let Some(t) = tried {
            memory.learn(&verified);
            return Ok(Some(tag(t, Attempt::Remembered)));
        }
        verified.clear();
    }
    let first = step_at(anchor, frame_gray, work_scale, masks, prev, last_frame, LK_LEVELS, None, false, &mut verified)?;
    if let Some(t) = first {
        memory.learn(&verified);
        return Ok(Some(tag(t, Attempt::All)));
    }
    verified.clear();
    // 常规深度下跟丢：放弃变换之前先用更深的金字塔重试一次。
    let deep = step_at(anchor, frame_gray, work_scale, masks, prev, last_frame, LK_DEEP_LEVELS, None, false, &mut verified)?;
    if let Some(t) = deep {
        memory.learn(&verified);
        return Ok(Some(tag(t, Attempt::Deep)));
    }
    if prev.scale * work_scale < FLAT_RATIO {
        // 参考图被缩小时的兜底：在去掉局部均值的图上跑同样的一步。只在其它所有尝试都跟丢的
        // 帧上运行，所以在已经跟丢的帧上只多花一步，回报最多是把一次重新锁定变成一次跟踪。
        verified.clear();
        let flat = step_at(anchor, frame_gray, work_scale, masks, prev, last_frame, LK_LEVELS, None, true, &mut verified)?;
        if let Some(t) = flat {
            memory.learn(&verified);
            return Ok(Some(tag(t, Attempt::Flat)));
        }
        return Ok(None);
    }
    Ok(None)
}

/// [`step`] 的单次尝试版本：常规深度、视野内的全部角点、不做静止检查、不重试。
///
/// 给「只想知道这张参考图在这一帧上能不能站得住」的调用方用：地图的另一图层在拖动时每个已
/// 定位的帧都要被问一次，而 [`step`] 在它站不住时要把四次尝试跑完 —— 实测蓝门地下最广档
/// 93 ms（已锁定图层自己的跟踪是 15 ms），`probe` 是 31–33 ms。那 93 ms 期间地图继续移动，
/// 下一帧的位移翻倍，光流随即跟丢。
///
/// 接受条件与 [`step`] 相同（[`MIN_INLIERS`]、[`MAX_RESIDUAL`]）。不记也不读角点记忆：每次
/// 都试全部角点，调用方要的只是一个「站不站得住」的答案。
pub fn probe(
    anchor: &Anchor,
    frame_gray: &Mat,
    work_scale: f64,
    masks: &[Rect],
    prev: Similarity,
) -> opencv::Result<Option<Track>> {
    let mut verified = Vec::new();
    let mut t = step_at(anchor, frame_gray, work_scale, masks, prev, None, LK_LEVELS, None, false, &mut verified)?;
    if let Some(track) = t.as_mut() {
        *track = tag(*track, Attempt::All);
    }
    Ok(t)
}

/// 对同一帧做局部光流精化：从 `prev` 出发强制跑光流拟合（跳过静止检查，也不用角点记忆收窄候选），
/// 串联两轮 [`step_at`] 让扭曲起点跟着最新拟合走，把 SIFT 粗拟合留下的像素级残差一次收干净。
///
/// 给初锁采纳与初锁后的头两帧用：锁定第 0 帧必须直接贴合地图本身，而不是等跟踪器后续帧
/// 慢慢逼近。只在已确认锁定的图层与视野内使用，图层归属校验仍由调用方负责。
pub fn refine(
    anchor: &Anchor,
    frame_gray: &Mat,
    work_scale: f64,
    masks: &[Rect],
    prev: Similarity,
) -> opencv::Result<Option<Track>> {
    let mut verified = Vec::new();
    let Some(first) = step_at(
        anchor,
        frame_gray,
        work_scale,
        masks,
        prev,
        None,
        LK_LEVELS,
        None,
        false,
        &mut verified,
    )?
    else {
        return Ok(None);
    };
    verified.clear();
    let second = step_at(
        anchor,
        frame_gray,
        work_scale,
        masks,
        first.transform,
        None,
        LK_LEVELS,
        None,
        false,
        &mut verified,
    )?;
    Ok(Some(tag(second.unwrap_or(first), Attempt::All)))
}

/// 标明 `t` 是由哪种尝试产生的。静止帧什么都没跑，不管请求的是哪一种。
fn tag(t: Track, attempt: Attempt) -> Track {
    Track {
        attempt: if t.still { Attempt::Still } else { attempt },
        ..t
    }
}

#[allow(clippy::too_many_arguments)]
fn step_at(
    anchor: &Anchor,
    frame_gray: &Mat,
    work_scale: f64,
    masks: &[Rect],
    prev: Similarity,
    last_frame: Option<&Mat>,
    levels: i32,
    // 要尝试哪些锚点角点，按下标给出；`None` 表示全部。
    keep: Option<&[bool]>,
    // 光流之前去掉两幅图的局部均值。
    flat: bool,
    // 接收被接受的那次迭代中通过校验的角点下标。
    verified: &mut Vec<u32>,
) -> opencv::Result<Option<Track>> {
    let t0 = Instant::now();

    // 静止帧：整步跳过。
    let mut stages = [0.0f64; 7];
    let t_still = Instant::now();
    let mut change = Change::default();
    if let Some(last) = last_frame {
        let between = Change::between(frame_gray, last)?;
        if let Some(c) = between {
            change = c;
        }
        // 尺寸不同的图无法比较，所以它们永远不是同一视图。
        if between.is_some() && change.ratio() < STILL_RATIO {
            stages[5] = t_still.elapsed().as_secs_f64() * 1000.0;
            return Ok(Some(Track {
                transform: prev,
                inliers: 0,
                residual: 0.0,
                iterations: 0,
                points: 0,
                pairs: 0,
                work_scale,
                shift: 0.0,
                attempt: Attempt::All,
                appearance: Appearance::default(),
                change,
                millis: t0.elapsed().as_secs_f64() * 1000.0,
                still: true,
                stages,
            }));
        }
    }
    stages[5] = t_still.elapsed().as_secs_f64() * 1000.0;

    // 这一帧的金字塔在这一步里只建一次，四次光流调用共用。
    let t_pyramid = Instant::now();
    let frame_flat = if flat { Some(flatten(frame_gray)?) } else { None };
    let frame_pyramid = lk_pyramid(frame_flat.as_ref().unwrap_or(frame_gray), levels)?;
    stages[1] += t_pyramid.elapsed().as_secs_f64() * 1000.0;
    let mut best: Option<Track> = None;
    let mut transform = prev;
    for iteration in 1..=2u32 {
        // 每次迭代都用当前变换扭曲参考图，并把角点重新投影过去。第二遍的作用是：缩放动画
        // 之后第一次拟合留下的残差超过 1 px，用它重新扭曲一次就能把余量消掉。
        let t_warp = Instant::now();
        let mut warped = Mat::default();
        warp_affine(
            &anchor.gray,
            &mut warped,
            &transform_matrix(transform, work_scale),
            Size::new(frame_gray.cols(), frame_gray.rows()),
            opencv::imgproc::INTER_LINEAR,
            opencv::core::BORDER_CONSTANT,
            opencv::core::Scalar::all(0.0),
        )?;
        stages[0] += t_warp.elapsed().as_secs_f64() * 1000.0;

        // 用同一个变换投影参考图角点，以决定哪些可用，但保留原始的参考图像素：`Similarity`
        // 把参考图像素映射到屏幕像素，所以拟合必须从参考图坐标出发。
        let t_project = Instant::now();
        // 先收进普通向量，再各用一次调用交出去：把 3000 个点一个一个推进 OpenCV 向量，
        // 就是跨绑定层的 3000 次调用。
        let mut src: Vec<Point2f> = Vec::with_capacity(anchor.corners.len());
        let mut refs: Vec<Point2f> = Vec::with_capacity(anchor.corners.len());
        let mut idxs: Vec<u32> = Vec::with_capacity(anchor.corners.len());
        for (i, c) in anchor.corners.iter().enumerate() {
            if keep.is_some_and(|k| !k.get(i).copied().unwrap_or(true)) {
                continue;
            }
            let (x, y) = transform.to_screen(c.x as f64, c.y as f64);
            let (wx, wy) = (x * work_scale, y * work_scale);
            if wx < 0.0 || wy < 0.0 || wx >= frame_gray.cols() as f64 || wy >= frame_gray.rows() as f64 {
                continue;
            }
            if masks.iter().any(|m| m.contains_point(wx, wy)) {
                continue;
            }
            src.push(Point2f::new(wx as f32, wy as f32));
            refs.push(c);
            idxs.push(i as u32);
        }
        if src.len() < MIN_INLIERS as usize {
            break;
        }
        let src = Vector::<Point2f>::from_slice(&src);
        stages[6] += t_project.elapsed().as_secs_f64() * 1000.0;

        // 正向与反向光流；一个点能回到原处才算有效。每个方向只建一次扭曲后参考图的金字塔，
        // 两遍共用。
        let t_pyramid = Instant::now();
        let warped_flat = if flat { Some(flatten(&warped)?) } else { None };
        let warped_pyramid = lk_pyramid(warped_flat.as_ref().unwrap_or(&warped), levels)?;
        stages[1] += t_pyramid.elapsed().as_secs_f64() * 1000.0;
        let t_forward = Instant::now();
        let (next, status) = flow(&warped_pyramid, &frame_pyramid, &src, levels)?;
        stages[2] += t_forward.elapsed().as_secs_f64() * 1000.0;
        // 反向那一遍只在正向保留下来的点上跑：正向跟丢的点无论反向怎么说都会被丢弃，
        // 把它们再流回去是白费功夫。真实地图上有一半的点正向就丢了。
        let t_backward = Instant::now();
        let mut kept_src = Vector::<Point2f>::new();
        let mut kept_next = Vector::<Point2f>::new();
        let mut kept_refs: Vec<Point2f> = Vec::new();
        let mut kept_idx: Vec<u32> = Vec::new();
        for i in 0..src.len() {
            // `calcOpticalFlowPyrLK` 跟踪住该点时把状态置为 1，跟丢时置为 0。
            if status.get(i)? == 0 {
                continue;
            }
            kept_src.push(src.get(i)?);
            kept_next.push(next.get(i)?);
            kept_refs.push(refs[i]);
            kept_idx.push(idxs[i]);
        }
        let (back, _) = flow(&frame_pyramid, &warped_pyramid, &kept_next, levels)?;
        stages[3] += t_backward.elapsed().as_secs_f64() * 1000.0;
        let mut pairs: Vec<(Point2f, Point2f)> = Vec::new();
        let mut survivors: Vec<u32> = Vec::new();
        for i in 0..kept_src.len() {
            let s = kept_src.get(i)?;
            let b = back.get(i)?;
            // 正反误差：点必须回到它出发的地方。若改从 `next` 量起，就变成比较两次光流的
            // 结果，任何只要动了一点的点都会通过。
            if ((s.x - b.x) as f64).hypot((s.y - b.y) as f64) >= FB_MAX {
                continue;
            }
            // 源点是参考图像素下的参考图角点；目标点是它在帧里到达的位置，工作像素。
            pairs.push((kept_refs[i], kept_next.get(i)?));
            survivors.push(kept_idx[i]);
        }
        if pairs.len() < MIN_INLIERS as usize {
            break;
        }
        verified.clear();
        verified.extend_from_slice(&survivors);

        let t_fit = Instant::now();
        let Some(fit) = fit_similarity(&pairs, work_scale)? else {
            break;
        };
        stages[4] += t_fit.elapsed().as_secs_f64() * 1000.0;
        // 工作图中心移动了多远：比较上一个变换把该点放在哪里、拟合又把它放在哪里。这一步在
        // 区域相对像素下工作，所以距离以屏幕像素计。
        let (cx, cy) = (frame_gray.cols() as f64 / 2.0, frame_gray.rows() as f64 / 2.0);
        let (rx, ry) = ((cx - prev.tx) / prev.scale, (cy - prev.ty) / prev.scale);
        let (nx, ny) = fit.0.to_screen(rx, ry);
        let shift = (nx - cx).hypot(ny - cy);
        let t = Track {
            transform: fit.0,
            inliers: fit.1,
            residual: fit.2,
            iterations: iteration,
            points: src.len() as i32,
            pairs: pairs.len() as i32,
            work_scale,
            shift,
            attempt: Attempt::All,
            appearance: Appearance::default(),
            change,
            millis: t0.elapsed().as_secs_f64() * 1000.0,
            still: false,
            stages,
        };
        // 下一次迭代用这次拟合来扭曲。
        transform = fit.0;
        best = Some(t);
        if t.residual <= RETRY_RESIDUAL && t.inliers >= MIN_INLIERS {
            break;
        }
    }

    match best {
        Some(t) if t.inliers >= MIN_INLIERS && t.residual <= MAX_RESIDUAL => Ok(Some(t)),
        _ => Ok(None),
    }
}

/// `frame_gray` 与「用 `transform` 扭曲后的参考图」相比如何，按 [`Appearance`] 给出。
///
/// 两幅图都在图像范围内每隔一个像素采样，并按边长 [`APPEARANCE_BLOCK`] 的块取平均；
/// 被掩膜碰到的块不参与，帧没有纹理的块也不参与 —— 游戏自己的面板、叠加层的标记以及地图上
/// 平坦的一片，都说明不了正在显示的是哪个图层。除以参考图自身的离散度，才让这个阈值适用于
/// 每张地图、每个缩放档；游戏把地图渲染得比参考图更暗或更亮这一点没有做校正，也不需要：
/// 在实机画面上，帧的块是参考图的 0.49 到 0.97 倍，全部都通过。
///
/// 可评判的内容太少时返回 `None`：范围太小、空闲块太少，或参考图在那里是平的。
pub fn appearance(
    anchor: &Anchor,
    frame_gray: &Mat,
    transform: Similarity,
    work_scale: f64,
    masks: &[Rect],
) -> opencv::Result<Option<Appearance>> {
    appearance_with_bounds(anchor, frame_gray, transform, work_scale, masks, anchor.pic)
}

/// 与 [`appearance`] 相同，但外观采样矩形由调用方指定（如参考图实际非黑内容外框 `content`，
/// 避免参考图四周大面积黑边稀释外观相关性或制造无纹理平坦块导致无法评判）。
pub fn appearance_with_bounds(
    anchor: &Anchor,
    frame_gray: &Mat,
    transform: Similarity,
    work_scale: f64,
    masks: &[Rect],
    bounds: Rect,
) -> opencv::Result<Option<Appearance>> {
    let (w, h) = (frame_gray.cols(), frame_gray.rows());
    // 图像范围换成工作像素，向内收一个像素以免比较到扭曲自身的边缘，再截成整块。
    let to_work = |v: f64, t: f64| (v * transform.scale + t) * work_scale;
    let area = Rect::new(
        to_work(bounds.x0 as f64, transform.tx).floor() as i32 + 1,
        to_work(bounds.y0 as f64, transform.ty).floor() as i32 + 1,
        to_work(bounds.x1 as f64, transform.tx).ceil() as i32 - 1,
        to_work(bounds.y1 as f64, transform.ty).ceil() as i32 - 1,
    )
    .clipped(&Rect::new(0, 0, w, h));
    let (nx, ny) = (area.width() / APPEARANCE_BLOCK, area.height() / APPEARANCE_BLOCK);
    if nx < APPEARANCE_MIN_SIDE / APPEARANCE_BLOCK || ny < APPEARANCE_MIN_SIDE / APPEARANCE_BLOCK {
        return Ok(None);
    }
    let (bw, bh) = (nx * APPEARANCE_BLOCK, ny * APPEARANCE_BLOCK);
    let frame = Mat::roi(frame_gray, opencv::core::Rect::new(area.x0, area.y0, bw, bh))?;

    // 参考图直接扭曲进采样网格。工作像素 `p` 显示的是参考像素 `(p - t·s) / s`，其中 `s` 是每个
    // 参考像素对应的工作像素数，`t·s` 是工作偏移；采样点 `i` 是范围内帧像素 `2i` 与 `2i + 1`
    // 的均值，所以它显示参考像素 `(2i + area.x0 + 0.5 - t·s) / s`。写成从参考像素到采样下标的
    // 正向映射，就是 `i = s/2 · src + (t·s − x0 − 0.5)/2`。`warp_affine` 做双线性插值，
    // 所以参考图正好在这些采样点上被读取。
    let s = transform.scale * work_scale;
    let mut matrix = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, opencv::core::Scalar::all(0.0))?;
    *matrix.at_2d_mut::<f64>(0, 0)? = s / 2.0;
    *matrix.at_2d_mut::<f64>(0, 2)? = (transform.tx * work_scale - area.x0 as f64 - 0.5) / 2.0;
    *matrix.at_2d_mut::<f64>(1, 1)? = s / 2.0;
    *matrix.at_2d_mut::<f64>(1, 2)? = (transform.ty * work_scale - area.y0 as f64 - 0.5) / 2.0;
    let mut warped = Mat::default();
    warp_affine(
        &anchor.gray,
        &mut warped,
        &matrix,
        Size::new(bw / 2, bh / 2),
        opencv::imgproc::INTER_LINEAR,
        BORDER_CONSTANT,
        opencv::core::Scalar::all(0.0),
    )?;
    let mut sampled = Mat::default();
    resize(&frame, &mut sampled, Size::new(bw / 2, bh / 2), 0.0, 0.0, INTER_AREA)?;
    // 两幅图都去掉 [`APPEARANCE_WINDOW`] 个采样点上的局部均值：剩下的是细节，也就是切换图层
    // 会改变的东西，而游戏加上的明暗被去掉了。
    let sampled = without_local_mean(&sampled, APPEARANCE_WINDOW)?;
    let warped = without_local_mean(&warped, APPEARANCE_WINDOW)?;

    // 哪些块算数：没有掩膜碰到的那些。
    let (nx, ny) = (nx as usize, ny as usize);
    let mut free = vec![true; nx * ny];
    for m in masks {
        // 工作像素下的掩膜，落到容纳它第一个和最后一个像素的块上。
        let bx0 = (m.x0 - area.x0).div_euclid(APPEARANCE_BLOCK).clamp(0, nx as i32 - 1);
        let bx1 = (m.x1 - 1 - area.x0).div_euclid(APPEARANCE_BLOCK).clamp(0, nx as i32 - 1);
        let by0 = (m.y0 - area.y0).div_euclid(APPEARANCE_BLOCK).clamp(0, ny as i32 - 1);
        let by1 = (m.y1 - 1 - area.y0).div_euclid(APPEARANCE_BLOCK).clamp(0, ny as i32 - 1);
        if m.x1 <= area.x0 || m.y1 <= area.y0 || m.x0 >= area.x0 + bw || m.y0 >= area.y0 + bh {
            continue;
        }
        for by in by0..=by1 {
            for bx in bx0..=bx1 {
                free[by as usize * nx + bx as usize] = false;
            }
        }
    }

    // 块求和，以及方差和协方差所需的三个乘积，一遍算完。
    let (hw, side) = (bw as usize / 2, APPEARANCE_BLOCK as usize / 2);
    let (mut sw, mut sr, mut sww, mut srr, mut swr) = (vec![0u64; nx * ny], vec![0u64; nx * ny], vec![0u64; nx * ny], vec![0u64; nx * ny], vec![0u64; nx * ny]);
    for y in 0..bh as usize / 2 {
        let frame_row = sampled.at_row::<u8>(y as i32)?;
        let ref_row = warped.at_row::<u8>(y as i32)?;
        let row = y / side * nx;
        for x in 0..hw {
            let (a, b) = (u64::from(frame_row[x]), u64::from(ref_row[x]));
            let i = row + x / side;
            sw[i] += a;
            sr[i] += b;
            sww[i] += a * a;
            srr[i] += b * b;
            swr[i] += a * b;
        }
    }
    let n = (side * side) as f64;
    let (mut sum_r, mut sum_rr, mut free_blocks) = (0u64, 0u64, 0usize);
    for (i, f) in free.iter().enumerate() {
        if *f {
            sum_r += sr[i];
            sum_rr += srr[i];
            free_blocks += 1;
        }
    }
    if free_blocks < APPEARANCE_MIN_BLOCKS {
        return Ok(None);
    }
    let mean_r = sum_r as f64 / (free_blocks as f64 * n);
    let std = (sum_rr as f64 / (free_blocks as f64 * n) - mean_r * mean_r).max(0.0).sqrt();
    if std < 1.0 {
        return Ok(None);
    }

    // 空闲块当中帧有纹理的那些。
    let mut judged: Vec<(f64, f64)> = Vec::with_capacity(free_blocks);
    for (i, f) in free.iter().enumerate() {
        let (mw, mr) = (sw[i] as f64 / n, sr[i] as f64 / n);
        if *f && sww[i] as f64 / n - mw * mw >= APPEARANCE_VARIANCE {
            judged.push((mw, mr));
        }
    }
    if judged.len() < APPEARANCE_MIN_BLOCKS {
        return Ok(None);
    }
    let count = judged.len() as f64;
    let (aw, ar) = (
        judged.iter().map(|(w, _)| w).sum::<f64>() / count,
        judged.iter().map(|(_, r)| r).sum::<f64>() / count,
    );
    let (mut abs, mut cov, mut vw, mut vr) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (w, r) in &judged {
        let (dw, dr) = (w - aw, r - ar);
        abs += (w - r).abs();
        cov += dw * dr;
        vw += dw * dw;
        vr += dr * dr;
    }
    if vw <= 0.0 || vr <= 0.0 {
        return Ok(None);
    }
    // 在参考图有纹理的块上算同样的相关系数：这些块的匹配情况才是「正在显示哪个图层」
    // 这个问题真正关心的。
    let mut ref_textured: Vec<(f64, f64)> = Vec::with_capacity(free_blocks);
    for (i, f) in free.iter().enumerate() {
        if !*f {
            continue;
        }
        let (mw, mr) = (sw[i] as f64 / n, sr[i] as f64 / n);
        if srr[i] as f64 / n - mr * mr >= APPEARANCE_VARIANCE {
            ref_textured.push((mw, mr));
        }
    }
    let reference_blocks = ref_textured.len();
    let reference_correlation = if reference_blocks >= REFERENCE_MIN_BLOCKS {
        let c = reference_blocks as f64;
        let (fw, fr) = (
            ref_textured.iter().map(|(w, _)| w).sum::<f64>() / c,
            ref_textured.iter().map(|(_, r)| r).sum::<f64>() / c,
        );
        let (mut cov, mut vf, mut vrr) = (0.0f64, 0.0f64, 0.0f64);
        for (w, r) in &ref_textured {
            let (dw, dr) = (w - fw, r - fr);
            cov += dw * dr;
            vf += dw * dw;
            vrr += dr * dr;
        }
        if vf > 0.0 && vrr > 0.0 {
            cov / (vf * vrr).sqrt()
        } else {
            0.0
        }
    } else {
        0.0
    };
    Ok(Some(Appearance {
        mismatch: abs / count / std,
        correlation: cov / (vw * vr).sqrt(),
        reference_correlation,
        reference_blocks,
    }))
}

/// `image` 减去它在 `window` 上的局部均值，以 128 为中心。
fn without_local_mean(image: &Mat, window: i32) -> opencv::Result<Mat> {
    let mut mean = Mat::default();
    blur_def(image, &mut mean, Size::new(window, window))?;
    let mut out = Mat::default();
    add_weighted_def(image, 1.0, &mean, -1.0, 128.0, &mut out)?;
    Ok(out)
}

/// `image` 减去它在 [`FLAT_WINDOW`] 上的局部均值，以 128 为中心。
fn flatten(image: &Mat) -> opencv::Result<Mat> {
    without_local_mean(image, FLAT_WINDOW)
}

/// 从 `from` 到 `to` 的正向光流，两者的金字塔已建好，每个点带一个状态标志。
fn flow(
    from: &Vector<Mat>,
    to: &Vector<Mat>,
    pts: &Vector<Point2f>,
    levels: i32,
) -> opencv::Result<(Vector<Point2f>, Vector<u8>)> {
    // 每次调用都有自己的输出缓冲区，所以反向那一遍看不到正向的结果。
    let mut next = pts.clone();
    let mut status = Vector::<u8>::new();
    let mut err = Vector::<f32>::new();
    let criteria = TermCriteria::new(
        TermCriteria_Type::COUNT as i32 | TermCriteria_Type::EPS as i32,
        30,
        0.01,
    )?;
    calc_optical_flow_pyr_lk(
        from,
        to,
        pts,
        &mut next,
        &mut status,
        &mut err,
        Size::new(LK_WIN, LK_WIN),
        levels,
        criteria,
        0,
        1e-4,
    )?;
    Ok((next, status))
}

/// 一幅图的 LK 金字塔：该图及其 `levels` 层缩小副本，连同它们的导数。
/// `calcOpticalFlowPyrLK` 每次调用都会重算同样的金字塔，除非直接给它一个，而一帧要跑四次
/// 光流调用。
fn lk_pyramid(image: &Mat, levels: i32) -> opencv::Result<Vector<Mat>> {
    let mut pyramid = Vector::<Mat>::new();
    build_optical_flow_pyramid(
        image,
        &mut pyramid,
        Size::new(LK_WIN, LK_WIN),
        levels,
        true,
        BORDER_REFLECT_101,
        BORDER_CONSTANT,
        true,
    )?;
    Ok(pyramid)
}

/// 在全分辨率屏幕像素下，对点对拟合相似变换。
///
/// 返回变换、内点数与均方根残差。
fn fit_similarity(
    pairs: &[(Point2f, Point2f)],
    work_scale: f64,
) -> opencv::Result<Option<(Similarity, i32, f64)>> {
    // 点对是（参考图像素下的参考图角点，它在工作像素下到达的位置）。`Similarity` 把参考图
    // 像素映射到屏幕像素，所以只转换目标点；源点已经在正确的空间里。
    let mut src = Vector::<Point2f>::new();
    let mut dst = Vector::<Point2f>::new();
    for (a, b) in pairs {
        src.push(*a);
        dst.push(Point2f::new(
            (b.x as f64 / work_scale) as f32,
            (b.y as f64 / work_scale) as f32,
        ));
    }
    let mut mask = Mat::default();
    // 只用 RANSAC：它判定哪些点对在 `RANSAC_PX` 之内一致。模型本身来自下面的
    // `scale_translation`，而不是这里返回的矩阵。
    let model = opencv::calib3d::estimate_affine_partial_2d(
        &src,
        &dst,
        &mut mask,
        opencv::calib3d::RANSAC,
        RANSAC_PX,
        2000,
        0.99,
        0,
    )?;
    if model.empty() {
        return Ok(None);
    }
    let inliers = opencv::core::count_non_zero(&mask)?;
    if inliers < MIN_INLIERS {
        return Ok(None);
    }
    let mut kept = Vec::with_capacity(pairs.len());
    for i in 0..pairs.len() {
        kept.push(*mask.at_2d::<u8>(i as i32, 0)? != 0);
    }
    scale_translation(&src, &dst, &kept)
}

/// 在 `kept` 标出的点对上做最小二乘 `dst = scale · src + (tx, ty)`。
///
/// 跟踪器只做缩放加平移 —— [`Similarity`]、扭曲、投影和残差全都不含旋转 —— 所以拟合也不能
/// 带旋转。`estimate_affine_partial_2d` 拟合四个参数，其中就有旋转，而它的旋转以参考图的
/// 原点为轴，离地图视图很远：在 buried-city 那帧上（2026-12-13），$0.03^\circ$ 变成了
/// 1.8 屏幕像素的平移，在该模型去掉旋转的投影上量出的残差是 965 个内点上 1.77 px，
/// 而这个拟合在同样的内点上是 0.36 px。跟踪器因此拒绝了一次本来正确的锁定。
///
/// `src` 和 `dst` 都在屏幕像素下。返回变换、所用点对数，以及这些点对上的均方根残差。
fn scale_translation(
    src: &Vector<Point2f>,
    dst: &Vector<Point2f>,
    kept: &[bool],
) -> opencv::Result<Option<(Similarity, i32, f64)>> {
    let (mut ax, mut ay, mut bx, mut by, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0usize);
    for i in 0..src.len() {
        if !kept[i] {
            continue;
        }
        let (a, b) = (src.get(i)?, dst.get(i)?);
        ax += a.x as f64;
        ay += a.y as f64;
        bx += b.x as f64;
        by += b.y as f64;
        n += 1;
    }
    if n < MIN_INLIERS as usize {
        return Ok(None);
    }
    let (ax, ay, bx, by) = (ax / n as f64, ay / n as f64, bx / n as f64, by / n as f64);
    let (mut num, mut den) = (0.0f64, 0.0f64);
    for i in 0..src.len() {
        if !kept[i] {
            continue;
        }
        let (a, b) = (src.get(i)?, dst.get(i)?);
        let (dx, dy) = (a.x as f64 - ax, a.y as f64 - ay);
        let (ex, ey) = (b.x as f64 - bx, b.y as f64 - by);
        num += dx * ex + dy * ey;
        den += dx * dx + dy * dy;
    }
    // 所有点对都落在同一个点上：没有可沿之缩放的方向。
    if den <= 0.0 {
        return Ok(None);
    }
    let scale = num / den;
    if scale <= 0.0 {
        return Ok(None);
    }
    let transform = Similarity {
        scale,
        tx: bx - scale * ax,
        ty: by - scale * ay,
    };
    let mut sum = 0.0f64;
    for i in 0..src.len() {
        if !kept[i] {
            continue;
        }
        let (a, b) = (src.get(i)?, dst.get(i)?);
        let (x, y) = transform.to_screen(a.x as f64, a.y as f64);
        sum += (x - b.x as f64).powi(2) + (y - b.y as f64).powi(2);
    }
    Ok(Some((transform, n as i32, (sum / n as f64).sqrt())))
}

/// 把参考图扭曲到工作图上的 2x3 矩阵。
fn transform_matrix(t: Similarity, work_scale: f64) -> Mat {
    let s = t.scale * work_scale;
    let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, opencv::core::Scalar::all(0.0))
        .expect("2x3 matrix");
    *m.at_2d_mut::<f64>(0, 0).expect("cell") = s;
    *m.at_2d_mut::<f64>(0, 2).expect("cell") = t.tx * work_scale;
    *m.at_2d_mut::<f64>(1, 1).expect("cell") = s;
    *m.at_2d_mut::<f64>(1, 2).expect("cell") = t.ty * work_scale;
    m
}

/// 两幅工作图之间的平均绝对差，按 8 位灰阶计。
///
/// 对被跟踪的图只需一个阈值：单通道时均值只有一个值，旧的三通道求和再除以三得到的
/// 就是均值本身。
fn mean_abs_diff(a: &Mat, b: &Mat) -> Option<f64> {
    if a.size().ok() != b.size().ok() {
        return None;
    }
    let mut diff = Mat::default();
    opencv::core::absdiff(a, b, &mut diff).ok()?;
    let mean = opencv::core::mean(&diff, &opencv::core::no_array()).ok()?;
    let channels = a.channels().max(1) as f64;
    Some((0..a.channels().max(1) as usize).map(|c| mean[c]).sum::<f64>() / channels)
}

/// 两幅探测图是否显示同一个地图视图。
///
/// 公开出来，是为了让引擎能分辨一个地图视图自上次探测以来是否变过；对同一个视图再探测
/// 一次只会再次落空。
pub fn unchanged(a: &Mat, b: &Mat) -> bool {
    mean_abs_diff(a, b).is_some_and(|d| d < PROBE_UNCHANGED_DIFF)
}

/// 只建一次参考金字塔；留给想复用它的调用方。
pub fn pyramid(gray: &Mat) -> opencv::Result<Vec<Mat>> {
    let mut out = Vector::<Mat>::new();
    build_pyramid(gray, &mut out, PYRAMID_LEVELS, opencv::core::BORDER_REFLECT_101)?;
    Ok(out.iter().collect())
}

/// 把一帧 BGR 转为灰度。
pub fn to_gray(frame: &Mat) -> opencv::Result<Mat> {
    let mut gray = Mat::default();
    cvt_color(frame, &mut gray, COLOR_BGR2GRAY, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT)?;
    Ok(gray)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::core::Scalar;
    use opencv::imgproc::{INTER_AREA, resize};

    fn gray_of(w: i32, h: i32, f: impl Fn(i32, i32) -> u8) -> Mat {
        let mut m = Mat::new_rows_cols_with_default(h, w, opencv::core::CV_8U, Scalar::all(0.0)).unwrap();
        for y in 0..h {
            for x in 0..w {
                *m.at_2d_mut::<u8>(y, x).unwrap() = f(x, y);
            }
        }
        m
    }

    /// 一张有纹理的参考图：没有纹理就没有可跟踪的角点。
    fn textured(w: i32, h: i32) -> Mat {
        gray_of(w, h, |x, y| {
            let v = (x * 37 + y * 17) % 251;
            let w2 = (x / 7 * 13 + y / 5 * 29) % 199;
            (v ^ w2) as u8
        })
    }

    #[test]
    fn the_warp_matrix_scales_the_transform_into_working_pixels() {
        let t = Similarity {
            scale: 2.0,
            tx: 10.0,
            ty: 20.0,
        };
        let m = transform_matrix(t, 0.5);
        assert_eq!(*m.at_2d::<f64>(0, 0).unwrap(), 1.0);
        assert_eq!(*m.at_2d::<f64>(0, 2).unwrap(), 5.0);
        assert_eq!(*m.at_2d::<f64>(1, 1).unwrap(), 1.0);
        assert_eq!(*m.at_2d::<f64>(1, 2).unwrap(), 10.0);
    }

    #[test]
    fn corners_outside_the_picture_extent_are_dropped() {
        let g = textured(400, 400);
        // 只有左半边有图像。
        let anchor = Anchor::new(&g, Rect::new(0, 0, 200, 400)).unwrap();
        assert!(anchor.corners() > 0, "the textured half must yield corners");
        for c in anchor.corners.iter() {
            assert!(c.x < 200.0, "corner {} is outside the picture extent", c.x);
        }
    }

    #[test]
    fn precomputed_corners_are_the_ones_the_detector_finds() {
        // 资源包存下角点，这样加载时不必在 4096 px 的图上跑 goodFeaturesToTrack
        // （230–280 ms）。它们必须与检测器本会找到的点完全相同。
        let g = textured(400, 400);
        let pic = Rect::new(0, 0, 400, 400);
        let detected = Anchor::new(&g, pic).unwrap();
        let listed: Vec<(f32, f32)> = detected.corners.iter().map(|c| (c.x, c.y)).collect();
        assert!(!listed.is_empty());
        let rebuilt = Anchor::from_corners(&g, pic, &listed);
        assert_eq!(rebuilt.corners(), detected.corners());
        for i in 0..detected.corners.len() {
            let (a, b) = (detected.corners.get(i).unwrap(), rebuilt.corners.get(i).unwrap());
            assert_eq!((a.x, a.y), (b.x, b.y), "corner {i}");
        }
    }

    #[test]
    fn precomputed_corners_outside_the_picture_extent_are_dropped_too() {
        let g = textured(200, 200);
        let pic = Rect::new(0, 0, 100, 100);
        let last = Anchor::from_corners(&g, pic, &[(10.0, 10.0), (150.0, 10.0), (10.0, 150.0)]);
        assert_eq!(last.corners(), 1, "only the point inside the picture extent is kept");
        let first = last.corners.get(0).unwrap();
        assert_eq!((first.x, first.y), (10.0, 10.0));
    }

    #[test]
    fn a_frame_identical_to_the_last_one_is_still() {
        let a = textured(200, 200);
        let b = a.clone();
        assert!(unchanged(&a, &b));
    }

    #[test]
    fn a_moved_frame_is_not_still() {
        let a = textured(200, 200);
        let b = gray_of(200, 200, |x, _y| if x < 100 { 255 } else { 0 });
        assert!(!unchanged(&a, &b));
    }

    #[test]
    fn still_compares_only_equal_sizes() {
        let a = textured(200, 200);
        let b = textured(100, 100);
        assert!(!unchanged(&a, &b));
    }

    #[test]
    fn the_distance_between_two_frames_does_not_depend_on_their_contrast() {
        // 同样的亚像素位移，分别作用在一张明亮的图和一张对比度只有它五分之一的图上：
        // 平均差相差五倍，比值几乎不变。
        let full = textured(400, 400);
        let mut dim = full.clone();
        for y in 0..dim.rows() {
            for x in 0..dim.cols() {
                let p = dim.at_2d::<u8>(y, x).unwrap();
                *dim.at_2d_mut::<u8>(y, x).unwrap() = (*p / 5) as u8;
            }
        }
        let shifted = |src: &Mat| {
            let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
            *m.at_2d_mut::<f64>(0, 0).unwrap() = 1.0;
            *m.at_2d_mut::<f64>(0, 2).unwrap() = 0.5;
            *m.at_2d_mut::<f64>(1, 1).unwrap() = 1.0;
            let mut out = Mat::default();
            warp_affine(src, &mut out, &m, Size::new(src.cols(), src.rows()), opencv::imgproc::INTER_LINEAR, BORDER_REFLECT_101, Scalar::all(0.0)).unwrap();
            out
        };
        let a = Change::between(&shifted(&full), &full).unwrap().unwrap();
        let b = Change::between(&shifted(&dim), &dim).unwrap().unwrap();
        assert!((a.ratio() - b.ratio()).abs() < 0.15 * a.ratio(), "ratio {} against {}", a.ratio(), b.ratio());
        // 一个单位的比值代表多少像素取决于纹理：真实地图每像素 0.93，这个合成图案是 1.6。
        // 与纹理无关的是两种对比度下比值相同，上面已断言；这里的上下界只说明半个像素的
        // 位移明显高于静止阈值。
        assert!(a.ratio() > 4.0 * STILL_RATIO && a.ratio() < 2.0, "ratio {} for half a pixel", a.ratio());
        // 完全相同的帧距离为零；尺寸不同则根本无从比较。
        assert_eq!(Change::between(&full, &full).unwrap().unwrap().ratio(), 0.0);
        assert!(Change::between(&full, &textured(100, 100)).unwrap().is_none());
        // 一张纯色图发生了变化，没有梯度可作判断依据：距离为无穷大。
        let flat = gray_of(100, 100, |_, _| 7);
        assert!(Change::between(&flat, &gray_of(100, 100, |_, _| 9)).unwrap().unwrap().ratio().is_infinite());
    }

    #[test]
    fn the_candidates_are_the_verified_corners_and_one_slice_of_the_rest() {
        let mut m = Memory::new();
        assert_eq!(m.verified(), 0);
        assert!(m.candidates(100).iter().all(|k| *k), "a fresh memory tries every corner");

        // 三个已校验的角点；下一步的切片偏移为 1：1、9、…、97。
        m.learn(&[3, 7, 40]);
        let k = m.candidates(100);
        assert_eq!(k.iter().filter(|k| **k).count(), 3 + 13, "{k:?}");
        assert!(k[3] && k[7] && k[40] && k[1] && k[9] && !k[0] && !k[2], "{k:?}");

        // 再下一步把切片往后移。
        m.learn(&[3]);
        let k = m.candidates(100);
        assert!(k[2] && k[3] && !k[1], "{k:?}");
        assert_eq!(m.verified(), 1);

        // 静止帧什么都不校验，也不改动记忆。
        m.learn(&[]);
        assert_eq!(m.verified(), 1);

        m.clear();
        assert!(m.candidates(100).iter().all(|k| *k), "a cleared memory tries every corner");
        assert_eq!(m.verified(), 0);
    }

    /// 把参考图缩小到 `ratio` 倍大小，就像缩小后的地图显示的那样，并叠上一层明暗：
    /// 增益从中间的 1.0 降到四角的 `edge`。
    fn reduced(reference: &Mat, ratio: f64, edge: f64) -> (Mat, Similarity) {
        let size = Size::new(
            (reference.cols() as f64 * ratio).round() as i32,
            (reference.rows() as f64 * ratio).round() as i32,
        );
        let mut frame = Mat::default();
        resize(reference, &mut frame, size, 0.0, 0.0, INTER_AREA).expect("resize");
        let (w, h) = (frame.cols(), frame.rows());
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f64 / w as f64 - 0.5, y as f64 / h as f64 - 0.5);
                let gain = 1.0 - (1.0 - edge) * (dx * dx + dy * dy) * 2.0;
                let p = frame.at_2d_mut::<u8>(y, x).expect("pixel");
                *p = (*p as f64 * gain).round().clamp(0.0, 255.0) as u8;
            }
        }
        (frame, Similarity { scale: ratio, tx: 0.0, ty: 0.0 })
    }

    #[test]
    fn a_shaded_zoomed_out_frame_is_rescued_by_removing_the_local_mean() {
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let mut verified: Vec<u32> = Vec::new();

        // 同一帧去掉明暗：普通光流能跟踪住它。没有这一段，测试可能因为与明暗无关的原因
        // 而通过。
        let (plain, prev) = reduced(&g, 0.45, 1.0);
        let tracked = step_at(&anchor, &plain, 1.0, &[], prev, None, LK_LEVELS, None, false, &mut verified)
            .unwrap()
            .expect("the unshaded frame tracks with the plain flow");
        assert!(tracked.inliers >= MIN_INLIERS, "inliers {}", tracked.inliers);

        // 加上明暗后，普通光流在两种深度下都会跟丢。
        let (shaded, prev) = reduced(&g, 0.45, 0.35);
        assert!(
            step_at(&anchor, &shaded, 1.0, &[], prev, None, LK_LEVELS, None, false, &mut verified).unwrap().is_none(),
            "the plain flow must lose the shaded frame, or the rescue proves nothing"
        );
        assert!(
            step_at(&anchor, &shaded, 1.0, &[], prev, None, LK_DEEP_LEVELS, None, false, &mut verified).unwrap().is_none(),
            "the deep retry must lose it too, or the rescue is not the last resort"
        );

        // `step` 把它救回来，并落在构造这一帧时所用的变换上。
        let t = step(&anchor, &shaded, 1.0, &[], prev, None, &mut Memory::new())
            .unwrap()
            .expect("the last resort tracks the shaded frame");
        assert!(t.inliers >= MIN_INLIERS, "inliers {}", t.inliers);
        assert!(t.residual <= MAX_RESIDUAL, "residual {}", t.residual);
        assert_eq!(t.attempt, Attempt::Flat, "the step that tracked it is the last resort");
        assert!((t.transform.scale - prev.scale).abs() < 0.005, "scale {}", t.transform.scale);
        assert!(t.transform.tx.abs() < 0.5 && t.transform.ty.abs() < 0.5, "translation {}", t.transform.tx);

        // 去除本身。常数偏移被完全去掉，常数增益 `g` 只缩放剩下的部分：
        // `flatten(g·x) = g·flatten(x) + 128·(1 − g)`，只差舍入误差。
        // 这正是 Lucas–Kanade 所不变的；被去掉的是缓慢的梯度。
        let flat = flatten(&shaded).expect("flatten");
        assert_eq!(flat.size().unwrap(), shaded.size().unwrap());
        let mut half = shaded.clone();
        for y in 0..shaded.rows() {
            for x in 0..shaded.cols() {
                let p = shaded.at_2d::<u8>(y, x).unwrap();
                *half.at_2d_mut::<u8>(y, x).unwrap() = ((*p as f64 + 20.0) * 0.5).round() as u8;
            }
        }
        let flat_half = flatten(&half).expect("flatten");
        let mut expected = Mat::default();
        opencv::core::add_weighted_def(&flat, 0.5, &flat, 0.0, 64.0, &mut expected).expect("expected");
        let mut diff = Mat::default();
        opencv::core::absdiff(&flat_half, &expected, &mut diff).expect("diff");
        let mean = opencv::core::mean(&diff, &opencv::core::no_array()).expect("mean");
        assert!(mean[0] < 1.5, "a constant gain and offset must leave only rounding, got {}", mean[0]);
        // 而且带明暗那一帧自身的梯度也没了：剩下的是居中的，均值为 128。
        let centre = opencv::core::mean(&flat, &opencv::core::no_array()).expect("mean");
        assert!((centre[0] - 128.0).abs() < 3.0, "the flattened image is centred on 128, got {}", centre[0]);
    }

    #[test]
    fn the_last_resort_is_not_tried_when_the_reference_is_enlarged() {
        // 参考图放大到两倍：普通光流能跟踪住它，没有东西被救，因为没有东西跟丢。这个测试
        // 钉住的是条件：高于 FLAT_RATIO 时失败的一步直接返回 `None` 而不做额外重试，
        // 而在这里用带 `flat` 的 `step_at` 本可以救回来。
        let g = textured(400, 400);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 400, 400)).expect("anchor");
        let prev = Similarity { scale: 2.0, tx: -200.0, ty: -200.0 };
        let mut frame = Mat::new_rows_cols_with_default(400, 400, opencv::core::CV_8U, Scalar::all(0.0)).unwrap();
        opencv::imgproc::warp_affine(
            &g, &mut frame, &transform_matrix(prev, 1.0), Size::new(400, 400),
            opencv::imgproc::INTER_LINEAR, BORDER_CONSTANT, Scalar::all(0.0),
        ).expect("warp");
        let t = step(&anchor, &frame, 1.0, &[], prev, None, &mut Memory::new()).unwrap().expect("tracks");
        assert!(prev.scale >= FLAT_RATIO, "this frame is above the ratio");
        assert_ne!(t.attempt, Attempt::Flat, "the last resort is not tried above the ratio");
        assert!(t.inliers >= MIN_INLIERS, "inliers {}", t.inliers);
    }

    #[test]
    fn a_shift_of_a_third_of_a_pixel_is_not_still_at_any_contrast() {
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let mut dim = g.clone();
        for y in 0..dim.rows() {
            for x in 0..dim.cols() {
                let p = dim.at_2d::<u8>(y, x).unwrap();
                *dim.at_2d_mut::<u8>(y, x).unwrap() = (*p / 5) as u8;
            }
        }
        let prev = Similarity { scale: 1.0, tx: 0.0, ty: 0.0 };
        let shifted = |src: &Mat| {
            let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
            *m.at_2d_mut::<f64>(0, 0).unwrap() = 1.0;
            *m.at_2d_mut::<f64>(0, 2).unwrap() = 1.0 / 3.0;
            *m.at_2d_mut::<f64>(1, 1).unwrap() = 1.0;
            let mut out = Mat::default();
            warp_affine(src, &mut out, &m, Size::new(src.cols(), src.rows()), opencv::imgproc::INTER_LINEAR, BORDER_REFLECT_101, Scalar::all(0.0)).unwrap();
            out
        };
        for (label, src) in [("full contrast", &g), ("a fifth of it", &dim)] {
            let frame = shifted(src);
            let change = Change::between(&frame, src).unwrap().unwrap();
            assert!(change.ratio() > STILL_RATIO, "{label}: r {} is not still", change.ratio());
            // 无论对比度如何，离三分之一像素远的一帧绝不会被当作静止而跳过：这一步要么
            // 跟踪住它，要么跟丢。变暗的纹理能否被跟踪住，取决于跟踪器的能力，而不是这条
            // 规则的：那里的取值是 0..=51 的整数，算不上地图。
            if let Some(t) = step(&anchor, &frame, 1.0, &[], prev, Some(src), &mut Memory::new()).unwrap() {
                assert!(!t.still, "{label}: a third of a pixel is not still");
            }
            // 同一帧再来一次，与自己比较，是静止的。
            let again = step(&anchor, &frame, 1.0, &[], prev, Some(&frame), &mut Memory::new()).unwrap().expect("still");
            assert!(again.still, "{label}: an identical frame is still");
        }
        // 全对比度的那一帧被跟踪住，并且落在它被平移到的位置。
        let t = step(&anchor, &shifted(&g), 1.0, &[], prev, Some(&g), &mut Memory::new()).unwrap().expect("tracked");
        assert!((t.shift - 1.0 / 3.0).abs() < 0.15, "tracked shift {}, expected a third of a pixel", t.shift);
    }

    #[test]
    fn refine_converges_a_perturbed_initial_lock_even_on_a_still_frame() {
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let truth = Similarity { scale: 1.2, tx: -60.0, ty: 35.0 };
        let mut frame = Mat::new_rows_cols_with_default(800, 800, opencv::core::CV_8U, Scalar::all(0.0)).unwrap();
        warp_affine(
            &g,
            &mut frame,
            &transform_matrix(truth, 1.0),
            Size::new(800, 800),
            opencv::imgproc::INTER_LINEAR,
            BORDER_REFLECT_101,
            Scalar::all(0.0),
        )
        .expect("warp");

        // 初锁粗拟合带了 (+6, -5) 像素平移误差：跟踪器因帧未变化判为 still 而直接返回 prev，
        // 而 `refine` 跳过静止检查直接光流拟合，必须把 (+6, -5) 的偏差收掉。
        let perturbed = Similarity { scale: truth.scale, tx: truth.tx + 6.0, ty: truth.ty - 5.0 };
        let ordinary = step(&anchor, &frame, 1.0, &[], perturbed, Some(&frame), &mut Memory::new())
            .unwrap()
            .expect("still step returns prev");
        assert!(ordinary.still);
        assert!((ordinary.transform.tx - perturbed.tx).abs() < 1e-9);

        let refined = refine(&anchor, &frame, 1.0, &[], perturbed)
            .unwrap()
            .expect("refine succeeds");
        assert!(!refined.still);
        assert!(refined.inliers >= MIN_INLIERS, "inliers {}", refined.inliers);
        // 在参考图四角与中心量测屏幕投影误差，均须远小于扰动前的 6 px。
        for (rx, ry) in [(100.0, 100.0), (500.0, 120.0), (150.0, 520.0), (450.0, 480.0), (300.0, 300.0)] {
            let (ex, ey) = truth.to_screen(rx, ry);
            let (gx, gy) = refined.transform.to_screen(rx, ry);
            let err = (ex - gx).hypot(ey - gy);
            assert!(err <= 2.0, "point ({rx},{ry}) error {err:.3} px > 2.0 after refine");
        }
    }

    #[test]
    fn a_similarity_fit_recovers_a_known_shift() {
        // 网格上的点，平移 (3, -2) 并缩放 1.5 倍。
        let mut pairs = Vec::new();
        for i in 0..8 {
            for j in 0..8 {
                let (x, y) = (i as f32 * 10.0, j as f32 * 10.0);
                pairs.push((
                    Point2f::new(x, y),
                    Point2f::new(1.5 * x + 3.0, 1.5 * y - 2.0),
                ));
            }
        }
        let (t, inliers, residual) = fit_similarity(&pairs, 1.0).unwrap().expect("fit");
        assert!(inliers >= MIN_INLIERS, "inliers {inliers}");
        assert!((t.scale - 1.5).abs() < 1e-3, "scale {}", t.scale);
        assert!((t.tx - 3.0).abs() < 1e-2, "tx {}", t.tx);
        assert!((t.ty + 2.0).abs() < 1e-2, "ty {}", t.ty);
        assert!(residual < 0.5, "residual {residual}");
    }

    #[test]
    fn a_fit_with_too_few_points_is_rejected() {
        let pairs: Vec<(Point2f, Point2f)> = (0..10)
            .map(|i| {
                let p = Point2f::new(i as f32 * 5.0, i as f32 * 3.0);
                (p, p)
            })
            .collect();
        assert!(fit_similarity(&pairs, 1.0).unwrap().is_none());
    }

    /// 一帧，其上的点绕参考图原点旋转 0.03°，离视图 2000 px —— 这正是 buried-city 截屏
    /// 显示出来的情况（2026-12-13）。保留旋转、再按无旋转投影的拟合，会让视图落在偏
    /// 1.8 px 的位置并把它报成残差，这正是当初跟踪器拒绝那次锁定的原因。
    #[test]
    fn a_slightly_rotated_view_far_from_the_origin_is_fitted_without_the_rotation() {
        let theta = 0.03f64.to_radians();
        let mut pairs = Vec::new();
        for i in 0..10 {
            for j in 0..9 {
                let (x, y) = (1400.0 + i as f64 * 88.0, 800.0 + j as f64 * 87.0);
                let (rx, ry) = (x * theta.cos() - y * theta.sin(), x * theta.sin() + y * theta.cos());
                pairs.push((
                    Point2f::new(x as f32, y as f32),
                    Point2f::new((1.6 * rx - 2227.6) as f32, (1.6 * ry - 1330.3) as f32),
                ));
            }
        }
        let (t, inliers, residual) = fit_similarity(&pairs, 1.0).unwrap().expect("fit");
        assert!(inliers >= MIN_INLIERS, "inliers {inliers}");
        assert!(residual < 0.5, "residual {residual}: the fit does not describe its own points");
        // 视图中心必须落在这些点所决定的位置上。
        let (cx, cy) = (1796.0, 1148.0);
        let (px, py) = t.to_screen(cx, cy);
        let (ex, ey) = {
            let (rx, ry) = (cx * theta.cos() - cy * theta.sin(), cx * theta.sin() + cy * theta.cos());
            (1.6 * rx - 2227.6, 1.6 * ry - 1330.3)
        };
        assert!((px - ex).hypot(py - ey) < 0.3, "the view's middle is {:.2} px off", (px - ex).hypot(py - ey));
    }

    #[test]
    fn the_reference_pyramid_has_the_requested_depth() {
        let g = textured(400, 400);
        let p = pyramid(&g).unwrap();
        assert_eq!(p.len(), (PYRAMID_LEVELS + 1) as usize);
    }

    #[test]
    fn a_still_frame_returns_the_previous_transform() {
        let g = textured(400, 400);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 400, 400)).unwrap();
        let frame = textured(400, 400);
        let prev = Similarity {
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        let t = step(&anchor, &frame, 1.0, &[], prev, Some(&frame), &mut Memory::new())
            .unwrap()
            .expect("still step");
        assert!(t.still);
        assert_eq!(t.attempt, Attempt::Still);
        assert_eq!(t.change.diff, 0.0, "identical frames differ by nothing");
        assert_eq!(t.change.ratio(), 0.0);
        assert_eq!(t.transform, prev);
        assert_eq!(t.iterations, 0);
    }

    /// 参考图在 `transform` 下的一帧，就像已锁定的地图显示的那样。
    fn shown(reference: &Mat, transform: Similarity, size: Size) -> Mat {
        let mut frame = Mat::default();
        warp_affine(
            reference,
            &mut frame,
            &transform_matrix(transform, 1.0),
            size,
            opencv::imgproc::INTER_LINEAR,
            BORDER_CONSTANT,
            Scalar::all(0.0),
        )
        .expect("warp");
        frame
    }

    #[test]
    fn a_frame_that_shows_the_reference_agrees_with_it() {
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let frame = shown(&g, transform, Size::new(700, 660));
        let a = appearance(&anchor, &frame, transform, 1.0, &[])
            .unwrap()
            .expect("a frame of the reference is judged");
        assert!(a.agrees(), "{a:?}");
        // 为什么要两个度量：用与参考图相同的方式构造出来的图，其块统计量也相同，所以它的
        // 不匹配度和参考图自身的一帧一样小 —— 只有相关系数能把它区分开。在真实图层上，
        // 不匹配度才是首先把它们分开的东西（0.55 对 0.67 及以上）；单靠任何一个阈值都不够。
        let other = textured(700, 660);
        let far = appearance(&anchor, &other, transform, 1.0, &[]).unwrap().expect("judged");
        assert!(far.mismatch < MAX_MISMATCH, "same statistics: {far:?}");
        assert!(far.correlation < 0.5 * MIN_CORRELATION, "{far:?}");
        assert!(!far.agrees(), "{far:?}");
    }

    #[test]
    fn a_frame_of_another_picture_does_not_agree_with_the_reference() {
        // 两张统计量相同、细节布局也相同的纹理 —— 第二张是第一张的镜像，这正是画在同一个
        // 轮廓上的另一图层在角点看来时的样子。这项校验不能被它骗过。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let mut mirrored = Mat::default();
        opencv::core::flip(&g, &mut mirrored, 1).expect("flip");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let frame = shown(&mirrored, transform, Size::new(700, 660));
        let a = appearance(&anchor, &frame, transform, 1.0, &[])
            .unwrap()
            .expect("judged");
        assert!(!a.agrees(), "another picture must not agree: {a:?}");
    }

    #[test]
    fn the_overlays_own_markers_do_not_count_against_the_reference() {
        // 叠加层画在地图不动的一帧上的东西：盖在地图上的徽标。被掩掉之后它们根本不参与
        // 评判；不掩的话就会参与。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let mut frame = shown(&g, transform, Size::new(700, 660));
        let mut badges = Vec::new();
        for by in 0..6 {
            for bx in 0..6 {
                let (x0, y0) = (60 + bx * 100, 50 + by * 96);
                let rect = Rect::new(x0, y0, x0 + 32, y0 + 32);
                opencv::imgproc::rectangle(
                    &mut frame,
                    opencv::core::Rect::new(rect.x0, rect.y0, rect.width(), rect.height()),
                    Scalar::all(255.0),
                    -1,
                    opencv::imgproc::LINE_8,
                    0,
                )
                .expect("rectangle");
                badges.push(rect);
            }
        }
        let unmasked = appearance(&anchor, &frame, transform, 1.0, &[]).unwrap().expect("judged");
        assert!(!unmasked.agrees(), "36 white badges must count against the frame: {unmasked:?}");
        let masked = appearance(&anchor, &frame, transform, 1.0, &badges).unwrap().expect("judged");
        assert!(masked.agrees(), "masked, the same frame agrees: {masked:?}");
    }

    #[test]
    fn the_reference_textured_correlation_tells_two_layers_apart() {
        // 一张地图的两个图层共用轮廓，所以其中一个图层的一帧，在另一个图层有纹理的块上
        // 可能与它相关（也可能不相关）—— 这个度量改为读取参考图自己有纹理的块，
        // 而来自另一图层的图与这些块并不匹配。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let frame = shown(&g, transform, Size::new(700, 660));
        let a = appearance(&anchor, &frame, transform, 1.0, &[]).unwrap().expect("judged");
        assert!(a.reference_blocks >= REFERENCE_MIN_BLOCKS, "{a:?}");
        assert!(a.reference_correlation > 0.8, "{a:?}");
        let mut mirrored = Mat::default();
        opencv::core::flip(&g, &mut mirrored, 1).expect("flip");
        let other = shown(&mirrored, transform, Size::new(700, 660));
        let b = appearance(&anchor, &other, transform, 1.0, &[]).unwrap().expect("judged");
        assert!(
            b.reference_correlation < 0.5 * a.reference_correlation,
            "another layer must correlate worse: own {a:?}, other {b:?}"
        );
    }

    #[test]
    fn masks_can_leave_few_enough_reference_blocks_for_the_layer_comparison() {
        // 最广缩放下，叠加层自己的标记盖住了大部分参考图纹理块（蓝门地下：没有面板遮挡的
        // 有 105 块，掩掉标记后剩 26 块）。在那里这项比较仍然必须能给出答案 ——
        // 这一帧就是同一张参考图。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let frame = shown(&g, transform, Size::new(700, 660));
        let full = appearance(&anchor, &frame, transform, 1.0, &[]).unwrap().expect("judged");
        let mut masks = Vec::new();
        for by in 0..6 {
            for bx in 0..6 {
                let (x0, y0) = (60 + bx * 100, 50 + by * 96);
                masks.push(Rect::new(x0, y0, x0 + 32, y0 + 32));
            }
        }
        let masked = appearance(&anchor, &frame, transform, 1.0, &masks).unwrap().expect("judged");
        assert!(masked.reference_blocks < full.reference_blocks, "the masks take blocks away");
        assert!(masked.reference_blocks >= REFERENCE_MIN_BLOCKS, "{masked:?}");
        assert!(masked.reference_correlation > 0.5, "{masked:?}");
    }

    #[test]
    fn appearance_needs_something_to_judge() {
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let transform = Similarity { scale: 1.0, tx: 0.0, ty: 0.0 };
        // 一帧纯色：没有任何帧有纹理的块。
        let flat = gray_of(700, 660, |_, _| 40);
        assert!(appearance(&anchor, &flat, transform, 1.0, &[]).unwrap().is_none());
        // 视图太小：块数少于下限。
        let small = shown(&g, transform, Size::new(48, 48));
        assert!(appearance(&anchor, &small, transform, 1.0, &[]).unwrap().is_none());
        // 视图被掩膜盖满：空闲块少于下限。
        let frame = shown(&g, transform, Size::new(700, 660));
        let all = vec![Rect::new(0, 0, 700, 660)];
        assert!(appearance(&anchor, &frame, transform, 1.0, &all).unwrap().is_none());
    }

    #[test]
    fn a_frame_without_enough_projected_corners_yields_nothing() {
        let g = textured(400, 400);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 400, 400)).unwrap();
        // 上一个变换把参考图放到了屏幕外很远的地方。
        let prev = Similarity {
            scale: 1.0,
            tx: 100_000.0,
            ty: 100_000.0,
        };
        let frame = textured(400, 400);
        assert!(step(&anchor, &frame, 1.0, &[], prev, None, &mut Memory::new()).unwrap().is_none());
    }

    #[test]
    fn a_probe_tracks_the_frame_it_is_shown() {
        // `probe` 是 `step` 的单次尝试版本：常规深度、全部角点、不做静止检查、不重试。它在
        // 跟踪路径上被用来问另一图层「你站得住吗」，所以站得住时必须给出与 `step` 相同的结果。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let prev = Similarity { scale: 1.0, tx: 4.0, ty: -3.0 };
        let frame = shown(&g, prev, Size::new(800, 800));
        let t = probe(&anchor, &frame, 1.0, &[], prev)
            .unwrap()
            .expect("the frame shows the reference");
        assert!(!t.still, "a probe never runs a still check");
        assert_eq!(t.attempt, Attempt::All, "a probe is one plain attempt");
        assert!(t.inliers >= MIN_INLIERS, "inliers {}", t.inliers);
        assert!(t.residual <= MAX_RESIDUAL, "residual {}", t.residual);
        assert!((t.transform.tx - prev.tx).abs() < 0.5 && (t.transform.ty - prev.ty).abs() < 0.5, "{:?}", t.transform);
    }

    #[test]
    fn a_probe_that_does_not_stand_does_not_retry() {
        // 另一图层在这一帧上站不住：`probe` 直接给 `None`。`step` 会用更深的金字塔与去掉局部
        // 均值的图再试两遍 —— 在蓝门地下最广档实测那三次尝试共 93 ms（`probe` 31–33 ms，已锁定
        // 图层自己的跟踪 15 ms）；那 93 ms 期间地图继续移动，下一帧的位移翻倍，光流随即跟丢。
        //
        // 这里构造的帧让 `step` 的重试确实能救回来（否则这个测试只证明了 `probe` 跟丢），
        // 而 `probe` 不重试。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let mut verified = Vec::new();
        let (shaded, prev) = reduced(&g, 0.45, 0.35);
        // 前提：`step` 的重试救得回来这一帧，而常规深度的单次尝试跟丢。
        assert!(
            step_at(&anchor, &shaded, 1.0, &[], prev, None, LK_LEVELS, None, false, &mut verified).unwrap().is_none(),
            "the plain attempt must lose the shaded frame, or the test proves nothing"
        );
        assert!(
            step(&anchor, &shaded, 1.0, &[], prev, None, &mut Memory::new()).unwrap().is_some(),
            "the retries must rescue the frame, or the test proves nothing"
        );
        assert!(probe(&anchor, &shaded, 1.0, &[], prev).unwrap().is_none());
    }

    #[test]
    fn a_probe_of_another_picture_cannot_beat_the_reference_itself() {
        // 跟踪路径上另一图层是用 `probe` 拟合的，所以「拟合成功」不等于「图层对」：光流会把
        // 轮廓的角点从这一张参考图跟踪到画在同一个轮廓上的另一张上。判图层的是拟合之后的
        // `appearance`，而它必须分得开 —— 否则另一图层会在每次比较里凭一次成功的拟合把正确的
        // 图层挤掉，点位撤下又重锁，正是要修的那种闪烁。
        let g = textured(800, 800);
        let anchor = Anchor::new(&g, Rect::new(0, 0, 800, 800)).expect("anchor");
        let mut mirrored = Mat::default();
        opencv::core::flip(&g, &mut mirrored, 1).expect("flip");
        let transform = Similarity { scale: 0.8, tx: 20.0, ty: 10.0 };
        let own = shown(&g, transform, Size::new(700, 660));
        let other = shown(&mirrored, transform, Size::new(700, 660));
        let truth = appearance(&anchor, &own, transform, 1.0, &[]).unwrap().expect("judged");
        assert!(truth.reference_correlation > 0.8, "{truth:?}");
        // 另一图层按自己的条件拟合（`probe`），然后在同一个视图上量外观。
        let fit = probe(&anchor, &other, 1.0, &[], transform)
            .unwrap()
            .expect("the flow follows the outline of the other picture");
        let rival = appearance(&anchor, &other, fit.transform, 1.0, &[]).unwrap().expect("judged");
        assert!(
            rival.reference_correlation < 0.5 * truth.reference_correlation,
            "another picture fitted on its own terms must correlate far worse: rival {rival:?}, own {truth:?}"
        );
        assert!(!rival.agrees(), "another picture must not agree with this reference: {rival:?}");
    }

}
