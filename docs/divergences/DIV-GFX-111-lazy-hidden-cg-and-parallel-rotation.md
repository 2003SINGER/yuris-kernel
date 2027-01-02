# DIV-GFX-111 · 隐藏 `CG[FILE,E=0]` 延后解码与大表面旋转并行（非语义分歧的内部优化）

- 状态:**fixed**(2027-01-02;回归 `yu-gfx/tests/lazy_asset.rs`、`yu-gfx/src/imagefilters.rs::tests::parallel_rotation_matches_serial_reference_bit_for_bit`)
- 优先级:高(猫忍之心3 动态 CG 后正文出现时冻结/掉帧)
- 关联:`DIV-GFX-084`(目录形 `FILE` 空白面)、`DIV-GFX-109`(`CG[FILE]` 透明灰归一化)、`DIV-GFX-110`(CGACT 组前置重算)
- 证据归档:`games/Data/yuris-kernel/2027-01-02/task5-nekonin3-perf/`(隐藏诊断,`presents=0`)

## 现象与复现

用户 Save 临时副本 → 标题「前情提要」→ 动态 CG(剑特效)→ 回想正文，1280×720 隐藏 wgpu。
改前同场景 1900 帧：avg 16.91ms / p95 17.55ms / **max 156.39ms**，稳态 work≥20ms 帧 21。
用户日志中的最大单帧卡顿量级一致；但日志里的 `gfx.imageop.unsupported`(GRADATION) 与 `gfx.layer.missing SPLBUFa601` 未在该隐藏场景复现，**不是本卡顿的根因**。

## 根因 1：正文出字时同步解码 127 张字模 PNG（约 153ms）

- `data\script\eris\font\全角文字表示処理.txt`(s47) 的 `es.ZENKAKU.INIT` 一次 `CG[ID=TX.1.*,FILE=cgsys_c/font/font_c20/...,E=0]`×90 与 `cgsys_c/font/font_c10/...`×90，共 180 个隐藏层。
- 这些字模资源约 720×400 RGBA/张；旧路径在 `CG` 建层时经 `surface_create → ensure_asset_shared` 同步解码约 127 张（约 127MB 像素），全部阻塞在出字帧。
- 隐藏基线：frame 1633 tick 153.8ms、1634 tick 29.4ms；文本真正绘制(1636/1637)反而只有约 13–18ms。

## 根因 2：动态 CG 每帧旋转大表面

- `es_sprite.yst`(s234) 每帧 `CGACT SIZE/SIZE2`(`SPLBUF101/201/601/701/801/901`)；`es_sprite_draw.yst`(s237 pc263) 每帧 `CGACT[ROTATION=1]` 旋转 1880×1920 的 `SPL601`。
- 旧 `apply_rotation` 单线程逐像素 f64，实测约 8.7–10.8ms/帧；叠加 size 与 render 后动态 CG 段 tick 18–25ms(偶发 39ms)，连续掉到 40–45fps。

## 修法

1. **隐藏资产层延后解码**(`crates/yu-gfx/src/state.rs`、`crates/yu-engine/src/engine.rs`)
   - `CG[ID,FILE,E=0]` 新建资产层时只建节点带 `TextureRef::Asset`，登记 `lazy_assets: 层 -> 资产 key`；不建 SurfaceStore 表面、不登记本 tick 预热。
   - 首次 `CGACT`/表面操作(COPY、SIZE、ROTATION、TEXT、LOAD/CLEAR/SWAP/MASK、各图像加工，源与目标均覆盖)前 `materialize_lazy` 调原 `surface_create`/`ensure_asset_shared`；`CGEND` 只丢标记不解码。
   - 引擎 tick 末资产预热扫描跳过 `is_lazy_layer`，避免把延后解码变回同帧同步；GPU 绘制/CPU 合成回退仍按 `TextureRef::Asset` 读已归一化资产。
   - `E=1` 可见层、目录形 `FILE`、已有层换图仍走原立即路径。
   - ONMOUSE/COLOR/CGINFO 无需表面即可从资产尺寸/像素回答，行为不变；`CGINFO[SX/SY]` 继续用 `asset_sizes` 回退。
