# YU-RIS on Powkiddy X55

ARM64 Linux · ROCKNIX · RK3566 / Mali-G52 · Vulkan

This fork adapts [yuris-kernel](https://github.com/NotFaceGUI/yuris-kernel) for a resource-constrained Linux handheld. **`x55/v2` is the development branch.** Start with the desktop host, use a separate test save directory, and compare with redraw reuse disabled if a scene stops updating.

[上游原始说明](README.upstream.md) · [Upstream English guide](README.en.md) · [测试数据与覆盖范围](https://github.com/2003SINGER/x55-galgame-platform/blob/fa3bea3/docs/ENGINE_RESULTS_20261229.md)

**macOS 桌面试验版** · [构建 YU-RIS.app、存档路径与 Metal 回归测试](tools/macos/README.md)

同一目录约定 · [yuris-kernel](https://github.com/2003SINGER/yuris-kernel/blob/dev/portable-launcher/README.md) · [krkrsdl2](https://github.com/2003SINGER/krkrsdl2/blob/dev/portable-kag/README.md) · [artemis-compat](https://github.com/2003SINGER/artemis-compat/blob/docs/portable-games/README.md)

## Windows 从这里开始 · YU-RIS

`dev/portable-launcher` 提供便携启动器实验。`x55/v2` 的掌机测试结果见下文。Windows 先用本机构建的 `yu-cli.exe` 验证路径，在仓库根目录运行 PowerShell，按实际位置修改第一行。

```powershell
$root = (Resolve-Path -LiteralPath 'D:\Games\测试 游戏').Path
$game = Join-Path $root 'Game'
$save = Join-Path $root 'Save'
New-Item -ItemType Directory -Force -Path $save | Out-Null
& .\target\release\yu-cli.exe run $game --mode desktop --backend wgpu --save-root $save
```

[桌面参数实现](crates/yu-cli/src/desktop.rs)中，`--patch` 选择文本编码。单个翻译文件可用 `--translate <文件绝对路径>`，启动器应先选出最终文件。桌面模式可重复传入 `--patch-dir` 挂载散装资源。Windows 不要照搬 Mac 的 Metal 参数。

macOS 用 [portable.py](tools/macos/portable.py) 封装单作 .app。运行 `游戏名.app/Contents/MacOS/Launcher --check-paths` 检查参数。通用 GUI 版默认存档在 Application Support。便携版已在 M3 上测试《夏之锁》和《猫忍之心3》到标题画面，跨端往返存档需单独验证。

## 便携游戏目录

每款游戏独立一个目录。以下是三端共用的目标布局，只放实际用到的启动器和补丁层。

```text
游戏名/
├── Game/              原版完整目录，保留原 EXE、插件和资源的相对位置
├── Save/              玩家存档，升级和回滚时保留
├── Patches/           可选，按游戏版本维护
│   ├── common/        多端共用
│   ├── windows/       Windows
│   ├── macos/         macOS
│   └── linux/x55/     X55 专用
├── 游戏名.exe          Windows 便携启动器（规划）
├── 游戏名.app          macOS 启动器
└── 游戏名.sh           X55 启动脚本
```

**Windows 接入**　已有相同版本的原版时，把完整原版放在 `Game/`，只需另外部署对应运行时、启动器和适用补丁。首次迁移先备份旧档，在副本上验证读写。直接打开 `Game/` 里的原 EXE 仍遵循原存档规则。不同运行时互读验证通过后再共用 `Save/`，否则分子目录隔离。避免多端同时写档。

### 接入已有中文补丁

以《夏之锁》1.01 的掌机汉化为例，保留原版 `Game/ysbin/yst00151.ybn`。将已适配的中文脚本及图片放进下面的目录。仅有 Windows 汉化 EXE 或只改编码都无法替代这些文件。补丁包含游戏脚本，只使用可信来源。

```text
Patches/common/
├── encoding.txt       一行 gbk，UTF-8 无 BOM
└── files/
    ├── ysbin/
    ├── cg/
    └── cgsys/
```

Windows 在前面的 PowerShell 示例中设置好 `$root`、`$game` 和 `$save` 后，使用以下命令。旧版 CLI 需重新编译。

```powershell
$patchArgs = @()
$codec = $null
foreach ($layer in 'common', 'windows') {
    $folder = Join-Path $root "Patches/$layer"
    $files = Join-Path $folder 'files'
    $marker = Join-Path $folder 'encoding.txt'
    if (Test-Path -LiteralPath $marker) {
        if (!(Test-Path -LiteralPath $files -PathType Container)) { throw "Missing $files" }
        $codec = (Get-Content -LiteralPath $marker -Raw).Trim()
    }
    if (Test-Path -LiteralPath $files -PathType Container) { $patchArgs += @('--patch-dir', $files) }
}
if ($codec) { $patchArgs += @('--patch', $codec) }
& .\target\release\yu-cli.exe run $game --mode desktop --backend wgpu --save-root $save @patchArgs
```

桌面引擎依次挂载游戏资源、命令行指定的各层和运行时生成的缩略图。同名文件后层优先。`files/` 用实体文件，符号链接会被跳过。这里只覆盖引擎资源查找，不能替换宿主程序、动态库或重定向存档。要复测原版，可暂时将 `Patches` 改名并使用独立测试档。

- Mac 单作启动器依次检查 `common` 和 `macos`，最后一个编码声明生效。GBK 使用苹方简体。`--check-paths` 可检查传参。
- [X55 适配脚本](tools/x55/portable.sh) 针对已安装 V2 mainline3-F5、黑体和手柄管理器的 ROCKNIX 设备。复制到单作目录，命名为 `夏之锁.sh`。旧二进制缺少 `--patch-dir`，脚本在内存中合并上面三个散装目录并链接原包，退出时清理。`bash 夏之锁.sh --test` 使用隔离存档跑 60 帧。直接运行走掌机图形界面。其他设备需要先适配宿主路径。

### 谁加载补丁

**当前实现**　Mac 便携版和《夏之锁》X55 适配脚本已支持下方目录。Windows 可以先用新构建的桌面 CLI。完整版本检查和自动冲突检测仍是设计目标。 三端启动器都可以调度补丁。以启动器自身所在目录为根（macOS 取 .app 的父目录），用绝对路径逐项传参，支持中文和空格。Windows 可从 `GetModuleFileNameW` 取得启动器路径，避免依赖快捷方式的工作目录。

1. 启动器检查游戏版本、引擎构建和所需能力。按明确列出的补丁及顺序选择 `common`，再选当前平台，最后选设备。X55 依次使用 `common → linux → linux/x55`，普通 Linux 跳过最后一层。只加载声明的文件，禁止路径越界和自动执行目录里的程序。
2. 引擎通过已有参数或资源查找接口读取选中的文件。同一资源由后层覆盖前层，同层冲突要明确顺序。未覆盖的资源回到 `Game/`。缺少必需补丁、版本不符或宿主无法加载时，报出具体原因并停止。可选项跳过时记录原因。
3. 每款游戏记录可复现的组合，包括原版版本、引擎提交、补丁版本和顺序。启动日志列出实际生效的层和存档路径。排错时先用测试档禁用全部补丁，再逐层启用。回滚时恢复匹配的运行时和补丁组合，保留玩家档。

**从 X55 迁移**　逐条检查现有脚本。编译依赖、缺失的引擎接口和通用读档修复进引擎仓库，重新构建对应平台。单作脚本或资源修正放该作补丁层，按键和性能参数留在启动器。先验证共用修正，再为确实有差异的平台加覆盖。仓库只提交代码、说明和可分发的测试样例。

**验收**　从其他工作目录启动，检查标题、对话推进、存档、退出重开和读档。再把整个目录移到带空格的中文路径重复测试，核对 `Game/` 没有新增写入。跨端验证用存档副本做 A 存 → B 读写 → A 再读。

## 选择版本

| 入口 | 适用场景 |
|---|---|
| [x55/v2](https://github.com/2003SINGER/yuris-kernel/tree/x55/v2) | 当前掌机开发线。基于上游 v2 的 `03edfcec`，包含 ARM64 兼容修复、VM 快速路径、画面复用和可选帧率显示 |
| [x55/v1](https://github.com/2003SINGER/yuris-kernel/tree/x55/v1) | 旧版复现与回退。原来的 `x55/main` 链接仍可用 |
| [独立图层优化](https://github.com/2003SINGER/yuris-kernel/commit/d801633e8c947f7ebd1ced2dde11e4d73b6a8728) | 在较新的上游 `cc8a4d57` 上单独评估遍历开销，附两项回归测试。无需引入掌机专用逻辑 |

## 构建与启动

使用仓库固定的 Rust 1.95.0。先按[上游说明](README.upstream.md)准备桌面构建依赖。以下命令构建当前主机架构的程序。请自行准备游戏，并使用独立的测试副本及存档环境。

```sh
git clone --branch dev/portable-launcher --recurse-submodules https://github.com/2003SINGER/yuris-kernel.git
cd yuris-kernel
cargo build --locked --release -p yu-cli --bin yu-cli
ROOT="/path/to/游戏名"
target/release/yu-cli run "$ROOT/Game" --save-root "$ROOT/Save" --mode desktop --backend wgpu --width 1280 --height 720 --fps 60
```

把 `ROOT` 改为单作目录。交叉编译时需要 AArch64 GNU 链接器、目标平台的库与 pkg-config 搜索路径。准备好 sysroot 后，构建命令为 `cargo build --locked --profile fast --target aarch64-unknown-linux-gnu -p yu-cli --bin yu-cli -j 2`。主机编译出的 x86-64 文件无法直接在 X55 上运行。

## 排查画面与输入问题

每次只改变一项，重启进程后重放同一场景。保持相同存档、帧率上限、渲染后端和输入序列。

| 设置 | 用途 |
|---|---|
| `X55_REDRAW=off` | 关闭桌面实时路径中默认启用的画面复用。对照菜单悬停、文字渐显、等待图标和读档后的首帧 |
| `X55_NATIVE_KEYCHECK=0`、`X55_NATIVE_XYREF3=0`、`X55_NATIVE_MOUSECHECK=0` | 分别关闭对应 VM 快速路径。默认只在已登记的脚本和函数指纹匹配时使用，否则继续解释执行 |
| `--debug-ui=fps` | 显示进程内帧率。若系统已有叠层，省略此选项 |
| `--frame-stats frames.csv` | 记录逐步开销。复用时逻辑步数与屏幕实际更新次数可能不同 |

## 证据和回退

2026-12 的 16 个作品入口中，15 个新增入口完成首帧检查。只有部分场景做过性能和画面对照。一个实时等待场景中，直接对图层字段计算签名后，平均签名耗时从约 710 降至 113 μs/帧。独立图层遍历实验的三个场景 work 降幅为 3.29%–3.88%。两项实验的基线和指标不同，不能相加。

旧测试记录中的 mainline 编号是实验检查点。以下标签固定当时的代码，切换版本前请备份存档，跨版本互读尚未全面验证。

| 历史记录 | 固定标签 | 内容 |
|---|---|---|
| v1 | [x55-v1-baseline](https://github.com/2003SINGER/yuris-kernel/tree/x55-v1-baseline) | 旧版公开基线 |
| mainline3 | [x55-v2-native](https://github.com/2003SINGER/yuris-kernel/tree/x55-v2-native) | 三个 VM 快速路径默认启用，画面复用仍需显式开启 |
| mainline6 | [x55-v2-reuse](https://github.com/2003SINGER/yuris-kernel/tree/x55-v2-reuse) | 默认复用和图层字段签名，首帧测试批次 |
| mainline7 | [x55-v2-fps](https://github.com/2003SINGER/yuris-kernel/tree/x55-v2-fps) | 增加可选帧率显示。旧分支仍保留供引用 |
