//! 数据包：`manifest.json`、种类表，以及每张参考图的图像 / 特征文件。
//!
//! 打开一个数据包很便宜 —— 一个清单加一张种类表 —— 因为参考集大约是二十张图及其特征，
//! 而引擎一次只需要其中一张。
//! 参考图需要的一切都在 `load_ref` 里读取，它在解码任何东西之前先按清单校验该文件的
//! SHA-256。
//!
//! 数据包由 `tools/pack.py` 写出；本模块只读。参考图一律从内存解码，绝不按路径解码：
//! `imread` 打不开国服的夹具文件名。
//!
//! 标记与地图数据 © MetaForge — <https://metaforge.app/arc-raiders>

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use opencv::core::{CV_32F, Mat, Point2f, Scalar, Size, Vector};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imdecode};
use opencv::imgproc::{INTER_AREA, resize};
use opencv::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::{Candidate, RefInfo, RefSource};
use crate::geo::{Geo, MapRect};
use crate::kinds::KindTable;
use crate::layout::Rect;
use crate::lock::Reference;

/// 本构建读取的数据包布局版本。
pub const PACK_VERSION: u32 = 1;

/// 数据包顺序中的地图 id：`tools/pack.py` 写出的顺序，也是引擎轮询的顺序。
pub const MAPS: [&str; 7] = [
    "dam",
    "spaceport",
    "buried-city",
    "blue-gate",
    "stella-montis",
    "riven-tides",
    "pendola-pass",
];

/// 缩略图直方图的箱数。
const HIST_BINS: usize = 64;
/// 取直方图所用的缩略图边长。
const THUMB: i32 = 64;
/// 一个 SIFT 描述子的列数。
const DESC_COLS: usize = 128;
/// `.feat` 文件的魔数。
const FEAT_MAGIC: &[u8; 4] = b"ARF1";

/// 一个已打开的数据包。
pub struct Pack {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub kinds: KindTable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Manifest {
    pub version: u32,
    pub generated: String,
    pub attribution: String,
    pub maps: BTreeMap<String, MapDef>,
    pub files: Vec<FileEntry>,
    pub seams: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MapDef {
    pub zh: String,
    pub en: String,
    pub layers: Vec<LayerDef>,
    /// 可玩区域，世界单位，`(y1, x1, y2, x2)`。
    pub world: [f64; 4],
    /// 同一区域在 zoom-0 瓦片像素下的范围。
    pub tile: [f64; 4],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LayerDef {
    pub index: u32,
    pub name: String,
}

/// 数据包的一个文件及其摘要。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FileEntry {
    /// 相对数据包根目录的路径，以 `/` 分隔。
    pub path: String,
    pub bytes: u64,
    /// 小写十六进制 SHA-256。
    pub sha256: String,
}

/// `ref/<key>.json`：一张参考图是什么、它在世界中的位置。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RefMeta {
    pub map: String,
    pub layer: u32,
    pub layer_name: String,
    pub spec: String,
    pub z: i32,
    pub ox: f64,
    pub oy: f64,
    pub scale: f64,
    /// 图像的 `[width, height]`。
    pub shape: [u32; 2],
    /// 含有图内容的区域，图像像素 `[x0, y0, x1, y1]`。
    pub pic: [f64; 4],
    pub seams: f64,
    pub features: u32,
    pub world: [f64; 4],
    pub tile: [f64; 4],
    /// 参考图的键，`"<map>_<layer>_<spec>"`。
    ///
    /// 文件里没有它：`tools/pack.py` 写元数据时不带这个字段，而键就是文件名，所以由
    /// `load_ref` 补上。读入时可选，读出时总是存在。
    #[serde(default)]
    pub key: String,
}

/// 一张参考图，已可供引擎使用。
pub struct LoadedRef {
    pub key: String,
    pub meta: RefMeta,
    pub geo: Geo,
    /// 含有图内容的图像像素。
    pub pic: Rect,
    /// 解码后的参考图，8 位单通道。
    pub gray: Mat,
    pub reference: Reference,
    /// `gray` 的缩略图直方图。
    pub hist: [f32; 64],
    /// 预计算的跟踪角点；数据包不带 `.corner` 文件时为空。
    pub corners: Vec<(f32, f32)>,
}

/// `detail` / `whole`；仓库里的旧夹具写作 `hi` / `full`。
fn normalize_spec(spec: &str) -> &str {
    match spec {
        "hi" => "detail",
        "full" => "whole",
        other => other,
    }
}

/// `(map, layer, spec)` 三元组的规范键。
fn canonical_key(map: &str, layer: u32, spec: &str) -> String {
    format!("{map}_{layer}_{}", normalize_spec(spec))
}

impl Pack {
    /// 打开数据包：读取 `manifest.json` 与 `kinds.json`。
    ///
    /// 返回数据包，以及途中发现的可读问题说明（显示在托盘里）。
    /// 清单缺失或格式错误是错误：没有清单就没有数据包。
    /// `kinds.json` 缺失或读不出来只是一个问题 —— 改用内置表 —— 因为标记仍然值得显示。
    /// 这里不读取 `ref/` 下的任何东西。
    pub fn open(root: &Path) -> Result<(Self, Vec<String>), String> {
        let manifest_path = root.join("manifest.json");
        let text = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("数据包无法读取 {}: {e}", manifest_path.display()))?;
        let manifest: Manifest = serde_json::from_str(&text)
            .map_err(|e| format!("数据包清单无法解析 {}: {e}", manifest_path.display()))?;

