#!/usr/bin/env python3
"""把 release 可执行文件与 README、SKILL、LICENSE 打成独立压缩包并生成 SHA-256。"""

import argparse
import hashlib
import platform
import stat
import sys
import tarfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS = ("README.md", "SKILL.md", "LICENSE")


def detect_platform() -> str:
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "linux" and machine in ("x86_64", "amd64"):
        return "linux-x86_64"
    if system == "darwin" and machine in ("arm64", "aarch64"):
        return "macos-arm64"
    if system == "windows" and machine in ("amd64", "x86_64"):
        return "windows-x86_64"
    raise SystemExit(f"不支持的平台：{system} {machine}")


def executable_name(platform_name: str) -> str:
    return "buaa-spoc.exe" if platform_name.startswith("windows") else "buaa-spoc"


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_archive(platform_name: str, binary: Path, out_dir: Path) -> Path:
    top = f"buaa-spoc-{platform_name}"
    entries = [(executable_name(platform_name), binary, True)]
    for name in DOCS:
        path = ROOT / name
        if not path.is_file():
            raise SystemExit(f"缺少交付文档：{path}")
        entries.append((name, path, False))

    suffix = ".zip" if platform_name.startswith("windows") else ".tar.gz"
    archive = out_dir / f"{top}{suffix}"
    if archive.exists():
        archive.unlink()

    if suffix == ".zip":
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            for name, source, is_binary in entries:
                info = zipfile.ZipInfo(f"{top}/{name}")
                info.date_time = (2026, 1, 1, 0, 0, 0)
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = ((0o100755 if is_binary else 0o100644) << 16)
                bundle.writestr(info, source.read_bytes())
    else:
        with tarfile.open(archive, "w:gz") as bundle:
            for name, source, is_binary in entries:
                info = tarfile.TarInfo(f"{top}/{name}")
                info.size = source.stat().st_size
                info.mtime = 1767225600  # 2026-01-01 UTC，固定元数据
                info.mode = 0o755 if is_binary else 0o644
                with source.open("rb") as handle:
                    bundle.addfile(info, handle)
    return archive


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", help="覆盖自动检测的平台标签")
    parser.add_argument("--binary", type=Path, help="release 可执行文件路径")
    parser.add_argument("--out-dir", type=Path, default=ROOT / "dist")
    args = parser.parse_args()

    platform_name = args.platform or detect_platform()
    binary = args.binary or (ROOT / "target" / "release" / executable_name(platform_name))
    binary = binary if binary.is_absolute() else ROOT / binary
    if not binary.is_file():
        raise SystemExit(f"找不到可执行文件：{binary}（先运行 cargo build --release）")
    if not platform_name.startswith("windows") and not binary.stat().st_mode & stat.S_IXUSR:
        raise SystemExit(f"可执行文件没有执行权限：{binary}")

    out_dir = args.out_dir if args.out_dir.is_absolute() else ROOT / args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    archive = build_archive(platform_name, binary, out_dir)
    checksum = sha256(archive)
    checksum_path = archive.with_name(archive.name + ".sha256")
    checksum_path.write_text(f"{checksum}  {archive.name}\n", encoding="utf-8")
    print(f"{archive}")
    print(checksum)
    print(f"{checksum_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
