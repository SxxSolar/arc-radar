//! 同进程连续帧 E 键切层测试：锁定一层后连续喂另一层真实截图，验证引擎在 10 帧内
//! 切到目标图层参考图、更新底图变换，并且按新图层筛出的点位集合随之改变。
//!
//! 素材路径全部来自环境变量 `ARCRADAR_SCREENSHOTS_DIR` 与 `ARCRADAR_DATA_DIR`，缺失时跳过。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arcradar_core::config::Config;
use arcradar_core::data::Pack;
use arcradar_core::engine::{Engine, SelfCapture};
use arcradar_core::markers::{self, MarkerSet};
use opencv::core::{Mat, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};

fn load_frame(path: &Path) -> Option<Mat> {
    let bytes = std::fs::read(path).ok()?;
    let buf = Vector::<u8>::from_slice(&bytes);
    imdecode(&buf, IMREAD_COLOR).ok()
}

fn load_set(pack: &Pack, map: &str) -> Option<MarkerSet> {
    let bytes = std::fs::read(pack.root.join("cn").join(format!("{map}.cn"))).ok()?;
    MarkerSet::from_cn(&bytes, map, &pack.kinds).ok()
}

fn select_layer(pack: &Pack, set: &MarkerSet, layer: u32) -> Vec<u32> {
    let cfg = Config::default();
    let enabled = cfg.enabled_kinds(&pack.kinds);
    let explicit = cfg.explicit_kinds(&pack.kinds);
    let mut unknown = Vec::new();
    markers::select(set, &pack.kinds, layer, &enabled, &explicit, &[], &mut unknown).rows
}

fn layer_of_key(key: &str) -> u32 {
    key.rsplit_once('_')
        .and_then(|(head, _)| head.rsplit_once('_'))
        .and_then(|(_, l)| l.parse().ok())
        .expect("reference key layer index")
}

fn run_switch(map: &str, from_layer: u32, to_layer: u32) {
    let Ok(shots) = std::env::var("ARCRADAR_SCREENSHOTS_DIR") else {
        eprintln!("skip layer_switch: ARCRADAR_SCREENSHOTS_DIR unset");
        return;
    };
    let Ok(data) = std::env::var("ARCRADAR_DATA_DIR") else {
        eprintln!("skip layer_switch: ARCRADAR_DATA_DIR unset");
        return;
    };
    let shots = PathBuf::from(shots);
    let from_path = shots.join(format!("raid_{map}_L{from_layer}_plain_01.png"));
    let to_path = shots.join(format!("raid_{map}_L{to_layer}_plain_01.png"));
    let (Some(from_frame), Some(to_frame)) = (load_frame(&from_path), load_frame(&to_path)) else {
        eprintln!("skip layer_switch for {map}: frames missing");
        return;
    };
    let (pack, _) = Pack::open(Path::new(&data)).expect("pack opens");
    let pack = Arc::new(pack);
    let set = load_set(&pack, map).expect("cn markers load");

    let mut engine = Engine::new(pack.clone());
    let own = SelfCapture::default();
    let mut locked_key = None;
    let mut frame_idx = 0usize;
    for i in 0..40 {
        let out = engine.step(&from_frame, frame_idx as f64 * 0.5, &own).unwrap();
        frame_idx += 1;
        if let Some(k) = out.key {
            if layer_of_key(&k) == from_layer {
                locked_key = Some(k);
                break;
            }
        }
        if out.note.as_deref().is_some_and(|n| n.starts_with("no reference")) && i > 25 {
            break;
        }
    }
    let from_key = locked_key.unwrap_or_else(|| panic!("{map} should lock initial layer {from_layer}"));
    let from_layer_idx = layer_of_key(&from_key);
    assert_eq!(from_layer_idx, from_layer, "{map} initial layer mismatch");
    let from_transform = engine.transform().expect("locked transform");
    let from_geo = engine.geo().unwrap();
    let from_rows = select_layer(&pack, &set, from_layer);
    let mut from_screen = Vec::new();
    markers::project(&set, &from_geo, &from_transform, &from_rows, &mut from_screen);

    // Feed target layer frames (up to 10 frames after initial switch).
    let mut switch_frames = 0usize;
    let mut switched_key = None;
    let mut switched_transform = None;
    for i in 0..20 {
        let now = frame_idx as f64 * 0.5;
        let out = engine.step(&to_frame, now, &own).unwrap();
        frame_idx += 1;
        switch_frames = i + 1;
        if let Some(k) = out.key {
            if layer_of_key(&k) == to_layer {
                switched_key = Some(k);
                switched_transform = engine.transform();
                break;
            }
        }
    }

    let Some(to_key) = switched_key else {
        panic!("{map} did not switch L{from_layer}->L{to_layer} within 20 frames (last key {:?})", engine.key());
    };
    let to_layer_idx = layer_of_key(&to_key);
    assert_eq!(to_layer_idx, to_layer, "{map} switched to wrong layer: {to_key}");
    assert_ne!(to_key, from_key, "reference key must change");
    assert!(switch_frames <= 10, "{map} switch took {switch_frames} frames (>10)");
    let to_transform = switched_transform.expect("switched transform");
    assert!(
        (to_transform.scale - from_transform.scale).abs() > 1e-4
            || (to_transform.tx - from_transform.tx).abs() > 0.5
            || (to_transform.ty - from_transform.ty).abs() > 0.5,
        "transform must update after layer switch: {from_transform:?} -> {to_transform:?}"
    );
    let to_geo = engine.geo().expect("switched geo");
    let to_rows = select_layer(&pack, &set, to_layer);
    assert_ne!(from_rows, to_rows, "selected row set must differ between layers");
    let mut to_screen = Vec::new();
    markers::project(&set, &to_geo, &to_transform, &to_rows, &mut to_screen);
    println!(
        "{map} L{from_layer}->L{to_layer}: {switch_frames} frames, {from_key} -> {to_key}, rows {} -> {}, transform {from_transform:?} -> {to_transform:?}",
        from_rows.len(),
        to_rows.len()
    );
}

#[test]
fn blue_gate_switches_both_directions() {
    run_switch("blue-gate", 1, 0);
    run_switch("blue-gate", 0, 1);
}

#[test]
fn spaceport_switches_both_directions() {
    run_switch("spaceport", 1, 0);
    run_switch("spaceport", 0, 1);
}

#[test]
fn stella_montis_switches_both_directions() {
    run_switch("stella-montis", 1, 0);
    run_switch("stella-montis", 0, 1);
}
