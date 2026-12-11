#!/bin/sh
# Install Quire for the current user: binary in ~/.local/bin, desktop entry in
# ~/.local/share/applications. Run after `cargo build --release`.
set -eu
cd "$(dirname "$0")/.."
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$bin" "$apps"
install -m 755 target/release/quire "$bin/quire.new"
mv "$bin/quire.new" "$bin/quire"
install -m 644 quire.desktop "$apps/quire.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" || true
echo "installed $bin/quire"
