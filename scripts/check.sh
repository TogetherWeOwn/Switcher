#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

WITH_BROWSER=0
WITH_FMT=1
for arg in "$@"; do
  case "$arg" in
    --with-browser) WITH_BROWSER=1 ;;
    --no-fmt) WITH_FMT=0 ;;
    *)
      echo "usage: $0 [--with-browser] [--no-fmt]" >&2
      exit 2
      ;;
  esac
done

echo "==> [1/5] Architecture & contract checks (scripts/check-arch.py)"
python3 scripts/check-arch.py

if [[ "$WITH_FMT" -eq 1 ]]; then
  echo "==> [2/5] Formatting (cargo fmt --all -- --check)"
  cargo fmt --all -- --check
fi

echo "==> [3/5] Production lint & disallowed-methods gate (cargo clippy --lib --bins)"
cargo clippy --workspace --lib --bins --locked -- -D warnings

echo "==> [4/5] All-targets lint gate (cargo clippy --all-targets)"
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::disallowed_methods

echo "==> [5/5] Workspace test suite (cargo test --workspace --locked)"
cargo test --workspace --locked

if [[ "$WITH_BROWSER" -eq 1 ]]; then
  echo "==> [browser] Headless Chromium browser suite"
  cargo test -p switcher-web --locked --test web -- --ignored
fi
