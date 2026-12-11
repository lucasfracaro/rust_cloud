#!/bin/bash
# Builds rust_cloud and installs it for this user (no password needed):
# the program in ~/.local/bin and the "rust_cloud" entry in the application
# menu. Then opens the setup window, which connects the accounts and starts
# the background service.
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v cargo >/dev/null; then
    echo "rust_cloud needs Rust to build: sudo pacman -S rust (or see https://rustup.rs)" >&2
    exit 1
fi
if ! command -v fusermount3 >/dev/null; then
    echo "rust_cloud needs FUSE 3: sudo pacman -S fuse3" >&2
    exit 1
fi

cargo build --release
bin="$HOME/.local/bin"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$bin" "$apps"
install -m 755 target/release/rust_cloud "$bin/rust_cloud"
sed "s|^Exec=rust_cloud|Exec=$bin/rust_cloud|" packaging/rust_cloud.desktop >"$apps/rust_cloud.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" 2>/dev/null || true

# A service already set up keeps running, now from the installed copy.
if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/rust_cloud.service" ]; then
    "$bin/rust_cloud" service install
fi

echo "Installed. Opening the setup window (also in the application menu as rust_cloud)."
if [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    nohup "$bin/rust_cloud" setup >/dev/null 2>&1 &
fi
