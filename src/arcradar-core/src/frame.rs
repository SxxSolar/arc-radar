//! 从一帧截屏里读出矩形。
//!
//! 桌面复制给出的是 BGRA 像素；静态图与回归测试提供的是 BGR。引擎要测量若干矩形 ——
//! 图例的标题带与图标列、地图视图、箭头周围的一块窗口 —— 矩形在被读取时才转换。
//! 这样只在少数几处被读取的帧，就只在这几处转换：把整帧 3440x1440 先转成 BGR，
//! 实测在 13 ms 的一帧里占了 2 ms，
//! 而那些像素根本没人看。

use opencv::core::{AlgorithmHint, Mat, Rect as CvRect};
use opencv::imgproc::{COLOR_BGR2GRAY, COLOR_BGRA2BGR, COLOR_BGRA2GRAY, cvt_color};
use opencv::prelude::*;

/// `frame` 的全部。
pub fn whole(frame: &Mat) -> CvRect {
    CvRect::new(0, 0, frame.cols(), frame.rows())
}

/// `r` 作为 BGR 图像：BGR 帧的矩形拷贝，或 BGRA 帧的转换结果。
pub fn bgr(frame: &Mat, r: CvRect) -> opencv::Result<Mat> {
    let view = Mat::roi(frame, r)?;
    if frame.channels() == 4 {
        let mut out = Mat::default();
        cvt_color(&view, &mut out, COLOR_BGRA2BGR, 0, AlgorithmHint::ALGO_HINT_DEFAULT)?;
        Ok(out)
    } else {
        Ok(view.clone_pointee())
    }
}

/// `r` 作为单通道图像。
pub fn gray(frame: &Mat, r: CvRect) -> opencv::Result<Mat> {
    let view = Mat::roi(frame, r)?;
    let code = if frame.channels() == 4 { COLOR_BGRA2GRAY } else { COLOR_BGR2GRAY };
    let mut out = Mat::default();
    cvt_color(&view, &mut out, code, 0, AlgorithmHint::ALGO_HINT_DEFAULT)?;
    Ok(out)
}
