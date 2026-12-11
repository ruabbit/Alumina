"""Rotate verified desktop releases in this project after acceptance."""
import hashlib
import json
from pathlib import Path
import re
import shutil

PREFIX = "ARMv7-Runtime-"
PACKAGES = {PREFIX + suffix for suffix in (
    "Linux-x64.tar.gz", "Windows-x64.zip", "macOS-arm64.zip", "private-source.zip"
)}


def verify(directory):
    manifest = directory / "SHA256SUMS"
    if directory.is_symlink() or manifest.is_symlink():
        raise ValueError(f"Unexpected symlink in {directory}")
    checks = {}
    for line in manifest.read_text().splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  (.+)", line)
        if not match or match[2] in checks:
            raise ValueError(f"Invalid checksum entry in {directory}")
        checks[match[2]] = match[1]
    if checks.keys() != PACKAGES:
        raise ValueError(f"Incomplete release manifest in {directory}")
    for name, digest in checks.items():
        archive = directory / name
        if archive.is_symlink():
            raise ValueError(f"Unexpected symlink at {archive}")
        with archive.open("rb") as data:
            if hashlib.file_digest(data, "sha256").hexdigest() != digest:
                raise ValueError(f"Checksum mismatch at {archive}")


def rotate(root):
    version = json.loads((root / "package.json").read_text())["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(f"Expected a stable release version, got {version}")
    output = root / "outputs"
    current = output / (PREFIX + version)
    verify(current)
    previous = []
    for entry in output.iterdir():
        match = re.fullmatch(PREFIX + r"(\d+\.\d+\.\d+)", entry.name)
        if match and entry.is_dir() and not entry.is_symlink():
            key = tuple(map(int, match[1].split(".")))
            if key < tuple(map(int, version.split("."))):
                previous.append((key, entry))
    previous.sort(reverse=True)
    # A partially generated build does not become the rollback release.
    rollback = next((p for _, p in previous if (p / "SHA256SUMS").is_file()), None)
    if rollback:
        verify(rollback)
    for _, path in previous:
        if path != rollback:
            shutil.rmtree(path)
    return [p.name for p in (current, rollback) if p]


if __name__ == "__main__":
    print("Retained:", ", ".join(rotate(Path(__file__).resolve().parents[1])))
