//! 离线拖动 / 缩放序列：用外部截图的界面外壳 + 数据包里的参考图合成带 ground truth 的帧序列，
//! 驱动引擎，统计失锁。
//!
//! 截图、数据包都不入库，这里只有测试代码。素材来自：
//!
//! - `ARCRADAR_DATA_DIR`（默认 `<仓库根>/data`，再试 `<仓库根>/../data`）—— 只读使用；
//! - `ARCRADAR_SCREENSHOTS_DIR`（默认 `<仓库根>/screenshots`，再试 `<仓库根>/../screenshots`）
//!   —— 必须含 `ARCRADAR_DRAG_FRAMES` 列出的帧（逗号分隔）；
//! - `ARCRADAR_DRAG_BADGES` —— 每帧画多少个叠加层徽标（默认 79）；
//! - `ARCRADAR_DRAG_SECONDS` —— 脚本总时长，秒（默认 12，即历史记录的 12 s 窗口）；
//! - `ARCRADAR_DRAG_STEPS` —— 覆盖默认脚本：`标签:秒:vx:vy:整步缩放倍数;…`；
//! - `ARCRADAR_DRAG_RATIO` —— 先用滚轮动画把地图缩到的工作图 ratio（默认 0，不缩放）；
//! - `ARCRADAR_DRAG_SHADE` —— 地图图像相对参考图的亮度系数（默认从截图实测）；
//! - `ARCRADAR_DRAG_SWITCH_AT` —— 在第几秒把地图换成同图另一图层的参考图（模拟按 E 换层）；
//! - `ARCRADAR_DRAG_REPORT` —— 给出路径时把逐帧记录写成 CSV。写到哪里由调用方决定，测试
//!   自己在仓库里什么都不写。
//!
//! 缺素材时整组跳过并打印一行说明。合成的帧只存在于内存里。
//!
//! 这是一个**报告**而不是通过/失败的断言：统计量打印出来，由读它的人判断。实机上「12 s 内
//! 9–11 次失锁」是历史记录里的数字，而这里合成的序列只是它的离线替身 —— 合成方式见下，
//! 它没有游戏里的换层动画、鼠标加速度和截图延迟。用它比较改动前后是可靠的；用它判断「实机
//! 一定不再闪」不是。
//!
//! ## 合成方式
//!
//! 截图只提供**界面外壳**：面板边框、HUD、图例 —— 它们在游戏里不随地图移动，而图例是地图门控
//! 读取的东西；外壳的地图区域先换成面板底色。地图图像本身从数据包的参考图按 ground truth
//! 变换渲染进面板：游戏在每个缩放档显示的都是同一张参考图（缩小用面积滤波），所以任何缩放与
//! 任何平移都能合成，而把截图再缩小只会在地图图像之外露出面板底色 —— 那是截图里没有、实机上
//! 也不会出现的东西。
//!
//! 地图图像的亮度按截图实测值相对参考图缩放（游戏把地图画得比参考图暗）。
//!
//! 叠加层的徽标按**引擎上一帧给出的变换**画进帧里，并把它们的矩形作为 `SelfCapture` 报给
//! 引擎 —— 引擎跟错时徽标也画错，掩膜随之过期，这正是实机上「拖动中图层校验看到过期掩膜」的
//! 处境。引擎没有变换时徽标不画。
//!
//! 地图按**实际经过的墙钟时间**移动：引擎一步花 250 ms，下一帧地图就走 250 ms 的位移。实机上
//! 地图在引擎处理上一帧期间继续移动，最广档的失锁正是这样来的。
//!
//! ## 统计量
//!
//! 失锁次数、无锁帧数（点位撤下的帧数）、最长无锁段、每次重锁耗用的帧数与毫秒、各类跟踪尝试
//! 的次数、内点分布（最少 / 中位数 / 低于 2 倍采纳门的步数）、慢步数、变换与 ground truth 的
//! 误差、换层后引擎锁到哪一层。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, Frame, SelfCapture};
use arcradar_core::layout::{Layout, Rect};
use arcradar_core::lock::Similarity;
use arcradar_core::track::{Attempt, MIN_INLIERS};
use opencv::core::{Mat, Point, Scalar, Size, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
use opencv::imgproc::{INTER_AREA, INTER_LINEAR, INTER_NEAREST, circle, cvt_color, warp_affine};
use opencv::prelude::*;

const DATA_ENV: &str = "ARCRADAR_DATA_DIR";
const SHOTS_ENV: &str = "ARCRADAR_SCREENSHOTS_DIR";
const REPORT_ENV: &str = "ARCRADAR_DRAG_REPORT";

/// 徽标直径，单位为参考像素；与 `render::size_for` 的 16 一致。
const BADGE_REF_PX: f64 = 16.0;
/// 地图面板边框线与图例左缘留出来的固定像素。
const EDGE: i32 = 3;
/// 一步超过这个毫秒数就算「慢步」：地图在这段时间里继续移动，下一帧的位移随之变大。
const SLOW_STEP_MS: f64 = 120.0;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("仓库根")
        .to_path_buf()
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn env_f64(name: &str) -> Option<f64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

fn pick(dirs: &[PathBuf], marker: &str) -> Option<PathBuf> {
    dirs.iter().find(|d| d.join(marker).is_file()).cloned()
}

fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = env_path(DATA_ENV) {
        return dir.join("manifest.json").is_file().then_some(dir);
    }
    let root = repo_root();
    pick(&[root.join("data"), root.join("../data")], "manifest.json")
}

