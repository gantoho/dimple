# ADR-0079：GUI 解析覆盖率抗锯齿与原生分辨率 ClearType 文本

- **状态**：已接受
- **日期**：2026-12-30
- **决策者**：用户反馈 GUI 按钮与字体仍有明显锯齿、无法高清显示；编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[视觉规范](../VISUAL_SPEC.md)、[交互规范](../INTERACTION_SPEC.md)、[ADR-0008](0008-self-drawn-control-and-settings-windows.md)、[ADR-0035](0035-fullscreen-history-overlay.md)、[ADR-0078](0078-history-overlay-text-quality-and-rich-preview-fit.md)
- **影响范围**：`dimple-win` 的 `app_ui`、`toolbar`、`app_ui::history` 绘制路径与新增内部 `raster` 模块；不改变布局语义、交互、配置、数据格式或线程/GPU 资源模型

## 背景与问题

主窗口、工具栏和历史浮层使用 GDI 图元绘制，再通过超采样与盒式降采样获得抗锯齿。存在两个结构性缺陷：

1. `RoundRect`、`Ellipse`、`Polyline` 等 GDI 图元本身没有抗锯齿。主窗口/工具栏的 4× 超采样只有 17 级覆盖率；全屏历史浮层在 1080p 为 2×（5 级覆盖率），4K 因内存上限回退 1×（完全无覆盖率抗锯齿），圆角卡片、胶囊按钮、边框和图标会出现明显阶梯。
2. 不透明主窗口页面的文字在 4× 超采样画布上绘制后再降采样，丢失了原生像素下的 ClearType 清晰度；且降采样后的字体度量与原生字体度量不一致，标签容易出现裁切或偏软。

## 决定

1. **引入 `dimple-win::raster` 分析覆盖率形状栅格器。**
   - 对填充/描边圆角矩形、填充/描边椭圆、圆头线段/折线与多边形填充计算解析覆盖率，直接混合到当前 DIB 像素缓冲区；圆角矩形内部与描边带使用扫描跨度/带状区域，避免整卡逐像素 SDF 开销。
   - 保留现有超采样与降采样流程：主窗口/工具栏仍为 4×，历史浮层仍按 `3,000,000` 像素阈值选择 2×/1×（不增加全屏画布内存）；1× 历史浮层现在也具备形状抗锯齿。
   - `app_ui`、`toolbar`、`app_ui::history` 共用的形状辅助函数（`fill_round_rect_ss`、`stroke_round_rect_ss`、`fill_ellipse_ss`、`stroke_round_rect_ss`、图标折线/多边形等）优先走 `raster`；`GDI` 文本和 `GdiAlphaBlend` 仍走原路径，并通过 `mark_gdi_dirty` / `flush_before_direct` 保证 GDI 批处理与直接像素写入顺序正确。
   - 设置页滚动视口同时维护 `ClipGuard`，保证直接栅格写入与 GDI 文本裁剪一致。
2. **不透明主窗口三页文字延迟到降采样后按原生分辨率绘制。**
   - `DeferredTextScope` 在 `render_main_window`、`render_hotkey_window`、`render_settings_window` 中收集 `draw_text_ss` 的文本命令；形状与图标仍按原超采样流程绘制，降采样完成后由 `flush_deferred_text` 在最终尺寸 DIB 上以原生像素字号和 `CLEARTYPE_QUALITY` 统一绘制文本（保留视口裁剪与按钮矩形裁剪）。
   - 工具栏、历史浮层等透明/分层窗口继续使用超采样灰度抗锯齿文本，不引入 ClearType 次像素彩色边缘到透明表面。
   - 主窗口/设置页的按钮宽度测量改用与延迟文本相同的原生字号与 ClearType 字体，保证 fit-content 按钮标签完整显示。
3. **不引入新依赖、线程或常驻 GPU/COM 资源。**
   - `raster` 仅为 CPU 像素写入，无新增 Win32/COM 动态加载或全局状态（线程局部 DIB 目标在渲染结束恢复）。
   - 文本延迟层使用一张与最终主窗口位图等大的临时 DIB（400×580 物理像素量级，失败路径自动释放），不改变空闲内存和托盘常驻资源模型。

## 理由

- 解析覆盖率直接作用于像素中心/边界，在任意超采样倍率和 DPI 下都能产生连续的边缘覆盖率，尤其解决 4K 历史浮层 1× 下形状无抗锯齿的问题，同时保持既有内存上限不升高。
- 主窗口文字在原生分辨率下绘制可获得与系统 ClearType 一致的水平清晰度；按钮和卡片轮廓仍由超采样保证大尺度平滑，二者不冲突。
- 不在 `dimple-win` 引入 Direct2D/DirectWrite 设备、不改变 `dimple-render` 的设备所有权，也不触碰无截图会话不创建 GPU 设备的约束。

## 备选方案

- **直接为所有自绘 GUI 引入 Direct2D/DirectWrite。** 不采用：需要重写主窗口/工具栏/历史浮层的全部布局绘制代码并引入 UI 线程 D2D 设备生命周期，超出本次质量修复范围且会改变资源模型。
- **把 4K 历史浮层阈值提高到 2×。** 不采用：双画布在 4K 约 265 MiB，违反临时画布内存约束；解析覆盖率可在 1× 下提供形状平滑。
- **使用 GDI+ 绘制抗锯齿形状。** 不采用：ADR-0004 已拒绝引入 GDI+。
- **把主窗口整体改为 8× 超采样。** 不采用：临时 DIB 内存与降采样耗时约为 4×，高 DPI 下峰值过高；原生 ClearType 文本无需提升超采样倍率。

## 影响

- 代码：新增 `crates/dimple-win/src/raster.rs`；`app_ui.rs` 形状辅助函数与图标绘制接入解析栅格并新增延迟文本收集/刷新；`toolbar.rs` 形状、图标、滑块与颜色控件接入解析栅格；`app_ui/history.rs` 在暗/白画布绘制期间激活栅格目标并标记 `GdiAlphaBlend`。
- 视觉：按钮/卡片/图标边缘在所有 DPI 与分辨率下更平滑；主窗口/快捷键/设置页文字使用原生 ClearType，更清晰；布局坐标与配色语义不变。
- 性能/内存：超采样临时画布尺寸与历史 1×/2× 阈值不变；主窗口多一张最终尺寸临时 DIB 用于文本合成；形状栅格使用跨度/带状写回控制开销。无新增线程、COM 或 GPU 对象。
- 测试：既有 312 项单元/集成测试继续通过；接口文档一致性测试（`repo_checks`）覆盖新增文档链接。真实桌面的 ClearType 观感仍需人工目视复核。

## 验证方式

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo build --release -p dimple-app --locked` 全部通过。
- 渲染回归测试覆盖主窗口/设置页/历史浮层像素颜色、图标、按钮与选中状态；检查延迟文本后按钮标签仍完整显示。
- 人工复核：100%/125%/150%/200% 缩放下主窗口文字、设置页滚动裁剪、工具栏图标与 4K 历史浮层按钮/卡片边缘；若仍有肉眼可见问题再调整字形提示或绘制模式。

## 回滚或迁移

- 回滚可在 `app_ui.rs`/`toolbar.rs` 的形状辅助函数移除 `crate::raster` 分支并删除 `raster.rs`，同时移除 `DeferredTextScope` 的调用；不涉及配置、持久化数据或文件格式迁移。
- 不需要迁移已有用户截图、剪贴板历史或设置文件。
