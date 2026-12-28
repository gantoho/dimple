# ADR-0075：应用 logo 更新为红色 Ferris 平面图

- **状态**：已接受
- **日期**：2026-12-28
- **决策者**：用户提供 `Dimple_20261228_200521.png` 并要求将其设置为新的 app logo；编码代理实施
- **关联文档**：[ADR-0012](0012-app-logo-resource-and-header-cleanup.md)、[ADR-0073](0073-ferris-app-logo-and-icon-refresh.md)、[架构设计](../ARCHITECTURE.md)、[视觉规范](../VISUAL_SPEC.md)
- **影响范围**：`assets/dimple_logo.png`、`crates/dimple-app/windows/dimple.ico`、exe/窗口/托盘图标资源；不改变图标资源 ID、加载路径、主窗口绘制或运行时依赖

## 背景与问题

ADR-0073 已将 logo 换成金属质感 Ferris 小螃蟹（源图 `ferris.png`，512 品牌 PNG 约 221 KB）。用户现在提供了新的红色平面 Ferris 图 `Dimple_20261228_200521.png`（1435 × 947 RGBA，约 66.7 KB），要求将其设置为 app logo。需要按既有品牌源文件/多尺寸 ICO 约定替换内容，并清理用过的根目录临时源图。

## 决定

1. **使用新的红色 Ferris 平面图作为唯一品牌源。**
   - 以 `Dimple_20261228_200521.png` 为源：清理 alpha 低于 8 的透明噪点，裁去四周透明空白得到内容框 `(8, 75)–(1423, 804)`（1415 × 729）；保持比例缩放到宽 `480` 原像素（480 × 247，LANCZOS），居中放入 `512 × 512` RGBA 画布（左右各 16、上下各 132/133 像素透明边距），96 DPI，保存优化后的 `assets/dimple_logo.png`（39,160 字节）。
   - 新 logo 取代 ADR-0073 的金属 Ferris 源图内容；`assets/dimple_logo.png` 仍是唯一正式品牌源，不保留单独源副本。作为处理输入的根目录 `Dimple_20261228_200521.png` 在生成并校验正式资源后删除。

2. **由新源文件重建多尺寸 Windows 图标。**
   - 从新 `assets/dimple_logo.png` 重建 `crates/dimple-app/windows/dimple.ico`，包含 `16/20/24/32/40/48/64/128/256` 九种尺寸，透明背景、逐帧可解码；文件 39,306 字节。
   - 资源 ID 1、`crates/dimple-app/windows/dimple.rc`、`build.rs` 的 `rerun-if-changed`、窗口类/托盘图标加载路径和安装器 `SetupIconFile` 均不变；exe、主窗口与托盘统一显示新红色 Ferris。主窗口仍不加载/常驻 logo 位图（ADR-0015）。

3. **文档同步。**
   - ADR-0073 保留为历史决定并标注 logo 内容由本 ADR 更新；同步 README ADR 索引、架构/视觉规范、发布说明和手动测试中的 Ferris 源图/文件尺寸描述。

## 备选方案

- **继续保留金属质感 Ferris。** 不采用：用户明确指定新的红色平面图作为 app logo。
- **直接把 1435 × 947 原图塞进 512 正方形或 ICO。** 不采用：会非等比拉伸/裁切两侧蟹钳，且不满足 ADR-0012 的 512 × 512 RGBA 品牌源约定。
- **只替换 `assets/dimple_logo.png` 不重建 ICO。** 不采用：exe、窗口和托盘实际使用嵌入的多尺寸 `dimple.ico`，只换 PNG 用户看不到变化。
- **保留根目录 `Dimple_20261228_200521.png`。** 不采用：内容已进入正式品牌源，保留会在仓库根目录留下重复临时输入。

## 影响

- 资源：`assets/dimple_logo.png` 更换为红色平面 Ferris 512 × 512 RGBA、39,160 字节；`crates/dimple-app/windows/dimple.ico` 重建为九种尺寸、39,306 字节；根目录 `Dimple_20261228_200521.png` 删除。
- 代码：无 Rust 源码、窗口行为、配置或数据结构修改；不变更资源 ID 与 `build.rs` 路径，release/安装包会重新嵌入新图标。
- 验证：Pillow 回读确认 PNG 为 512 × 512 RGBA、透明边距与内容尺寸；ICO 九帧逐帧可解码；release 构建、嵌入式图标提取、全量测试与手动测试清单复核。
