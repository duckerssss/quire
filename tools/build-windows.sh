#!/bin/sh
# Cross-build the Windows zip from Linux. Needs the x86_64-pc-windows-gnu Rust target
# (rustup target add x86_64-pc-windows-gnu) and mingw-w64 (gcc, binutils).
set -e
cd "$(dirname "$0")/.."
ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name=quire-$ver-windows-x86_64
target=${CARGO_TARGET_DIR:-target}
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    cargo build --release --target x86_64-pc-windows-gnu --bin quire
rm -rf "dist/$name" "dist/$name.zip"
mkdir -p "dist/$name"
x86_64-w64-mingw32-strip -o "dist/$name/Quire.exe" "$target/x86_64-pc-windows-gnu/release/quire.exe"
cp README.md LICENSE assets/LICENSE-icons "dist/$name/"
(cd dist && bsdtar -a -cf "$name.zip" "$name")
echo "dist/$name.zip"
