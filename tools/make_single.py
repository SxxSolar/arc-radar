#!/usr/bin/env python3
"""构建单文件发行版：把数据包追加到 release 可执行文件末尾。

    python tools/make_single.py [--out dist/ArcRadar-single.exe]

文件布局为

    <exe bytes> <zip> "ARCDATA1" <u64 little-endian zip length>

zip 内的数据条目直接位于 zip 根目录（`manifest.json`、`kinds.json`、`cn/*.cn`、
`ref/*.json|.jpg|.feat`），另有随包许可与说明文件（`README.txt`、`CREDITS-icons.txt`、
`LICENSE-game-icons.txt`、`THIRD_PARTY_NOTICES.txt`、`LICENSE`）。

`src/arcradar-app/src/bundle.rs` 从自身文件读取尾部数据，首次使用时把 zip 原样解压到
%LOCALAPPDATA%\\ArcRadar\\data-<digest>；此后该目录就是数据包，许可与说明文件也在该目录下。
没有尾部的 exe 行为不变：优先用 exe 旁边的 data，其次用 ./data。
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import struct
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MAGIC = b"ARCDATA1"

LICENSE_ENTRIES = {
    "README.txt": "--note",
    "CREDITS-icons.txt": "--credits",
    "LICENSE-game-icons.txt": "--icons-license",
    "THIRD_PARTY_NOTICES.txt": "--notices",
    "LICENSE": "--license-file",
}


def allowed_data_relpath(rel: str) -> bool:
    """发行包允许携带的数据文件相对路径（POSIX 分隔符）。"""
    if not rel or "\\" in rel or rel.startswith("/"):
        return False
    parts = rel.split("/")
    if any(p in ("", ".", "..") or p.startswith(".") for p in parts):
        return False
    if rel in ("manifest.json", "kinds.json"):
        return True
    if len(parts) != 2:
        return False
    name = parts[1]
    if parts[0] == "cn":
        return name.endswith(".cn") and len(name) > len(".cn")
    if parts[0] == "ref":
        return name.endswith((".json", ".jpg", ".feat", ".corner"))
    return False


def _check_zip_bytes(zip_bytes: bytes) -> None:
    with zipfile.ZipFile(io.BytesIO(zip_bytes)) as zf:
        names = [n for n in zf.namelist() if not n.endswith("/")]
        for name in names:
            if not allowed_data_relpath(name) and name not in LICENSE_ENTRIES:
                raise RuntimeError(f"zip 中出现非白名单条目: {name}")
        manifest = json.loads(zf.read("manifest.json").decode("utf-8"))
        entries = manifest.get("files")
        if not isinstance(entries, list):
            raise RuntimeError("manifest.json 的 files 字段不是列表")
        listed = {e["path"]: e for e in entries}
        expected_data = {n for n in names if n != "manifest.json" and n not in LICENSE_ENTRIES}
        if set(listed) != expected_data:
            raise RuntimeError("manifest.files 与 zip 数据文件集合不一致")
        for rel in expected_data:
            raw = zf.read(rel)
            e = listed[rel]
            if e["bytes"] != len(raw) or e["sha256"].lower() != hashlib.sha256(raw).hexdigest():
                raise RuntimeError(f"文件校验值不匹配: {rel}")
        for name in LICENSE_ENTRIES:
            if name not in names:
                raise RuntimeError(f"缺少随包许可/说明文件: {name}")


def build_payload(binary: bytes, data: Path, license_files: dict[str, Path]) -> tuple[bytes, int]:
    blobs: dict[str, bytes] = {}
    for p in sorted(data.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(data).as_posix()
        if rel != "manifest.json" and allowed_data_relpath(rel):
            blobs[rel] = p.read_bytes()
    for name, src in license_files.items():
        if not src.is_file():
            raise FileNotFoundError(f"missing license/note file ({name}): {src}")
        blobs[name] = src.read_bytes()

    manifest = json.loads((data / "manifest.json").read_text(encoding="utf-8"))
    manifest["files"] = [
        {"path": rel, "bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
        for rel, raw in sorted(blobs.items())
        if rel not in LICENSE_ENTRIES
    ]
    blobs["manifest.json"] = json.dumps(manifest, ensure_ascii=False, indent=1).encode("utf-8")

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for rel, raw in sorted(blobs.items()):
            zf.writestr(rel, raw)
    zip_bytes = buf.getvalue()
    _check_zip_bytes(zip_bytes)

    payload = binary + zip_bytes + MAGIC + struct.pack("<Q", len(zip_bytes))
    return payload, len(blobs) - len(LICENSE_ENTRIES)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--exe", default=str(ROOT / "src" / "target" / "release" / "arcradar-app.exe"))
    ap.add_argument("--data", default=str(ROOT / "data"))
    ap.add_argument("--out", default=str(ROOT / "dist" / "ArcRadar-single.exe"))
    ap.add_argument("--notices", default=str(ROOT / "THIRD_PARTY_NOTICES.txt"))
    ap.add_argument("--license-file", default=str(ROOT / "LICENSE"))
    ap.add_argument("--credits", default=str(ROOT / "tools" / "CREDITS-icons.txt"))
    ap.add_argument("--icons-license", default=str(ROOT / "src" / "arcradar-app" / "assets" / "icons" / "LICENSE-game-icons.txt"))
    ap.add_argument("--note", default=str(ROOT / "tools" / "README.txt"))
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

    license_files = {
        "README.txt": Path(args.note),
        "CREDITS-icons.txt": Path(args.credits),
        "LICENSE-game-icons.txt": Path(args.icons_license),
        "THIRD_PARTY_NOTICES.txt": Path(args.notices),
        "LICENSE": Path(args.license_file),
    }
    payload, files = build_payload(binary, data, license_files)
    zip_bytes = payload[len(binary):-16]
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(payload)
    print(f"single: {out}")
    print(f"size:   {len(payload) / 1e6:.1f} MB (exe {len(binary) / 1e6:.1f} + data zip {len(zip_bytes) / 1e6:.1f}, {files} data files)")
    print(f"sha256: {hashlib.sha256(payload).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
