#!/bin/sh
set -eu

usage() {
    echo 'Usage: install.sh install|uninstall BUNDLE_DIR [--files-only]' >&2
    echo 'BUNDLE_DIR must contain switcher-linux-<x86_64|aarch64> and its .sha256 sidecar.' >&2
    echo 'Set SWITCHER_PREFIX to override the default ~/.local prefix.' >&2
    exit 2
}

[ "$#" -ge 2 ] && [ "$#" -le 3 ] || usage
operation=$1
bundle=$2
option=${3-}
case "$operation" in install|uninstall) ;; *) usage ;; esac
case "$option" in ''|--files-only) ;; *) usage ;; esac

[ "$(uname -s)" = Linux ] || { echo 'Switcher requires Linux.' >&2; exit 1; }
architecture=$(uname -m)
case "$architecture" in
    x86_64|aarch64) ;;
    *) echo "Unsupported Linux architecture: $architecture" >&2; exit 1 ;;
esac

scratch=$(mktemp -d "${TMPDIR:-/tmp}/switcher-install.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 1' HUP INT TERM

verify_copy() {
    source_file=$bundle/$1-linux-$architecture
    destination=$scratch/$1
    expected=$(cat -- "$source_file.sha256")
    expected=${expected%%[[:space:]]*}
    case "$expected" in ''|*[!0123456789abcdef]*) echo 'Invalid SHA-256 checksum.' >&2; exit 1 ;; esac
    [ "${#expected}" -eq 64 ] || { echo 'Invalid SHA-256 checksum.' >&2; exit 1; }
    cp -- "$source_file" "$destination"
    actual=$(sha256sum < "$destination")
    actual=${actual%% *}
    [ "$actual" = "$expected" ] || { echo "SHA-256 mismatch for $source_file" >&2; exit 1; }
}

verify_copy switcher
chmod 0700 "$scratch/switcher"
if [ "$operation" = install ]; then
    set -- install
else
    set -- uninstall --yes
fi
if [ -n "$option" ]; then
    set -- "$@" "$option"
fi
"$scratch/switcher" "$@"
