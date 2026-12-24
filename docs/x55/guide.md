# Build and run on X55

This source branch builds a Linux desktop executable. The ROCKNIX menu entry and controller-to-pointer helper used during testing are external. Start with a keyboard and mouse or an existing input mapper. Keep working binaries and saves separate.

## Cross-build on Linux

Use a Linux host with a recent stable Rust toolchain, the AArch64 GNU target, a matching C/C++ cross toolchain and sysroot, pkg-config, and **ARM64** ALSA development files (including `alsa.pc` and `libasound.so`). A build from a GitHub source ZIP lacks the submodule.

```sh
git clone --branch x55/main --recurse-submodules https://github.com/2003SINGER/yuris-kernel.git
cd yuris-kernel
rustup target add aarch64-unknown-linux-gnu
# Example for a Debian multiarch host. Adjust to the target ALSA package.
export X55_PKG_CONFIG_LIBDIR=/usr/lib/aarch64-linux-gnu/pkgconfig
bash tools/build-x55.sh -j 2
file target/aarch64-unknown-linux-gnu/fast/yu-cli
aarch64-linux-gnu-readelf -d target/aarch64-unknown-linux-gnu/fast/yu-cli | grep NEEDED
```

For non-rustup toolchains, install the matching target standard library through the toolchain provider. Use a fresh target directory when switching sysroots. The helper uses the workspace `fast` profile with desktop and mimalloc defaults. Check for existing `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` if CPU flags are ignored. The test machine used a local ALSA package and a linker workaround for mismatched glibc versions. The helper deliberately expects compatible libraries. If ALSA references missing glibc symbols, check the sysroot and library versions before deploying.

## On the handheld

Copy the AArch64 executable into a separate test directory. Run inside the device's graphical session with working Vulkan, Wayland and audio. External movie playback may require `ffmpeg` and `ffprobe`. Supply your own files. Replace both example paths.

```sh
GAME=/path/to/game
FONT=/path/to/font.ttf
SAVE=$(mktemp -d)
echo "Test saves: $SAVE"
YURIS_DESKTOP_FPS_LOG=1 ./yu-cli run "$GAME" --mode desktop \
  --backend wgpu --wgpu-backend vulkan --fullscreen \
  --font "$FONT" --fps 30 --asset-cache-mb 96 --prefetch-mb 32 \
  --save-root "$SAVE"
```

Check host logs for `direct=true`. The FPS log is a diagnostic counter and may drift during long runs. Do not use it to count unique displayed images. Only add `--patch gbk` if appropriate for the game's translation.

## Experiments

Start without these overrides, then compare the same input sequence and save copy. Use a subshell to scope changes. For the specific combination used in the long run see [results](results.md).

| Variable | Experiment | Check |
| --- | --- | --- |
| `YURIS_PUMP=1` | Batch VM work | Waits, script yields, audio timing |
| `YURIS_IF_SKIP=1` | Fold eligible false branches | Nested control flow |
| `YURIS_FAST_LOOPS=1` | Guarded empty scans | Active sprite and button slots |
| `YURIS_NATIVE=keycheck,xyref3,xyref2` | Execute recognized function bodies | Button layout and input |
| `YURIS_REDRAW=reuse` | Reuse unchanged frames | Text, wait icon and cursor |
| `YURIS_DIRTY=replay` | Replay eligible small changes with reuse | Overlap, hover, transitions |

A script mismatch can leave optimized functions inactive. To compare against the interpreter, unset `YURIS_NATIVE` and use `YURIS_NATIVE_SHADOW=keycheck,xyref3,xyref2` for diagnostics only. Unset overrides to return to this branch's default behavior. For a complete rollback including renderer changes, switch back to your original executable and its corresponding saves.

## Host regression checks

```sh
cargo test --locked -p yu-rt --lib
cargo test --locked -p yu-gfx --test group
cargo test --locked -p yu-backend-wgpu --lib
```

When reporting a problem, include the commit, toolchain, device, driver, launch switches, enabled variables and a short input sequence. Remove personal paths from logs. Keep game data, fonts and saves private.
