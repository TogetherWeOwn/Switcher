#!/usr/bin/env bash
set -euo pipefail

SKILL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SPEC="$SKILL_DIR/spec/ControlRemoteAuth.tla"
CFG="$SKILL_DIR/spec/ControlRemoteAuth.cfg"

find_tla2tools() {
  if [[ -n "${TLA2TOOLS:-}" && -f "$TLA2TOOLS" ]]; then
    printf '%s\n' "$TLA2TOOLS"
    return 0
  fi
  for candidate in \
    "${XDG_CACHE_HOME:-$HOME/.cache}/switcher-tla/tla2tools.jar" \
    "$HOME/.local/share/tla2tools/tla2tools.jar" \
    "/usr/share/java/tla2tools.jar"; do
    if [[ -f "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

JAR="$(find_tla2tools || true)"
if [[ -z "$JAR" ]]; then
  cat >&2 <<'EOF'
error: tla2tools.jar not found.
Download TLA+ Tools v1.7.4 (sha256: 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88):
  https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
Then set TLA2TOOLS=/path/to/tla2tools.jar (or save it to ~/.cache/switcher-tla/tla2tools.jar).
EOF
  exit 2
fi

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

"${JAVA:-java}" -cp "$JAR" tlc2.TLC \
  -workers 1 -fp 0 -lncheck final \
  -metadir "$TMPDIR/meta" \
  -config "$CFG" \
  "$SPEC"
