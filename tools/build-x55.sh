#!/usr/bin/env bash
# Cross-build the desktop CLI from Linux. Supply target ALSA via pkg-config.
set -euo pipefail
cd "$(dirname "$0")/.."
target=aarch64-unknown-linux-gnu
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
export CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++
export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
export PKG_CONFIG_ALLOW_CROSS=1
: "${X55_PKG_CONFIG_LIBDIR:?Set X55_PKG_CONFIG_LIBDIR to the ARM64 directory containing alsa.pc}"
export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="$X55_PKG_CONFIG_LIBDIR"
export PKG_CONFIG_PATH_aarch64_unknown_linux_gnu=""
if [[ ! -f yu-emote/Cargo.toml ]]; then
  echo 'Initialize the yu-emote submodule first (git submodule update --init --recursive).' >&2
  exit 1
fi
PKG_CONFIG_LIBDIR="$X55_PKG_CONFIG_LIBDIR" PKG_CONFIG_PATH="" pkg-config --exists alsa || {
  echo 'Cannot resolve target alsa.pc' >&2
  exit 1
}
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-cpu=cortex-a55"
exec cargo build --locked --profile fast --target "$target" -p yu-cli --bin yu-cli "$@"
