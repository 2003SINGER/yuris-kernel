#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
if ! command -v cargo >/dev/null && command -v brew >/dev/null; then
    export PATH="$(brew --prefix rustup)/bin:$PATH"
fi
export CARGO_PROFILE_FAST_DEBUG=0
cargo build --locked --profile fast -p yu-cli --bin yu-cli
out="${CARGO_TARGET_DIR:-target}/fast"
app="$out/YU-RIS.app"
mkdir -p "$app/Contents/MacOS"
cp "$out/yu-cli" "$app/Contents/MacOS/"
xcrun swiftc -module-cache-path "$out/../swift-cache" -O tools/macos/Launcher.swift -o "$app/Contents/MacOS/YU-RIS"
cp tools/macos/Info.plist "$app/Contents/"
codesign --force --sign - "$app/Contents/MacOS/yu-cli"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
echo "$app"
