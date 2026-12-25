# Hermes-RS Multi-Platform Packaging & Installers

This directory contains all packaging definitions for distributing `hermes-rs` across **Windows (x64)**, **Linux (x86_64 & Armbian ARM64)**, and **macOS (Apple Silicon)**.

All installers are **100% self-contained**, include **zero telemetry**, verify **SHA-256 checksums** when downloading releases, and **never overwrite** existing user `.env`, `config.yaml`, `state.db`, or `MEMORY.md`.

---

## 1. Script Installers (`scripts/`)

### Windows (PowerShell 5.1+)
- **Install from local release build (`target\release\`):**
  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -FromLocal
  ```
- **Install from GitHub Releases (with SHA-256 verification) + background service:**
  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Version v2.0.0 -InstallService
  ```
- **Isolated / CI dry-run install (no PATH mutation):**
  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -FromLocal -NonInteractive -SkipPath -InstallDir C:\Temp\hermes-bin -HomeDir C:\Temp\hermes-home
  ```
- **Uninstall (preserves `state.db` & `MEMORY.md` unless `-PurgeData` is passed):**
  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1
  ```

### Linux (VPS / Ubuntu / Debian / Armbian ARM64) & macOS
- **Install from local release build:**
  ```bash
  bash scripts/install.sh --from-local --non-interactive
  ```
- **Install from GitHub Releases + systemd user service + linger:**
  ```bash
  bash scripts/install.sh --version v2.0.0 --install-service
  ```
- **Uninstall (preserves `~/.hermes/` unless `--purge-data` is passed):**
  ```bash
  bash scripts/uninstall.sh
  ```
> **Note:** 32-bit ARM (`armv7l`/`armhf`) is explicitly rejected; use a 64-bit Linux OS (`aarch64` / Armbian 64-bit).

---

## 2. Windows GUI Installers (`packaging/windows/`)

### Inno Setup (`.exe` Setup)
- File: [`packaging/windows/hermes-rs.iss`](windows/hermes-rs.iss)
- Features: Per-user default (`PrivilegesRequired=lowest`, no UAC required) with optional all-users dialog, automatic PATH management + uninstall cleanup, Start Menu shortcuts (**Hermes TUI** & **Hermes Web Dashboard**), and optional **Install Background Service (On Logon)** checkbox.
- Build locally (requires [Inno Setup 6](https://jrsoftware.org/isinfo.php)):
  ```powershell
  cargo build --workspace --release
  iscc /DAppVersion=1.0.6 packaging\windows\hermes-rs.iss
  ```
  Output: `target\installers\hermes-rs-1.0.6-x64-setup.exe`.

### WiX / `cargo-wix` (`.msi` Enterprise Installer)
- Files: [`packaging/windows/main.wxs`](windows/main.wxs) + `[package.metadata.wix]` in `crates/hermes-cli/Cargo.toml`
- Build locally (requires WiX Toolset v3 & `cargo install cargo-wix`):
  ```powershell
  cargo build --workspace --release
  cargo wix -p hermes-cli --no-build --output target\installers\hermes-rs-1.0.6-x64.msi
  ```
- Silent install:
  ```powershell
  msiexec /i target\installers\hermes-rs-1.0.6-x64.msi /qn
  ```

---

## 3. Debian / Ubuntu / Armbian `.deb` Packages (`packaging/deb/`)

Configured in `[package.metadata.deb]` inside `crates/hermes-cli/Cargo.toml`:
- Installs `/usr/bin/hermes` and `/usr/bin/hermes-acp`
- Installs `/usr/lib/systemd/user/hermes-gateway.service`
- Installs `/usr/share/doc/hermes-rs/config.yaml.example`
- Includes `postinst` and `prerm` maintainer scripts

Build locally (`cargo install cargo-deb`):
```bash
# Native x86_64 (amd64)
cargo build --workspace --release
cargo deb -p hermes-cli --no-build

# Cross-compile Armbian ARM64 (arm64) via cargo-zigbuild
cargo zigbuild --workspace --release --target aarch64-unknown-linux-gnu.2.31
cargo deb -p hermes-cli --no-build --target aarch64-unknown-linux-gnu
```

---

## 4. Automated Multi-Platform Release CI

Push a semantic version tag (`git tag v2.0.0 && git push origin v2.0.0`) or trigger **Actions -> Release Multi-Platform Artifacts** (`workflow_dispatch`) in [`.github/workflows/release.yml`](../.github/workflows/release.yml) to build and publish all Windows, Linux x86_64, Linux ARM64 (Armbian), macOS Apple Silicon artifacts, installer scripts, and `SHA256SUMS.txt`.
