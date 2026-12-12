#!/bin/bash
# Builds rust_cloud and installs it for this user (no password needed):
# the program in ~/.local/bin, the "rust_cloud" entry in the application
# menu and the Dolphin plugins (state icons, "Keep on this device" / "Free up
# space"). Then opens the setup window, which connects the accounts and starts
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

# Dolphin plugins, in ~/.local. Qt finds them through QT_PLUGIN_PATH, set for
# the next sessions by a Plasma environment script.
if command -v cmake >/dev/null && [ -d /usr/lib/cmake/KF6KIO ]; then
    cmake -S dolphin -B dolphin/build -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX="$HOME/.local" >/dev/null
    cmake --build dolphin/build -j"$(nproc)"
    cmake --install dolphin/build >/dev/null
    envdir="${XDG_CONFIG_HOME:-$HOME/.config}/plasma-workspace/env"
    mkdir -p "$envdir"
    cat >"$envdir/rust_cloud.sh" <<'ENV'
# rust_cloud: Dolphin plugins installed in ~/.local
export QT_PLUGIN_PATH="$HOME/.local/lib/qt6/plugins${QT_PLUGIN_PATH:+:$QT_PLUGIN_PATH}"
ENV
    case ":${QT_PLUGIN_PATH:-}:" in
        *":$HOME/.local/lib/qt6/plugins:"*) ;;
        *) echo "The Dolphin icons and menu show up after logging out and in again." ;;
    esac
else
    echo "Skipping the Dolphin plugins (they need cmake and the KDE Frameworks 6 KIO headers)."
fi

# A service already set up keeps running, now from the installed copy.
if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/rust_cloud.service" ]; then
    "$bin/rust_cloud" service install
fi

echo "Installed. Opening the setup window (also in the application menu as rust_cloud)."
if [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    nohup "$bin/rust_cloud" setup >/dev/null 2>&1 &
fi