fn shots_dir() -> Option<PathBuf> {
    if let Some(dir) = env_path(SHOTS_ENV) {
        return dir.is_dir().then_some(dir);
    }
    let root = repo_root();
    pick(&[root.join("screenshots"), root.join("../screenshots")], "index.json")
}

/// 默认只跑最广档的那一帧：3440×1440 的蓝门地下层，工作图 ratio 0.286 —— 19 张实机截图里
/// ratio 最高的一张，也是历史记录里失锁的那一层。
fn frames_to_run() -> Vec<String> {
    match std::env::var("ARCRADAR_DRAG_FRAMES") {
        Ok(v) if !v.trim().is_empty() => v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        _ => vec!["raid_blue-gate_L0_plain_02.png".to_string()],
    }
}

fn badge_count() -> usize {
    std::env::var("ARCRADAR_DRAG_BADGES").ok().and_then(|v| v.parse().ok()).unwrap_or(79)
}

/// 脚本总时长，秒。历史记录的窗口是 12 s。
fn total_seconds() -> f64 {
    env_f64("ARCRADAR_DRAG_SECONDS").unwrap_or(12.0)
}

/// 目标「工作图 ratio」；0 表示不缩放。
fn target_ratio() -> f64 {
    env_f64("ARCRADAR_DRAG_RATIO").unwrap_or(0.0)
}

/// 第几秒换层；`None` 表示不换。
fn switch_at() -> Option<f64> {
    env_f64("ARCRADAR_DRAG_SWITCH_AT").filter(|v| *v > 0.0)
}

fn load(path: &Path) -> Mat {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("无法读取 {}：{e}", path.display()));
    let buf = Vector::<u8>::from_slice(&bytes);
    let m = imdecode(&buf, IMREAD_COLOR).unwrap_or_else(|e| panic!("无法解码 {}：{e}", path.display()));
    assert!(!m.empty(), "{} 不是图像", path.display());
    m
}

/// 脚本里的一步：持续 `seconds` 秒，速度 `(vx, vy)` 屏幕像素每秒，缩放 `zoom` 是**整步的倍数**
/// （1.0 不变）——写成整步的倍数，缩放动画两段才能正好抵消。
struct Step {
    label: String,
    seconds: f64,
    vx: f64,
    vy: f64,
    zoom: f64,
}

fn step(label: &str, seconds: f64, vx: f64, vy: f64, zoom: f64) -> Step {
    Step { label: label.to_string(), seconds, vx, vy, zoom }
}

