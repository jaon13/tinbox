#!/usr/bin/env python3
"""Packages tinbox and tinbox-ui release binaries into a portable Windows ZIP,
an optional Inno Setup 6 installer (`--installer`), and SHA256SUMS.

Pure Python 3 stdlib only. Strictly forbids bundling GPL-2.0-only vmlinux ELF kernels,
private signing keys (*.priv), or external openvmm.exe binaries in the archive.
"""

from __future__ import annotations

import argparse
import hashlib
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

DOC_FILES = (
    "LICENSE",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "THIRD_PARTY_NOTICES.md",
    "README.md",
)

FORBIDDEN_SUFFIXES = (".elf", ".priv")
FORBIDDEN_NAMES = ("openvmm.exe",)
OPTIONAL_ISL_LANGUAGES = (
    ("HasKorean", "Korean.isl"),
    ("HasJapanese", "Japanese.isl"),
    ("HasSpanish", "Spanish.isl"),
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def ensure_clean_stage(stage_dir: Path) -> None:
    for item in stage_dir.rglob("*"):
        if not item.is_file():
            continue
        name_lower = item.name.lower()
        if name_lower.endswith(FORBIDDEN_SUFFIXES) or name_lower in FORBIDDEN_NAMES:
            raise RuntimeError(f"Refusing to package forbidden file: {item}")


def find_iscc(override: str) -> Path:
    candidates: list[Path] = []
    if override:
        candidates.append(Path(override))
    on_path = shutil.which("iscc")
    if on_path:
        candidates.append(Path(on_path))
    candidates.extend(
        [
            Path(r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"),
            Path(r"C:\Program Files\Inno Setup 6\ISCC.exe"),
        ]
    )
    for cand in candidates:
        if cand.is_file():
            return cand.resolve()
    raise FileNotFoundError(
        "Inno Setup 6 compiler (ISCC.exe) not found. Install via `choco install innosetup` or pass --iscc <path>."
    )


def build_installer(
    repo_root: Path,
    version: str,
    stage_dir: Path,
    out_dir: Path,
    iscc_override: str,
) -> Path:
    iss_path = repo_root / "packaging" / "inno" / "tinbox.iss"
    if not iss_path.is_file():
        raise FileNotFoundError(f"Inno Setup script missing: {iss_path}")

    iscc = find_iscc(iscc_override)
    langs_dir = iscc.parent / "Languages"
    app_version = version.lstrip("v") or version
    installer_path = out_dir / f"tinbox-{version}-x86_64-pc-windows-msvc-setup.exe"
    if installer_path.exists():
        installer_path.unlink()

    cmd = [
        str(iscc),
        f"/DMyAppTag={version}",
        f"/DMyAppVersion={app_version}",
        f"/DStageDir={stage_dir}",
        f"/DOutDir={out_dir}",
    ]
    for define_name, isl_file in OPTIONAL_ISL_LANGUAGES:
        if (langs_dir / isl_file).is_file():
            cmd.append(f"/D{define_name}=1")
    ico_path = repo_root / "assets" / "icons" / "tinbox.ico"
    if ico_path.is_file():
        cmd.append(f"/DIconFile={ico_path}")
    cmd.append(str(iss_path))

    print(f"=== Building Windows Installer with {iscc} ===")
    subprocess.run(cmd, cwd=repo_root, check=True)
    if not installer_path.is_file():
        raise RuntimeError(f"Expected installer not produced: {installer_path}")
    return installer_path


def build_package(
    repo_root: Path,
    version: str,
    out_dir: Path,
    skip_build: bool,
    make_installer: bool,
    iscc_override: str,
    target_triple: str,
    target_dir_override: str,
) -> None:
    if not skip_build:
        cmd = ["cargo", "build", "--release", "--workspace"]
        if target_triple != "x86_64-pc-windows-msvc":
            cmd.extend(["--target", target_triple])
        subprocess.run(cmd, cwd=repo_root, check=True)

    bin_dir = (
        Path(target_dir_override).resolve()
        if target_dir_override
        else (
            repo_root / "target" / "release"
            if target_triple == "x86_64-pc-windows-msvc"
            else repo_root / "target" / target_triple / "release"
        )
    )
    files_to_copy: list[tuple[Path, str]] = [
        (bin_dir / "tinbox.exe", "tinbox.exe"),
        (bin_dir / "tinbox-ui.exe", "tinbox-ui.exe"),
        (repo_root / "artifacts" / "whpx-ctr-init", "artifacts/whpx-ctr-init"),
        (repo_root / "artifacts" / "tinbox-guestd", "artifacts/tinbox-guestd"),
        (repo_root / "skills" / "tinbox" / "SKILL.md", "skills/tinbox/SKILL.md"),
        (repo_root / "scripts" / "setup-runtime.ps1", "scripts/setup-runtime.ps1"),
    ]
    for doc in DOC_FILES:
        files_to_copy.append((repo_root / doc, doc))

    missing = [src for src, _ in files_to_copy if not src.is_file()]
    if missing:
        lines = "\n  - ".join(str(p) for p in missing)
        raise FileNotFoundError(f"Required release input(s) missing:\n  - {lines}")

    out_dir.mkdir(parents=True, exist_ok=True)
    package_name = f"tinbox-{version}-{target_triple}"
    stage_dir = out_dir / package_name
    zip_path = out_dir / f"{package_name}.zip"

    if stage_dir.exists():
        shutil.rmtree(stage_dir)
    if zip_path.exists():
        zip_path.unlink()

    for src, rel in files_to_copy:
        dst = stage_dir / Path(rel)
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)

    ensure_clean_stage(stage_dir)

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for item in sorted(stage_dir.rglob("*")):
            if item.is_file():
                arcname = item.relative_to(stage_dir).as_posix()
                zf.write(item, arcname=arcname)

    checksums = [(sha256_file(zip_path), zip_path.name)]
    installer_path: Path | None = None
    if make_installer:
        installer_path = build_installer(repo_root, version, stage_dir, out_dir, iscc_override)
        checksums.append((sha256_file(installer_path), installer_path.name))

    checksums.extend(
        [
            (sha256_file(bin_dir / "tinbox.exe"), "tinbox.exe"),
            (sha256_file(bin_dir / "tinbox-ui.exe"), "tinbox-ui.exe"),
            (sha256_file(repo_root / "artifacts" / "whpx-ctr-init"), "artifacts/whpx-ctr-init"),
            (sha256_file(repo_root / "artifacts" / "tinbox-guestd"), "artifacts/tinbox-guestd"),
        ]
    )
    sums_path = out_dir / (
        "SHA256SUMS" if target_triple == "x86_64-pc-windows-msvc" else f"SHA256SUMS-{target_triple}"
    )
    sums_content = "\n".join(f"{digest}  {name}" for digest, name in checksums) + "\n"
    sums_path.write_bytes(sums_content.encode("utf-8"))

    print("\n=== Tinbox Release Package Ready ===")
    print(f"  ZIP:         {zip_path} ({zip_path.stat().st_size} bytes)")
    if installer_path is not None:
        print(f"  INSTALLER:   {installer_path} ({installer_path.stat().st_size} bytes)")
    for digest, name in checksums:
        print(f"  SHA256 ({name}): {digest}")
    print(f"  SHA256SUMS:  {sums_path}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Package tinbox Windows portable release ZIP & optional installer.")
    parser.add_argument("--version", default="v0.4.0", help="Release tag/version (e.g. v0.4.0)")
    parser.add_argument("--skip-build", action="store_true", help="Skip cargo build --release --workspace")
    parser.add_argument("--installer", action="store_true", help="Also build Inno Setup 6 setup.exe installer")
    parser.add_argument("--iscc", default="", help="Optional explicit path to ISCC.exe")
    parser.add_argument("--out-dir", default="", help="Output directory (defaults to <repo>/dist)")
    parser.add_argument(
        "--target-triple",
        default="x86_64-pc-windows-msvc",
        help="Windows Rust target triple (e.g. x86_64-pc-windows-msvc or aarch64-pc-windows-msvc)",
    )
    parser.add_argument(
        "--target-dir",
        default="",
        help="Optional explicit directory containing compiled tinbox.exe / tinbox-ui.exe",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    out_dir = Path(args.out_dir).resolve() if args.out_dir else repo_root / "dist"
    build_package(
        repo_root,
        args.version,
        out_dir,
        args.skip_build,
        args.installer,
        args.iscc,
        args.target_triple,
        args.target_dir,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
