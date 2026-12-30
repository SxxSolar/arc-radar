//! 地下图层连续缩放死区回归测试（真实数据包 + 真实 L0 界面外壳，绝不静默跳过）。
//!
//! 素材来源：
//! - `ARCRADAR_DATA_DIR`（缺省找仓库根 `data` / `../data`）：数据包参考图与种类表；
//! - `ARCRADAR_SCREENSHOTS_DIR`（缺省找仓库根 `../screenshots`）：真实 L0 实机截图外壳
//!   （`raid_blue-gate_L0_plain_01.png` 1920×1080、`raid_blue-gate_L0_plain_02.png` 3440×1440，
//!   `raid_spaceport_L0_plain_01.png`、`raid_stella-montis_L0_plain_01.png`）。
//!
//! 合成方式（只动地图窗内绘图区，图例、标题门控带、窗框、底部 ESC 操作栏逐像素保持原图）：
//! - 矩阵 A（内容占比矩阵）：用参考图灰度 `ref/<map>_<layer>_whole.jpg` 按 ground-truth 相似变换
//!   把非黑内容渲染到窗内绘图区中央，非黑内容宽占绘图区宽度从 ~12% 到 ~92% 共 14 档（步长约 6%），
//!   驱动真实 `Engine::step` 多帧收敛 + 3 帧连续保持校验；要求锁定的 `key` 属于 `<map>_0_*`（绝不允许 `_1_`）。
//! - 矩阵 B（真实截图缩放矩阵）：把真实 L0 截图的窗内像素按正变换 `q = sc + z*(p - sc)` 缩小到不同倍率
//!   `z ∈ [1.00 .. 0.26]` 共 14 档（窗内其它处露出面板底色，与实机滚轮缩小一致），同样驱动 `Engine::step`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, SelfCapture};
use arcradar_core::layout::Layout;
use arcradar_core::lock::Similarity;
use arcradar_core::panels;
use opencv::core::{Mat, Point, Scalar, Size, Vector, no_array};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
use opencv::imgproc::{
    COLOR_BGR2GRAY, COLOR_GRAY2BGR, INTER_AREA, INTER_LINEAR, INTER_NEAREST, bounding_rect, cvt_color, warp_affine,
};
use opencv::prelude::*;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("仓库根").to_path_buf()
}

fn required_env_dir(name: &str, marker: &str) -> PathBuf {
    if let Some(v) = std::env::var_os(name).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        assert!(p.join(marker).exists(), "{name}={} 下缺少 {marker}", p.display());
        return p;
    }
    let root = repo_root();
    let fallbacks: &[PathBuf] = if name == "ARCRADAR_DATA_DIR" {
        &[root.join("data"), root.join("../data")]
    } else {
        &[root.join("screenshots"), root.join("../screenshots")]
    };
    for f in fallbacks {
        if f.join(marker).exists() {
            return f.clone();
        }
    }
    panic!("未设置 {name} 且找不到 {marker}（连续缩放回归不允许静默跳过）");
}

fn load_img(path: &Path) -> Mat {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", path.display()));
    imdecode(&Vector::<u8>::from_slice(&bytes), IMREAD_COLOR).unwrap_or_else(|e| panic!("解码 {} 失败：{e}", path.display()))
}

fn content_bbox(gray: &Mat) -> (f64, f64, f64, f64) {
    let mut mask = Mat::default();
    opencv::core::in_range(gray, &Scalar::all(20.0), &Scalar::all(255.0), &mut mask).unwrap();
    let mut pts = Vector::<Point>::new();
    opencv::core::find_non_zero(&mask, &mut pts).unwrap();
    assert!(!pts.is_empty(), "参考图全黑");
    let r = bounding_rect(&pts).unwrap();
    (r.x as f64, r.y as f64, (r.x + r.width) as f64, (r.y + r.height) as f64)
}

/// 地图外壳与绘制区域（图例/标题/窗框/底部栏保持原图）。
struct Shell {
    shell: Mat,
    area: opencv::core::Rect,
}

