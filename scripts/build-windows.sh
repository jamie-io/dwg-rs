#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Jamie Jahn
# SPDX-License-Identifier: GPL-3.0-or-later
# Build dwg2gltf.exe for 64-bit Windows (x86_64-pc-windows-gnu) on Linux.
# Needs the Rust target (rustup target add x86_64-pc-windows-gnu) and the
# MinGW-w64 cross compiler (x86_64-w64-mingw32-gcc).
#
# The exe carries no directory of the build machine: source paths in panic
# messages and C __FILE__ strings are rewritten (this checkout to /dwg-rs,
# the Rust toolchain to /rust, the cargo home to /cargo), and the symbol
# table, which names the build's target folder, is left out (a backtrace
# shows addresses instead of function names).
#   scripts/build-windows.sh       -> target/x86_64-pc-windows-gnu/release/dwg2gltf.exe
set -euo pipefail
cd "$(dirname "$0")/.."
target=x86_64-pc-windows-gnu
sysroot=$(rustc --print sysroot)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# when several prefixes match, rustc takes the last one: the checkout last,
# as it may lie inside one of the others
remap="--remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$sysroot=/rust --remap-path-prefix=$PWD=/dwg-rs"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$remap -C strip=symbols"
export CFLAGS_x86_64_pc_windows_gnu="${CFLAGS_x86_64_pc_windows_gnu:+$CFLAGS_x86_64_pc_windows_gnu }-ffile-prefix-map=$PWD=/dwg-rs"
cargo build --release --offline --target "$target" -p dwg2gltf --bin dwg2gltf
echo "${CARGO_TARGET_DIR:-target}/$target/release/dwg2gltf.exe"