/// 正常拖动、甩动、滚轮缩放动画与斜向拖动，按 `total` 秒等比缩放。
///
/// 速度取实机量级：鼠标拖动 300 px/s、甩动 900 px/s，滚轮动画每秒约 60 % 的对数缩放。
///
/// `ARCRADAR_DRAG_STEPS` 覆盖它：`标签:秒:vx:vy:整步缩放倍数;…`。
fn drag_script(total: f64) -> Vec<Step> {
    if let Ok(text) = std::env::var("ARCRADAR_DRAG_STEPS")
        && !text.trim().is_empty()
    {
        return text
            .split(';')
            .filter(|s| !s.trim().is_empty())
            .map(|s| {
                let f: Vec<&str> = s.split(':').collect();
                assert!(f.len() == 5, "ARCRADAR_DRAG_STEPS 的一步需要 标签:秒:vx:vy:zoom，得到 {s:?}");
                step(
                    f[0],
                    f[1].parse().unwrap_or_else(|_| panic!("秒 {}", f[1])),
                    f[2].parse().unwrap_or_else(|_| panic!("vx {}", f[2])),
                    f[3].parse().unwrap_or_else(|_| panic!("vy {}", f[3])),
                    f[4].parse().unwrap_or_else(|_| panic!("zoom {}", f[4])),
                )
            })
            .collect();
    }
    let base = [
        step("settle", 0.5, 0.0, 0.0, 1.0),
        step("drag +x", 2.0, 300.0, 0.0, 1.0),
        step("drag -x", 2.0, -300.0, 0.0, 1.0),
        step("fling +x", 0.5, 900.0, 0.0, 1.0),
        step("fling -x", 0.5, -900.0, 0.0, 1.0),
        step("wheel in", 0.5, 0.0, 0.0, 1.6),
        step("wheel out", 1.5, 0.0, 0.0, 1.0 / 1.6),
        step("drag diag", 1.5, 240.0, 180.0, 1.0),
        step("drag diag back", 1.5, -240.0, -180.0, 1.0),
        step("settle", 0.5, 0.0, 0.0, 1.0),
    ];
    let sum: f64 = base.iter().map(|s| s.seconds).sum();
    let k = total / sum;
    base.into_iter()
        .map(|s| Step { label: s.label, seconds: s.seconds * k, vx: s.vx, vy: s.vy, zoom: s.zoom })
        .collect()
}

/// 把当前缩放带到目标「工作图 ratio」（每个参考像素占多少工作像素）的滚轮动画。
///
/// 历史记录里最广档失锁发生在 ratio ≈ 0.26（蓝门地下，`docs/PROGRESS.md` 2026-12-15 22:05），
/// 19 张实机截图里最广的一档是 0.286。要复现更广的档位，就用滚轮动画把地图缩到同一个 ratio
/// 再拖 —— 这也正是用户打开地图后滚到最广再拖动的顺序。
fn zoom_to(ratio: f64, target: f64) -> Vec<Step> {
    let z = target / ratio;
    if target <= 0.0 || (z - 1.0).abs() < 1e-3 {
        return Vec::new();
    }
    let seconds = (z.ln().abs() / 1.6f64.ln()).max(0.1);
    vec![
        step(if z < 1.0 { "wheel out to ratio" } else { "wheel in to ratio" }, seconds, 0.0, 0.0, z),
        step("settle after wheel", 0.3, 0.0, 0.0, 1.0),
    ]
}

/// 一帧的合成器：界面外壳（截图）、参考图（地图世界）与地图图像移动的区域。
struct Synth {
    /// 界面外壳：截图，但地图区域已经换成面板底色 —— 游戏把地图拖出视野时露出的是面板自己的
    /// 深色底，而不是另一张地图。留着截图自己的地图图像会让引擎把「地图被拖走」看成「地图没动」。
    shell: Mat,
    /// 参考图，8 位单通道。
    world: Mat,
    /// 地图图像移动的区域：地图面板之内、图例左缘以左，四周各留 [`EDGE`] 个像素给面板自己的
    /// 边框线 —— 游戏里那条线不随地图动。
    area: Rect,
}