impl Shell {
    fn from_screenshot(bg: &Mat) -> Self {
        // 与引擎一致：选门控成立的候选布局。
        let cands = arcradar_core::layout::candidates(bg.cols(), bg.rows());
        let mut lay: Layout = cands[0];
        for l in &cands {
            let runs = panels::icon_runs(bg, (0, 0), l, bg.rows()).unwrap();
            if arcradar_core::gate::evidence_with_rows(bg, (0, 0), l, &runs).unwrap().open() {
                lay = *l;
                break;
            }
        }
        let mut det = panels::Detector::new();
        let p = det.detect(bg, (0, 0), &lay, 0.0, panels::Own::default()).unwrap();
        let win = p.window;
        let leg_left = p.legend.as_ref().map(|l| l.left).unwrap_or_else(|| lay.rect([1008.0, 0.0, 1018.0, 0.0]).x0);
        let ax0 = win.x0 + 10;
        let ay0 = win.y0 + 10;
        let ax1 = (leg_left - 24).min(win.x1 - 10);
        let ay1 = win.y1 - 10;
        let area = opencv::core::Rect::new(ax0, ay0, (ax1 - ax0).max(64), (ay1 - ay0).max(64));
        let mut gray = Mat::default();
        cvt_color(
            &Mat::roi(bg, area).unwrap(),
            &mut gray,
            COLOR_BGR2GRAY,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut vals: Vec<u8> = gray.data_bytes().unwrap().to_vec();
        vals.sort_unstable();
        let bv = vals.get(vals.len() / 8).copied().unwrap_or(10) as f64;
        let mut shell = bg.clone();
        Mat::roi_mut(&mut shell, area).unwrap().set_to(&Scalar::all(bv), &no_array()).unwrap();
        Self { shell, area }
    }

    /// ground-truth 渲染参考图非黑内容：非黑宽 = `fill * area.width`。
    fn render_ref_fill(&self, world: &Mat, fill: f64) -> (Mat, f64) {
        let (bx0, by0, bx1, by1) = content_bbox(world);
        let bw = bx1 - bx0;
        let s = (fill * self.area.width as f64) / bw;
        let tx = (self.area.x + self.area.width / 2) as f64 - s * ((bx0 + bx1) * 0.5);
        let ty = (self.area.y + self.area.height / 2) as f64 - s * ((by0 + by1) * 0.5);
        let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
        *m.at_2d_mut::<f64>(0, 0).unwrap() = s;
        *m.at_2d_mut::<f64>(1, 1).unwrap() = s;
        *m.at_2d_mut::<f64>(0, 2).unwrap() = tx - self.area.x as f64;
        *m.at_2d_mut::<f64>(1, 2).unwrap() = ty - self.area.y as f64;
        let interp = if s < 1.0 { INTER_AREA } else { INTER_LINEAR };
        let mut warped = Mat::default();
        warp_affine(world, &mut warped, &m, Size::new(self.area.width, self.area.height), interp, opencv::core::BORDER_CONSTANT, Scalar::all(0.0)).unwrap();
        let ones = Mat::new_rows_cols_with_default(world.rows(), world.cols(), opencv::core::CV_8U, Scalar::all(255.0)).unwrap();
        let mut mask = Mat::default();
        warp_affine(&ones, &mut mask, &m, Size::new(self.area.width, self.area.height), INTER_NEAREST, opencv::core::BORDER_CONSTANT, Scalar::all(0.0)).unwrap();
        let mut colour = Mat::default();
        cvt_color(&warped, &mut colour, COLOR_GRAY2BGR, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT).unwrap();
        let mut out = self.shell.clone();
        Mat::roi_mut(&mut out, self.area).unwrap();
        {
            let mut dst = Mat::roi_mut(&mut out, self.area).unwrap();
            colour.copy_to_masked(&mut dst, &mask).unwrap();
        }
        (out, s)
    }

    /// 真实截图窗内像素绕绘制区中心按前向矩阵缩小 `z` 倍。
    fn render_real_zoom(&self, bg: &Mat, z: f64) -> Mat {
        let scx = (self.area.x + self.area.width / 2) as f64;
        let scy = (self.area.y + self.area.height / 2) as f64;
        let mut m = Mat::new_rows_cols_with_default(2, 3, opencv::core::CV_64F, Scalar::all(0.0)).unwrap();
        *m.at_2d_mut::<f64>(0, 0).unwrap() = z;
        *m.at_2d_mut::<f64>(1, 1).unwrap() = z;
        *m.at_2d_mut::<f64>(0, 2).unwrap() = scx * (1.0 - z);
        *m.at_2d_mut::<f64>(1, 2).unwrap() = scy * (1.0 - z);
        let mut warped = Mat::default();
        warp_affine(bg, &mut warped, &m, Size::new(bg.cols(), bg.rows()), INTER_LINEAR, opencv::core::BORDER_CONSTANT, Scalar::all(10.0)).unwrap();
        let mut o_mask = Mat::new_rows_cols_with_default(bg.rows(), bg.cols(), opencv::core::CV_8U, Scalar::all(0.0)).unwrap();
        Mat::roi_mut(&mut o_mask, opencv::core::Rect::new(self.area.x + 8, self.area.y + 8, self.area.width - 16, self.area.height - 16)).unwrap()
            .set_to(&Scalar::all(255.0), &no_array()).unwrap();
        let mut mask = Mat::default();
        warp_affine(&o_mask, &mut mask, &m, Size::new(bg.cols(), bg.rows()), INTER_NEAREST, opencv::core::BORDER_CONSTANT, Scalar::all(0.0)).unwrap();
        let mut out = self.shell.clone();
        {
            let mut dst = Mat::roi_mut(&mut out, self.area).unwrap();
            let w_roi = Mat::roi(&warped, self.area).unwrap();
            let m_roi = Mat::roi(&mask, self.area).unwrap();
            w_roi.copy_to_masked(&mut dst, &m_roi).unwrap();
        }
        out
    }
}

struct TierRow {
    label: String,
    input_scale: f64,
    locked_key: String,
    inliers: i32,
    final_scale: f64,
    pass: bool,
    note: String,
}

fn drive_engine(pack: &Arc<Pack>, frame: &Mat, expect_map: &str, expect_layer: u32) -> (bool, String, i32, f64, String) {
    let mut eng = Engine::new(pack.clone());
    let mut notes: Vec<String> = Vec::new();
    let mut last_note = String::new();
    for i in 0..75 {
        let out = eng.step(frame, i as f64 * 0.4, &SelfCapture::default()).expect("engine.step");
        if let Some(n) = &out.note {
            if !n.contains("unchanged") && !n.contains("pending") && n != &last_note && notes.len() < 4 {
                notes.push(format!("f{i}:{n}"));
            }
            last_note = n.clone();
        }
        if let Some(k) = out.key.clone() {
            let prefix = format!("{expect_map}_{expect_layer}_");
            if !k.starts_with(&prefix) {
                notes.push(format!("f{i}:wrong key {k}"));
                continue;
            }
            let mut fin_s = out.match_.map(|m| m.transform.scale).unwrap_or(0.0);
            // 连续跟踪 3 帧仍保持同一图层与同一 key 前缀。
            let mut stable = true;
            for j in 1..=3 {
                let o2 = eng.step(frame, (i + j) as f64 * 0.4, &SelfCapture::default()).unwrap();
                match &o2.key {
                    Some(k2) if k2.starts_with(&prefix) => {
                        if let Some(m) = o2.match_ {
                            fin_s = m.transform.scale;
                        }
                    }
                    _ => {
                        stable = false;
                        notes.push(format!("track lost f{}: {:?}", i + j, o2.note));
                        break;
                    }
                }
            }
            let inl = out.match_.map(|m| m.inliers).unwrap_or(0);
            if stable {
                return (true, k, inl, fin_s, "ok".to_string());
            }
        }
    }
    (false, "-".to_string(), 0, 0.0, notes.join(" ;; "))
}

fn print_table(title: &str, col0: &str, rows: &[TierRow]) {
    println!("\n=== {title} ===");
    println!("| {col0} | 输入尺度 | 锁定 key | 内点数 | 最终 scale | 结果 | 备注 |");
    println!("|---|---|---|---|---|---|---|");
    for r in rows {
        println!(
            "| {} | {:.4} | {} | {} | {:.4} | {} | {} |",
            r.label, r.input_scale, r.locked_key, r.inliers, r.final_scale,
            if r.pass { "PASS" } else { "FAIL" },
            r.note.replace('|', "/")
        );
    }
}

#[test]
fn blue_gate_underground_continuous_scale_matrix_14_tiers() {
    let data = required_env_dir("ARCRADAR_DATA_DIR", "manifest.json");
    let shots = required_env_dir("ARCRADAR_SCREENSHOTS_DIR", "raid_blue-gate_L0_plain_01.png");
    let pack = Arc::new(Pack::open(&data).expect("打开数据包").0);
    let fills = [0.12, 0.18, 0.24, 0.30, 0.36, 0.42, 0.48, 0.54, 0.60, 0.66, 0.72, 0.80, 0.88, 0.92];
    let zs = [1.00f64, 0.93, 0.87, 0.80, 0.74, 0.68, 0.62, 0.56, 0.50, 0.45, 0.40, 0.35, 0.30, 0.26];

    let s1920 = load_img(&shots.join("raid_blue-gate_L0_plain_01.png"));
    assert_eq!((s1920.cols(), s1920.rows()), (1920, 1080));
    let s3440 = load_img(&shots.join("raid_blue-gate_L0_plain_02.png"));
    assert_eq!((s3440.cols(), s3440.rows()), (3440, 1440));

    let world = pack.load_ref("blue-gate_0_whole").expect("blue-gate_0_whole").gray;

    // 矩阵 A1：1920×1080 蓝门地下（14 档非黑内容占绘制区宽 12%..92%）
    let sh1920 = Shell::from_screenshot(&s1920);
    let mut a1920 = Vec::new();
    for &f in &fills {
        let (frame, s) = sh1920.render_ref_fill(&world, f);
        let (pass, k, inl, fs, note) = drive_engine(&pack, &frame, "blue-gate", 0);
        a1920.push(TierRow { label: format!("{:.0}%", f * 100.0), input_scale: s, locked_key: k, inliers: inl, final_scale: fs, pass, note });
    }
    print_table("矩阵 A1：1920×1080 蓝门地下（非黑宽/窗内绘图区宽）", "内容占比", &a1920);

    // 矩阵 A2：3440×1440 蓝门地下
    let sh3440 = Shell::from_screenshot(&s3440);
    let mut a3440 = Vec::new();
    for &f in &fills {
        let (frame, s) = sh3440.render_ref_fill(&world, f);
        let (pass, k, inl, fs, note) = drive_engine(&pack, &frame, "blue-gate", 0);
        a3440.push(TierRow { label: format!("{:.0}%", f * 100.0), input_scale: s, locked_key: k, inliers: inl, final_scale: fs, pass, note });
    }
    print_table("矩阵 A2：3440×1440 蓝门地下（非黑宽/窗内绘图区宽）", "内容占比", &a3440);

    // 矩阵 B1 / B2：真实 L0 截图正变换连续缩小 z = 1.00..0.26
    let mut b1920 = Vec::new();
    for &z in &zs {
        let frame = sh1920.render_real_zoom(&s1920, z);
        let (pass, k, inl, fs, note) = drive_engine(&pack, &frame, "blue-gate", 0);
        b1920.push(TierRow { label: format!("z={z:.2}"), input_scale: 0.6151 * z, locked_key: k, inliers: inl, final_scale: fs, pass, note });
    }
    print_table("矩阵 B1：1920×1080 蓝门地下真实截图连续缩小", "相对原图 z", &b1920);

    let mut b3440 = Vec::new();
    for &z in &zs {
        let frame = sh3440.render_real_zoom(&s3440, z);
        let (pass, k, inl, fs, note) = drive_engine(&pack, &frame, "blue-gate", 0);
        b3440.push(TierRow { label: format!("z={z:.2}"), input_scale: 0.5469 * z, locked_key: k, inliers: inl, final_scale: fs, pass, note });
    }
    print_table("矩阵 B2：3440×1440 蓝门地下真实截图连续缩小", "相对原图 z", &b3440);

    for (name, rows) in [("A1-1920", &a1920), ("A2-3440", &a3440), ("B1-1920", &b1920), ("B2-3440", &b3440)] {
        let passed = rows.iter().filter(|r| r.pass).count();
        assert_eq!(passed, rows.len(), "{name} 有 {}/{} 档未锁定到 blue-gate_0_*：{:#?}", rows.len() - passed, rows.len(), rows.iter().filter(|r| !r.pass).map(|r| &r.note).collect::<Vec<_>>());
        for r in rows {
            assert!(!r.locked_key.contains("_1_"), "{name} 误锁到第 1 层地表参考图：{}", r.locked_key);
        }
    }
}

#[test]
fn spaceport_and_stella_montis_underground_samples_lock_layer0_not_layer1() {
    let data = required_env_dir("ARCRADAR_DATA_DIR", "manifest.json");
    let shots = required_env_dir("ARCRADAR_SCREENSHOTS_DIR", "raid_spaceport_L0_plain_01.png");
    let pack = Arc::new(Pack::open(&data).expect("打开数据包").0);

    for (map, shot_file, label) in [
        ("spaceport", "raid_spaceport_L0_plain_01.png", "太空港地下"),
        ("stella-montis", "raid_stella-montis_L0_plain_01.png", "星辰山下层"),
    ] {
        let img = load_img(&shots.join(shot_file));
        let sh = Shell::from_screenshot(&img);
        let ref_key = format!("{map}_0_whole");
        let world = pack.load_ref(&ref_key).unwrap_or_else(|e| panic!("加载 {ref_key} 失败：{e}")).gray;
        // 抽 3 个缩放档（非黑宽占绘图区 22%、32%、48%）+ 真实截图缩小 z=0.70。
        let mut rows = Vec::new();
        for f in [0.22, 0.32, 0.48] {
            let (frame, s) = sh.render_ref_fill(&world, f);
            let (pass, k, inl, fs, note) = drive_engine(&pack, &frame, map, 0);
            rows.push(TierRow { label: format!("fill {:.0}%", f * 100.0), input_scale: s, locked_key: k, inliers: inl, final_scale: fs, pass, note });
        }
        let fz = sh.render_real_zoom(&img, 0.70);
        let (pass, k, inl, fs, note) = drive_engine(&pack, &fz, map, 0);
        rows.push(TierRow { label: "真实图 z=0.70".to_string(), input_scale: 0.70, locked_key: k, inliers: inl, final_scale: fs, pass, note });
        print_table(&format!("{label}（期望 layer 0）"), "档位", &rows);
        for r in &rows {
            assert!(r.pass, "{label} 抽样档 {} 未锁定到 {map}_0_*：{}", r.label, r.note);
            assert!(!r.locked_key.contains("_1_"), "{label} 误锁到第 1 层：{}", r.locked_key);
        }
    }
}

/// 防误锁交叉验证：地表实机帧（含真实 UI 外壳）不得锁到蓝门地下 `blue-gate_0_*`；
/// 地下帧不得锁到蓝门地表 `blue-gate_1_*`。
#[test]
fn surface_frames_never_lock_underground_layer0() {
    let data = required_env_dir("ARCRADAR_DATA_DIR", "manifest.json");
    let shots = required_env_dir("ARCRADAR_SCREENSHOTS_DIR", "raid_blue-gate_L1_plain_01.png");
    let pack = Arc::new(Pack::open(&data).expect("打开数据包").0);
    for file in ["raid_blue-gate_L1_plain_01.png", "raid_blue-gate_L1_plain_02.png"] {
        let p = shots.join(file);
        assert!(p.is_file(), "缺少地表实机截图 {}", p.display());
        let frame = load_img(&p);
        let mut eng = Engine::new(pack.clone());
        for i in 0..40 {
            let out = eng.step(&frame, i as f64 * 0.4, &SelfCapture::default()).unwrap();
            if let Some(k) = out.key {
                assert!(!k.starts_with("blue-gate_0_"), "{file} 地表帧被误锁到地下参考图 {k}");
                assert!(k.starts_with("blue-gate_1_"), "{file} 未锁到地表参考图：{k}");
                break;
            }
        }
        assert_eq!(eng.layer(), Some(1), "{file} 应锁定地表 layer 1");
    }
}

fn _unused_similarity_marker(_: Similarity) {}
