#!/bin/sh
# Installs RustCord for you only (no root needed): the program in ~/.local/bin,
# plus its entry and icon in the app menu. Run it again for a manual update.
# `./install.sh --uninstall` removes it again.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
# Ignore relative XDG paths, which the updater cannot locate consistently.
case "$bin" in /*) ;; *) bin="$HOME/.local/bin" ;; esac
case "$bin" in /*) ;; *) echo "The install directory must be absolute." >&2; exit 1 ;; esac
data="${XDG_DATA_HOME:-$HOME/.local/share}"
icon="$data/icons/hicolor/256x256/apps/rustcord.png"
entry="$data/applications/rustcord.desktop"
marker="$bin/.rustcord-managed"
previous="$bin/.rustcord-previous"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$marker" "$bin/rustcord" "$previous" "$entry" "$icon"
    echo "RustCord is uninstalled. Your settings and login stay in ~/.config/rustcord,"
    echo "~/.cache/rustcord and your keyring until you delete them."
    exit 0
fi

mkdir -p -m 755 "$bin"
mkdir -p "$(dirname "$icon")" "$(dirname "$entry")"
install -m 755 "$here/rustcord" "$bin/rustcord"
install -m 644 "$here/rustcord.png" "$icon"
sed "s|^Exec=.*|Exec=\"$bin/rustcord\"|" "$here/rustcord.desktop" > "$entry"
chmod 644 "$entry"
install -m 644 /dev/null "$marker"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$(dirname "$entry")" || true

echo "RustCord is installed: find it in your app menu, or run $bin/rustcord"
