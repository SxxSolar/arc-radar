//! 初始锁定：对参考地图图像做 SIFT + 暴力比率测试 + RANSAC 相似变换。
//!
//! 游戏内地图是公开参考图像的正北向上渲染，所以从参考像素到屏幕像素的变换是一个
//! 均匀缩放加一个平移。

use opencv::calib3d::{RANSAC, estimate_affine_partial_2d};
use opencv::core::{DMatch, KeyPoint, Mat, NORM_L2, Point2f, Vector, count_non_zero};
use opencv::features2d::{BFMatcher, Feature2DTrait, SIFT};
use opencv::prelude::*;

/// 对两个最近邻做 Lowe 比率测试。
pub const RATIO: f32 = 0.78;
/// RANSAC 重投影阈值，全分辨率屏幕像素。
pub const RANSAC_PX: f64 = 3.0;
/// 地图永远是正北向上：带旋转的拟合就是错的拟合。
pub const MAX_ROTATION_DEG: f64 = 1.0;
/// 关键点少于这个数的帧不是地图（空白或平坦的图像）。
pub const MIN_KEYPOINTS: usize = 30;

/// 均匀缩放 + 平移，参考图像像素 -> 全分辨率屏幕像素。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Similarity {
    pub scale: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Similarity {
    #[inline]
    pub fn to_screen(&self, x: f64, y: f64) -> (f64, f64) {
        (self.scale * x + self.tx, self.scale * y + self.ty)
    }
}

/// 一张参考地图图像的关键点与描述子。
pub struct Reference {
    pub keypoints: Vector<Point2f>,
    pub descriptors: Mat,
}

impl Reference {
    /// 一次性提取参考关键点与描述子；它们由数据层缓存在磁盘上。
    pub fn detect(gray: &Mat, nfeatures: i32) -> opencv::Result<Self> {
        let (keypoints, descriptors) = detect(gray, nfeatures)?;
        let keypoints = keypoints.iter().map(|k| k.pt()).collect::<Vec<_>>();
        Ok(Self {
            keypoints: Vector::<Point2f>::from_slice(&keypoints),
            descriptors,
        })
    }
}

/// 一帧在一张参考图上通过校验的锁定。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    pub transform: Similarity,
    pub inliers: i32,
}

/// `gray`（8 位单通道）的 SIFT 关键点与描述子。
pub fn detect(gray: &Mat, nfeatures: i32) -> opencv::Result<(Vector<KeyPoint>, Mat)> {
    let mut sift = SIFT::create(nfeatures, 3, 0.03, 10.0, 1.6, false)?;
    let mut keypoints = Vector::new();
    let mut descriptors = Mat::default();
    sift.detect_and_compute(
        gray,
        &Mat::default(),
        &mut keypoints,
        &mut descriptors,
        false,
    )?;
    Ok((keypoints, descriptors))
}

/// 比率测试之后，一帧的地图区域与一张参考图之间的点对应关系。
///
/// `src` 是参考像素，`dst` 是全分辨率屏幕像素。由调用方去拟合；比率测试已经去掉了
/// 含糊的匹配，但没去掉错的匹配。
#[derive(Debug, Default)]
pub struct Correspondences {
    pub src: Vector<Point2f>,
    pub dst: Vector<Point2f>,
}

/// `frame_gray` 的关键点及其在 `reference` 中通过比率测试的匹配。
///
/// `frame_gray` 是按 `work_scale` 缩放后的区域，所以屏幕像素 = 像素 / `work_scale`。
/// 关键点少于 [`MIN_KEYPOINTS`] 的帧不产生任何结果。
pub fn correspondences(
    frame_gray: &Mat,
    work_scale: f64,
    reference: &Reference,
    nfeatures: i32,
) -> opencv::Result<Correspondences> {
    FrameFeatures::detect(frame_gray, nfeatures)?.correspondences(work_scale, reference)
}

/// 一帧图像的 SIFT 特征，
/// 只检测一次，好让多张参考图都能与它匹配。
///
/// 一次锁定尝试会用同一张确认尺寸的图像去对最多三张参考图 —— `whole` 参考图的深度
/// 重试、确认、以及该地图的另一图层 —— 而在 1280 px 下每张都重新检测一次帧特征
/// 要花 80–150 ms（2026-12-15）。
pub struct FrameFeatures {
    keypoints: Vector<KeyPoint>,
    descriptors: Mat,
}

impl FrameFeatures {
    /// 在 `gray` 上最多检测 `nfeatures` 个关键点。
    pub fn detect(gray: &Mat, nfeatures: i32) -> opencv::Result<Self> {
        let (keypoints, descriptors) = detect(gray, nfeatures)?;
        Ok(Self { keypoints, descriptors })
    }

