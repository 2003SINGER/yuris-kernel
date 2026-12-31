# YU-RIS on Powkiddy X55

ARM64 Linux · ROCKNIX · RK3566 / Mali-G52 · Vulkan

This fork adapts [yuris-kernel](https://github.com/NotFaceGUI/yuris-kernel) for a resource-constrained Linux handheld. **`x55/v2` is the development branch.** Start with the desktop host, use a separate test save directory, and compare with redraw reuse disabled if a scene stops updating.

[上游原始说明](README.upstream.md) · [Upstream English guide](README.en.md) · [测试数据与覆盖范围](https://github.com/2003SINGER/x55-galgame-platform/blob/fa3bea3/docs/ENGINE_RESULTS_20261229.md)

**macOS 桌面试验版** · [构建 YU-RIS.app、存档路径与 Metal 回归测试](tools/macos/README.md)

## 选择版本

| 入口 | 适用场景 |
|---|---|
| [x55/v2](https://github.com/2003SINGER/yuris-kernel/tree/x55/v2) | 当前掌机开发线。基于上游 v2 的 `03edfcec`，包含 ARM64 兼容修复、VM 快速路径、画面复用和可选帧率显示 |
| [x55/v1](https://github.com/2003SINGER/yuris-kernel/tree/x55/v1) | 旧版复现与回退。原来的 `x55/main` 链接仍可用 |
| [独立图层优化](https://github.com/2003SINGER/yuris-kernel/commit/d801633e8c947f7ebd1ced2dde11e4d73b6a8728) | 在较新的上游 `cc8a4d57` 上单独评估遍历开销，附两项回归测试。无需引入掌机专用逻辑 |

## 构建与启动

使用仓库固定的 Rust 1.95.0。先按[上游说明](README.upstream.md)准备桌面构建依赖。以下命令构建当前主机架构的程序。请自行准备游戏，并使用独立的测试副本及存档环境。

```sh
git clone --branch x55/v2 --recurse-submodules https://github.com/2003SINGER/yuris-kernel.git
cd yuris-kernel
cargo build --locked --release -p yu-cli --bin yu-cli
target/release/yu-cli run "$GAME" --mode desktop --backend wgpu --width 1280 --height 720 --fps 60
```

把 `GAME` 设为测试工程目录。交叉编译时需要 AArch64 GNU 链接器、目标平台的库与 pkg-config 搜索路径。准备好 sysroot 后，构建命令为 `cargo build --locked --profile fast --target aarch64-unknown-linux-gnu -p yu-cli --bin yu-cli -j 2`。主机编译出的 x86-64 文件无法直接在 X55 上运行。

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
