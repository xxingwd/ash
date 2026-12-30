"""Sign the three portable binaries as one release, without extra download assets."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys


FILES = ("ash", "ash.exe", "ash-desktop.exe")


def sha256(path: Path) -> str:
    if not path.stat().st_size:
        raise ValueError(f"empty binary: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prepare(directory: Path, signer: str) -> None:
    commit = os.environ["GITHUB_SHA"]
    build = int(os.environ["GITHUB_RUN_NUMBER"])
    digests = {name: sha256(directory / name) for name in FILES}
    payload = json.dumps(
        {"commit": commit, "build": build, "sha256": digests}, separators=(",", ":")
    )
    manifest = directory / "manifest.json"
    manifest.write_bytes(payload.encode("ascii"))
    subprocess.run([signer, "signer", "sign", str(manifest)], check=True)
    signature = (directory / "manifest.json.sig").read_text(encoding="ascii").strip()

    sums = "\n".join(f"{digest}  {name}" for name, digest in digests.items())
    notes = f"""Rolling build of [main](https://github.com/xxingwd/ash/commit/{commit}) · `{commit}`

- Linux x86_64 CLI — `ash` (run `chmod +x ash` after downloading)
- Windows x64 CLI — `ash.exe`
- Windows x64 Desktop — `ash-desktop.exe` (requires WebView2)

Run `ash --update` or use the update button next to Settings in Ash Desktop.
If migrating from the installer or archived Linux CLI, download the portable binary once.

#### SHA-256

```text
{sums}
```

<!-- ash-update {payload} {signature} -->
"""
    (directory / "notes.md").write_text(notes, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), sys.argv[2])
