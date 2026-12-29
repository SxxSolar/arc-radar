//! 校准截图：在截取到的一帧上画出 UI 像素参考网格和检测到的矩形，写到 `captures/`。
//!
//! 网格让错位不借助任何测量工具就能看出来：每条线都标着它的参考坐标，所以一个偏了的矩形
//! 能与一个偏了的布局缩放区分开。

use std::path::{Path, PathBuf};

use arcradar_core::layout::{Layout, REF_H, REF_W};
use arcradar_core::panels;
use opencv::core::{Mat, Point, Rect as CvRect, Scalar, Vector};
use opencv::imgcodecs::{IMWRITE_JPEG_QUALITY, imencode};
use opencv::imgproc::{FONT_HERSHEY_SIMPLEX, LINE_AA, line, put_text, rectangle};
use opencv::prelude::*;

use crate::diag::stamp;

/// 网格步长，单位为参考像素，以及画得更粗的那个倍数。
const STEP: f64 = 100.0;
const MAJOR: f64 = 500.0;

fn color(rgb: [u8; 3]) -> Scalar {
    Scalar::new(rgb[2] as f64, rgb[1] as f64, rgb[0] as f64, 0.0)
}

fn frame_rect(out: &mut Mat, r: arcradar_core::layout::Rect, rgb: [u8; 3], thickness: i32) -> opencv::Result<()> {
    if r.is_empty() {
        return Ok(());
    }
    rectangle(
        out,
        CvRect::new(r.x0, r.y0, r.width(), r.height()),
        color(rgb),
        thickness,
        LINE_AA,
        0,
    )
}

/// 把 `frame` 按截取时的样子（什么都没画）写成 `out_dir/calib-<stamp>.png`。标注截图是从
/// 同一批像素来的，所以两者可以互相对照。
pub fn original(out_dir: &Path, frame: &Mat) -> Result<PathBuf, String> {
    if frame.empty() {
        return Err("没有可用的画面".to_string());
    }
    std::fs::create_dir_all(out_dir).map_err(|e| format!("无法创建 {}: {e}", out_dir.display()))?;
    let path = out_dir.join(format!("calib-{}.png", stamp()));
    let mut buf = Vector::<u8>::new();
    imencode(".png", frame, &mut buf, &Vector::<i32>::new()).map_err(|e| format!("编码原图失败: {e}"))?;
    std::fs::write(&path, buf.to_vec()).map_err(|e| format!("无法写入 {}: {e}", path.display()))?;
    Ok(path)
}

/// 在 `frame` 的一份拷贝上画出网格和检测到的矩形，写成
/// `out_dir/calibrate-<stamp>-<mode>.jpg`。返回文件路径。
pub fn capture(out_dir: &Path, frame: &Mat, lay: &Layout) -> Result<PathBuf, String> {
    if frame.empty() {
        return Err("没有可用的画面".to_string());
    }
    std::fs::create_dir_all(out_dir).map_err(|e| format!("无法创建 {}: {e}", out_dir.display()))?;
    let mut out = frame.clone();
    let area = lay.rect([0.0, 0.0, REF_W, REF_H]);
    let font = (0.42 * lay.scale).max(0.4);

    // 网格：每 100 个参考像素一条细线，每 500 个一条粗线，标上参考坐标，这样矩形的位置可以
    // 直接从图上读出来。
    let mut x = 0.0;
    while x <= REF_W {
        let sx = lay.x(x).round() as i32;
        let major = (x / MAJOR).fract() == 0.0;
        line(&mut out, Point::new(sx, area.y0), Point::new(sx, area.y1), color([90, 90, 90]), if major { 2 } else { 1 }, LINE_AA, 0)
            .map_err(|e| format!("绘制网格失败: {e}"))?;
        put_text(&mut out, &format!("{x:.0}"), Point::new(sx + 3, area.y0 + (14.0 * lay.scale) as i32), FONT_HERSHEY_SIMPLEX, font, color([200, 200, 200]), 1, LINE_AA, false)
            .map_err(|e| format!("绘制网格标签失败: {e}"))?;
        x += STEP;
    }
    let mut y = 0.0;
    while y <= REF_H {
        let sy = lay.y(y).round() as i32;
        let major = (y / MAJOR).fract() == 0.0;
        line(&mut out, Point::new(area.x0, sy), Point::new(area.x1, sy), color([90, 90, 90]), if major { 2 } else { 1 }, LINE_AA, 0)
            .map_err(|e| format!("绘制网格失败: {e}"))?;
        put_text(&mut out, &format!("{y:.0}"), Point::new(area.x0 + 3, sy - 3), FONT_HERSHEY_SIMPLEX, font, color([200, 200, 200]), 1, LINE_AA, false)
            .map_err(|e| format!("绘制网格标签失败: {e}"))?;
        y += STEP;
    }

    let detected = panels::detect(frame, (0, 0), lay).map_err(|e| format!("面板检测失败: {e}"))?;
    let thick = (2.0 * lay.scale).round().max(1.0) as i32;
    // 地图窗口：绿色。面板掩膜：红色。门控裁剪框：黄色。用于匹配的地图视图：青色。
    frame_rect(&mut out, detected.window, [0, 255, 0], thick).map_err(|e| format!("绘制检测矩形失败: {e}"))?;
    for m in detected.masks(lay.scale) {
        frame_rect(&mut out, m, [255, 0, 0], thick).map_err(|e| format!("绘制检测矩形失败: {e}"))?;
    }
    frame_rect(&mut out, arcradar_core::gate::crop_rect(lay), [255, 255, 0], thick)
        .map_err(|e| format!("绘制检测矩形失败: {e}"))?;
    frame_rect(&mut out, lay.map_view(), [0, 255, 255], thick).map_err(|e| format!("绘制检测矩形失败: {e}"))?;

    // 每个布局一个文件：比 16:9 更宽的显示器有两个候选，两个都画。
    let mode = match lay.mode {
        arcradar_core::layout::Mode::Center => "center",
        arcradar_core::layout::Mode::Edge => "edge",
    };
    let path = out_dir.join(format!("calibrate-{}-{mode}.jpg", stamp()));
    let mut buf = Vector::<u8>::new();
    let params = Vector::<i32>::from_slice(&[IMWRITE_JPEG_QUALITY, 90]);
    imencode(".jpg", &out, &mut buf, &params).map_err(|e| format!("编码校准截图失败: {e}"))?;
    std::fs::write(&path, buf.to_vec()).map_err(|e| format!("无法写入 {}: {e}", path.display()))?;
    Ok(path)
}
