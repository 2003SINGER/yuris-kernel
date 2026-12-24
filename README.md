# YU-RIS on Powkiddy X55

**Experimental ARM64 Linux fork · RK3566 / Mali-G52 · ROCKNIX / Wayland**

This branch targets the X55 handheld. It combines direct Vulkan presentation, opt-in VM and redraw optimizations, and fixes for long sessions and dialogue shadows. Based on [NotFaceGUI/yuris-kernel 0.6.2](https://github.com/NotFaceGUI/yuris-kernel/tree/28eb8a352b8c86f08443f6a668a52da904f49d3d).

[Build and run](docs/x55/guide.md) · [Measurements](docs/x55/results.md) · [Upstream README](README.upstream.md)

## 这个分支适合谁

这里是 X55 掌机的实验源码。想在 ARM64 Linux 上运行自有的 YU-RIS 游戏，或复测掌机上的脚本和渲染开销，可以从这里开始。掌机菜单、手柄映射、字体、游戏文件和存档需自行准备。

| 目标 | 改动与边界 |
| --- | --- |
| 让 Mali 上的游戏窗口直接显示画面 | [桌面宿主](crates/yu-platform/host-desktop/src/lib.rs)优先使用引擎纹理，日志里的 `direct=true` 可确认是否走通。另有[转场着色器兼容改动](https://github.com/NotFaceGUI/yuris-kernel/pull/17)。 |
| 降低每帧脚本开销 | [循环优化](crates/yu-rt/src/vm/fastpath.rs)和[函数原生化](crates/yu-rt/src/vm/native.rs)默认关闭。只有匹配已验证脚本和运行条件才走优化路径。 |
| 减少重复绘制和临时纹理分配 | [画面复用](crates/yu-render/wgpu/src/lib.rs)与局部重绘可单独测试。[图层纹理池](crates/yu-render/wgpu/src/surfaces.rs)的空闲缓存预算为 24 MiB，不代表 GPU 总内存上限。 |
| 恢复正文软阴影 | [图层状态](crates/yu-gfx/src/state.rs)在原地 BLUR5 前保留文字快照，避免清理临时层时丢失字形。 |

## 实测范围

《夏之锁》v0.481 的一次 **40 分钟自动翻页**测试按时结束，最后采到第 **54,240** 帧，期间未触发 OOM。进程 RSS 峰值约 1,099 MiB。快翻时帧率仍有波动，未验证连续数小时运行。结果来自本分支所依据的掌机测试版。

- [从源码构建、启动和回退 / Build, launch and rollback](docs/x55/guide.md)
- [测试条件与限制 / Test protocol and limitations](docs/x55/results.md)
- [上游设计讨论 / Upstream discussion #14](https://github.com/NotFaceGUI/yuris-kernel/issues/14)

## 分支、署名与许可

`x55/main` 是掌机版。此 fork 的 [master](https://github.com/2003SINGER/yuris-kernel/tree/master) 保留上游基线。通用引擎的文档、发布记录和原始作者信息请看[上游中文说明](README.upstream.md)及 [English README](README.en.md)。上游 CI 徽章与发布包仅对应上游。

Original engine by [NotFaceGUI and contributors](https://github.com/NotFaceGUI/yuris-kernel). X55 integration and testing by [2003SINGER](https://github.com/2003SINGER) with AI-assisted development. This is an independent experimental fork. See [GPL-3.0-or-later](LICENSE), [NOTICE](NOTICE) and [third-party notices](THIRD-PARTY-NOTICES.md).