    pub fn len(&self) -> usize {
        self.keypoints.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keypoints.is_empty()
    }

    /// 对 `reference` 做比率测试匹配；
    /// `src` 为参考像素，`dst` 为全分辨率屏幕像素。
    pub fn correspondences(&self, work_scale: f64, reference: &Reference) -> opencv::Result<Correspondences> {
        let mut out = Correspondences::default();
        if self.keypoints.len() < MIN_KEYPOINTS {
            return Ok(out);
        }
        let matcher = BFMatcher::create(NORM_L2, false)?;
        let mut knn = Vector::<Vector<DMatch>>::new();
        matcher.knn_train_match_def(&self.descriptors, &reference.descriptors, &mut knn, 2)?;

        out.src.reserve(knn.len());
        out.dst.reserve(knn.len());
        for pair in knn.iter() {
            if pair.len() < 2 {
                continue;
            }
            let (best, second) = (pair.get(0)?, pair.get(1)?);
            if best.distance >= RATIO * second.distance {
                continue;
            }
            let p = self.keypoints.get(best.query_idx as usize)?.pt();
            out.src.push(reference.keypoints.get(best.train_idx as usize)?);
            out.dst.push(Point2f::new(
                (p.x as f64 / work_scale) as f32,
                (p.y as f64 / work_scale) as f32,
            ));
        }
        Ok(out)
    }

    /// 这些特征对 `reference` 的 RANSAC 相似变换；参见 [`match_frame`]。
    pub fn match_reference(
        &self,
        work_scale: f64,
        reference: &Reference,
        min_inliers: i32,
    ) -> opencv::Result<Option<Match>> {
        let pairs = self.correspondences(work_scale, reference)?;
        fit(&pairs, min_inliers)
    }
}

/// 对通过比率测试的对应关系拟合相似变换并做接受性检查。
fn fit(pairs: &Correspondences, min_inliers: i32) -> opencv::Result<Option<Match>> {
    if (pairs.src.len() as i32) < min_inliers {
        return Ok(None);
    }
    let mut mask = Mat::default();
    let m = estimate_affine_partial_2d(
        &pairs.src,
        &pairs.dst,
        &mut mask,
        RANSAC,
        RANSAC_PX,
        2000,
        0.99,
        10,
    )?;
    if m.empty() {
        return Ok(None);
    }
    let inliers = count_non_zero(&mask)?;
    if inliers < min_inliers {
        return Ok(None);
    }
    let (r0, r1) = (m.at_row::<f64>(0)?, m.at_row::<f64>(1)?);
    let scale = r0[0].hypot(r1[0]);
    if scale <= 0.0 || r1[0].atan2(r0[0]).to_degrees().abs() > MAX_ROTATION_DEG {
        return Ok(None);
    }
    Ok(Some(Match {
        transform: Similarity {
            scale,
            tx: r0[2],
            ty: r1[2],
        },
        inliers,
    }))
}

/// 把一帧截屏的地图区域与 `reference` 匹配。
///
/// `frame_gray` 是按 `work_scale` 缩放后的区域，所以屏幕像素 = 像素 / `work_scale`。
/// 调用方把该区域的偏移加到返回的平移上。
///
/// 帧不是地图、拟合带旋转、
/// 或 RANSAC 后存活的匹配少于 `min_inliers` 时返回 `None`。
pub fn match_frame(
    frame_gray: &Mat,
    work_scale: f64,
    reference: &Reference,
    min_inliers: i32,
    nfeatures: i32,
) -> opencv::Result<Option<Match>> {
    let pairs = correspondences(frame_gray, work_scale, reference, nfeatures)?;
    fit(&pairs, min_inliers)
}

/// 一帧对应关系的完整仿射拟合，
/// 即 2x3 矩阵 `[[a, b, tx], [c, d, ty]]`，供诊断用。
///
/// 引擎用相似变换来锁定，所以被拉伸或剪切的地图会在这里显现出来，而不会出现在
/// 会拒绝它的锁定本身里。
pub fn affine_fit(pairs: &Correspondences) -> opencv::Result<Option<[f64; 6]>> {
    if pairs.src.len() < MIN_KEYPOINTS {
        return Ok(None);
    }
    let mut mask = Mat::default();
    let m = opencv::calib3d::estimate_affine_2d(
        &pairs.src,
        &pairs.dst,
        &mut mask,
        RANSAC,
        RANSAC_PX,
        2000,
        0.99,
        10,
    )?;
    if m.empty() {
        return Ok(None);
    }
    let (r0, r1) = (m.at_row::<f64>(0)?, m.at_row::<f64>(1)?);
    Ok(Some([r0[0], r0[1], r0[2], r1[0], r1[1], r1[2]]))
}
