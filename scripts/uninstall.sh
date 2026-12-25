#!/usr/bin/env bash
# Hermes-RS Uninstaller for Linux and macOS.
# Removes installed binaries and background service while preserving user data
# (~/.hermes/state.db, MEMORY.md, .env, config.yaml) unless --purge-data is passed.

set -euo pipefail

PREFIX=""
HERMES_HOME="${HERMES_HOME:-$HOME/.hermes}"
PURGE_DATA=0
NON_INTERACTIVE=0
BINARIES=(hermes hermes-acp hermes-batch hermes-compress)

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix) PREFIX="${2:?missing value for --prefix}"; shift 2 ;;
        --home) HERMES_HOME="${2:?missing value for --home}"; shift 2 ;;
        --purge-data) PURGE_DATA=1; shift ;;
        --non-interactive) NON_INTERACTIVE=1; shift ;;
        -h|--help)
            echo "Usage: uninstall.sh [--prefix <dir>] [--home <dir>] [--purge-data] [--non-interactive]"
            exit 0
            ;;
        *) echo "[hermes-rs] Unknown option: $1" >&2; exit 1 ;;
    esac
done

if [[ -z "$PREFIX" ]]; then
    if [[ "${EUID:-$(id -u)}" -eq 0 ]]; then
        PREFIX="/usr/local/bin"
    else
        PREFIX="$HOME/.local/bin"
    fi
fi

if [[ -x "$PREFIX/hermes" ]]; then
    echo "[hermes-rs] Stopping/removing background service (if installed)..."
    "$PREFIX/hermes" service stop >/dev/null 2>&1 || true
    "$PREFIX/hermes" service uninstall >/dev/null 2>&1 || true
fi

for bin in "${BINARIES[@]}"; do
    if [[ -f "$PREFIX/$bin" ]]; then
        rm -f "$PREFIX/$bin"
        echo "[hermes-rs] Removed $PREFIX/$bin"
    fi
done

if [[ "$PURGE_DATA" -eq 1 ]]; then
    if [[ "$NON_INTERACTIVE" -eq 0 ]]; then
        read -r -p "Purge all user data in '$HERMES_HOME' (state.db, MEMORY.md, .env, config.yaml)? [y/N] " confirm
        if [[ "$confirm" != "y" && "$confirm" != "Y" ]]; then
            echo "[hermes-rs] Aborted data purge. Preserved '$HERMES_HOME'."
            exit 0
        fi
    fi
    rm -rf "$HERMES_HOME"
    echo "[hermes-rs] Purged '$HERMES_HOME'."
else
    echo "[hermes-rs] Preserved user data at '$HERMES_HOME'."
fi

echo "[hermes-rs] Uninstall complete."
