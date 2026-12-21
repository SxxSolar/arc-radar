#!/usr/bin/env python3
"""构建单文件发行版：把数据包追加到 release 可执行文件末尾。

    python tools/make_single.py [--out dist/ArcRadar-single.exe]

文件布局为

    <exe bytes> <zip of data/> "ARCDATA1" <u64 little-endian zip length>

`src/arcradar-app/src/bundle.rs` 从自身文件读取尾部数据，首次使用时把 zip 解压到
%LOCALAPPDATA%\\ArcRadar\\data-<digest>；此后该目录就是数据包
（用户的配置和点位缓存仍在原来的位置）。
没有尾部的 exe 行为不变：优先用 exe 旁边的 data，其次用 ./data。
"""
from __future__ import annotations

import argparse
import hashlib
import struct
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MAGIC = b"ARCDATA1"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--exe", default=str(ROOT / "src" / "target" / "release" / "arcradar-app.exe"))
    ap.add_argument("--data", default=str(ROOT / "data"))
    ap.add_argument("--out", default=str(ROOT / "dist" / "ArcRadar-single.exe"))
    args = ap.parse_args()

    exe = Path(args.exe)
    data = Path(args.data)
    out = Path(args.out)
    if not exe.is_file():
        print(f"missing exe: {exe}", file=sys.stderr)
        return 2
    if not (data / "manifest.json").is_file():
        print(f"not a data pack: {data}", file=sys.stderr)
        return 2
    binary = exe.read_bytes()
    if b"fixture: {}x{}, fixed strip" in binary:
        print("this exe was built with the fixture feature; rebuild without it", file=sys.stderr)
        return 2
    if binary[-16:-8] == MAGIC:
        print("this exe already carries a data pack; use the plain release build", file=sys.stderr)
        return 2

    out.parent.mkdir(parents=True, exist_ok=True)
    tmp_zip = out.with_suffix(".zip.tmp")
    files = 0
    with zipfile.ZipFile(tmp_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for p in sorted(data.rglob("*")):
            if not p.is_file() or p.name == "manifest.json.tmp":
                continue
            rel = p.relative_to(data).as_posix()
            # cn-raw 是生成工具的中间产物，程序不读它，
            # 随包分发等于把国服点位原样送出去。
            if rel.startswith("cn-raw/"):
                continue
            zf.write(p, rel)
            files += 1
    zip_bytes = tmp_zip.read_bytes()
    tmp_zip.unlink()
    payload = binary + zip_bytes + MAGIC + struct.pack("<Q", len(zip_bytes))
    out.write_bytes(payload)
    print(f"single: {out}")
    print(f"size:   {len(payload) / 1e6:.1f} MB (exe {len(binary) / 1e6:.1f} + data zip {len(zip_bytes) / 1e6:.1f}, {files} files)")
    print(f"sha256: {hashlib.sha256(payload).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
