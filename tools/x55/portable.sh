#!/bin/bash
# X55 V2 host adapter for YU-RIS 0.481 (packed pac + loose GBK overrides).
set -euo pipefail
self=$(readlink -f "$0")
root=$(dirname "$self")
base=/storage/x55-port-tests
platform=$base/platform-v1-stage
bin=$base/yuris-v2-manual/v2-mainline3-f5/yu-cli-v2-ml3f5
font=$base/yuris-fast5-manual-20261220/simhei.ttf
[[ -x $bin && -r $font && -d $root/Game/pac && -f $root/Patches/common/files/ysbin/yst.ybn ]] || {
    echo "Missing X55 runtime, font, game or GBK scripts" >&2
    exit 1
}
cd "$root"
if [[ $# == 0 ]]; then
    # Retain the installed controller and exit handling without editing test manifests.
    exec python3 - "$self" "$platform" <<'PY'
import json, pathlib, shlex, subprocess, sys, tempfile
launcher, platform = sys.argv[1], pathlib.Path(sys.argv[2])
manifest = json.loads((platform / 'extra-tests/manifests/manifest-natsu-v2-ml3f5.json').read_text())
with tempfile.TemporaryDirectory(prefix='yu-host-') as tmp:
    script = pathlib.Path(tmp) / 'run.sh'
    script.write_text('#!/bin/bash\nexec bash ' + shlex.quote(launcher) + ' --play\n')
    script.chmod(0o700)
    manifest.update(game_id='portable-natsu', host_id='portable-natsu',
                    entry_script=str(script), notes='Portable YU-RIS 0.481')
    config = pathlib.Path(tmp) / 'manifest.json'
    config.write_text(json.dumps(manifest))
    sys.exit(subprocess.call([sys.executable, str(platform / 'x55_run.py'), '--manifest',
                             str(config), '--state-dir', str(platform / 'state/portable-natsu')]))
PY
fi
# Old X55 builds skip symlinked loose files. Only stage loose data in RAM.
view=$(mktemp -d /tmp/yu-view.XXXXXXXX)
trap 'rm -rf -- "$view"' EXIT
ln -s "$root/Game/pac" "$view/pac"
cp Game/{yscfg.dat,yssfs.dat,natsunokusari.exe} "$view/"
codec=
for layer in Game Patches/{common,linux,linux/x55}; do
    src=$layer
    if [[ $layer != Game ]]; then
        src=$layer/files
        if [[ -f $layer/encoding.txt ]]; then
            codec=$(tr -d '\r\n' < "$layer/encoding.txt")
            [[ -d $src ]]
        fi
    fi
    for dir in cg cgsys ysbin; do
        if [[ -d $src/$dir ]]; then
            mkdir -p "$view/$dir"
            cp -R "$src/$dir/." "$view/$dir/"
        fi
    done
done
[[ $codec == gbk ]] || { echo "Expected GBK patch" >&2; exit 1; }
args=(run "$view" --patch "$codec" --font "$font" --font-lock)
case "$1" in
    --test)
        "$bin" "${args[@]}" --save-root "$view/test-save" --frames 60
        ;;
    --play)
        export XDG_RUNTIME_DIR=/run/0-runtime-dir WAYLAND_DISPLAY=wayland-1
        export PULSE_SERVER="unix:$XDG_RUNTIME_DIR/pulse/native"
        export SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock | head -1)
        mkdir -p "$root/Save"
        swaymsg '[app_id="emulationstation"] fullscreen disable' >/dev/null || true
        trap 'swaymsg "[app_id=emulationstation] fullscreen enable, focus" >/dev/null || true; rm -rf -- "$view"' EXIT
        cd "$view"
        "$bin" "${args[@]}" --save-root "$root/Save" --mode desktop --backend wgpu \
            --wgpu-backend vulkan --pipeline-prewarm on --fullscreen --width 1280 --height 720 \
            --fps 60 --fps-monitor --asset-cache-mb 96 --prefetch-mb 32 --plan-ir=on
        ;;
    *) exit 2 ;;
esac
