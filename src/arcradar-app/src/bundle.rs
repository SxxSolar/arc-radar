//! 单文件分发：数据包 zip 附加在可执行文件后面。
//!
//! `tools/make_single.py` 复制发布版 exe，附加一个 `data/` 的 zip 和一个 16 字节的尾部
//! （`ARCDATA1` 加小端 u64 的 zip 长度）。启动时运行时读取自己的文件，找到这个尾部，
//! 并且 —— 第一次 —— 把 zip 解压到 `%LOCALAPPDATA%\ArcRadar\data-<digest>` 下面；从那以后
//! 这个目录就是数据包。没有尾部的 exe 返回 `None`，照常套用 `data` 文件夹的规则。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"ARCDATA1";
const TRAILER: usize = 16;

/// 16 字节尾部里存的 zip 长度：魔数加长度，而长度必须放得进尾部之前的内容里（`total` 是
/// 整个文件）。普通 exe 的结尾绝不会是这个样子。
fn trailer_length(tail: &[u8], total: u64) -> Option<u64> {
    if tail.len() != TRAILER || &tail[..8] != MAGIC {
        return None;
    }
    let n = u64::from_le_bytes(tail[8..16].try_into().ok()?);
    if n == 0 || n + TRAILER as u64 > total {
        return None;
    }
    Some(n)
}

/// 附加在本可执行文件后面的 zip，构建带有它时才有。
///
/// 只读尾部和 zip —— 不读那 68 MB 的整个文件 —— 所以没有内置包的启动（或已有缓存解压
/// 目录的启动）不必为整个可执行文件付出代价。
fn zip_bytes() -> Option<Vec<u8>> {
    let exe = std::env::current_exe().ok()?;
    let mut f = std::fs::File::open(exe).ok()?;
    let len = f.seek(SeekFrom::End(0)).ok()?;
    if len < TRAILER as u64 {
        return None;
    }
    f.seek(SeekFrom::Start(len - TRAILER as u64)).ok()?;
    let mut tail = [0u8; TRAILER];
    f.read_exact(&mut tail).ok()?;
    let n = trailer_length(&tail, len)?;
    f.seek(SeekFrom::Start(len - TRAILER as u64 - n)).ok()?;
    let mut zip = vec![0u8; n as usize];
    f.read_exact(&mut zip).ok()?;
    Some(zip)
}

/// 解压出来的数据包目录；本 exe 没有内置数据时为 `None`。
pub fn data_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let zip = zip_bytes()?;
        let digest = Sha256::digest(&zip);
        let tag: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        let base = crate::app::local_dir().join(format!("data-{tag}"));
        if base.join("manifest.json").is_file() {
            return Some(base);
        }
        match extract(&zip, &base) {
            Ok(()) => Some(base),
            Err(e) => {
                eprintln!("内置数据包解压失败：{e}");
                None
            }
        }
    })
    .clone()
}

fn extract(zip: &[u8], base: &Path) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| format!("zip 无法读取: {e}"))?;
    let tmp = base.with_extension("part");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("无法创建 {}: {e}", tmp.display()))?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| format!("zip 条目 {i}: {e}"))?;
        let name = file.name().to_string();
        if name.is_empty() || name.contains("..") || name.starts_with('/') || name.contains(':') {
            continue;
        }
        let out = tmp.join(&name);
        if file.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("无法创建 {}: {e}", out.display()))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建 {}: {e}", parent.display()))?;
        }
        let mut f = std::fs::File::create(&out).map_err(|e| format!("无法创建 {}: {e}", out.display()))?;
        std::io::copy(&mut file, &mut f).map_err(|e| format!("写入 {}: {e}", out.display()))?;
    }
    if base.exists() {
        std::fs::remove_dir_all(base).map_err(|e| format!("无法替换 {}: {e}", base.display()))?;
    }
    std::fs::rename(&tmp, base).map_err(|e| format!("无法改名 {}: {e}", base.display()))?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn trailer(n: u64) -> Vec<u8> {
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&n.to_le_bytes());
        v
    }

    #[test]
    fn a_trailer_is_magic_and_a_length_that_fits() {
        assert_eq!(trailer_length(&trailer(100), 1000), Some(100));
        // 没有魔数：普通可执行文件的最后几个字节。
        let mut plain = trailer(100);
        plain[0] = b'X';
        assert_eq!(trailer_length(&plain, 1000), None);
        // 长度越过了文件开头。
        assert_eq!(trailer_length(&trailer(1000), 1000), None);
        assert_eq!(trailer_length(&trailer(0), 1000), None);
        // 不是 16 字节的尾部。
        assert_eq!(trailer_length(&trailer(100)[..15], 1000), None);
    }
}