        let mut problems = Vec::new();
        let kinds_path = root.join("kinds.json");
        let kinds = match std::fs::read_to_string(&kinds_path) {
            Ok(text) => match KindTable::from_json(&text) {
                Ok(kinds) => kinds,
                Err(e) => {
                    problems.push(format!("种类表无法解析，改用内置表: {e}"));
                    KindTable::builtin()
                }
            },
            Err(e) => {
                problems.push(format!("种类表缺失，改用内置表: {e}"));
                KindTable::builtin()
            }
        };
        Ok((
            Self {
                root: root.to_path_buf(),
                manifest,
                kinds,
            },
            problems,
        ))
    }

    /// 数据包是否按本构建的布局写出。
    pub fn version_ok(&self) -> bool {
        self.manifest.version == PACK_VERSION
    }

    /// 清单中各地图要求的全部参考图，已排序：`"<map>_<layer>_<spec>"`。
    ///
    /// 这个列表由地图表推出，而不是来自磁盘上的文件，所以下载失败的参考图也会出现在
    /// 这里，并在引擎尝试加载它时报告问题，
    /// 而不是悄悄缩小引擎轮询的集合。
    pub fn ref_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (map, def) in &self.manifest.maps {
            for layer in &def.layers {
                for spec in ["detail", "whole"] {
                    keys.push(canonical_key(map, layer.index, spec));
                }
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    /// 一张参考图的三个文件是否都存在。
    pub fn has_ref(&self, key: &str) -> bool {
        let key = self.canonical(key);
        let dir = self.root.join("ref");
        ["json", "jpg", "feat"]
            .iter()
            .all(|ext| dir.join(format!("{key}.{ext}")).is_file())
    }

    /// 加载一张参考图：元数据、图像、特征、几何。
    ///
    /// 清单列出了图像的摘要时，会按它校验图像，这样被截断的下载或手工改过的文件会被
    /// 报告出来，而不是被锁定到。
    pub fn load_ref(&self, key: &str) -> Result<LoadedRef, String> {
        let key = self.canonical(key);
        let dir = self.root.join("ref");

        let meta_path = dir.join(format!("{key}.json"));
        let meta_text = std::fs::read_to_string(&meta_path)
            .map_err(|e| format!("文件无法读取 {}: {e}", meta_path.display()))?;
        let mut meta: RefMeta = serde_json::from_str(&meta_text)
            .map_err(|e| format!("参考图元数据无法解析 {}: {e}", meta_path.display()))?;
        // 文件名就是键；元数据自己的 `spec` 可能用的是旧写法。
        meta.spec = normalize_spec(&meta.spec).to_string();
        meta.key = key.clone();

        let jpg_path = dir.join(format!("{key}.jpg"));
        let jpg = read_file(&jpg_path)?;
        self.verify(&format!("ref/{key}.jpg"), &jpg)?;
        let gray = decode_gray(&jpg, &jpg_path)?;

        let feat_path = dir.join(format!("{key}.feat"));
        let feat = read_file(&feat_path)?;
        self.verify(&format!("ref/{key}.feat"), &feat)?;
        let (points, descriptors) = parse_feat(&feat)
            .map_err(|e| format!("参考图特征无法解析 {}: {e}", feat_path.display()))?;

        let reference = Reference {
            keypoints: Vector::<Point2f>::from_slice(
                &points
                    .iter()
                    .map(|&(x, y)| Point2f::new(x, y))
                    .collect::<Vec<_>>(),
            ),
            descriptors: descriptor_mat(&descriptors)?,
        };

        let geo = Geo {
            map: MapRect {
                world: meta.world,
                tile: meta.tile,
            },
            z: meta.z,
            ox: meta.ox,
            oy: meta.oy,
            scale: meta.scale,
        };
        let pic = Rect::new(
            meta.pic[0].round() as i32,
            meta.pic[1].round() as i32,
            meta.pic[2].round() as i32,
            meta.pic[3].round() as i32,
        );
        let hist = descriptor(&gray);
        // 跟踪角点：可选，因为在预计算它们之前构建的数据包仍然必须能加载
        // （那样引擎就照旧运行检测器）。
        let corners = match std::fs::read(dir.join(format!("{key}.corner"))) {
            Ok(bytes) => {
                self.verify(&format!("ref/{key}.corner"), &bytes)?;
                parse_corners(&bytes)
                    .map_err(|e| format!("角点文件无法解析 {}: {e}", dir.join(format!("{key}.corner")).display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("角点文件无法读取 {}: {e}", dir.join(format!("{key}.corner")).display())),
        };
        Ok(LoadedRef {
            key,
            meta,
            geo,
            pic,
            gray,
            reference,
            hist,
            corners,
        })
    }

    /// 一张地图的原始 `markers/<map>.json` 文本；由调用方解析。
    pub fn read_markers(&self, map: &str) -> Result<String, String> {
        let path = self.root.join("markers").join(format!("{map}.json"));
        std::fs::read_to_string(&path).map_err(|e| format!("点位文件无法读取 {}: {e}", path.display()))
    }

    /// 本数据包的地图 id，已排序。
    pub fn map_ids(&self) -> Vec<String> {
        self.manifest.maps.keys().cloned().collect()
    }

    /// 一张参考图的特征，只读它的 `.feat` 文件。
    ///
    /// 锁定在选定参考图之前先用这些特征探测，所以这条路径只读一个文件并解析它；
    /// 图像与它的角点留给 [`Pack::load_ref`]，
    /// 由它按清单校验这两个文件。
    pub fn load_features(&self, key: &str) -> Result<Reference, String> {
        let key = self.canonical(key);
        let feat_path = self.root.join("ref").join(format!("{key}.feat"));
        let feat = read_file(&feat_path)?;
        let (points, descriptors) = parse_feat(&feat)
            .map_err(|e| format!("参考图特征无法解析 {}: {e}", feat_path.display()))?;
        Ok(Reference {
            keypoints: Vector::<Point2f>::from_slice(
                &points
                    .iter()
                    .map(|&(x, y)| Point2f::new(x, y))
                    .collect::<Vec<_>>(),
            ),
            descriptors: descriptor_mat(&descriptors)?,
        })
    }

    /// 按清单的摘要校验数据包的一个文件。清单没有列出的文件一律接受：清单是数据包
    /// 自己的记录，不是策略。
    fn verify(&self, rel: &str, bytes: &[u8]) -> Result<(), String> {
        let Some(entry) = self.manifest.files.iter().find(|f| f.path == rel) else {
            return Ok(());
        };
        let digest = hex_sha256(bytes);
        if digest.eq_ignore_ascii_case(&entry.sha256) {
            return Ok(());
        }
        Err(format!(
            "文件校验失败 {rel}: 清单 sha256 {}，实际 {digest}",
            entry.sha256
        ))
    }

    /// 规格写法归一化后的键，使旧的 `hi` / `full` 名字也能用。
    ///
    /// 只动末尾的规格：地图 id 含 `-` 但绝不含 `_`，
    /// 所以从右边切分不会被地图名搞混。
    fn canonical(&self, key: &str) -> String {
        match key.rsplit_once('_') {
            Some((head, spec)) => format!("{head}_{}", normalize_spec(spec)),
            None => key.to_string(),
        }
    }
}

impl RefSource for Pack {
    fn keys(&self) -> Vec<String> {
        self.ref_keys()
    }

    /// 从键本身读出地图与图层：
    /// 这段代码在每个探测周期都运行，绝不能碰磁盘。
    fn info(&self, key: &str) -> Option<RefInfo> {
        let (head, _) = key.rsplit_once('_')?;
        let (map, layer) = head.rsplit_once('_')?;
        let layer = layer.parse().ok()?;
        self.manifest.maps.contains_key(map).then(|| RefInfo {
            map: map.to_string(),
            layer,
        })
    }

    fn features(&self, key: &str) -> Result<Reference, String> {
        self.load_features(key)
    }

    fn load(&self, key: &str) -> Result<Candidate, String> {
        let loaded = self.load_ref(key)?;
        Ok(Candidate {
            key: loaded.key,
            map: loaded.meta.map,
            layer: loaded.meta.layer,
            reference: loaded.reference,
            pic: loaded.pic,
            gray: loaded.gray,
            geo: loaded.geo,
            corners: loaded.corners,
        })
    }
}

/// 读取一个文件，出错时带上文件名。
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("文件无法读取 {}: {e}", path.display()))
}

/// `bytes` 的小写十六进制 SHA-256。
fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 把内存中的 JPEG 解码为 8 位灰度图。
fn decode_gray(bytes: &[u8], path: &Path) -> Result<Mat, String> {
    let buf = Vector::<u8>::from_slice(bytes);
    let gray = imdecode(&buf, IMREAD_GRAYSCALE)
        .map_err(|e| format!("参考图无法解码 {}: {e}", path.display()))?;
    if gray.empty() {
        // 不是图像的缓冲区对 OpenCV 来说不算错误，只会给出一个空结果。
        return Err(format!("参考图无法解码 {}: 不是图像", path.display()));
    }
    Ok(gray)
}

/// 由行主序描述子值构成的 `N × 128` `CV_32F`，即 `BFMatcher` 期望的布局。
fn descriptor_mat(values: &[f32]) -> Result<Mat, String> {
    let rows = values.len() / DESC_COLS;
    if values.len() != rows * DESC_COLS {
        return Err(format!("特征描述子长度 {} 不是 {DESC_COLS} 的倍数", values.len()));
    }
    let rows_i32 = i32::try_from(rows).map_err(|_| format!("特征数量 {rows} 过大"))?;
    let mut mat = Mat::new_rows_cols_with_default(rows_i32, DESC_COLS as i32, CV_32F, Scalar::all(0.0))
        .map_err(|e| format!("特征描述子无法分配: {e}"))?;
    for (i, row) in values.chunks_exact(DESC_COLS).enumerate() {
        // `i < rows <= i32::MAX`，且新分配的 Mat 是连续的。
        let dst = mat
            .at_row_mut::<f32>(i as i32)
            .map_err(|e| format!("特征描述子无法写入: {e}"))?;
        dst.copy_from_slice(row);
    }
    Ok(mat)
}

/// 解析 `.feat` 文件：`b"ARF1"`、`u32` N、`N × 2 × f32` 角点、`N × 128 × f32` 描述子，
/// 全部小端，长度恰为 `8 + N * 8 + N * 128 * 4` 字节。
///
/// 描述子保持 `f32`：它们就是 SIFT 给出的结果，
/// 量化会改变锁定所施加的比率测试。
pub fn parse_feat(bytes: &[u8]) -> Result<(Vec<(f32, f32)>, Vec<f32>), String> {
    const HEADER: usize = 8;
    const POINT: usize = 8;
    const DESC: usize = DESC_COLS * 4;
    if bytes.len() < HEADER {
        return Err(format!("特征文件只有 {} 字节，没有头部", bytes.len()));
    }
    if &bytes[..4] != FEAT_MAGIC {
        return Err("特征文件标识不是 ARF1".to_string());
    }
    let count = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let points_len = count.checked_mul(POINT).ok_or("特征数量溢出")?;
    let desc_len = count.checked_mul(DESC).ok_or("特征数量溢出")?;
    let expected = HEADER
        .checked_add(points_len)
        .and_then(|n| n.checked_add(desc_len))
        .ok_or("特征文件长度溢出")?;
    if bytes.len() != expected {
        return Err(format!(
            "特征文件长度 {} 与特征数 {count} 不符，应为 {expected}",
            bytes.len()
        ));
    }

    let mut points = Vec::with_capacity(count);
    let mut descriptors = Vec::with_capacity(desc_len / 4);
    let mut rest = &bytes[HEADER..];
    for _ in 0..count {
        let (x, tail) = read_f32(rest)?;
        let (y, tail) = read_f32(tail)?;
        points.push((x, y));
        rest = tail;
    }
    while !rest.is_empty() {
        let (value, tail) = read_f32(rest)?;
        descriptors.push(value);
        rest = tail;
    }
    Ok((points, descriptors))
}

/// 从 `bytes` 开头取出一个小端 `f32`，以及它之后的内容。
fn read_f32(bytes: &[u8]) -> Result<(f32, &[u8]), String> {
    let (head, tail) = bytes.split_at_checked(4).ok_or("特征文件在读取中截断")?;
    let value = f32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    Ok((value, tail))
}

/// `tools/pack.py` 写出的跟踪角点：`ARC1`、
/// 一个 u32 计数，然后是 `count` 对小端 f32。
pub fn parse_corners(bytes: &[u8]) -> Result<Vec<(f32, f32)>, String> {
    if bytes.len() < 8 {
        return Err(format!("角点文件只有 {} 字节，没有头部", bytes.len()));
    }
    if &bytes[..4] != b"ARC1" {
        return Err("角点文件标识不是 ARC1".to_string());
    }
    let count = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let expected = count
        .checked_mul(8)
        .and_then(|n| n.checked_add(8))
        .ok_or("角点数量溢出")?;
    if bytes.len() != expected {
        return Err(format!(
            "角点文件长度 {} 与角点数 {count} 不符，应为 {expected}",
            bytes.len()
        ));
    }
    let mut points = Vec::with_capacity(count);
    let mut rest = &bytes[8..];
    for _ in 0..count {
        let (x, tail) = read_f32(rest)?;
        let (y, tail) = read_f32(tail)?;
        points.push((x, y));
        rest = tail;
    }
    Ok(points)
}

/// `gray` 的 64×64 缩略图的 64 箱直方图，归一化到和为 1。
///
/// 用来便宜地区分参考图 —— 引擎把截屏帧的直方图与每张参考图的直方图比较，而不用加载
/// 参考图。空图像，或者不是 8 位单通道的图像，
/// 没有直方图：结果全为零。
pub fn descriptor(gray: &Mat) -> [f32; 64] {
    let mut out = [0f32; HIST_BINS];
    if gray.empty() {
        return out;
    }
    let mut small = Mat::default();
    if resize(gray, &mut small, Size::new(THUMB, THUMB), 0.0, 0.0, INTER_AREA).is_err() {
        return out;
    }
    let mut total = 0f32;
    for y in 0..small.rows() {
        let Ok(row) = small.at_row::<u8>(y) else {
            continue;
        };
        for v in row {
            out[usize::from(*v) * HIST_BINS / 256] += 1.0;
            total += 1.0;
        }
    }
    if total > 0.0 {
        for v in out.iter_mut() {
            *v /= total;
        }
    }
    out
}

/// 两个归一化直方图的直方图交集，`0..=1`。
pub fn similarity(a: &[f32; 64], b: &[f32; 64]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x.min(*y)).sum::<f32>().clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::core::{CV_8U, KeyPoint};
    use opencv::features2d::{Feature2DTrait, SIFT};
    use opencv::imgcodecs::{IMWRITE_JPEG_QUALITY, imencode};

    const MANIFEST: &str = r#"{
      "version": 1,
      "generated": "2026-12-11T08:00:00Z",
      "attribution": "Map data © MetaForge — https://metaforge.app/arc-raiders",
      "maps": {
        "dam": {
          "zh": "大坝战场", "en": "Dam Battlegrounds",
          "layers": [{"index": 0, "name": "地表"}],
          "world": [1634.8691424096007, 5260.799310066582, 3292.914501442535, 2848.1510404315172],
          "tile":  [47.17178678359251, 152.00390625, 95.2611648323476, 82.04135491430883]
        },
        "spaceport": {
          "zh": "太空港", "en": "The Spaceport",
          "layers": [{"index": 0, "name": "地下"}, {"index": 1, "name": "地表"}],
          "world": [0.0, 0.0, 100.0, 100.0],
          "tile":  [0.0, 0.0, 1.0, 1.0]
        }
      },
      "files": [],
      "seams": {"dam_0_detail": 1.61}
    }"#;

