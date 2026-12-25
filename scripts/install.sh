#!/usr/bin/env bash
# Hermes-RS Installer for Linux (x86_64 & Armbian ARM64) and macOS.
# 100% self-contained, zero telemetry, verifies SHA-256 checksums,
# never overwrites existing ~/.hermes/.env or ~/.hermes/config.yaml,
# and enforces chmod 600 on ~/.hermes/.env.

set -euo pipefail

FROM_LOCAL=0
VERSION="latest"
REPO="vanohendrawan43-stack/hermes-rs"
PREFIX=""
HERMES_HOME="${HERMES_HOME:-$HOME/.hermes}"
INSTALL_SERVICE=0
NON_INTERACTIVE=0

BINARIES=(hermes hermes-acp hermes-batch hermes-compress)

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --from-local          Copy release binaries from ./target/release instead of downloading
  --version <tag>       Release tag to install (default: latest)
  --repo <owner/name>   GitHub repository (default: vanohendrawan43-stack/hermes-rs)
  --prefix <dir>        Binary install dir (default: /usr/local/bin if root, else ~/.local/bin)
  --home <dir>          Hermes data/config dir (default: ~/.hermes)
  --install-service     Run `hermes service install` and enable systemd linger on Linux
  --non-interactive     Skip interactive prompts
  -h, --help            Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --from-local) FROM_LOCAL=1; shift ;;
        --version) VERSION="${2:?missing value for --version}"; shift 2 ;;
        --repo) REPO="${2:?missing value for --repo}"; shift 2 ;;
        --prefix) PREFIX="${2:?missing value for --prefix}"; shift 2 ;;
        --home) HERMES_HOME="${2:?missing value for --home}"; shift 2 ;;
        --install-service) INSTALL_SERVICE=1; shift ;;
        --non-interactive) NON_INTERACTIVE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "[hermes-rs] Unknown option: $1" >&2; usage >&2; exit 1 ;;
    esac
done

detect_target() {
    local os arch
    os="$(uname -s | tr '[:upper:]' '[:lower:]')"
    arch="$(uname -m)"

    case "$arch" in
        armv7l|armv6l|armhf|arm)
            echo "[hermes-rs] ERROR: Detected 32-bit ARM ($arch)." >&2
            echo "[hermes-rs] hermes-rs requires a 64-bit Linux OS (aarch64 / arm64, e.g. Armbian 64-bit)." >&2
            exit 1
            ;;
        x86_64|amd64) arch="x86_64" ;;
        aarch64|arm64) arch="aarch64" ;;
        *)
            echo "[hermes-rs] ERROR: Unsupported CPU architecture: $arch" >&2
            exit 1
            ;;
    esac

    case "$os" in
        linux)
            echo "${arch}-unknown-linux-gnu"
            ;;
        darwin)
            if [[ "$arch" != "aarch64" ]]; then
                echo "[hermes-rs] ERROR: Prebuilt macOS binaries target Apple Silicon (aarch64-apple-darwin); build from source for Intel macOS." >&2
                exit 1
            fi
            echo "aarch64-apple-darwin"
            ;;
        *)
            echo "[hermes-rs] ERROR: Unsupported OS: $os" >&2
            exit 1
            ;;
    esac
}

verify_sha256() {
    local file="$1" sums="$2" asset="$3"
    local expected actual
    expected="$(awk -v a="$asset" '{gsub(/^\*/, "", $2); if ($2 == a) {print tolower($1); exit}}' "$sums")"
    if [[ -z "$expected" ]]; then
        echo "[hermes-rs] ERROR: No SHA-256 entry for $asset in SHA256SUMS.txt" >&2
        exit 1
    fi
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file" | awk '{print tolower($1)}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file" | awk '{print tolower($1)}')"
    else
        echo "[hermes-rs] ERROR: Neither sha256sum nor shasum is available for checksum verification." >&2
        exit 1
    fi
    if [[ "$actual" != "$expected" ]]; then
        echo "[hermes-rs] ERROR: SHA-256 mismatch for $asset! Expected $expected, got $actual" >&2
        exit 1
    fi
    echo "[hermes-rs] SHA-256 verified for $asset."
}

