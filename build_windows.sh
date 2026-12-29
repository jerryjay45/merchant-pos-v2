#!/usr/bin/env bash
# Cross-builds dist/MerchantPOS.exe (64-bit Windows 10+) from Linux.
# On Arch:  sudo pacman -S --needed mingw-w64-gcc rustup
#           rustup default stable && rustup target add x86_64-pc-windows-gnu
set -euo pipefail
cd "$(dirname "$0")"

target=x86_64-pc-windows-gnu

command -v x86_64-w64-mingw32-gcc >/dev/null || {
    echo "MinGW is missing: sudo pacman -S --needed mingw-w64-gcc" >&2; exit 1; }
libdir=$(rustc --print target-libdir --target "$target")
compgen -G "$libdir/libstd-*" >/dev/null || {
    echo "Rust's Windows target is missing: rustup target add $target" >&2; exit 1; }

export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
export CARGO_PROFILE_RELEASE_STRIP=true

cargo build --release --locked -p pos-app --target "$target"

mkdir -p dist
cp "${CARGO_TARGET_DIR:-target}/$target/release/pos-app.exe" dist/MerchantPOS.exe
echo "Built dist/MerchantPOS.exe"
