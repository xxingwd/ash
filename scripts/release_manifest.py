"""Prepare the rolling release after both platform builds have succeeded."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import sys


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prepare(directory: Path, repository: str, commit: str, build: str) -> None:
    linux = "ash-linux-x86_64.tar.gz"
    files = [linux, "ash-windows-x86_64.exe", "ash-desktop-windows-x86_64.exe"]
    for name in files:
        if not (directory / name).stat().st_size:
            raise ValueError(f"empty release asset: {name}")

    (directory / "version.txt").write_text(f"{commit}\n", encoding="ascii", newline="\n")
    digests = {name: sha256(directory / name) for name in [*files, "version.txt"]}
    (directory / "SHA256SUMS").write_text(
        "".join(f"{digest}  {name}\n" for name, digest in digests.items()),
        encoding="ascii",
        newline="\n",
    )

    # A cached update.json must keep pointing to the exact archive it describes.
    archive = f"ash-{commit}-{build}-linux-x86_64.tar.gz"
    shutil.copyfile(directory / linux, directory / archive)
    manifest = {
        "schema": 1,
        "app": "ash",
        "channel": "main",
        "commit": commit,
        "assets": [{
            "target": "x86_64-unknown-linux-musl",
            "url": f"https://github.com/{repository}/releases/download/main/{archive}",
            "sha256": digests[linux],
        }],
    }
    (directory / "update.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    prepare(
        Path(sys.argv[1]),
        os.environ["GITHUB_REPOSITORY"],
        os.environ["GITHUB_SHA"],
        f"{os.environ['GITHUB_RUN_ID']}-{os.environ['GITHUB_RUN_ATTEMPT']}",
    )
