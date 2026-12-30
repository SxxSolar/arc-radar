//! 初锁精度回归：首次 `Engine` 锁定第 0 帧的 transform 与继续喂同一帧 10 步后的
//! 收敛 transform 之间的点位平均偏移不得超过 6 像素。
//!
//! 历史问题：SIFT 粗拟合后初锁若直接采纳，点位与地图自带的灰点之间有十几像素偏移，
//! 要等跟踪器后续若干帧才慢慢贴合。本测试用现成实机截图钉住「第 0 帧即贴合」。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, SelfCapture};
use arcradar_core::geo::Geo;
use arcradar_core::lock::Similarity;
use arcradar_core::markers::MarkerSet;
use opencv::core::{Mat, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};

fn load_frame(path: &Path) -> Option<Mat> {
    let bytes = std::fs::read(path).ok()?;
    imdecode(&Vector::<u8>::from_slice(&bytes), IMREAD_COLOR).ok()
}

fn marker_offsets(t0: &Similarity, t1: &Similarity, geo: &Geo, set: &MarkerSet) -> (f64, f64) {
    let mut sum = 0.0f64;
    let mut max_d = 0.0f64;
    for row in &set.rows {
        let (x, y) = geo.world_to_image(row.lat, row.lng);
        let (ax, ay) = t0.to_screen(x, y);
        let (bx, by) = t1.to_screen(x, y);
        let d = (ax - bx).hypot(ay - by);
        sum += d;
        max_d = max_d.max(d);
    }
    (sum / set.rows.len().max(1) as f64, max_d)
}

#[test]
fn frame0_lock_transform_is_within_6px_of_settled_transform() {
    let (Ok(shots), Ok(data)) = (
        std::env::var("ARCRADAR_SCREENSHOTS_DIR"),
        std::env::var("ARCRADAR_DATA_DIR"),
    ) else {
        eprintln!("skip initial_refine: ARCRADAR_SCREENSHOTS_DIR / ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let (pack, _) = Pack::open(Path::new(&data)).unwrap();
    let pack = Arc::new(pack);

    for (file, map) in [
        ("raid_blue-gate_L1_plain_01.png", "blue-gate"),
        ("raid_blue-gate_L1_plain_02.png", "blue-gate"),
        ("raid_dam_L0_plain_01.png", "dam"),
        ("raid_dam_L0_plain_02.png", "dam"),
    ] {
        let Some(frame) = load_frame(&shots.join(file)) else {
            eprintln!("skip {file}: missing");
            continue;
        };
        let bytes = std::fs::read(pack.root.join("cn").join(format!("{map}.cn"))).unwrap();
        let set = MarkerSet::from_cn(&bytes, map, &pack.kinds).unwrap();
        let mut engine = Engine::new(pack.clone());
        let mut first = None;
        for i in 0..40 {
            let out = engine
                .step(&frame, i as f64 * 0.05, &SelfCapture::default())
                .unwrap();
            if let (Some(k), Some(m)) = (&out.key, out.match_) {
                first = Some((k.clone(), m.transform, m.inliers, out.panels.as_ref().map(|p| p.window)));
                break;
            }
        }
        let (key, t0, inliers, _) = first.unwrap_or_else(|| panic!("{file} did not lock"));
        let geo = engine.geo().expect("locked geo");
        for i in 40..50 {
            engine
                .step(&frame, i as f64 * 0.05, &SelfCapture::default())
                .unwrap();
        }
        let t_settled = engine.transform().expect("still locked after 10 more steps");
        let (avg, max) = marker_offsets(&t0, &t_settled, &geo, &set);
        let origin_shift = (t0.tx - t_settled.tx).abs().max((t0.ty - t_settled.ty).abs());
        println!(
            "{file}: locked {key} sift_inliers={inliers}, t0=(s={:.6}, tx={:.3}, ty={:.3}), settled=(s={:.6}, tx={:.3}, ty={:.3}), marker avg diff={avg:.4} px, max diff={max:.4} px, origin shift={origin_shift:.4} px",
            t0.scale, t0.tx, t0.ty, t_settled.scale, t_settled.tx, t_settled.ty,
        );
        assert!(avg <= 6.0, "{file}: frame-0 marker mean offset {avg:.3} px > 6 px (max {max:.3})");
        assert!(max <= 6.0, "{file}: frame-0 marker max offset {max:.3} px > 6 px");
    }
}
