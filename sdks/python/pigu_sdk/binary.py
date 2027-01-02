"""Standalone `< 6 MB` Pigu CLI binary resolver, auto-downloader (SHA-256 verified), and file attachment helper."""

from __future__ import annotations

import base64
import hashlib
import mimetypes
import os
import platform
import shutil
import stat
import tarfile
import tempfile
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path
from typing import Dict, Optional, Tuple, Union

DEFAULT_RELEASE_BASE_URL = "https://github.com/AntarcticLu/pigu/releases"


def _binary_name() -> str:
    return "pigu.exe" if os.name == "nt" else "pigu"


def _resolve_platform_asset() -> Tuple[str, str]:
    sys_name = platform.system().lower()
    machine = platform.machine().lower()
    if machine in ("arm64", "aarch64"):
        arch = "arm64"
    elif machine in ("x86_64", "amd64", "x64"):
        arch = "x64"
    else:
        raise RuntimeError(f"Unsupported CPU architecture for Pigu CLI auto-download: {machine}")

    if sys_name == "darwin":
        return f"pigu-cli-darwin-{arch}.tar.gz", "tar.gz"
    if sys_name == "linux":
        return f"pigu-cli-linux-{arch}.tar.gz", "tar.gz"
    if sys_name == "windows" and arch == "x64":
        return "pigu-cli-windows-x64.zip", "zip"
    raise RuntimeError(f"Unsupported platform/arch for Pigu CLI auto-download: {sys_name}/{arch}")


def _build_download_url(
    asset_name: str,
    *,
    version: Optional[str] = None,
    download_base_url: Optional[str] = None,
) -> str:
    if download_base_url and download_base_url.strip():
        return f"{download_base_url.strip().rstrip('/')}/{asset_name}"
    ver = (version or "").strip()
    if ver and ver != "latest":
        tag = ver if ver.startswith("v") else f"v{ver}"
        return f"{DEFAULT_RELEASE_BASE_URL}/download/{urllib.parse.quote(tag, safe='')}/{asset_name}"
    return f"{DEFAULT_RELEASE_BASE_URL}/latest/download/{asset_name}"


def _fetch_expected_sha256(
    asset_name: str,
    *,
    version: Optional[str] = None,
    download_base_url: Optional[str] = None,
    timeout: float = 30.0,
) -> Optional[str]:
    url = _build_download_url("SHA256SUMS.txt", version=version, download_base_url=download_base_url)
    try:
        req = urllib.request.Request(url, headers={"User-Agent": "pigu-sdk-python"})
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            text = resp.read().decode("utf-8", errors="replace")
        for line in text.splitlines():
            parts = line.strip().split(None, 1)
            if len(parts) == 2 and len(parts[0]) == 64:
                digest, fname = parts[0].lower(), parts[1].lstrip("*").strip()
                if fname == asset_name:
                    return digest
    except Exception:
        return None
    return None


def ensure_pigu_binary(
    *,
    version: Optional[str] = None,
    download_base_url: Optional[str] = None,
    cache_dir: Optional[Union[str, Path]] = None,
    verify_sha256: bool = True,
    timeout: float = 120.0,
) -> str:
    """Downloads the standalone `< 6 MB` pure-Rust `pigu` CLI archive and returns its cached path."""
    ver_key = (version or "latest").strip() or "latest"
    cache_root = Path(cache_dir) if cache_dir is not None else (Path.home() / ".pigu" / "cache" / "bin")
    target_dir = cache_root / ver_key
    exe_name = _binary_name()
    target_bin = target_dir / exe_name

    if target_bin.is_file():
        return str(target_bin)

    asset_name, archive_type = _resolve_platform_asset()
    url = _build_download_url(asset_name, version=version, download_base_url=download_base_url)
    req = urllib.request.Request(url, headers={"User-Agent": "pigu-sdk-python"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = resp.read()

    if verify_sha256:
        expected = _fetch_expected_sha256(
            asset_name,
            version=version,
            download_base_url=download_base_url,
            timeout=min(timeout, 30.0),
        )
        if expected:
            actual = hashlib.sha256(data).hexdigest().lower()
            if actual != expected:
                raise RuntimeError(f"SHA-256 mismatch for {asset_name}: expected {expected}, got {actual}")

    target_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target_dir, prefix=".extract-") as tmp_str:
        tmp_dir = Path(tmp_str)
        archive_path = tmp_dir / asset_name
        archive_path.write_bytes(data)

        if archive_type == "tar.gz":
            with tarfile.open(archive_path, "r:gz") as tf:
                try:
                    tf.extractall(tmp_dir, filter="data")
                except TypeError:
                    tf.extractall(tmp_dir)
        else:
            with zipfile.ZipFile(archive_path, "r") as zf:
                zf.extractall(tmp_dir)

        extracted: Optional[Path] = None
        for cand in (tmp_dir / "bin" / exe_name, tmp_dir / exe_name):
            if cand.is_file():
                extracted = cand
                break
        if extracted is None:
            raise RuntimeError(f"Downloaded archive {asset_name} did not contain {exe_name}")

        tmp_target = target_dir / f".{exe_name}.{os.getpid()}.tmp"
        shutil.copy2(extracted, tmp_target)
        if os.name != "nt":
            tmp_target.chmod(tmp_target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        os.replace(tmp_target, target_bin)

    return str(target_bin)


def resolve_pigu_binary(
    *,
    bin: Optional[str] = None,
    auto_download: bool = False,
    version: Optional[str] = None,
    download_base_url: Optional[str] = None,
    cache_dir: Optional[Union[str, Path]] = None,
    verify_sha256: bool = True,
) -> str:
    """Resolves `pigu` via explicit path, `PIGU_BIN`, `~/.pigu/bin`, `~/.local/bin`, `PATH`, or auto-download."""
    explicit = (bin or os.environ.get("PIGU_BIN") or "").strip()
    if explicit:
        return explicit

    exe_name = _binary_name()
    home = Path.home()
    for cand in (home / ".pigu" / "bin" / exe_name, home / ".local" / "bin" / exe_name):
        if cand.is_file():
            return str(cand)

    found = shutil.which(exe_name)
    if found:
        return found

    if auto_download:
        return ensure_pigu_binary(
            version=version,
            download_base_url=download_base_url,
            cache_dir=cache_dir,
            verify_sha256=verify_sha256,
        )
    return exe_name


def attachment_from_file(
    file_path: Union[str, Path],
    *,
    mime: Optional[str] = None,
) -> Dict[str, str]:
    """Loads a local image or file as an inline `data:` URI attachment ready for `sessions.prompt/ask`."""
    path = Path(file_path)
    raw = path.read_bytes()
    resolved_mime = (mime or "").strip()
    if not resolved_mime:
        guessed, _ = mimetypes.guess_type(str(path))
        resolved_mime = guessed or "application/octet-stream"
    b64 = base64.b64encode(raw).decode("ascii")
    return {
        "name": path.name,
        "mime": resolved_mime,
        "uri": f"data:{resolved_mime};base64,{b64}",
    }