if [[ -z "$PREFIX" ]]; then
    if [[ "${EUID:-$(id -u)}" -eq 0 ]]; then
        PREFIX="/usr/local/bin"
    else
        PREFIX="$HOME/.local/bin"
    fi
fi

TARGET="$(detect_target)"
echo "[hermes-rs] Target: $TARGET | Install dir: $PREFIX | Home: $HERMES_HOME"
mkdir -p "$PREFIX"

if [[ "$FROM_LOCAL" -eq 1 ]]; then
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
    RELEASE_DIR="$REPO_ROOT/target/release"
    if [[ ! -d "$RELEASE_DIR" ]]; then
        echo "[hermes-rs] ERROR: $RELEASE_DIR not found. Run 'cargo build --workspace --release' first." >&2
        exit 1
    fi
    for bin in "${BINARIES[@]}"; do
        install -m 0755 "$RELEASE_DIR/$bin" "$PREFIX/$bin"
    done
    echo "[hermes-rs] Installed 4 binaries from $RELEASE_DIR."
else
    if ! command -v curl >/dev/null 2>&1; then
        echo "[hermes-rs] ERROR: curl is required to download releases." >&2
        exit 1
    fi
    TAG="$VERSION"
    if [[ "$TAG" == "latest" ]]; then
        TAG="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
    fi
    if [[ -z "$TAG" ]]; then
        echo "[hermes-rs] ERROR: Failed to resolve release tag." >&2
        exit 1
    fi
    ASSET="hermes-rs-${TAG}-${TARGET}.tar.gz"
    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT

    echo "[hermes-rs] Downloading $ASSET ..."
    curl -fsSL "$BASE_URL/$ASSET" -o "$TMP_DIR/$ASSET"
    curl -fsSL "$BASE_URL/SHA256SUMS.txt" -o "$TMP_DIR/SHA256SUMS.txt"
    verify_sha256 "$TMP_DIR/$ASSET" "$TMP_DIR/SHA256SUMS.txt" "$ASSET"

    tar -xzf "$TMP_DIR/$ASSET" -C "$TMP_DIR"
    for bin in "${BINARIES[@]}"; do
        FOUND="$(find "$TMP_DIR" -type f -name "$bin" | head -n1)"
        if [[ -z "$FOUND" ]]; then
            echo "[hermes-rs] ERROR: Binary $bin missing from archive $ASSET" >&2
            exit 1
        fi
        install -m 0755 "$FOUND" "$PREFIX/$bin"
    done
    echo "[hermes-rs] Installed Hermes-RS $TAG to $PREFIX."
fi

# Initialize starter config without overwriting existing files
mkdir -p "$HERMES_HOME"
ENV_FILE="$HERMES_HOME/.env"
CFG_FILE="$HERMES_HOME/config.yaml"

if [[ ! -f "$ENV_FILE" ]]; then
    cat >"$ENV_FILE" <<'EOF'
# Hermes-RS environment secrets (created by install.sh)
# Existing .env files are never overwritten on upgrade.
# OPENROUTER_API_KEY=sk-or-...
EOF
    chmod 600 "$ENV_FILE"
    echo "[hermes-rs] Created starter $ENV_FILE (chmod 600)."
else
    chmod 600 "$ENV_FILE" || true
    echo "[hermes-rs] Preserving existing $ENV_FILE."
fi

if [[ ! -f "$CFG_FILE" ]]; then
    cat >"$CFG_FILE" <<'EOF'
_config_version: 61
EOF
    echo "[hermes-rs] Created starter $CFG_FILE."
else
    echo "[hermes-rs] Preserving existing $CFG_FILE."
fi

if [[ ":$PATH:" != *":$PREFIX:"* ]]; then
    echo "[hermes-rs] NOTE: Add '$PREFIX' to your PATH (e.g. export PATH=\"$PREFIX:\$PATH\")."
fi

if [[ "$INSTALL_SERVICE" -eq 1 ]]; then
    echo "[hermes-rs] Installing background service..."
    "$PREFIX/hermes" service install || echo "[hermes-rs] WARN: 'hermes service install' returned non-zero." >&2
    if [[ "$(uname -s)" == "Linux" ]] && command -v loginctl >/dev/null 2>&1; then
        loginctl enable-linger "${USER:-$(id -un)}" || true
    fi
fi

echo "[hermes-rs] Installation complete! Run 'hermes --help' to begin."
