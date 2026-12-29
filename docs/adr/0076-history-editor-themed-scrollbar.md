# ADR-0076：历史文字编辑框自绘主题滚动条并按需显示

- **状态**：已接受
- **日期**：2026-12-29
- **决策者**：用户反馈剪贴板编辑内容时滚动条样式不对，且内容长度不需要滚动时滚动条仍显示；编码代理实施
- **关联文档**：[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[ADR-0064](0064-history-text-reedit.md)、[ADR-0071](0071-history-rich-image-edit-and-auto-paste.md)
- **影响范围**：`dimple-win::text_input` 的不透明固定框 `TextInput::create_box` 模式及其滚动条绘制/交互；`dimple-win::app_ui::history` 的编辑框主题滚动条颜色；不改变编辑状态机、输入法、提交语义、历史数据或卡片几何

## 背景与问题

ADR-0064 第 1 项让固定框编辑复用系统原生多行 EDIT，并设置 `WS_VSCROLL` 使用 EDIT 自带滚动条。实际在深色紧凑剪贴板编辑卡片中，原生滚动条是系统经典灰白条（宽槽、箭头、常驻显示），与圆角深色卡片和主题不匹配；短内容只有数行时也显示滚动条，容易让用户误以为还有更多内容。用户要求修正编辑内容时的滚动条样式，并让不需要滚动时完全不显示。

## 决定

1. **固定框 EDIT 不再使用原生非客户滚动条。**
   - `TextInput::create_box` 的窗口样式移除 `WS_VSCROLL`，保留 `ES_MULTILINE | ES_AUTOVSCROLL | ES_NOHIDESEL | ES_WANTRETURN`；原生白色滚动条不再出现。仍复用系统 EDIT 的输入、选区、撤销、IME 和键盘导航。
   - 固定框右侧按当前字体大小保留窄滚动条槽（`boxed_scrollbar_gutter(font_px)`），用 `EM_GETRECT`/`EM_SETRECTNP` 将换行文本格式矩形右缘内缩到槽左侧；不改变编辑卡片或输入区的外层布局。`move_to`/`WM_SIZE` 后重算格式矩形。

2. **按需显示并匹配主题的自绘细滚动条。**
   - 子类从 `EM_GETLINECOUNT` 取得换行后的总行数，从字体行高估算可视行数（`client_height / line_height`）；仅当 `total_lines > visible_lines` 时存在滚动条几何并绘制，短内容不绘制轨道、滑块或原生条。`EM_GETFIRSTVISIBLELINE` 把首可见行映射到轨道内的圆头滑块（最小滑块按字体而非固定像素）。
   - 轨道/滑块颜色由 `history_edit_scrollbar_track(theme)` / `history_edit_scrollbar_thumb(theme)` 提供，分别对应主题 `divider` / `checkbox_border`（浅色 `#ECEEF2 / #C2C9D3`，深色 `#2A2C32 / #3F444D`），与历史列表细滚动条一致；轨道宽约 1/4 字号（至少 3 px），两端圆角，绘制在 EDIT 客户区右侧槽内。
   - 子类在默认绘制后叠加滚动条：`WM_PAINT` 先调用原 EDIT 过程再画轨道/滑块；`WM_CHAR`、粘贴/剪切/清空/撤销、IME 组合变化、方向/翻页键、窗口尺寸变化后使滚动条重算。没有原生滚动条时，`WM_MOUSEWHEEL` 通过 `EM_LINESCROLL` 滚动并重绘；`PageUp/PageDown`/方向键等沿用原生 EDIT 导航。
   - `WM_LBUTTONDOWN` 在滚动条槽内命中滑块或轨道时开始拖拽（点击轨道把滑块中心跳到指针处），`WM_MOUSEMOVE` 将指针位置线性映射到首可见行并 `EM_LINESCROLL`，`WM_LBUTTONUP`/`WM_CAPTURECHANGED` 结束并重绘。文本区域点击仍交给原 EDIT 处理。

3. **回归与文档。**
   - `text_input::tests::{boxed_scrollbar_is_hidden_until_wrapped_content_overflows, boxed_scrollbar_pointer_mapping_spans_the_scroll_range}` 验证行数不溢出时返回 `None`、溢出时滑块在轨道内、首末位置映射完整；保留既有 EDIT 提交/换行/输入法测试。
   - 更新视觉规范输入区描述、交互规范文字编辑条款、架构/ADR-0064 状态、README ADR 索引、手动测试和追踪矩阵；按项目规则，尚未发布的本修复记录在 `docs/releases/UNRELEASED.md`，不写入已冻结的 `v0.1.10` 发布说明。ADR-0064 的 EDIT 自带滚动条细节由本 ADR 修订，其余编辑决策保持不变。

## 备选方案

- **给原生滚动条套用 `DarkMode_Explorer` 主题。** 不采用：仍是系统宽槽/箭头的经典滚动条，不跟随自绘面板的圆角与细轨道语言，短内容仍可能显示。
- **只调用 `ShowScrollBar` 隐藏/显示原生条。** 不采用：显示时依旧是灰白经典样式，且显隐会改变 EDIT 非客户区宽度导致文本换行重排；自绘槽保持几何稳定。
- **修改 `WS_VSCROLL`/移除 EDIT 滚动能力，改由全自绘文本编辑器。** 不采用：必须保留原生 EDIT 的中文输入法、选区与撤销能力；只在固定框子类中维护垂直滚动条，文本池仍由系统 EDIT 负责。
- **固定总是显示滚动条。** 不采用：用户明确内容不需要滚动时不应出现，且会造成“下面还有更多内容”的误导。

## 影响

- 代码：`crates/dimple-win/src/text_input.rs` 新增固定框滚动条几何、按需绘制、轨道点击/滑块拖动、滚轮/尺寸/文本变化重绘；`crates/dimple-win/src/app_ui/history.rs` 及其 re-export 新增主题轨道/滑块颜色；`dimple-app` 创建编辑框时传入 `BoxedInputColors`。不改变原生 EDIT 的 IME、选区、撤销、提交/取消消息和编辑布局。
- 视觉：固定编辑框不再出现灰白系统条；短内容零滚动条，溢出时显示与主题一致的圆头细轨道/滑块。交互：滚轮、键盘和拖动/点击轨道均可滚动。