2. **大表面旋转按行并行**(`crates/yu-gfx/src/imagefilters.rs`)
   - ≥200,000 像素时 `rayon::par_chunks_mut` 按行并行；每行预算 `sin*fy`/`cos*fy`，逐像素表达式顺序 `(cos*fx + sin_fy)+cx` 与旧实现一致；小图仍单线程。
   - 输出与旧单线程逐位一致，并有 448×448 参考实现对拍单测。
3. **诊断增强**(仅 `--profile-commands`/`--profile-frames` 开启时采样)
   - `crates/yu-rt/src/vm.rs`、`plan_exec.rs`：新增按调用点累计纳秒 `prof_site_ns`(参考解释器与 Plan 快路径都记命中/时间)；`take_profile_sites_by_time` 按累计时间排序取热点，解决按命中数排序看不到低频昂贵 `CG/CGACT` 的问题。
   - `crates/yu-engine/src/engine.rs`、`crates/yu-platform/host-desktop/src/lib.rs`：profile 输出新增 `[site-time]`；正常关闭诊断时零写入。

## 验收对照（隐藏 diagnostic，1280×720，1900 帧）

| | 改前 | 改后(`rot-prev`) | 最终 binary 复测 |
|---|---:|---:|---:|
| p50 / p95 | 16.67 / 17.55ms | 16.67 / 17.33ms | 16.67 / 17.46–17.57ms |
| max | 156.39ms | 87.71ms | 96.72–100.21ms |
| 稳态 work≥20ms | 21 帧 | 5 帧 | 6–7 帧 |
| 正文出字段(1633–1635) | 153.8 / 29.4 / 14.2ms | 约 1ms；绘制段 1636/1637=12.4/17.8ms | 约 2ms；绘制段 1637/1638≈20ms |
| 动态 CG(1592–1605) | 39.5ms 后持续 18–20.6ms | 14.6、15.0、16.1、13.9 后 13.3–14.9ms | 首帧后 13.1–16.3ms |
| 场景解析 tick | 105.4ms(1347) | 87.0ms(1346) | 95.8–99.5ms(1346) |

- 最终帧 OCR：`回想` y≈128、`律` y≈546、正文 y≈572–576、底部菜单 y≈694；未观察到正文跑到左上角。
- 残余：场景解析仍需 87–100ms/次；profiling 显示该 tick 约 127 万条命令，主要是 `_strmid`/`_findstrleft` 等字符串解析(`VARACT`、`VARINFO`、`IF`)，与图像/上传/GPU 无关。本轮不冒险改造 VM 字符串语义，留作后续。

## 回归与基线说明

- 新增 `yu-gfx/tests/lazy_asset.rs`：E=0 延后不建面 → 首次 COPY2 物化得到种子像素；E=1 立即建面；未使用层 CGEND 不解码。
- `info_query.rs::cg_file_load_normalizes_transparent_pixels_to_official_gray` 的 `CG` 从 E=0 改为 E=1：延后解码下 E=0 不再有“命令时刻表面”，用可见层覆盖同一装载归一化路径；E=0 的 ONMOUSE 透传由 `invisible_mask_onmouse_samples_own_surface_like_official` 覆盖。
- `yu-gfx --tests --no-fail-fast` 除测试机字体/文本环境既有失败外全绿；同 HEAD 暂存改动前复跑结果一致(`text_compose` 2、`group` 3、`text_pipeline` 4 项失败)。
- `yu-gfx --test lazy_asset` 3 passed、`--test info_query` 34 passed/1 ignored、`--lib parallel_rotation` 1 passed；`yu-rt --lib` 191、`yu-engine --lib` 119、`yu-cli --lib` 18 passed。
- 未做可见窗口验证(按任务要求只做隐藏运行)；其他窗口尺寸、`SPLBUFa601` missing 与 GRADATION unsupported 未验证。
