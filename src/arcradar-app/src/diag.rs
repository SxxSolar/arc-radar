//! 诊断导出：最后一帧、调用方的报告和日志尾巴，放进同一个带时间戳的目录。

use std::path::{Path, PathBuf};

use opencv::core::{Mat, Vector};
use opencv::imgcodecs::{IMWRITE_JPEG_QUALITY, imencode};
use opencv::prelude::*;

use crate::log;

/// UTC 时间，格式 `YYYYMMDD-HHMMSS`，与日志文件命名用的是同一个时钟。
pub fn stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = now.div_euclid(86_400);
    let secs = now.rem_euclid(86_400);
    // 由天数推算公历日期（Howard Hinnant 的算法），已平移使第 0 天是 1970-01-01。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// 一帧 BGR 画面的 JPEG 字节。`imwrite` 打不开非 ASCII 路径，而诊断目录可能就在这样的路径
/// 下面，所以图像在内存里编码，再作为文件写出。
fn jpeg(frame: &Mat) -> Result<Vec<u8>, String> {
    let mut buf = Vector::<u8>::new();
    let params = Vector::<i32>::from_slice(&[IMWRITE_JPEG_QUALITY, 90]);
    imencode(".jpg", frame, &mut buf, &params).map_err(|e| format!("编码截图失败: {e}"))?;
    Ok(buf.to_vec())
}

/// 在 `root` 下面写出一个导出目录：有画面时写 `frame.jpg`，`report.json` 原样写入 `report`，
/// `config.json` 写入当时生效的配置，`log.txt` 写入日志最后 400 行。
pub fn export(root: &Path, frame: Option<&Mat>, report: &str, config: &str) -> Result<PathBuf, String> {
    let dir = root.join(format!("diag-{}", stamp()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建 {}: {e}", dir.display()))?;
    if let Some(frame) = frame {
        if !frame.empty() {
            std::fs::write(dir.join("frame.jpg"), jpeg(frame)?)
                .map_err(|e| format!("无法写入 frame.jpg: {e}"))?;
        }
    }
    std::fs::write(dir.join("report.json"), report).map_err(|e| format!("无法写入 report.json: {e}"))?;
    std::fs::write(dir.join("config.json"), config).map_err(|e| format!("无法写入 config.json: {e}"))?;
    std::fs::write(dir.join("log.txt"), log::tail(400)).map_err(|e| format!("无法写入 log.txt: {e}"))?;
    Ok(dir)
}
