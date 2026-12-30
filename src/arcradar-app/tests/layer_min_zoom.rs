//! 切层到蓝门地下最小缩略图的状态机回归测试：
//! - 锁定地表 `blue-gate_1_*` 后连续喂入缩到最小的地下实机截图；
//! - 凡未锁定到 `blue-gate_0_*` 的帧，绝不残留上一张参考图的 `key` / `transform` / `match_`
//!   供调用方继续绘制（`engine.key()`、`engine.transform()`、`engine.geo()` 同步为 `None`）；
//! - 锁定参考图 `key` 解析出的图层索引与 `out.layer`、`engine.layer()` 严格一致；
//! - 15 帧内锁定到 `blue-gate_0_*`，投影点位落在地图窗口内且集中在矿洞图形区域内。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arcradar_core::config::Config;
use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, SelfCapture};

use arcradar_core::markers::{self, MarkerSet};
use opencv::core::{Mat, Point, Scalar, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, IMWRITE_JPEG_QUALITY, imdecode};
use opencv::prelude::*;

fn load_frame(path: &Path) -> Option<Mat> {
    let bytes = std::fs::read(path).ok()?;
    imdecode(&Vector::<u8>::from_slice(&bytes), IMREAD_COLOR).ok()
}

fn key_layer(key: &str) -> Option<u32> {
    let (head, _) = key.rsplit_once('_')?;
    let (_, l) = head.rsplit_once('_')?;
    l.parse().ok()
}

fn select_rows(pack: &Pack, set: &MarkerSet, layer: u32) -> Vec<u32> {
    let cfg = Config::default();
    let enabled = cfg.enabled_kinds(&pack.kinds);
    let explicit = cfg.explicit_kinds(&pack.kinds);
    markers::select(
        set,
        &pack.kinds,
        layer,
        &enabled,
        &explicit,
        &[],
        &mut Vec::new(),
    )
    .rows
}

/// 引擎一帧的可绘制点位数（严格模仿调用方绘制循环：只有 `key`、`transform`、`geo` 都在时才投影）。
fn drawable_count(
    pack: &Pack,
    set: &MarkerSet,
    engine: &Engine,
    out_key: Option<&str>,
    out_layer: Option<u32>,
) -> (usize, Vec<(f32, f32)>) {
    let (Some(key), Some(layer), Some(transform), Some(geo)) =
        (out_key, out_layer, engine.transform(), engine.geo())
    else {
        return (0, Vec::new());
    };
    // 图层必须与锁定 key 解析出的图层一致。
    let kl = key_layer(key).expect("reference key carries layer");
    assert_eq!(layer, kl, "out.layer must equal layer of locked key {key}");
    assert_eq!(
        engine.layer(),
        Some(kl),
        "engine.layer() must match locked key layer"
    );
    assert_eq!(
        engine.key(),
        Some(key),
        "engine.key() must equal out.key while locked"
    );
    let rows = select_rows(pack, set, layer);
    let mut screen = Vec::new();
    markers::project(set, &geo, &transform, &rows, &mut screen);
    (screen.len(), screen)
}

fn write_evidence_jpeg(
    path: &Path,
    img: &Mat,
    points: &[(f32, f32)],
    window: arcradar_core::layout::Rect,
) {
    let mut canvas = img.clone();
    for (x, y) in points {
        if window.contains_point(*x as f64, *y as f64) {
            let _ = opencv::imgproc::circle(
                &mut canvas,
                Point::new(*x as i32, *y as i32),
                4,
                Scalar::new(0.0, 0.0, 255.0, 0.0),
                -1,
                opencv::imgproc::LINE_AA,
                0,
            );
        }
    }
    // 以投影点簇中心裁 760×560 区域，再缩放到长边不超过 1200。
    let (cx, cy) = if points.is_empty() {
        (1720i32, 640i32)
    } else {
        let mx = points.iter().map(|p| p.0).sum::<f32>() / points.len() as f32;
        let my = points.iter().map(|p| p.1).sum::<f32>() / points.len() as f32;
        (mx as i32, my as i32)
    };
    let x0 = (cx - 380).max(0).min(canvas.cols() - 760);
    let y0 = (cy - 280).max(0).min(canvas.rows() - 560);
    let roi = Mat::roi(&canvas, opencv::core::Rect::new(x0, y0, 760, 560)).expect("roi");
    let mut buf = Vector::<u8>::new();
    let params = Vector::from_slice(&[IMWRITE_JPEG_QUALITY, 88]);
    if opencv::imgcodecs::imencode(".jpg", &roi, &mut buf, &params).is_ok() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, buf.to_vec());
    }
}

