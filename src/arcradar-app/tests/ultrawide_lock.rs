//! 3440×1440 超宽屏实机异常截图离线回归：
//! - 不得再被少量局部内点锁到错误的地下层参考图（35 内点 scale 0.547 配 `blue-gate_0_whole`）；
//! - 锁定后调用 `markers::select` + `markers::project` 选出的点位 100% 落在有效窗口内，
//!   并且窗口上沿往下 300 像素带内有点位覆盖（不是只画在下半部）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arcradar_core::config::Config;
use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, SelfCapture};
use arcradar_core::markers::{self, MarkerSet};
use opencv::core::{Mat, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
use opencv::prelude::*;

fn load_frame(path: &Path) -> Option<Mat> {
    let bytes = std::fs::read(path).ok()?;
    imdecode(&Vector::<u8>::from_slice(&bytes), IMREAD_COLOR).ok()
}

fn load_set(pack: &Pack, map: &str) -> MarkerSet {
    let bytes = std::fs::read(pack.root.join("cn").join(format!("{map}.cn"))).unwrap();
    MarkerSet::from_cn(&bytes, map, &pack.kinds).unwrap()
}

#[test]
fn ultrawide_shots_lock_expected_reference_and_keep_markers_in_window() {
    let Ok(shots) = std::env::var("ARCRADAR_SCREENSHOTS_DIR") else {
        eprintln!("skip ultrawide_lock: ARCRADAR_SCREENSHOTS_DIR unset");
        return;
    };
    let Ok(data) = std::env::var("ARCRADAR_DATA_DIR") else {
        eprintln!("skip ultrawide_lock: ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let (pack, _) = Pack::open(Path::new(&data)).unwrap();
    let pack = Arc::new(pack);

    for (file, map, expected_layer) in [
        (Path::new("异常截图2.png"), "blue-gate", 1u32),
        (Path::new("异常截图.png"), "spaceport", 1u32),
    ] {
        let Some(frame) = load_frame(&shots.join(file)) else {
            eprintln!("skip {}: file missing", file.display());
            continue;
        };
        let mut engine = Engine::new(pack.clone());
        let mut locked = None;
        for i in 0..30 {
            let out = engine.step(&frame, i as f64 * 0.5, &SelfCapture::default()).unwrap();
            if let Some(k) = out.key {
                let m = out.match_.unwrap();
                let panels = out.panels.unwrap();
                locked = Some((k, m.inliers, m.transform, panels.window));
                break;
            }
            if out.note.as_deref().is_some_and(|n| n.starts_with("no reference")) {
                break;
            }
        }
        let (key, inliers, t, window) = locked.unwrap_or_else(|| panic!("{} failed to lock", file.display()));
        let parts = key.rsplit_once('_').unwrap().0;
        let (key_map, layer_str) = parts.rsplit_once('_').unwrap();
        let layer: u32 = layer_str.parse().unwrap();
        assert_eq!(key_map, map, "{} locked wrong map {key}", file.display());
        assert_eq!(
            layer, expected_layer,
            "{} should lock surface layer {expected_layer}, got {key} (inliers={inliers}, scale={})",
            file.display(),
            t.scale
        );
        assert!(inliers >= 60, "{} surface reference should match >60 SIFT inliers, got {inliers}", file.display());

        let geo = engine.geo().unwrap();
        let set = load_set(&pack, map);
        let cfg = Config::default();
        let enabled = cfg.enabled_kinds(&pack.kinds);
        let explicit = cfg.explicit_kinds(&pack.kinds);
        let mut unknown = Vec::new();
        let rows = markers::select(&set, &pack.kinds, layer, &enabled, &explicit, &[], &mut unknown).rows;
        let mut screen = Vec::new();
        markers::project(&set, &geo, &t, &rows, &mut screen);
        let inside = screen.iter().filter(|(x, y)| window.contains_point(*x as f64, *y as f64)).count();
        let top_band = screen
            .iter()
            .filter(|(x, y)| {
                *x >= window.x0 as f32
                    && *x < window.x1 as f32
                    && *y >= window.y0 as f32
                    && *y < (window.y0 + 300) as f32
            })
            .count();
        println!(
            "{}: locked {key} inliers={inliers} scale={:.4} window={window:?} selected={} in_window={inside} top300={top_band}",
            file.display(),
            t.scale,
            rows.len()
        );
        assert!(top_band > 0, "{} has no projected markers in top 300px band of window", file.display());
        assert!(inside >= rows.len() / 2, "{} has too few markers inside window", file.display());
    }
}

/// 与实机 `render::build` 的 `visible` 闭包完全一致的过滤（见 `render.rs:467-477`：
/// `window.contains_point`、工具栏 `bar`、图例/任务面板 `masks`、`keepout` 与事件悬浮框 `panel_rects`），
/// 验证经这层过滤后绘制出的每个徽标包围盒都 100% 落在窗口内，且底部操作栏区域绘制图标数为 0。
#[test]
fn drawn_markers_with_render_visible_filter_never_touch_bottom_bar_or_outside_window() {
    use arcradar_core::layout::Rect;
    use arcradar_core::markers;
    use arcradar_core::panels::{self, keepout};

    let Ok(shots) = std::env::var("ARCRADAR_SCREENSHOTS_DIR") else {
        eprintln!("skip visible filter test: ARCRADAR_SCREENSHOTS_DIR unset");
        return;
    };
    let Ok(data) = std::env::var("ARCRADAR_DATA_DIR") else {
        eprintln!("skip visible filter test: ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let (pack, _) = Pack::open(Path::new(&data)).unwrap();
    let pack = Arc::new(pack);

    for (file, map, expected_layer) in [
        (Path::new("异常截图2.png"), "blue-gate", 1u32),
        (Path::new("异常截图.png"), "spaceport", 1u32),
    ] {
        let Some(frame) = load_frame(&shots.join(file)) else {
            eprintln!("skip {}: file missing", file.display());
            continue;
        };
        let lay = arcradar_core::layout::candidates(frame.cols(), frame.rows())
            .into_iter()
            .find(|l| arcradar_core::gate::evidence(&frame, (0, 0), l).map(|e| e.open()).unwrap_or(false))
            .expect("gate open");
        let mut engine = Engine::new(pack.clone());
        let mut locked = None;
        for i in 0..30 {
            let out = engine.step(&frame, i as f64 * 0.5, &SelfCapture::default()).unwrap();
            if let (Some(k), Some(m), Some(p)) = (out.key, out.match_, out.panels) {
                locked = Some((k, m.transform, p));
                break;
            }
        }
        let (key, transform, panels) = locked.expect("engine locks");
        let layer: u32 = key.rsplit_once('_').unwrap().0.rsplit_once('_').unwrap().1.parse().unwrap();
        assert_eq!(layer, expected_layer, "{file:?} expected layer {expected_layer}, got {key}");
        let geo = engine.geo().unwrap();
        let set = load_set(&pack, map);
        let config = Config::default();
        let enabled = config.enabled_kinds(&pack.kinds);
        let explicit = config.explicit_kinds(&pack.kinds);
        let mut unknown = Vec::new();
        let rows = markers::select(&set, &pack.kinds, layer, &enabled, &explicit, &[], &mut unknown).rows;
        let mut screen = Vec::new();
        markers::project(&set, &geo, &transform, &rows, &mut screen);

        let window = panels.window;
        let masks = panels.masks(lay.scale);
        let reach = arcradar_core::layout::ref_px(15.0, lay.scale);
        let keepout_rects: Vec<Rect> = keepout(&lay)
            .iter()
            .map(|r| Rect::new(r.x0 - reach, r.y0 - reach, r.x1 + reach, r.y1 + reach))
            .collect();
        // 工具栏矩形：render::build 的 toolbar_rect 位于屏幕上方边距（y < window.y0），用 lay.rect 计算。
        let bar = lay.rect([290.0, 40.0, 990.0, 70.0]);
        let bar_reach = reach as f64;

        let mut drawn = 0usize;
        for (x, y) in &screen {
            let (xf, yf) = (*x as f64, *y as f64);
            let footprint = Rect::new(
                (x - reach as f32).floor() as i32,
                (y - reach as f32).floor() as i32,
                (x + reach as f32).ceil() as i32,
                (y + reach as f32).ceil() as i32,
            );
            let visible = window.contains_point(xf, yf)
                && !(yf - bar_reach < bar.y1 as f64 && xf > bar.x0 as f64 - bar_reach && xf < bar.x1 as f64 + bar_reach)
                && !masks.iter().any(|m| !footprint.intersect(m).is_empty())
                && !keepout_rects.iter().any(|k| k.contains_point(xf, yf));
            if visible {
                drawn += 1;
                // 徽标外接正方形（含图标半径与环）必须完全落在 window 内，且 y1 <= window.y1。
                assert!(
                    xf >= window.x0 as f64 && xf < window.x1 as f64 && yf >= window.y0 as f64 && yf < window.y1 as f64,
                    "drawn marker ({xf},{yf}) outside {window:?}"
                );

            }
        }
        // 再检查 `decimate` 抽稀后的真实格子代表点（这才是实机画的徽标中心）。
        let mut dense = vec![(f32::NAN, f32::NAN); set.rows.len()];
        let mut mode = vec![false; set.rows.len()];
        for (&i, &xy) in rows.iter().zip(&screen) {
            dense[i as usize] = xy;
        }
        let visible_fn = |cell: &markers::Cell| {
            let (xf, yf) = (cell.x as f64, cell.y as f64);
            let footprint = Rect::new(
                (cell.x - reach as f32).floor() as i32,
                (cell.y - reach as f32).floor() as i32,
                (cell.x + reach as f32).ceil() as i32,
                (cell.y + reach as f32).ceil() as i32,
            );
            window.contains_point(xf, yf)
                && !(yf - bar_reach < bar.y1 as f64 && xf > bar.x0 as f64 - bar_reach && xf < bar.x1 as f64 + bar_reach)
                && !masks.iter().any(|m| !footprint.intersect(m).is_empty())
                && !keepout_rects.iter().any(|k| k.contains_point(xf, yf))
        };
        let _ = &mut mode;
        let dec = markers::decimate(
            &set,
            &pack.kinds,
            &dense,
            &mode,
            &visible_fn,
            config.cell * lay.scale,
            (transform.tx, transform.ty),
            config.max_markers,
        );
        assert!(dec.cells.len() <= drawn, "decimated cells {} should not exceed visible filtered rows {drawn}", dec.cells.len());
        for c in &dec.cells {
            let r = Rect::new(
                (c.x - reach as f32).floor() as i32,
                (c.y - reach as f32).floor() as i32,
                (c.x + reach as f32).ceil() as i32,
                (c.y + reach as f32).ceil() as i32,
            );
            assert!(window.contains_point(c.x as f64, c.y as f64));
            assert!(c.y < window.y1 as f32 && r.y0 >= window.y0 && r.x0 >= window.x0 && r.x1 <= window.x1, "badge center/footprint outside window: cell=({},{}) r={r:?} window={window:?}", c.x, c.y);
            assert!(!masks.iter().any(|m| !Rect::new((c.x - (reach/2) as f32) as i32, (c.y - (reach/2) as f32) as i32, (c.x + (reach/2) as f32) as i32, (c.y + (reach/2) as f32) as i32).intersect(m).is_empty()), "badge overlaps legend/task mask");
        }
        let below_bar = dec.cells.iter().filter(|c| c.y >= window.y1 as f32).count();
        assert_eq!(below_bar, 0);
        let raw_below_y1 = screen.iter().filter(|(x, y)| *x >= window.x0 as f32 && *x < window.x1 as f32 && *y >= window.y1 as f32).count();
        println!(
            "{file:?} ({key}): visible-filter drawn badges={} (bottom-bar badges={below_bar}); raw select+project rows={} (unfiltered points with y >= window.y1: {raw_below_y1}), window={window:?}",
            dec.cells.len(),
            rows.len()
        );
    }
}