impl Synth {
    /// 把截图的地图区域换成面板底色，量出底色。
    ///
    /// 底色取该区域里最暗的那四分之一分位：地图图像四周就是面板底色，而地图本身比它亮。
    fn blank_panel(shell: &Mat, area: &Rect) -> Mat {
        let cv = opencv::core::Rect::new(area.x0, area.y0, area.width(), area.height());
        let mut gray = Mat::default();
        cvt_color(
            &Mat::roi(shell, cv).expect("roi"),
            &mut gray,
            opencv::imgproc::COLOR_BGR2GRAY,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .expect("gray");
        let mut values: Vec<u8> = gray.data_bytes().expect("bytes").to_vec();
        values.sort_unstable();
        let bg = values.get(values.len() / 4).copied().unwrap_or(12) as f64;
        let mut out = shell.clone();
        let mut dst = Mat::roi_mut(&mut out, cv).expect("roi");
        dst.set_to(&Scalar::all(bg), &opencv::core::no_array()).expect("fill");
        out
    }

    /// 地图图像按 ground truth 变换 `t`（参考图像素 → 屏幕像素）渲染进面板。
    ///
    /// 只有 `area` 之内会变：面板边框、HUD 与图例都逐像素保持外壳 —— 游戏里地图图像是裁在
    /// 面板里的，图例浮在它上面，而图例是地图门控读取的东西。参考图之外是面板底色。
    fn frame(&self, t: Similarity, shade: f64) -> Mat {
        let (w, h) = (self.area.width(), self.area.height());
        let cv = opencv::core::Rect::new(self.area.x0, self.area.y0, w, h);
        let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
        *m.at_2d_mut::<f64>(0, 0).unwrap() = t.scale;
        *m.at_2d_mut::<f64>(1, 1).unwrap() = t.scale;
        *m.at_2d_mut::<f64>(0, 2).unwrap() = t.tx - self.area.x0 as f64;
        *m.at_2d_mut::<f64>(1, 2).unwrap() = t.ty - self.area.y0 as f64;
        // 游戏缩小时是滤波过的：缩小用面积平均，放大用双线性。直接用双线性缩小会引入合成器
        // 自己的混叠，让「参考图被缩小」这件事看起来比实机更糟。
        let interp = if t.scale < 1.0 { INTER_AREA } else { INTER_LINEAR };
        let mut warped = Mat::default();
        warp_affine(
            &self.world,
            &mut warped,
            &m,
            Size::new(w, h),
            interp,
            opencv::core::BORDER_CONSTANT,
            Scalar::all(0.0),
        )
        .expect("warp");
        // 哪些目标像素真的采到了参考图：其余的露出面板底色。
        let ones = Mat::new_rows_cols_with_default(self.world.rows(), self.world.cols(), opencv::core::CV_8U, Scalar::all(255.0)).unwrap();
        let mut mask = Mat::default();
        warp_affine(
            &ones,
            &mut mask,
            &m,
            Size::new(w, h),
            INTER_NEAREST,
            opencv::core::BORDER_CONSTANT,
            Scalar::all(0.0),
        )
        .expect("mask");
        if shade != 1.0 {
            let mut shaded = Mat::default();
            warped.convert_to(&mut shaded, -1, shade, 0.0).expect("shade");
            warped = shaded;
        }
        let mut colour = Mat::default();
        cvt_color(&warped, &mut colour, opencv::imgproc::COLOR_GRAY2BGR, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT)
            .expect("gray2bgr");
        // 只覆盖采到了参考图的像素：其余位置保持外壳自己的面板底色。目标已经是尺寸与类型都对
        // 的外壳区域，所以带掩膜的拷贝只写被掩到的像素，不会留下未初始化的内存。
        let mut out = self.shell.clone();
        {
            let mut dst = Mat::roi_mut(&mut out, cv).expect("roi");
            colour.copy_to_masked(&mut dst, &mask).expect("copy");
        }
        out
    }

    /// 截图中地图图像的亮度相对「按 `t` 扭曲后的参考图」的比值。
    ///
    /// 只在参考图**有内容**的像素上量（空白瓦片与面板底色都是黑的，会把比值拉高）：历史记录里
    /// 实测帧的块是参考图的 0.49 到 0.97 倍（`track.rs` 的 `appearance` 注释），量出来应该落在
    /// 同一个区间。
    fn shade_of(&self, t: Similarity) -> f64 {
        let (w, h) = (self.area.width(), self.area.height());
        let cv = opencv::core::Rect::new(self.area.x0, self.area.y0, w, h);
        let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
        *m.at_2d_mut::<f64>(0, 0).unwrap() = t.scale;
        *m.at_2d_mut::<f64>(1, 1).unwrap() = t.scale;
        *m.at_2d_mut::<f64>(0, 2).unwrap() = t.tx - self.area.x0 as f64;
        *m.at_2d_mut::<f64>(1, 2).unwrap() = t.ty - self.area.y0 as f64;
        let mut warped = Mat::default();
        warp_affine(
            &self.world,
            &mut warped,
            &m,
            Size::new(w, h),
            if t.scale < 1.0 { INTER_AREA } else { INTER_LINEAR },
            opencv::core::BORDER_CONSTANT,
            Scalar::all(0.0),
        )
        .expect("warp");
        let mut content = Mat::default();
        opencv::core::in_range(&warped, &Scalar::all(24.0), &Scalar::all(255.0), &mut content).expect("in_range");
        let mut gray = Mat::default();
        cvt_color(
            &Mat::roi(&self.shell, cv).expect("roi"),
            &mut gray,
            opencv::imgproc::COLOR_BGR2GRAY,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .expect("gray");
        let a = opencv::core::mean(&gray, &content).expect("mean")[0];
        let b = opencv::core::mean(&warped, &content).expect("mean")[0];
        if b <= 0.0 { 1.0 } else { (a / b).clamp(0.2, 2.0) }
    }
}

/// ground truth：屏幕' = z·(屏幕 − c) + c + d。
fn compose(t0: Similarity, z: f64, d: (f64, f64), c: (f64, f64)) -> Similarity {
    Similarity {
        scale: z * t0.scale,
        tx: z * (t0.tx - c.0) + c.0 + d.0,
        ty: z * (t0.ty - c.1) + c.1 + d.1,
    }
}

/// 伪随机但确定的参考图像素点，落在 `pic` 之内。
fn badge_points(pic: Rect, n: usize) -> Vec<(f64, f64)> {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    (0..n)
        .map(|_| {
            let x = pic.x0 as f64 + next() * (pic.width() as f64 - 1.0).max(1.0);
            let y = pic.y0 as f64 + next() * (pic.height() as f64 - 1.0).max(1.0);
            (x, y)
        })
        .collect()
}

struct Record {
    index: usize,
    step: String,
    key: Option<String>,
    attempt: Option<Attempt>,
    inliers: i32,
    residual: f64,
    points: i32,
    pairs: i32,
    shift: f64,
    change: f64,
    note: Option<String>,
    error: Option<f64>,
    scale_error: Option<f64>,
    millis: f64,
    /// 引擎三个阶段的耗时：门控、面板检测、锁定或跟踪。
    stages: [f64; 3],
    /// 跟踪一步里各阶段的耗时：扭曲参考图、建金字塔、正向光流、反向光流、拟合、静止检查、投影。
    track_stages: [f64; 7],
}

#[derive(Default)]
struct Summary {
    frames: usize,
    /// 引擎报告跟丢或图层不符的次数。
    losses: usize,
    /// 引擎没有给出 key 的帧数（点位撤下的帧数）。
    unlocked: usize,
    /// 最长的一段连续无 key 帧数。
    longest_gap: usize,
    /// 每次重锁耗用的帧数。
    relock_frames: Vec<usize>,
    /// 每次重锁耗用的毫秒。
    relock_ms: Vec<f64>,
    attempts: BTreeMap<String, usize>,
    /// 实际定位了地图的步数。
    located: usize,
    /// 其中内点数低于 2 倍采纳门的步数：跟得住，但只是勉强过线，再差一步就是失锁。
    thin: usize,
    /// 内点数的中位数与最小值。
    inliers_median: i32,
    inliers_min: i32,
    /// 超过 [`SLOW_STEP_MS`] 的步数，以及这些步之后那一帧的位移（屏幕像素）中位数。
    slow_steps: usize,
    /// 一步的耗时中位数，毫秒。
    step_ms_median: f64,
    step_ms: f64,
    error_max: f64,
    error_mean: f64,
    error_n: usize,
    /// 换层之后引擎锁到的 key，以及花了多少帧才换过去。
    switched: Option<(String, usize)>,
}

impl Summary {
    fn text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "  帧 {}，失锁 {} 次，无锁 {} 帧，最长无锁 {} 帧，重锁 {} 次（各 {} 帧）",
            self.frames,
            self.losses,
            self.unlocked,
            self.longest_gap,
            self.relock_frames.len(),
            self.relock_frames.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("/")
        );
        if !self.relock_ms.is_empty() {
            let _ = writeln!(
                s,
                "  重锁耗时（毫秒）：{}",
                self.relock_ms.iter().map(|n| format!("{n:.0}")).collect::<Vec<_>>().join("/")
            );
        }
        let mut kinds: Vec<(&String, &usize)> = self.attempts.iter().collect();
        kinds.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let _ = writeln!(
            s,
            "  跟踪尝试：{}",
            kinds.iter().map(|(a, n)| format!("{a} {n}")).collect::<Vec<_>>().join("，")
        );
        let _ = writeln!(
            s,
            "  定位 {} 步：内点中位数 {}、最少 {}；内点 < 2×采纳门（{}）的 {}/{} 步",
            self.located,
            self.inliers_median,
            self.inliers_min,
            2 * MIN_INLIERS,
            self.thin,
            self.located
        );
        let _ = writeln!(
            s,
            "  每步耗时：中位数 {:.1} ms、平均 {:.1} ms；慢步（> {:.0} ms）{} 次",
            self.step_ms_median,
            self.step_ms / self.frames.max(1) as f64,
            SLOW_STEP_MS,
            self.slow_steps
        );
        if self.error_n > 0 {
            let _ = writeln!(
                s,
                "  与 ground truth 的误差：最大 {:.2} px，平均 {:.2} px（{} 帧）",
                self.error_max,
                self.error_mean / self.error_n as f64,
                self.error_n
            );
        }
        if let Some((key, frames)) = &self.switched {
            let _ = writeln!(s, "  换层后锁到 {key}，用了 {frames} 帧");
        }
        s
    }
}

