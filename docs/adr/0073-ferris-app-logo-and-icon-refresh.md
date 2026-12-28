# ADR-0073：应用 logo 更换为 Ferris 并重建多尺寸图标

- **状态**：已接受；logo 图像内容由 [ADR-0075](0075-red-ferris-app-logo.md) 更新为红色平面 Ferris，资源机制保持不变
- **日期**：2026-12-28
- **决策者**：用户提供根目录 `ferris.png` 作为新的 app logo，要求替换并删除多余文件；编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[视觉规范](../VISUAL_SPEC.md)、[ADR-0012](0012-app-logo-resource-and-header-cleanup.md)、[ADR-0015](0015-strip-main-window-extra-content.md)
- **影响范围**：`assets/dimple_logo.png`、`crates/dimple-app/windows/dimple.ico`、应用 exe/窗口/托盘图标资源；不改变图标资源 ID、加载路径、主窗口绘制或运行时依赖

## 背景与问题

用户提供了根目录的 `ferris.png`（1024 × 1024 RGBA）作为新的 app logo。按 ADR-0012，正式品牌资源固定保存在 `assets/dimple_logo.png`，并负责生成多尺寸 `crates/dimple-app/windows/dimple.ico`；原资源及旧的 `assets/dimple_logo_source.png` 需要被替换或清理。当前仓库中的图标/源图仍是占位旧资源，需要换成新的 Ferris 小螃蟹并保持 exe、窗口与托盘图标一致。

## 决定

1. **新的唯一品牌源文件为 `assets/dimple_logo.png`。**
   - 以用户提供的 `ferris.png` 为源：清理 alpha 低于 8 的透明噪点，裁去四周透明空白并保留 32 原像素留白，等比缩放后居中放入 `512 × 512` RGBA 画布（96 DPI）；输出优化后的 PNG `assets/dimple_logo.png`（约 221 KB）。
   - 不再保留单独的品牌源副本：移除 `assets/dimple_logo_source.png`；根目录 `ferris.png` 在生成正式资源并校验后删除，避免仓库中出现两个同名/重复来源。
   - ADR-0012 的源文件约定（`assets/dimple_logo.png` 为 512 × 512 RGBA）保持不变，仅更新其中的 logo 内容。

2. **由新源文件重建多尺寸 Windows 图标。**
   - 从新 `assets/dimple_logo.png` 生成 `crates/dimple-app/windows/dimple.ico`，包含 `16/20/24/32/40/48/64/128/256` 九种尺寸；透明背景，PNG 压缩 256 帧与其余帧均可解码。
   - 资源 ID 1、`crates/dimple-app/windows/dimple.rc`、`build.rs` 的 `rerun-if-changed`、窗口类/托盘 `LoadIconW` 加载路径与安装器 `SetupIconFile` 均不变；新图标自动覆盖 exe、主窗口与托盘显示。主窗口仍不加载/常驻 logo 位图（ADR-0015），不引入运行时 PNG 解码或新资源依赖。

3. **文档与清理范围。**
   - 新增本 ADR，更新 ADR-0012 状态说明、README ADR 索引、架构/视觉资源描述和发布说明；删除旧的 `assets/dimple_logo_source.png` 与根目录 `ferris.png`。
   - 不删除历史截图、源码或其他非 logo 文件；不改动版本号、安装包标识或用户数据。

## 备选方案

- **直接把 `ferris.png` 重命名为 `assets/dimple_logo.png`。** 不采用：原图 1024 × 1024 四周透明区域大、体积约 1.77 MB，包含低 alpha 噪点，不符合 512 × 512 的已约定源文件规范；改为裁边、清噪、缩放并优化后的 512 PNG。
- **仅替换 PNG，不重建 ICO。** 不采用：exe、窗口和托盘使用嵌入的 `dimple.ico`，只换 PNG 不会改变用户看到的图标。
- **只保留一个 16 × 16 ico 或直接嵌入 1024 图。** 不采用：Windows 任务栏/资源管理器在高 DPI 和大图标视图需要到 256 像素的多尺寸帧；保留旧 16 尺寸会模糊，单一大图也不符合既有资源约定。
- **保留 `assets/dimple_logo_source.png` 或根目录 `ferris.png`。** 不采用：两者在替换后均为冗余文件，容易让后续维护误用旧来源；只保留文档约定的 canonical `assets/dimple_logo.png`。

## 影响

- 资源：`assets/dimple_logo.png` 更换为 512 × 512 RGBA（约 221 KB）；`crates/dimple-app/windows/dimple.ico` 重建为九种尺寸（约 102 KB）；`assets/dimple_logo_source.png` 与根目录 `ferris.png` 删除。
- 代码：无 Rust 源码、窗口行为、配置或数据结构修改；`build.rs` 仍跟踪 `windows/dimple.ico`，release/安装包会重新嵌入新图标。文档同步 ADR-0012/README/架构/视觉/发布说明。
- 验证：用 Pillow 回读确认新 PNG 为 512 × 512 RGBA、alpha 干净；ICO 帧尺寸为 16/20/24/32/40/48/64/128/256 且逐帧可解码；检查 release 构建和全量测试；真实桌面资源管理器/托盘图标外观按手动测试复核。

## 回滚

从 Git 恢复旧 `assets/dimple_logo.png`、`assets/dimple_logo_source.png`、`crates/dimple-app/windows/dimple.ico`，并恢复 ADR-0012 内容及根目录 `ferris.png`（若仍需保留），重新构建即可。不改动用户配置或历史数据。