    const REF_META: &str = r#"{
      "map": "dam", "layer": 0, "layer_name": "地表", "spec": "whole",
      "z": 3, "ox": 0, "oy": 0, "scale": 2.0,
      "shape": [256, 192], "pic": [0.0, 0.0, 256.0, 192.0],
      "seams": 1.61, "features": 0,
      "world": [1634.8691424096007, 5260.799310066582, 3292.914501442535, 2848.1510404315172],
      "tile":  [47.17178678359251, 152.00390625, 95.2611648323476, 82.04135491430883]
    }"#;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arcradar-data-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(path, bytes).expect("write");
    }

    /// 纹理足够 SIFT 使用的确定性噪声：纯色图像没有特征。
    fn noise(w: i32, h: i32) -> Mat {
        let mut m = Mat::new_rows_cols_with_default(h, w, CV_8U, Scalar::all(0.0)).expect("mat");
        let mut state: u32 = 0x2545_F491;
        for y in 0..h {
            for x in 0..w {
                // xorshift：固定种子，所以夹具每次运行都相同。
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let v = (state >> 8) as u8;
                *m.at_2d_mut::<u8>(y, x).expect("pixel") = v;
            }
        }
        m
    }

    fn jpeg(gray: &Mat) -> Vec<u8> {
        let mut buf = Vector::<u8>::new();
        let params = Vector::<i32>::from_slice(&[IMWRITE_JPEG_QUALITY, 92]);
        imencode(".jpg", gray, &mut buf, &params).expect("encode");
        buf.as_slice().to_vec()
    }

    /// `tools/pack.py` 会为 `gray` 写出的 `.feat` 字节，以及特征数。
    fn feat(gray: &Mat) -> (Vec<u8>, usize) {
        let mut sift = SIFT::create(6000, 3, 0.03, 10.0, 1.6, false).expect("sift");
        let mut keypoints = Vector::<KeyPoint>::new();
        let mut descriptors = Mat::default();
        sift.detect_and_compute(gray, &Mat::default(), &mut keypoints, &mut descriptors, false)
            .expect("detect");
        assert!(!descriptors.empty(), "the fixture must produce features");
        assert_eq!(descriptors.typ(), CV_32F);
        assert_eq!(descriptors.cols(), DESC_COLS as i32);
        assert_eq!(descriptors.rows() as usize, keypoints.len());

        let mut out = Vec::new();
        out.extend_from_slice(FEAT_MAGIC);
        out.extend_from_slice(&(keypoints.len() as u32).to_le_bytes());
        for k in keypoints.iter() {
            let p = k.pt();
            out.extend_from_slice(&p.x.to_le_bytes());
            out.extend_from_slice(&p.y.to_le_bytes());
        }
        for y in 0..descriptors.rows() {
            let row = descriptors.at_row::<f32>(y).expect("row");
            for v in row {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        (out, keypoints.len())
    }

    /// 只有一张参考图 `dam_0_whole` 的数据包，其 JPEG 摘要列在清单里。
    fn pack_with_ref(dir: &Path, gray: &Mat) -> (Pack, usize) {
        let jpg = jpeg(gray);
        let (feat, n) = feat(gray);
        write(&dir.join("kinds.json"), KindTable::builtin().to_json().as_bytes());
        write(&dir.join("ref").join("dam_0_whole.json"), REF_META.as_bytes());
        write(&dir.join("ref").join("dam_0_whole.jpg"), &jpg);
        write(&dir.join("ref").join("dam_0_whole.feat"), &feat);
        let manifest = format!(
            r#"{{"version":1,"generated":"2026-12-11T08:00:00Z","attribution":"Map data © MetaForge — https://metaforge.app/arc-raiders","maps":{{"dam":{{"zh":"大坝战场","en":"Dam Battlegrounds","layers":[{{"index":0,"name":"地表"}}],"world":[1634.8691424096007,5260.799310066582,3292.914501442535,2848.1510404315172],"tile":[47.17178678359251,152.00390625,95.2611648323476,82.04135491430883]}}}},"files":[{{"path":"ref/dam_0_whole.jpg","bytes":{},"sha256":"{}"}}],"seams":{{}}}}"#,
            jpg.len(),
            hex_sha256(&jpg)
        );
        write(&dir.join("manifest.json"), manifest.as_bytes());
        let (pack, problems) = Pack::open(dir).expect("open");
        assert!(problems.is_empty(), "{problems:?}");
        (pack, n)
    }

    #[test]
    fn a_manifest_parses() {
        let m: Manifest = serde_json::from_str(MANIFEST).expect("manifest");
        assert_eq!(m.version, PACK_VERSION);
        assert_eq!(m.generated, "2026-12-11T08:00:00Z");
        assert_eq!(m.attribution, "Map data © MetaForge — https://metaforge.app/arc-raiders");
        assert_eq!(m.maps.len(), 2);
        let dam = &m.maps["dam"];
        assert_eq!(dam.zh, "大坝战场");
        assert_eq!(dam.en, "Dam Battlegrounds");
        assert_eq!(dam.layers.len(), 1);
        assert_eq!(dam.layers[0].index, 0);
        assert_eq!(dam.layers[0].name, "地表");
        assert_eq!(dam.world[0], 1634.8691424096007);
        assert_eq!(dam.tile[1], 152.00390625);
        assert_eq!(m.seams["dam_0_detail"], 1.61);
        assert!(m.files.is_empty());
    }

    #[test]
    fn a_reference_metadata_parses() {
        let m: RefMeta = serde_json::from_str(REF_META).expect("meta");
        assert_eq!(m.map, "dam");
        assert_eq!(m.layer, 0);
        assert_eq!(m.layer_name, "地表");
        assert_eq!(m.spec, "whole");
        assert_eq!(m.z, 3);
        assert_eq!(m.scale, 2.0);
        assert_eq!(m.shape, [256, 192]);
        assert_eq!(m.pic, [0.0, 0.0, 256.0, 192.0]);
        assert_eq!(m.seams, 1.61);
        assert_eq!(m.key, "", "the file carries no key; load_ref fills it in");
    }

    #[test]
    fn a_missing_or_malformed_manifest_is_an_error() {
        let dir = temp_dir("no-manifest");
        assert!(Pack::open(&dir).is_err());
        write(&dir.join("manifest.json"), b"{ not json");
        assert!(Pack::open(&dir).is_err());
        write(&dir.join("manifest.json"), br#"{"version": 1}"#);
        assert!(Pack::open(&dir).is_err(), "the other keys are required");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_or_broken_kinds_file_falls_back_to_the_builtin_table() {
        let dir = temp_dir("kinds");
        write(&dir.join("manifest.json"), MANIFEST.as_bytes());
        let (pack, problems) = Pack::open(&dir).expect("open");
        assert_eq!(pack.kinds, KindTable::builtin());
        assert_eq!(problems.len(), 1);

        write(&dir.join("kinds.json"), b"[{\"category\": ");
        let (pack, problems) = Pack::open(&dir).expect("open");
        assert_eq!(pack.kinds, KindTable::builtin());
        assert_eq!(problems.len(), 1);

        let table = KindTable::builtin();
        write(&dir.join("kinds.json"), table.to_json().as_bytes());
        let (pack, problems) = Pack::open(&dir).expect("open");
        assert_eq!(pack.kinds, table);
        assert!(problems.is_empty());
        assert!(pack.version_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_come_from_the_map_table_and_alias_the_old_spec_names() {
        let dir = temp_dir("keys");
        write(&dir.join("manifest.json"), MANIFEST.as_bytes());
        let (pack, _) = Pack::open(&dir).expect("open");
        assert_eq!(
            pack.ref_keys(),
            [
                "dam_0_detail",
                "dam_0_whole",
                "spaceport_0_detail",
                "spaceport_0_whole",
                "spaceport_1_detail",
                "spaceport_1_whole",
            ]
        );
        assert_eq!(pack.map_ids(), ["dam", "spaceport"]);
        // ref/ 下什么都不存在，所以没有哪张参考图是完整的。
        assert!(!pack.has_ref("dam_0_whole"));
        assert_eq!(
            pack.info("spaceport_1_detail"),
            Some(RefInfo {
                map: "spaceport".into(),
                layer: 1
            })
        );
        assert_eq!(pack.info("dam_0_hi"), pack.info("dam_0_detail"));
        assert_eq!(pack.info("nosuchmap_0_whole"), None);
        assert_eq!(pack.info("dam_0"), None);
        assert_eq!(pack.info("dam_0_whole_x"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_version_mismatch_is_reported() {
        let dir = temp_dir("version");
        let text = MANIFEST.replace("\"version\": 1", "\"version\": 2");
        write(&dir.join("manifest.json"), text.as_bytes());
        let (pack, _) = Pack::open(&dir).expect("open");
        assert!(!pack.version_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feat_round_trips() {
        let gray = noise(256, 192);
        let (bytes, n) = feat(&gray);
        assert_eq!(bytes.len(), 8 + n * 8 + n * 128 * 4);
        let (points, descriptors) = parse_feat(&bytes).expect("parse");
        assert_eq!(points.len(), n);
        assert_eq!(descriptors.len(), n * 128);

        // 与 SIFT 产生的结果逐位相同。
        let mut sift = SIFT::create(6000, 3, 0.03, 10.0, 1.6, false).expect("sift");
        let mut keypoints = Vector::<KeyPoint>::new();
        let mut expected = Mat::default();
        sift.detect_and_compute(&gray, &Mat::default(), &mut keypoints, &mut expected, false)
            .expect("detect");
        for (i, k) in keypoints.iter().enumerate() {
            let p = k.pt();
            assert_eq!(points[i], (p.x, p.y));
        }
        for y in 0..expected.rows() {
            let row = expected.at_row::<f32>(y).expect("row");
            assert_eq!(&descriptors[y as usize * 128..(y as usize + 1) * 128], row);
        }
    }

    #[test]
    fn a_truncated_or_foreign_feat_is_rejected() {
        let gray = noise(96, 96);
        let (bytes, n) = feat(&gray);
        assert!(n > 0);
        assert!(parse_feat(&bytes).is_ok());

        assert!(parse_feat(&[]).is_err());
        assert!(parse_feat(&bytes[..7]).is_err());
        let mut wrong_magic = bytes.clone();
        wrong_magic[0] = b'X';
        assert!(parse_feat(&wrong_magic).is_err());
        assert!(parse_feat(&bytes[..bytes.len() - 1]).is_err(), "one byte short");
        assert!(parse_feat(&bytes[..bytes.len() - 4]).is_err(), "one f32 short");
        let mut longer = bytes.clone();
        longer.extend_from_slice(&[0u8; 4]);
        assert!(parse_feat(&longer).is_err(), "one f32 too long");
        let mut lying = bytes.clone();
        lying[4..8].copy_from_slice(&(u32::MAX).to_le_bytes());
        assert!(parse_feat(&lying).is_err());
        // 声称零个特征的文件头是格式正确且为空的。
        assert_eq!(parse_feat(b"ARF1\0\0\0\0").expect("empty"), (Vec::new(), Vec::new()));
    }

    #[test]
    fn precomputed_corners_parse_and_bad_ones_are_rejected() {
        let bytes = |points: &[(f32, f32)]| {
            let mut out = b"ARC1".to_vec();
            out.extend_from_slice(&(points.len() as u32).to_le_bytes());
            for &(x, y) in points {
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
            }
            out
        };
        let two = [(10.5f32, 20.25f32), (300.0, 10.0)];
        assert_eq!(parse_corners(&bytes(&two)).expect("corners"), two.to_vec());
        assert_eq!(parse_corners(&bytes(&[])).expect("empty"), Vec::new());

        assert!(parse_corners(&[]).is_err());
        assert!(parse_corners(&bytes(&two)[..7]).is_err(), "short header");
        assert!(parse_corners(&bytes(&two)[..bytes(&two).len() - 1]).is_err(), "one byte short");
        let mut wrong_magic = bytes(&two);
        wrong_magic[0] = b'X';
        assert!(parse_corners(&wrong_magic).is_err());
        let mut lying = bytes(&two);
        lying[4..8].copy_from_slice(&(u32::MAX).to_le_bytes());
        assert!(parse_corners(&lying).is_err());
    }

    #[test]
    fn a_pack_without_a_corner_file_loads_with_no_corners() {
        // 旧数据包和测试用的合成数据包没有 `.corner`；加载仍然必须可行
        // （那样引擎就退回自行检测角点）。
        let dir = temp_dir("no-corners");
        let gray = noise(128, 128);
        let (pack, _) = pack_with_ref(&dir, &gray);
        let loaded = pack.load_ref("dam_0_whole").expect("load");
        assert!(loaded.corners.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corner_file_is_read_and_a_corrupt_one_is_reported() {
        let dir = temp_dir("corners");
        let gray = noise(128, 128);
        let (pack, _) = pack_with_ref(&dir, &gray);
        let bytes = {
            let mut out = b"ARC1".to_vec();
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&10.0f32.to_le_bytes());
            out.extend_from_slice(&20.0f32.to_le_bytes());
            out
        };
        write(&dir.join("ref").join("dam_0_whole.corner"), &bytes);
        let loaded = pack.load_ref("dam_0_whole").expect("load");
        assert_eq!(loaded.corners, vec![(10.0, 20.0)]);

        write(&dir.join("ref").join("dam_0_whole.corner"), b"ARC1");
        let err = pack.load_ref("dam_0_whole").err().expect("short corner file");
        assert!(err.contains("dam_0_whole.corner"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reference_loads_from_a_synthetic_pack() {
        let dir = temp_dir("load");
        let gray = noise(256, 192);
        let (pack, n) = pack_with_ref(&dir, &gray);
        assert!(pack.has_ref("dam_0_whole"));

        let loaded = pack.load_ref("dam_0_whole").expect("load");
        assert_eq!(loaded.key, "dam_0_whole");
        assert_eq!(loaded.meta.key, "dam_0_whole");
        assert_eq!(loaded.meta.map, "dam");
        assert_eq!(loaded.meta.layer, 0);
        assert_eq!(loaded.meta.spec, "whole");
        assert_eq!(loaded.gray.cols(), 256);
        assert_eq!(loaded.gray.rows(), 192);
        assert_eq!(loaded.gray.typ(), CV_8U);
        assert_eq!(loaded.pic, Rect::new(0, 0, 256, 192));
        assert_eq!(loaded.reference.keypoints.len(), n);
        assert_eq!(loaded.reference.descriptors.rows() as usize, n);
        assert_eq!(loaded.reference.descriptors.cols(), DESC_COLS as i32);
        assert_eq!(loaded.reference.descriptors.typ(), CV_32F);
        assert_eq!(loaded.geo.z, 3);
        assert_eq!(loaded.geo.scale, 2.0);
        // 几何就是元数据里的世界 / 瓦片矩形。
        assert_eq!(loaded.geo.map.world, loaded.meta.world);
        assert_eq!(loaded.geo.map.tile, loaded.meta.tile);
        // 可玩区域在图像像素下的范围就是它在 zoom `z` 下的瓦片范围乘以图像缩放 ——
        // 这只在几何由元数据的字段构建时才成立。
        let (x1, y1) = loaded.geo.world_to_image(loaded.meta.world[0], loaded.meta.world[1]);
        let (x2, y2) = loaded.geo.world_to_image(loaded.meta.world[2], loaded.meta.world[3]);
        let k = 2f64.powi(loaded.meta.z) * loaded.meta.scale;
        let tile_dx = (loaded.meta.tile[3] - loaded.meta.tile[1]).abs() * k;
        let tile_dy = (loaded.meta.tile[2] - loaded.meta.tile[0]).abs() * k;
        assert!(((x2 - x1).abs() - tile_dx).abs() < 1e-6, "x span");
        assert!(((y2 - y1).abs() - tile_dy).abs() < 1e-6, "y span");
        let (lat, lng) = loaded.geo.image_to_world(x1, y1);
        assert!((lat - loaded.meta.world[0]).abs() < 1e-6 && (lng - loaded.meta.world[1]).abs() < 1e-6);
        assert_eq!(loaded.hist, descriptor(&loaded.gray));
        assert!((loaded.hist.iter().sum::<f32>() - 1.0).abs() < 1e-4);

        // 引擎对同一张参考图的视图。
        let candidate = pack.load("dam_0_whole").expect("candidate");
        assert_eq!(candidate.key, "dam_0_whole");
        assert_eq!(candidate.map, "dam");
        assert_eq!(candidate.layer, 0);
        assert_eq!(candidate.pic, loaded.pic);
        assert_eq!(candidate.gray.size().expect("size"), loaded.gray.size().expect("size"));
        assert_eq!(candidate.geo, loaded.geo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_spec_names_load_the_same_reference() {
        let dir = temp_dir("alias");
        let gray = noise(256, 192);
        let (pack, _) = pack_with_ref(&dir, &gray);
        let whole = pack.load_ref("dam_0_whole").expect("whole");
        let full = pack.load_ref("dam_0_full").expect("full");
        assert_eq!(full.key, whole.key);
        assert_eq!(full.meta.spec, "whole");
        assert_eq!(full.reference.keypoints.len(), whole.reference.keypoints.len());
        assert!(
            pack.load_ref("dam_0_hi")
                .err()
                .is_some_and(|e| e.contains("dam_0_detail")),
            "hi is detail, and this pack has no detail reference"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_digest_mismatch_is_rejected() {
        let dir = temp_dir("digest");
        let gray = noise(256, 192);
        let (pack, _) = pack_with_ref(&dir, &gray);
        assert!(pack.load_ref("dam_0_whole").is_ok());

        // 长度相同、字节不同：文件是损坏了，而不是被替换了。
        let path = dir.join("ref").join("dam_0_whole.jpg");
        let mut bytes = std::fs::read(&path).expect("read");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        write(&path, &bytes);
        let err = pack.load_ref("dam_0_whole").err().expect("mismatch");
        assert!(err.contains("sha256"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unlisted_image_is_accepted_and_missing_files_are_reported() {
        let dir = temp_dir("unlisted");
        let gray = noise(128, 128);
        write(&dir.join("manifest.json"), MANIFEST.as_bytes());
        write(&dir.join("ref").join("dam_0_whole.json"), REF_META.as_bytes());
        write(&dir.join("ref").join("dam_0_whole.jpg"), &jpeg(&gray));
        let (feat, _) = feat(&gray);
        write(&dir.join("ref").join("dam_0_whole.feat"), &feat);
        let (pack, _) = Pack::open(&dir).expect("open");
        assert!(pack.load_ref("dam_0_whole").is_ok(), "no digest listed, so nothing to check");

        std::fs::remove_file(dir.join("ref").join("dam_0_whole.feat")).expect("remove");
        assert!(!pack.has_ref("dam_0_whole"));
        let err = pack.load_ref("dam_0_whole").err().expect("missing feat");
        assert!(err.contains("dam_0_whole.feat"), "{err}");

        std::fs::remove_file(dir.join("ref").join("dam_0_whole.json")).expect("remove");
        assert!(pack.load_ref("dam_0_whole").is_err());
        assert!(pack.load_ref("dam_1_whole").is_err());
        assert!(pack.load_ref("nosuchmap_0_whole").is_err());
        assert!(pack.read_markers("dam").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_undecodable_image_is_reported() {
        let dir = temp_dir("garbage");
        let gray = noise(64, 64);
        let (feat, _) = feat(&gray);
        write(&dir.join("manifest.json"), MANIFEST.as_bytes());
        write(&dir.join("ref").join("dam_0_whole.json"), REF_META.as_bytes());
        write(&dir.join("ref").join("dam_0_whole.jpg"), b"this is not a JPEG");
        write(&dir.join("ref").join("dam_0_whole.feat"), &feat);
        let (pack, _) = Pack::open(&dir).expect("open");
        let err = pack.load_ref("dam_0_whole").err().expect("not an image");
        assert!(err.contains("dam_0_whole.jpg"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markers_are_returned_as_text() {
        let dir = temp_dir("markers");
        write(&dir.join("manifest.json"), MANIFEST.as_bytes());
        let text = r#"{"map":"dam","fetched":1796928904.0,"pack_version":1,"rows":[]}"#;
        write(&dir.join("markers").join("dam.json"), text.as_bytes());
        let (pack, _) = Pack::open(&dir).expect("open");
        assert_eq!(pack.read_markers("dam").expect("markers"), text);
        assert!(pack.read_markers("spaceport").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_descriptor_is_a_normalised_histogram_of_the_thumbnail() {
        let dark = Mat::new_rows_cols_with_default(200, 300, CV_8U, Scalar::all(10.0)).expect("mat");
        let light = Mat::new_rows_cols_with_default(200, 300, CV_8U, Scalar::all(240.0)).expect("mat");
        let d = descriptor(&dark);
        let l = descriptor(&light);
        assert!((d.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!((l.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(d[..4].iter().sum::<f32>() > 0.99, "value 10 falls in the first bins");
        assert!(l[60..].iter().sum::<f32>() > 0.99, "value 240 falls in the last bins");
        assert_eq!(similarity(&d, &d), 1.0);
        assert_eq!(similarity(&l, &l), 1.0);
        assert_eq!(similarity(&d, &l), 0.0);

        // 均匀渐变会铺满每一个箱。
        let mut ramp = Mat::new_rows_cols_with_default(64, 64, CV_8U, Scalar::all(0.0)).expect("mat");
        for y in 0..64 {
            for x in 0..64 {
                *ramp.at_2d_mut::<u8>(y, x).expect("pixel") = (x * 4) as u8;
            }
        }
        let r = descriptor(&ramp);
        assert!(r.iter().all(|v| *v > 0.0));
        assert!((r.iter().sum::<f32>() - 1.0).abs() < 1e-5);

        // 空图像没有直方图，而两张这样的图并不「相同」。
        let empty = descriptor(&Mat::default());
        assert_eq!(empty, [0f32; HIST_BINS]);
        assert_eq!(similarity(&empty, &empty), 0.0);
    }

    #[test]
    fn similarity_is_an_intersection() {
        let mut a = [0f32; HIST_BINS];
        let mut b = [0f32; HIST_BINS];
        a[0] = 0.6;
        a[1] = 0.4;
        b[0] = 0.25;
        b[2] = 0.75;
        assert!((similarity(&a, &b) - 0.25).abs() < 1e-6);
        assert!((similarity(&a, &a) - 1.0).abs() < 1e-6);
        assert_eq!(similarity(&a, &[0f32; HIST_BINS]), 0.0);
    }
}
