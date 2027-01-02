# 在 macOS 上运行 YU-RIS

在 Apple M3、macOS 27.2.1 上验证了 arm64 构建、Metal 窗口、合成脚本、截图和逐帧统计。另用两款游戏验证了标题菜单，尚未验证完整流程。构建脚本生成本机架构的临时签名应用，未做 Developer ID 签名或公证。

## 构建与启动

需要 Xcode Command Line Tools、Rust（由仓库固定版本）、CMake 和已初始化的 yu-emote 子模块。影片解码另需 FFmpeg。首次构建可在仓库根目录运行：

```sh
brew install rustup cmake ffmpeg
export PATH="$(brew --prefix rustup)/bin:$PATH"
git submodule update --init --recursive
tools/macos/build.sh
open target/fast/YU-RIS.app
```

选择游戏根目录。启动器使用系统自带的 Hiragino Sans 作为宿主默认字体，避免脚本未指定字体且系统没有 MS Gothic 时对白留空。未开启 `--font-lock`，脚本仍可选择其他已安装字体。应用从 Homebrew 默认目录查找外部 ffmpeg 和 ffprobe。每个游戏的存档和日志放在 `~/Library/Application Support/YU-RIS/<目录名>-<路径摘要>/` 下的 `save/` 和 `player.jsonl`。移动游戏目录会改变摘要，需要手动迁移存档。首次测试请用游戏副本。

也可在终端直接运行。将 GAME 指向游戏根目录，使用独立的存档目录：

```sh
target/fast/yu-cli run "$GAME" --mode desktop --backend wgpu \
  --wgpu-backend metal --font "Hiragino Sans" --save-root "$(mktemp -d)"
```

显式选择 `metal` 只尝试 Metal。默认 `auto` 保持原有平台选择。窗口被遮挡时，宿主允许当次取帧失败，后续继续尝试。退出日志的 `frames` 记录逻辑帧，`presents` 记录实际调用呈现的次数，含额外重绘。

## 无游戏素材的回归测试

在已登录、桌面可见的 Mac 上执行。窗口测试会短暂打开真实窗口，要求至少一次呈现、PNG 截图和 8 条逐帧记录。若桌面锁定或窗口全程不可见，测试可能失败。

```sh
cargo test --locked -p yu-cli --test metal_desktop -- --ignored --nocapture
X55_REDRAW=off cargo test --locked -p yu-cli --test metal_desktop -- --ignored --nocapture
cargo test --locked -p yu-backend-wgpu --test wgpu -- --nocapture --test-threads=1
```

最后一组测试允许无 GPU 时跳过渲染，请核对日志中实际的 `adapter` 和 `[metal]` 标记。真实游戏仍需验证标题到正文、键鼠与 Retina 坐标、日文字体、语音和影片同步、后台恢复及重启读档。

## 本地单游戏应用

启动器会优先打开包内的 `Contents/Resources/Game/` 游戏目录，未内置游戏时显示目录选择器。命令行传入的绝对路径优先级最高。制作本地副本时，每个游戏应使用独立且稳定的 `CFBundleIdentifier`，在放入资源和图标后重新签名。内置游戏的存档位于 `~/Library/Application Support/YU-RIS/<CFBundleIdentifier>/save/`，移动应用不会改变此位置。目录选择器模式下的存档仍按游戏路径分开，二者不会自动合并。游戏和图标只保留在本机。

## 外置 Game 和 Save 的便携目录

在开发副本中准备好 `Game/`，把已有存档复制到相邻的 `Save/`。从仓库根目录运行以下命令。构建器拒绝覆盖现有应用。

```sh
python3 tools/macos/portable.py "$GAME_FOLDER" target/fast/yu-cli --id example
```

可用 `--icon /path/to/local.icns` 指定本地图标。应用以自身位置查找 Game 和 Save，移动时带上整个目录。双击会直接使用外层 Save，不合并 Game 内的存档。命令行运行包内的 `Contents/MacOS/Launcher --check-paths` 可打印参数。YU-RIS 的 `--smoke` 会运行 420 帧并写入日志和截图，限测试副本使用。

同一工具可接收名为 `krkrsdl2` 的独立 Mac 二进制，实验性地加载 Game/data.xp3，指定外层 Save。打包成功只表示路径和签名可用，不能保证 Windows 插件兼容。YU-RIS 便携版会加载 [Patches 资源层](../../README.md#接入已有中文补丁)，需要支持 `--patch-dir` 的桌面运行时；窗口关闭确认还需运行时支持 `--close-label`。KiriKiri 尚未接入。

启动器按 `common → macos` 读 `Patches/<层>/encoding.txt` 与 `window-close.txt`（后者最后声明生效，路径必须留在 `Patches/` 内）：

- `encoding.txt` 写 `gbk` 时使用 `PingFang SC`，写 `big5`/`cp950` 时使用 `PingFang TC`，并追加 `--font-lock`；同时通过 `--patch-dir` 挂载同层 `files/`。
- `window-close.txt` 写一个脚本标签（《猫忍之心3》为 `ES.TITLE.BTN.END.ON`），启动器传 `--close-label`。该标签让窗口红叉复用游戏自己的退出确认界面；未配置时仍由脚本经 `@_WINDOW_EXEC_CLOSE=1` 弹通用 `DIALOG`。
- `--check-paths` 只打印最终参数并退出，不打开窗口。例：《猫忍之心3》应看到 `--patch big5 --patch-dir …/Patches/common/files --font PingFang TC --font-lock --close-label ES.TITLE.BTN.END.ON`；《夏之锁》应看到 `--patch gbk --patch-dir … --font PingFang SC --font-lock`。

`--smoke` 会运行 420 帧并打开真实桌面窗口，仅限已登录的 Mac 与测试副本使用。
