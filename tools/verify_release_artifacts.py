#!/usr/bin/env python3
"""校验 ArcRadar 发行产物（zip 或单文件 exe）只包含白名单数据与随包许可文件。

    python tools/verify_release_artifacts.py --zip dist/ArcRadar.zip
    python tools/verify_release_artifacts.py --single dist/ArcRadar-single.exe
    python tools/verify_release_artifacts.py --zip dist/ArcRadar.zip --single dist/ArcRadar-single.exe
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

MAGIC = b"ARCDATA1"
TRAILER = 16
FORBIDDEN_SUBSTRINGS = ("markers", "cn-raw", "python-prototype", "tools-private")
FORBIDDEN_SUFFIXES = (".py", ".tmp", ".pyc")
ROOT_DOCS = ("README.txt", "CREDITS-icons.txt", "THIRD_PARTY_NOTICES.txt", "LICENSE")


def allowed_data_relpath(rel: str) -> bool:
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


def verify_zip_bytes(zip_bytes: bytes, label: str, root_prefix: str | None, data_prefix: str) -> list[str]:
    """校验 zip 字节内容；root_prefix 为 None 时自动兼容「根目录」或「单一顶层目录」。"""
    errors: list[str] = []
    with zipfile.ZipFile(io.BytesIO(zip_bytes)) as zf:
        file_names = [n for n in zf.namelist() if not n.endswith("/")]
        lower_names = [n.lower() for n in file_names]

        for n in file_names:
            nl = n.lower()
            if any(bad in nl for bad in FORBIDDEN_SUBSTRINGS):
                errors.append(f"[{label}] 禁止的路径子串出现在条目里: {n}")
            if nl.endswith(FORBIDDEN_SUFFIXES) or ".git" in nl:
                errors.append(f"[{label}] 禁止的文件类型/目录条目: {n}")

        prefix = root_prefix
        if prefix is None:
            top_levels = {n.split("/", 1)[0] for n in file_names if "/" in n}
            prefix = f"{next(iter(top_levels))}/" if len(top_levels) == 1 else ""

        manifest_names = [n for n in file_names if n == f"{prefix}{data_prefix}manifest.json"]
        if len(manifest_names) != 1:
            errors.append(f"[{label}] 找不到唯一的 {prefix}{data_prefix}manifest.json")
            return errors
        manifest_raw = zf.read(manifest_names[0])
        try:
            manifest = json.loads(manifest_raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as e:
            errors.append(f"[{label}] manifest.json 无法解析: {e}")
            return errors

        entries = manifest.get("files")
        if not isinstance(entries, list):
            errors.append(f"[{label}] manifest.files 不是列表")
            return errors
        listed: dict[str, dict] = {}
        for e in entries:
            if not isinstance(e, dict) or "path" not in e or "bytes" not in e or "sha256" not in e:
                errors.append(f"[{label}] manifest.files 含格式错误的条目: {e!r}")
                continue
            p = e["path"]
            if p in listed:
                errors.append(f"[{label}] manifest.files 重复路径: {p}")
            listed[p] = e

        for n in file_names:
            if data_prefix:
                if not n.startswith(f"{prefix}{data_prefix}"):
                    continue
                rel = n[len(prefix) + len(data_prefix):]
            else:
                if not n.startswith(prefix):
                    continue
                rel = n[len(prefix):]
                if rel in ROOT_DOCS or rel == "LICENSE-game-icons.txt":
                    continue
            if rel == "manifest.json":
                continue
            if not allowed_data_relpath(rel):
                errors.append(f"[{label}] data/ 下出现非白名单文件: {rel}")
            elif rel not in listed:
                errors.append(f"[{label}] zip 中的文件未列入 manifest.files: {rel}")

        for rel, e in listed.items():
            full = f"{prefix}{data_prefix}{rel}"
            if full not in file_names:
                errors.append(f"[{label}] manifest.files 里的文件不在 zip 中: {rel}")
                continue
            raw = zf.read(full)
            digest = hashlib.sha256(raw).hexdigest()
            if int(e["bytes"]) != len(raw) or str(e["sha256"]).lower() != digest:
                errors.append(f"[{label}] 字节数或 sha256 不匹配: {rel}")

        for doc in ROOT_DOCS:
            if f"{prefix}{doc}" not in file_names:
                errors.append(f"[{label}] 缺少随包文件 {prefix}{doc}")

    return errors


def extract_single_zip(exe_bytes: bytes) -> bytes:
    if len(exe_bytes) < TRAILER:
        raise ValueError("单文件可执行文件太短，没有尾部数据")
    tail = exe_bytes[-TRAILER:]
    if tail[:8] != MAGIC:
        raise ValueError("单文件可执行文件尾部缺少 ARCDATA1 魔数")
    n = struct.unpack("<Q", tail[8:])[0]
    if n == 0 or n + TRAILER > len(exe_bytes):
        raise ValueError(f"尾部 zip 长度非法: {n}")
    zip_bytes = exe_bytes[-TRAILER - n:-TRAILER]
    with zipfile.ZipFile(io.BytesIO(zip_bytes)):
        pass
    return zip_bytes


def verify_artifacts(zip_path: Path | None, single_path: Path | None, data_dir: Path | None = None) -> list[str]:
    errors: list[str] = []
    if zip_path is not None:
        try:
            errors.extend(verify_zip_bytes(Path(zip_path).read_bytes(), str(zip_path), "ArcRadar/", "data/"))
        except Exception as e:
            errors.append(f"[{zip_path}] zip 读取失败: {e}")
    if single_path is not None:
        try:
            zb = extract_single_zip(Path(single_path).read_bytes())
            errors.extend(verify_zip_bytes(zb, str(single_path), "", ""))
        except Exception as e:
            errors.append(f"[{single_path}] 单文件尾部 zip 读取失败: {e}")
    if data_dir is not None:
        mpath = data_dir / "manifest.json"
        if mpath.is_file():
            m = json.loads(mpath.read_text(encoding="utf-8"))
            for e in m.get("files", []):
                p = data_dir / e["path"]
                if not p.is_file():
                    errors.append(f"[data-dir] 缺少 {e['path']}")
        else:
            errors.append(f"[data-dir] 没有 manifest.json: {data_dir}")
    return errors


def self_test() -> int:
    import tempfile

    with tempfile.TemporaryDirectory(prefix="arcradar-verify-selftest-") as tmp:
        base = Path(tmp)
        data = base / "data"
        (data / "cn").mkdir(parents=True)
        (data / "ref").mkdir()
        (data / "markers").mkdir()
        (data / "cn" / "dam.cn").write_bytes(b"CN-DATA")
        (data / "ref" / "dam_0.json").write_text("{}", encoding="utf-8")
        (data / "ref" / "dam_0.jpg").write_bytes(b"JPG")
        (data / "ref" / "dam_0.feat").write_bytes(b"ARF1")
        (data / "kinds.json").write_text("[]", encoding="utf-8")
        (data / "markers" / "evil.json").write_text("{}", encoding="utf-8")
        (data / "manifest.json.tmp").write_text("{}", encoding="utf-8")
        (data / "manifest.json").write_text("{}", encoding="utf-8")

        fake_exe = base / "fake.exe"
        fake_exe.write_bytes(b"MZ" + b"\x00" * 8192)
        docs = {
            "README.txt": base / "tools" / "README.txt",
            "CREDITS-icons.txt": base / "tools" / "CREDITS-icons.txt",
            "THIRD_PARTY_NOTICES.txt": base / "THIRD_PARTY_NOTICES.txt",
            "LICENSE": base / "LICENSE",
        }
        for rel, p in docs.items():
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(rel, encoding="utf-8")

        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import make_single

        lic = {
            "README.txt": docs["README.txt"],
            "CREDITS-icons.txt": docs["CREDITS-icons.txt"],
            "THIRD_PARTY_NOTICES.txt": docs["THIRD_PARTY_NOTICES.txt"],
            "LICENSE": docs["LICENSE"],
            "LICENSE-game-icons.txt": docs["LICENSE"],
        }
        payload, _ = make_single.build_payload(fake_exe.read_bytes(), data, lic)
        single = base / "ArcRadar-single.exe"
        single.write_bytes(payload)
        errs = verify_artifacts(None, single)
        assert not errs, f"self-test single failed: {errs}"
        zb = extract_single_zip(payload)
        with zipfile.ZipFile(io.BytesIO(zb)) as zf:
            names = zf.namelist()
            assert "markers/evil.json" not in names
            assert "manifest.json.tmp" not in names

        # 单文件损坏必须报错
        import json as _json
        bad = base / "bad.exe"
        buf = io.BytesIO()
        with zipfile.ZipFile(io.BytesIO(zb)) as src, zipfile.ZipFile(buf, "w") as dst:
            for info in src.infolist():
                body = b"tampered" if info.filename == "cn/dam.cn" else src.read(info.filename)
                dst.writestr(info, body)
        bad_zip = buf.getvalue()
        bad.write_bytes(fake_exe.read_bytes() + bad_zip + MAGIC + struct.pack("<Q", len(bad_zip)))
        assert verify_artifacts(None, bad), "tampered sha256 was not detected"
    print("self-test OK")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--zip", type=Path, help="ArcRadar.zip 路径")
    ap.add_argument("--single", type=Path, help="ArcRadar-single.exe 路径")
    ap.add_argument("--data-dir", type=Path, help="生成时的 data 目录（可选，用于额外核对清单）")
    ap.add_argument("--self-test", action="store_true", help="运行内置自测后退出")
    args = ap.parse_args()

    if args.self_test:
        return self_test()
    if args.zip is None and args.single is None:
        ap.error("至少指定 --zip 或 --single 之一")

    errors = verify_artifacts(args.zip, args.single, args.data_dir)
    if errors:
        for e in errors:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print("verify_release_artifacts: OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