/// 一张底图上跑完整个脚本。
fn run_frame(pack: &Arc<Pack>, shot: &Path, report: &mut String) -> (String, Summary) {
    let shell = load(shot);
    let (w, h) = (shell.cols(), shell.rows());
    let mut engine = Engine::new(pack.clone());
    let keys = pack.ref_keys();
    let warm = engine.prewarm(&keys);
    let _ = warm.join();

    // 初始锁定在真实截图上：与 `--analyze` 相同的循环。
    let mut out = Frame::default();
    let mut now = 0.0f64;
    let started = Instant::now();
    for _ in 0..keys.len() + 1 {
        out = engine.step(&shell, now, &SelfCapture::default()).expect("step");
        now += 1.0 / 60.0;
        if out.key.is_some() || out.note.as_deref().is_some_and(|n| n.starts_with("no reference")) {
            break;
        }
    }
    let lock_ms = started.elapsed().as_secs_f64() * 1000.0;
    let key = out.key.clone().unwrap_or_else(|| panic!("{} 锁不上：{:?}", shot.display(), out.note));
    let t0 = engine.transform().expect("锁定带着变换");
    let lay: Layout = engine.layout().expect("锁定带着布局");
    let panels = out.panels.expect("锁定带着面板");
    let window = panels.window;
    let masks = panels.masks(lay.scale);
    let loaded = pack.load_ref(&key).unwrap_or_else(|e| panic!("参考图 {key}：{e}"));
    let pic = loaded.pic;
    // 地图图像移动的区域：面板之内、图例左缘以左，四周留出面板自己的边框线。
    let left = panels.legend.map_or(window.x0, |l| l.left).min(window.x1);
    let area = Rect::new(
        window.x0 + EDGE,
        window.y0 + EDGE,
        (left - EDGE).max(window.x0 + EDGE + 1),
        window.y1 - EDGE,
    );
    let centre = ((area.x0 + area.x1) as f64 / 2.0, (area.y0 + area.y1) as f64 / 2.0);
    // 亮度在原始截图上量（它的地图图像就是游戏画的），合成器用空白面板作外壳。
    let shade = env_f64("ARCRADAR_DRAG_SHADE").unwrap_or_else(|| {
        Synth { shell: shell.clone(), world: loaded.gray.clone(), area }.shade_of(t0)
    });
    let mut synth = Synth {
        shell: Synth::blank_panel(&shell, &area),
        world: loaded.gray.clone(),
        area,
    };
    let rival = engine.rival_key(&key).map(|k| {
        let r = pack.load_ref(&k).unwrap_or_else(|e| panic!("参考图 {k}：{e}"));
        (k, r.gray)
    });
    let points = badge_points(pic, badge_count());
    let half = (BADGE_REF_PX * lay.scale / 2.0).ceil() as i32;
    let work_scale = 1280.0 / (window.width().max(window.height()) as f64);
    let ratio = t0.scale * work_scale;
    let mut script = zoom_to(ratio, target_ratio());
    script.extend(drag_script(total_seconds()));

    let mut summary = Summary::default();
    summary.inliers_min = i32::MAX;
    let mut records: Vec<Record> = Vec::new();
    let mut inliers_seen: Vec<i32> = Vec::new();
    let mut step_ms_seen: Vec<f64> = Vec::new();
    let mut gap = 0usize;
    let mut gap_ms = 0.0f64;
    let mut index = 0usize;
    let (mut z, mut d) = (1.0f64, (0.0f64, 0.0f64));
    let mut last_transform: Option<Similarity> = Some(t0);
    // 地图按**实际经过的时间**移动：引擎每一步花多少毫秒，下一帧地图就走多远。实机上地图在
    // 引擎处理上一帧期间继续移动，最广档的失锁正是这样来的 —— 一步慢了，两帧之间的位移就大
    // 出一倍，光流够不着。固定 16.7 ms 的时钟会把这个效应完全抹掉。
    let total: f64 = script.iter().map(|s| s.seconds).sum();
    let started = Instant::now();
    // `elapsed`：自序列开始以来的墙钟秒数（上一步结束之后更新）。`script_t`：上一帧开始时的
    // 墙钟秒数。两者之差就是这一帧之前真实过去了多久。
    let mut elapsed = 0.0f64;
    let mut script_t = 0.0f64;
    let spans: Vec<(f64, f64, &Step)> = {
        let mut acc = 0.0f64;
        script
            .iter()
            .map(|s| {
                let from = acc;
                acc += s.seconds;
                (from, acc, s)
            })
            .collect()
    };
    let mut switched_at: Option<usize> = None;
    loop {
        if script_t >= total {
            break;
        }
        let real_dt = (elapsed - script_t).max(0.0);
        script_t = elapsed;
        let Some((_, _, step)) = spans.iter().find(|(from, to, _)| script_t >= *from && script_t < *to) else {
            break;
        };
        let step = *step;
        // 换层：地图图像换成同图另一图层的参考图，画在同一个位置。
        if let (Some(at), Some((rival_key, rival_gray))) = (switch_at(), &rival)
            && script_t >= at
            && switched_at.is_none()
        {
            synth.world = rival_gray.clone();
            switched_at = Some(index);
            summary.switched = Some((rival_key.clone(), usize::MAX));
        }
        // `zoom` 是整步的倍数，按这一步已经过去的比例摊到每一帧。
        z *= step.zoom.powf((real_dt / step.seconds.max(1e-6)).min(1.0));
        d = (d.0 + step.vx * real_dt, d.1 + step.vy * real_dt);
        let truth = compose(t0, z, d, centre);
        let mut frame = synth.frame(truth, shade);

        // 叠加层按引擎上一帧给出的变换画徽标；引擎没有变换时它什么都不画。
        let mut own = SelfCapture::default();
        if let Some(t) = last_transform {
            for (x, y) in &points {
                let (sx, sy) = t.to_screen(*x, *y);
                let rect = Rect::new(
                    (sx - half as f64).floor() as i32,
                    (sy - half as f64).floor() as i32,
                    (sx + half as f64).ceil() as i32,
                    (sy + half as f64).ceil() as i32,
                );
                if !window.contains_point(sx, sy) || masks.iter().any(|m| !rect.intersect(m).is_empty()) {
                    continue;
                }
                let _ = circle(
                    &mut frame,
                    Point::new(sx.round() as i32, sy.round() as i32),
                    half,
                    Scalar::new(205.0, 205.0, 205.0, 0.0),
                    -1,
                    opencv::imgproc::LINE_AA,
                    0,
                );
                own.sprites.push(rect);
            }
        }

        let step_started = Instant::now();
        let out = engine.step(&frame, now, &own).expect("step");
        let millis = step_started.elapsed().as_secs_f64() * 1000.0;
        summary.step_ms += millis;
        step_ms_seen.push(millis);
        if millis > SLOW_STEP_MS {
            summary.slow_steps += 1;
        }
        // 引擎的时钟按它实际花的墙钟时间走；地图在下一步之前也已经按同样的时间走过。
        elapsed = started.elapsed().as_secs_f64();
        now += millis / 1000.0;
        last_transform = engine.transform();

        let lost = out
            .note
            .as_deref()
            .is_some_and(|n| n.starts_with("tracking lost") || n.starts_with("frame does not show"));
        if lost {
            summary.losses += 1;
        }
        if out.key.is_none() {
            summary.unlocked += 1;
            gap += 1;
            gap_ms += millis;
            summary.longest_gap = summary.longest_gap.max(gap);
        } else if gap > 0 {
            summary.relock_frames.push(gap);
            summary.relock_ms.push(gap_ms);
            gap = 0;
            gap_ms = 0.0;
        }
        // 换层之后引擎锁到哪一层、用了多少帧。
        if let (Some(from), Some((rival_key, _))) = (switched_at, &rival)
            && let Some((want, frames)) = summary.switched.as_mut()
            && *frames == usize::MAX
            && out.key.as_deref() == Some(rival_key.as_str())
        {
            *frames = index - from;
            let _ = want;
        }
        let mut error = None;
        let mut scale_error = None;
        if out.key.is_some()
            && let Some(t) = engine.transform()
            && switched_at.is_none()
        {
            // 视图中心（屏幕坐标 `centre`）在 ground truth 下对应的参考图像素，再经引擎的变换
            // 投回屏幕：两者之差就是这一帧上标记会偏多远。
            let p = ((centre.0 - truth.tx) / truth.scale, (centre.1 - truth.ty) / truth.scale);
            let (ex, ey) = t.to_screen(p.0, p.1);
            let e = (ex - centre.0).hypot(ey - centre.1);
            error = Some(e);
            scale_error = Some((t.scale / truth.scale - 1.0).abs());
            summary.error_max = summary.error_max.max(e);
            summary.error_mean += e;
            summary.error_n += 1;
        }
        if let Some(t) = &out.track
            && !t.still
        {
            *summary.attempts.entry(format!("{:?}", t.attempt)).or_insert(0) += 1;
            summary.inliers_min = summary.inliers_min.min(t.inliers);
            summary.located += 1;
            if t.inliers < 2 * MIN_INLIERS {
                summary.thin += 1;
            }
            inliers_seen.push(t.inliers);
        }
        records.push(Record {
            index,
            step: step.label.clone(),
            key: out.key.clone(),
            attempt: out.track.as_ref().map(|t| t.attempt),
            inliers: out.track.as_ref().map_or(0, |t| t.inliers),
            residual: out.track.as_ref().map_or(0.0, |t| t.residual),
            points: out.track.as_ref().map_or(0, |t| t.points),
            pairs: out.track.as_ref().map_or(0, |t| t.pairs),
            shift: out.track.as_ref().map_or(0.0, |t| t.shift),
            change: out.track.as_ref().map_or(0.0, |t| t.change.ratio()),
            note: out.note.clone(),
            error,
            scale_error,
            millis,
            stages: out.stages,
            track_stages: out.track.as_ref().map_or([0.0; 7], |t| t.stages),
        });
        index += 1;
    }
    summary.frames = index;
    inliers_seen.sort_unstable();
    summary.inliers_median = inliers_seen.get(inliers_seen.len() / 2).copied().unwrap_or(0);
    step_ms_seen.sort_by(|a, b| a.total_cmp(b));
    summary.step_ms_median = step_ms_seen.get(step_ms_seen.len() / 2).copied().unwrap_or(0.0);
    if summary.inliers_min == i32::MAX {
        summary.inliers_min = 0;
    }

    let mut head = String::new();
    let _ = writeln!(
        head,
        "{}：{w}x{h}，锁定 {key}（{lock_ms:.0} ms），scale {:.6}，工作图 ratio {:.3} → {:.3}，亮度系数 {:.2}，窗口 {:?}，徽标 {} 个",
        shot.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        t0.scale,
        ratio,
        ratio * z,
        shade,
        window,
        points.len()
    );
    let _ = writeln!(report, "# {head}");
    let _ = writeln!(
        report,
        "index,step,key,attempt,inliers,residual,points,pairs,shift,change,error_px,scale_err,ms,note,gate_ms,panels_ms,engine_ms,warp_ms,pyramid_ms,fwd_ms,back_ms,fit_ms,still_ms,project_ms"
    );
    for r in &records {
        let _ = writeln!(
            report,
            "{},{},{},{},{},{:.3},{},{},{:.2},{:.4},{},{},{:.1},{},{:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{}",
            r.index,
            r.step,
            r.key.clone().unwrap_or_default(),
            r.attempt.map_or("-".to_string(), |a| format!("{a:?}")),
            r.inliers,
            r.residual,
            r.points,
            r.pairs,
            r.shift,
            r.change,
            r.error.map_or(String::new(), |e| format!("{e:.2}")),
            r.scale_error.map_or(String::new(), |e| format!("{e:.5}")),
            r.millis,
            r.note.clone().unwrap_or_default().replace(',', ";"),
            r.stages[0],
            r.stages[1],
            r.stages[2],
            r.track_stages[0],
            r.track_stages[1],
            r.track_stages[2],
            r.track_stages[3],
            r.track_stages[4],
            r.track_stages[5],
            r.track_stages[6],
        );
    }
    (head, summary)
}

#[test]
fn the_widest_zoom_drag_sequence_is_reported() {
    let Some(data) = data_dir() else {
        println!("跳过拖动序列（没有数据包）：设置 {DATA_ENV}");
        return;
    };
    let Some(shots) = shots_dir() else {
        println!("跳过拖动序列（没有截图目录）：设置 {SHOTS_ENV}");
        return;
    };
    let (pack, problems) = Pack::open(&data).unwrap_or_else(|e| panic!("数据包 {}：{e}", data.display()));
    for p in &problems {
        println!("数据包：{p}");
    }
    let pack = Arc::new(pack);
    let mut report = String::new();
    let mut ran = 0usize;
    for name in frames_to_run() {
        let shot = shots.join(&name);
        if !shot.is_file() {
            println!("跳过 {name}：{} 不存在", shot.display());
            continue;
        }
        let (head, summary) = run_frame(&pack, &shot, &mut report);
        println!("{head}{}", summary.text());
        ran += 1;
    }
    if let Some(path) = env_path(REPORT_ENV) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, report).unwrap_or_else(|e| panic!("无法写入 {}：{e}", path.display()));
        println!("逐帧记录已写入 {}", path.display());
    }
    assert!(ran > 0, "没有可跑的帧：{}", shots.display());
}
