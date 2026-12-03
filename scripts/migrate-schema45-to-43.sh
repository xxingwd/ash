#!/usr/bin/env bash
set -euo pipefail

repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
exec cargo run --quiet --locked --manifest-path "$repo_dir/Cargo.toml" -p ash-migrate -- --rollback-45-to-43 "$@"
