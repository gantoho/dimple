# ADR-0023：文本图元记录 GDI 实测尺寸以对齐选中框和命中区域

- **状态**：已接受
- **日期**：2026-12-20
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)
- **影响范围**：`dimple-core` 文本图元数据模型、`dimple-render` 文本测量接口、`dimple-app` 文本提交与选中框/手柄/命中

## 背景与问题

文本标注提交后由 `dimple-render` 按原生 EDIT 的 GDI 字体参数实测排版并栅格化（ADR-0022）。但 `dimple-core` 出于平台无关约束不能调用 Win32/GDI，`AnnotationShape::Text` 的交互包围盒此前使用按字符类别估算的宽度（ASCII 约 0.55 em、空格 0.28 em、CJK 1 em）和估算行高。估算值只适用于常见中英混排；长数字串或部分拉丁字形的实际 GDI 步进更宽（例如长数字串中每个数字约 0.6 em），导致选中轮廓、缩放手柄和点击命中区域明显短于实际渲染文字，用户看到文字伸出选中框外。

## 决定

1. 在 `dimple-core::annotation` 新增可复制的 `TextExtent { width, height }`，`AnnotationShape::Text` 增加 `extent` 字段记录该文本图元渲染位图的实测物理像素尺寸。
2. `dimple-render` 公开 `measure_text(text, font_px)`：使用与 `rasterize_text` 完全相同的 GDI 字体创建、逐行 `DrawTextW(DT_CALCRECT | DT_SINGLELINE | ...)` 测量、换行规范化、`text_line_height` 行高与 `+2` 像素画布余量，返回最终位图宽高；尺寸上限检查沿用同一函数，避免测量和渲染分叉。
3. `dimple-app` 在提交文本（新增或重新编辑替换）时调用 `measure_text`，把结果写入文本图元的 `extent`；若测量返回错误则记录警告并回退到 `TextExtent::estimate`，不阻止提交，后续渲染仍按既有错误路径处理超限尺寸。
4. `AnnotationShape::Text` 的 `bounds()` 与 `hit_test()` 直接使用 `position` 与 `extent`（非空文本，宽高至少 1 像素）；`translate` 只平移 `position`，`extent` 不变。选中轮廓、缩放手柄、拖动夹取和点击命中共用该包围盒，因此与渲染位图一致。
5. `TextExtent::estimate` 仅作为测量不可用时的显式回退保留在 `dimple-core`，不再作为正常提交路径的默认值。重编辑和右键拖动移动后提交都会重新测量。

## 理由

- 选中框、手柄和命中区域使用与渲染同一套 GDI 度量，长数字/英文/中英混排文本的框与文字实际宽度完全一致。
- 测量结果作为图元数据保存在内存文档中，`dimple-core` 仍不依赖 Win32/GDI，`dimple-render` 与 `dimple-win` 仍互不依赖；UI 层在提交边界完成平台测量，符合分层约束。
- 文本颜色和样式调整不改变字形宽度；文本内容或位置变化只在重新提交时重测，运行期无需重复测量或维护跨层缓存。

## 备选方案

- **在 `dimple-core` 内调用 Win32/GDI 测量。** 不采用：破坏平台无关核心边界，也让 `dimple-core` 依赖 Windows 平台。
- **继续使用字符宽度估算并调大系数。** 不采用：不同字符（数字、空格、拉丁字母、中文、全角符号）实际步进不同，任何固定系数都会在某些文本上偏宽或偏窄。
- **在渲染层维护文本到包围盒的旁路缓存，由 `dimple-app` 自行替换命中/轮廓。** 不采用：包围盒还会被拖动夹取、撤销历史、选区平移等多处使用，旁路容易与图元数据不一致；把实测尺寸存入图元是单一事实来源。
- **把文本图元改为直接保存包围盒矩形而不保存 position/size。** 不采用：渲染仍需锚点与字号，重编辑也需要原始内容、字号和位置；追加 `extent` 改动最小且语义清晰。

## 影响

- `dimple-core`：`AnnotationShape::Text` 增加 `extent: TextExtent`；`Annotation::text` 增加 `extent` 参数；`lib.rs` 导出 `TextExtent`。没有持久化格式变化（文本图元仅存在于当前会话内存文档）。
- `dimple-render`：`text_raster` 抽出字体创建、逐行测宽和尺寸校验辅助函数，并公开 `measure_text`；`annotations.rs`/`offscreen.rs` 适配新字段。
- `dimple-app`：`commit_text_edit` 调用 `measure_text` 并写入 `TextExtent`，测量失败时警告并回退估算。
- 交互/视觉：文本提交后的选中轮廓、手柄和命中区域与渲染文本一致，解决文字伸出选中框的问题。
- 性能/内存：每次文本提交多做一次 GDI 字体创建与逐行测宽，开销远小于随后栅格化且只发生一次；每个文本图元仅多 8 字节。

## 验证方式

- 单元测试：
  - `dimple-render::text_raster`：`measure_text` 与 `rasterize_text` 对中英数字混合、长数字串、多行、制表符和 `\r\n`/`\r` 换行返回相同宽高；
  - `dimple-core::annotation`：文本 `bounds`/`hit_test` 使用记录的 `extent` 半开边界，`translate` 平移后尺寸不变，空文本无包围盒。
- 回归：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、桌面 ignored 测试和 release 构建。
- 人工复核：输入长数字串和中英混排文本，提交后选中图元，确认蓝色选中轮廓和四角手柄贴合文字实际宽度，拖动和点击区域一致。

## 回滚或迁移

无持久化数据。回滚可移除 `TextExtent` 字段与 `measure_text` 公开接口，恢复 `AnnotationShape::Text` 仅用 `position`/`text`/`size` 估算包围盒；不影响历史会话之外的任何数据。
