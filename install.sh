#!/bin/sh
# Install MultiOut for the current user (no root needed).
#   ./install.sh              install (builds first when run from source)
#   ./install.sh --uninstall  remove
#
# Works both from a source checkout and from an extracted release
# package, which ships a ready-made `multiout` binary next to this script.
set -eu

cd "$(dirname "$0")"

BIN_DIR="$HOME/.local/bin"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
APP_DIR="$DATA_DIR/applications"
ICON_DIR="$DATA_DIR/icons/hicolor"

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APP_DIR" || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICON_DIR" || true
}

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$BIN_DIR/multiout" "$APP_DIR/multiout.desktop" \
        "$ICON_DIR/scalable/apps/multiout.svg" "$ICON_DIR/256x256/apps/multiout.png"
    refresh
    echo "MultiOut removed."
    exit 0
fi

if [ -x ./multiout ]; then
    BINARY=./multiout
else
    cargo build --release
    BINARY=target/release/multiout
fi

install -Dm755 "$BINARY" "$BIN_DIR/multiout"
install -Dm644 assets/multiout.svg "$ICON_DIR/scalable/apps/multiout.svg"
install -Dm644 assets/multiout.png "$ICON_DIR/256x256/apps/multiout.png"
# Point the launcher at the installed binary, so it works even when
# ~/.local/bin is not on the desktop session's PATH.
mkdir -p "$APP_DIR"
sed "s|^Exec=multiout\$|Exec=$BIN_DIR/multiout|" packaging/multiout.desktop > "$APP_DIR/multiout.desktop"
refresh

echo "MultiOut installed. Find it in your application launcher."
