# ADR-0056：系统剪贴板监听、富文本复制历史与高亮文字贴图

- **状态**：已接受（富文本预览卡片保持原生 1:1 像素、仅在超出视口时缩小，由 [ADR-0078](0078-history-overlay-text-quality-and-rich-preview-fit.md) 修订）
- **日期**：2026-12-25
- **决策者**：用户请求
- **关联文档**：[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[ADR-0027](0027-clipboard-text-pin.md)、[ADR-0031](0031-bounded-copy-history.md)、[ADR-0049](0049-history-thumbnail-list-preview-zoom-and-copy-menu.md)、[ADR-0053](0053-more-settings-scroll-and-hotkey-extensions.md)
- **影响范围**：`dimple-core::rich_text`（新增富文本模型与 CF_HTML 解析）、`dimple-win::clipboard`（读写 HTML Format）、`dimple-win::window`（剪贴板监听事件）、`dimple-win::app_ui`（历史富文本预览）、`dimple-render::text_pin`（富文本贴图渲染）、`dimple-app`（外部剪贴板摄入、历史数据模型、贴图/复制链路）

## 背景与问题

原复制历史只记录 Dimple 自身复制/贴图写入剪贴板的内容，且文字只保存纯文本；文字贴图统一渲染为无格式等宽深色卡片，历史预览也只显示纯文本。用户要求：

- 系统剪贴板中被其他程序复制的所有文字/图片也收集进历史面板，使历史面板可覆盖普通剪贴板管理器的用途；
- 复制文字内容在历史面板中保持原文字格式；贴图时才渲染为图片，并尽可能保留 VS Code 等来源的语法高亮（前景色、背景色、粗斜体、下划线等）。

## 决定

1. **监听外部剪贴板**：主窗口 `WindowKind::Canvas` 在创建时调用 `AddClipboardFormatListener`，收到 `WM_CLIPBOARDUPDATE` 时投递 `WindowEventKind::ClipboardChanged`；窗口销毁时 `RemoveClipboardFormatListener`。该监听不因模态状态屏蔽事件，事件只包含“剪贴板已变化”，实际读取仍在 UI 线程完成。
2. **自身写入抑制**：所有 Dimple 成功发布剪贴板的位置（截图复制/贴图、贴图复制、历史复制、放大镜颜色复制）在发布后记录当前剪贴板序号 `own_clipboard_sequence`；剪贴板事件对应序号等于该值时忽略，避免把自身写入重复记录、重排历史或形成循环。自身写入仍由原有逻辑记录历史。
3. **外部内容摄入**：`record_copy_history` 开启时，外部剪贴板变化由 UI 线程读取：
   - 文字：读取 `CF_UNICODETEXT` 与注册格式 `HTML Format`（上限 `1 MiB`）；有 HTML 时解析为可选 `RichTextDoc`，与纯文本一起写入历史；仅 HTML 无纯文本时使用解析文本。
   - 图片：按既有 PNG/DIBV5/DIB 顺序取得字节后复制到 CPU 工作线程，规范化为 PNG 并计算 `ImageFingerprint`，完成后经新消息回到 UI 线程记入历史；新的剪贴板变化取消旧任务，陈旧结果丢弃。读取或解码失败只记日志，不影响系统剪贴板。
   - 开关关闭时不追加外部内容；已有历史保留。去重仍按纯文本/图片指纹，重复内容刷新为最新。
4. **富文本模型（`dimple-core::rich_text`，不依赖 Win32）**：
   - `RichTextStyle` 保存可选前景色/背景色（`0xAARRGGBB`）、粗体、斜体、下划线及字体族/字号提示；
   - `RichTextDoc` 保存纯文本、按样式合并的 `RichTextSpan` 列表、文档级前景/背景/字体族/字号与原始 HTML 片段；
   - `RichTextDoc::from_html` 解析 CF_HTML 标记（`StartFragment`/`EndFragment` 或注释标记）内的 HTML 子集：`span/div/pre/br/p/b/strong/i/em/u/code/font` 等，内联 `style`（颜色、背景、字重、斜体、下划线、字体族、字号、空白保留）与 `color/bgcolor/face` 属性、实体解码、块级换行与 `pre`/`white-space` 空白保留；无任何样式修饰时返回 `None`，回退纯文本；限制 HTML `1 MiB`、纯文本 `200,000` 字符、片段 `512 KiB`，超限回退纯文本。
5. **剪贴板读写**：`ClipboardContent::Text` 携带 `ClipboardText { plain, html }`；文字发布提供 `publish_text_with_html`，在同一个剪贴板事务中写入 `CF_UNICODETEXT` 与注册的 `HTML Format`（带合法 CF_HTML 偏移头），失败时清空并回滚。文字贴图复制、历史文字复制和带富文本的历史/剪贴板来源均携带解析后的 HTML 片段发布；无富文本时仍只写纯文本。
6. **历史模型与预览**：`CopyHistoryEntry::Text` 保存 `{ text, rich: Option<Arc<RichTextDoc>> }`，去重键仍为纯文本；存储字节数同时计入纯文本与富文本片段。历史浮层中，带富文本的文字条目在选中时由既有 CPU 工作池调用与文字贴图相同的 `render_rich_text_pin` 生成卡片位图（使用历史浮层当前 DPI），预览区按适应视口绘制该位图，因此预览与贴图使用同一套字体族、字号、文档/span 背景与前景、粗斜体、下划线、换行和高亮结果；生成期间显示“正在生成文字预览…”，失败或超出文字贴图上限时回退纯文本预览。纯文本条目继续直接绘制原文。列表行摘要仍为纯文本摘要（最多 120 字符）。
7. **富文本贴图渲染**：`dimple-render::render_rich_text_pin(doc, dpi)` 在 GDI 离屏位图上按文档字体族（缺省 `Consolas`）、字号（限制 8–32 DIP）、文档背景色与前景色渲染；为粗体/斜体/下划线 8 种组合创建字体，按字符用对应字体测量宽度并换行，按样式 run 精确测量绘制，保留 span 前景/背景色；沿用文字贴图 `20,000` 字符/`400` 行上限、不透明卡片与失败回退规则。`PinState` 保存 `rich_text`，文字贴图复制时携带富文本发布 HTML，历史/剪贴板贴图准备将富文本传入渲染；图片贴图或重新编辑为图片时清空。
8. **放大镜颜色复制**纳入复制历史（纯文本、无富文本），并标记自身剪贴板序号。

## 理由

- `AddClipboardFormatListener` 是 Windows 提供的标准剪贴板变化通知，不需要轮询或低级钩子，符合既有无钩子/无异步运行时约束；
- 自写序号抑制在 UI 线程串行完成，避免自己复制时历史被重复重排；
- CF_HTML 是 VS Code、浏览器与 Office 共用的标准富文本格式，解析层放在 `dimple-core` 可独立单测且不污染 Win32 边界；
- 历史保留解析后的 span + 原始片段，预览与后续贴图共用同一模型，避免重复解析；图片规范化放既有 CPU 工作池，不阻塞 UI 线程。

## 备选方案

- **轮询剪贴板序号**：需要定时器且延迟更高，不采用。
- **直接保存 HTML 字符串、在需要时解析**：会反复解析大 HTML，且历史预览/贴图/复制都依赖解析结果，不采用。
- **历史预览直接渲染为贴图位图**：字体尺寸与布局不匹配历史浮层，且会增加位图缓存，不采用；改为按 span 在现有 GDI 画面内绘制。
- **支持完整 CSS/浏览器布局**：超出轻量原生目标；仅解析可映射到 GDI 文本属性的子集，其余回退纯文本。
- **仅监听 Dimple 自身发布**：无法满足“覆盖剪贴板功能”的外部复制收集需求，不采用。

## 影响

- 用户可见：复制历史会记录外部程序复制的文字/图片；文字条目在历史预览中保留颜色/背景/粗斜体/下划线；从历史或剪贴板贴文字时显示为保留格式的图片并尽可能保留高亮；复制文字贴图/历史文字时同时向剪贴板写入纯文本与 HTML Format。
- 模块/线程：新增 `dimple-core::rich_text`；`dimple-win::clipboard` 扩展读取/发布；`dimple-win::window` 监听剪贴板；外部图片规范化在 CPU 工作池；UI 线程仍独占剪贴板 API 与 App 状态。
- 资源：单条历史存储字节增加富文本片段，仍受 16 条 / 12 MiB 历史预算约束；外部图片在规范化期间只持有一份 PNG 字节，新事件取消旧任务。
- 兼容性：`AddClipboardFormatListener`/`RemoveClipboardFormatListener` 为 user32 基线 API，无需动态加载；无配置 schema 变化；无新依赖。
- 文档：修订 ADR-0027“不解析 HTML”的范围、ADR-0031 记录时机与文字内容表示、ADR-0049 历史文字预览/复制说明。

## 验证方式

- 单测：CF_HTML 解析（VS Code 高亮/背景/字体、实体、粗斜体、无格式回退、超限回退）、CF_HTML 发布偏移、富文本贴图渲染颜色/背景、富文本历史记录与去重/存储字节。
- 手测（待补）：从 VS Code 复制带高亮代码，打开 `Alt+V` 历史浮层确认文字预览保留高亮；按 `Alt+E` 贴出该条目确认贴图保留背景与颜色；对文字贴图 `Ctrl+C` 粘回 VS Code 并确认高亮仍保留；从浏览器/记事本/画图分别复制文字与图片确认自动进入历史且自身复制不重排历史。
- `cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建。

## 回滚或迁移

- 若富文本解析或监听出现兼容问题，可仅回退外部剪贴板监听与 HTML 发布，保留 `CopyHistoryEntry` 的 `rich: None` 路径；历史仍为纯文本/图片，去重与剪贴板语义不变。
- 配置无新增字段，无需迁移；历史不落盘，重启即清空。