#[test]
fn surface_to_min_zoom_never_draws_stale_points_and_locks_underground() {
    let Ok(shots) = std::env::var("ARCRADAR_SCREENSHOTS_DIR") else {
        eprintln!("skip layer_min_zoom: ARCRADAR_SCREENSHOTS_DIR unset");
        return;
    };
    let Ok(data) = std::env::var("ARCRADAR_DATA_DIR") else {
        eprintln!("skip layer_min_zoom: ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let data_dir = PathBuf::from(&data);
    let surf_path = shots.join("异常截图2.png");
    let min_path = shots.join("蓝门地下图层缩小后的标记效果.png");
    let (Some(surf), Some(min_zoom)) = (load_frame(&surf_path), load_frame(&min_path)) else {
        eprintln!("skip layer_min_zoom: blue-gate real screenshots missing");
        return;
    };
    let (pack, _) = Pack::open(&data_dir).expect("pack opens");
    let pack = Arc::new(pack);
    let cn = std::fs::read(data_dir.join("cn").join("blue-gate.cn")).expect("blue-gate.cn exists");
    let set = MarkerSet::from_cn(&cn, "blue-gate", &pack.kinds).expect("marker set parses");

    let mut engine = Engine::new(pack.clone());
    let own = SelfCapture::default();
    let mut now = 0.0f64;

    // 第一阶段：连续喂蓝门地表截图，锁定 `blue-gate_1_*`。
    let mut surface_locked = None;
    for i in 0..20 {
        let out = engine.step(&surf, now, &own).expect("engine step");
        now += 0.5;
        let layer_of_key = out.key.as_deref().and_then(key_layer);
        assert_eq!(
            out.layer, layer_of_key,
            "surface frame {i}: out.layer mismatch"
        );
        if out.key.is_none() {
            assert_eq!(
                engine.transform(),
                None,
                "unlocked frame must not expose stale transform"
            );
            assert_eq!(engine.geo(), None);
            assert_eq!(engine.key(), None);
            assert_eq!(out.match_, None);
            assert!(!engine.is_locked());
        }
        if let Some(k) = &out.key {
            if key_layer(k) == Some(1) {
                surface_locked = Some(k.clone());
                let (drawable, _) =
                    drawable_count(&pack, &set, &engine, out.key.as_deref(), out.layer);
                println!(
                    "surface frame {i}: locked {k} layer {:?} inliers {:?} scale {:?} drawable {drawable}",
                    out.layer,
                    out.match_.map(|m| m.inliers),
                    out.match_.map(|m| m.transform.scale)
                );
                break;
            }
        }
    }
    let surf_key = surface_locked.expect("must lock blue-gate_1_* on surface screenshot");
    assert!(
        surf_key.starts_with("blue-gate_1_"),
        "expected blue-gate_1_*, got {surf_key}"
    );
    assert!(engine.is_locked());
    assert_eq!(engine.layer(), Some(1));

    // 第二阶段：切到蓝门地下最小缩略图，最多 15 帧。
    let mut locked_min_key: Option<String> = None;
    let mut locked_points: Vec<(f32, f32)> = Vec::new();
    let mut locked_window = arcradar_core::layout::Rect::new(0, 0, 1, 1);
    let mut phase2_notes = Vec::new();
    for i in 0..15 {
        let out = engine.step(&min_zoom, now, &own).expect("engine step");
        now += 0.5;
        let layer_of_key = out.key.as_deref().and_then(key_layer);
        assert_eq!(
            out.layer, layer_of_key,
            "min-zoom frame {i}: out.layer must match locked key layer"
        );
        let (drawable, points) =
            drawable_count(&pack, &set, &engine, out.key.as_deref(), out.layer);
        if out.key.is_none() {
            assert_eq!(drawable, 0, "unlocked frame {i} must draw zero points");
            assert_eq!(
                engine.transform(),
                None,
                "unlocked frame {i} must not retain transform"
            );
            assert_eq!(
                engine.key(),
                None,
                "unlocked frame {i} must not retain engine.key"
            );
            assert_eq!(engine.geo(), None);
            assert_eq!(out.match_, None);
            assert!(!engine.is_locked());
        } else {
            assert!(engine.is_locked());
            let k = out.key.as_deref().unwrap();
            assert_ne!(
                key_layer(k),
                Some(1),
                "min-zoom underground screen must not stay locked to surface reference {k}"
            );
        }
        let scale = out.match_.map(|m| m.transform.scale).unwrap_or(0.0);
        let inliers = out.match_.map(|m| m.inliers).unwrap_or(0);
        println!(
            "min-zoom frame {i}: key={:?} layer={:?} inliers={inliers} scale={scale:.4} drawable={drawable} note={:?}",
            out.key, out.layer, out.note
        );
        phase2_notes.push((i, out.key.clone(), out.layer, scale, drawable));
        if let Some(k) = &out.key {
            if key_layer(k) == Some(0) {
                assert!(
                    k.starts_with("blue-gate_0_"),
                    "expected blue-gate_0_*, got {k}"
                );
                locked_window = out
                    .panels
                    .map(|p| p.window)
                    .unwrap_or_else(|| arcradar_core::layout::Rect::new(0, 0, 1, 1));
                locked_points = points;
                locked_min_key = Some(k.clone());
                break;
            }
        }
    }

    let min_key = locked_min_key
        .expect("must lock to blue-gate_0_* within 15 frames after switch to min-zoom");
    assert_eq!(engine.layer(), Some(0));
    let transform = engine.transform().expect("locked transform present");
    assert!(
        transform.scale >= 0.12 && transform.scale < 0.5,
        "min-zoom scale should be small, got {transform:?}"
    );
    let inside = locked_points
        .iter()
        .filter(|(x, y)| locked_window.contains_point(*x as f64, *y as f64))
        .count();
    assert!(
        inside >= locked_points.len() / 2,
        "most projected points must be inside map window ({inside}/{})",
        locked_points.len()
    );

    // 点位必须集中在矿洞图形区域，而不是散满整张地图窗口：
    // 包围盒面积小于地图窗口面积的 3%，且中心落在窗口中央三分之一区域。
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (x, y) in &locked_points {
        min_x = min_x.min(*x);
        max_x = max_x.max(*x);
        min_y = min_y.min(*y);
        max_y = max_y.max(*y);
    }
    let bbox_area = ((max_x - min_x) * (max_y - min_y)) as f64;
    let win_area = (locked_window.width().max(1) * locked_window.height().max(1)) as f64;
    let ratio = bbox_area / win_area;
    println!(
        "locked min-zoom {min_key}: scale {:.4} projected {} in_window {} bbox {}x{} (window area ratio {:.5})",
        transform.scale,
        locked_points.len(),
        inside,
        max_x - min_x,
        max_y - min_y,
        ratio
    );
    assert!(
        ratio < 0.03,
        "projected min-zoom markers spread too wide: bbox/window area = {ratio:.5}"
    );

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let evidence = manifest_dir.join("../../../.scratch/layer_min_zoom_overlay.jpg");
    write_evidence_jpeg(&evidence, &min_zoom, &locked_points, locked_window);
    println!("evidence image: {}", evidence.display());
}

/// 跟丢清锁契约（用真实截图关门控后喂无关噪声帧，不依赖额外文件）：
/// 锁定 `blue-gate_0_whole` 后喂入地图窗口内的纯色/扰动画面，凡 `out.key` 为空的帧，
/// 引擎的 `key` / `transform` / `geo` 必须同步为空，绝不残留旧变换。
#[test]
fn tracking_loss_clears_all_drawable_state() {
    let Ok(shots) = std::env::var("ARCRADAR_SCREENSHOTS_DIR") else {
        eprintln!("skip tracking_loss_clears_all_drawable_state: ARCRADAR_SCREENSHOTS_DIR unset");
        return;
    };
    let Ok(data) = std::env::var("ARCRADAR_DATA_DIR") else {
        eprintln!("skip tracking_loss_clears_all_drawable_state: ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let Some(mut frame) = load_frame(&shots.join("raid_blue-gate_L0_plain_01.png")) else {
        eprintln!("skip tracking_loss_clears_all_drawable_state: fixture missing");
        return;
    };
    let (pack, _) = Pack::open(Path::new(&data)).expect("pack opens");
    let mut engine = Engine::new(Arc::new(pack));
    let own = SelfCapture::default();
    let mut locked = false;
    for i in 0..20 {
        let out = engine.step(&frame, i as f64 * 0.5, &own).unwrap();
        if out.key.is_some() {
            locked = true;
            assert_eq!(out.key.as_deref(), engine.key());
            assert!(out.layer.is_some());
            break;
        }
    }
    assert!(locked, "must lock raid_blue-gate_L0_plain_01.png first");

    // 把地图视图中央涂成大块纯黑块破坏跟踪与外观（保留顶部标题门控带）。
    let mv = engine.layout().unwrap().map_view();
    opencv::imgproc::rectangle(
        &mut frame,
        opencv::core::Rect::new(mv.x0, mv.y0 + 40, mv.width(), mv.height() - 80),
        Scalar::new(8.0, 8.0, 8.0, 0.0),
        -1,
        opencv::imgproc::LINE_8,
        0,
    )
    .unwrap();

    for i in 0..30 {
        let now = 20.0 + i as f64 * 0.5;
        let out = engine.step(&frame, now, &own).unwrap();
        let key_layer = out.key.as_deref().and_then(key_layer);
        assert_eq!(out.layer, key_layer);
        if out.key.is_none() {
            assert_eq!(engine.key(), None);
            assert_eq!(
                engine.transform(),
                None,
                "frame {i}: engine.transform must be cleared"
            );
            assert_eq!(engine.geo(), None);
            assert_eq!(engine.layer(), None);
            assert_eq!(out.match_, None);
            assert!(!engine.is_locked());
        }
    }
}
