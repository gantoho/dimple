# ADR-0074：复制历史/剪贴板图片另存为 PNG

- **状态**：已接受
- **日期**：2026-12-28
- **决策者**：用户要求“剪贴板支持另存为图片”；编码代理实施
- **关联文档**：[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[架构设计](../ARCHITECTURE.md)、[ADR-0033](0033-copy-content-history.md)、[ADR-0049](0049-history-overlay-zoom-and-context-menu.md)、[ADR-0053](0053-pin-window-visual-interaction-redesign.md)、[ADR-0057](0057-compact-clipboard-mode-and-history-performance.md)、[ADR-0070](0070-layered-copy-history-retention-and-lazy-payloads.md)、[ADR-0071](0071-rich-text-editing-and-history-image-editing.md)
- **影响范围**：`dimple-win::history_menu` 的原生右键菜单项；`dimple-app` 复制历史图片另存为的 Effect、保存任务、状态反馈与退出清理；复制历史/紧凑剪贴板的右键菜单与 `Ctrl+S`；不改变截图保存、贴图保存和剪贴板发布语义

## 背景与问题

复制历史（全屏浮层与纯剪贴板/紧凑面板）中的图片条目可以编辑、复制、贴图、固定和删除，但还不能把历史里的图片保存为文件。用户要求剪贴板支持另存为图片；贴图窗口已有右键“另存为…”和 `Ctrl+S` 的既有交互，可以复用其保存对话框、默认目录、临时文件/崩溃恢复标记和状态反馈方式。

历史图片以原始 PNG 压缩字节保存在 `HistoryPng`（内存或内容寻址文件，ADR-0070）；保存应保留该原始分辨率与压缩字节，而不是保存预览缩放后的画布或重新绘制的缩略图。

## 决定

1. **入口与菜单项。**
   - 复用既有的复制历史原生右键菜单（全屏浮层与紧凑剪贴板共用），在图片条目的“复制图片”之后、“贴图”之前增加“另存为图片…”。文字条目不具备此能力，菜单项显示但置灰；其余菜单项顺序与不可用置灰规则不变（ADR-0049、ADR-0071）。
   - 面板可见且选中条目为图片时，`Ctrl+S` 打开同一另存为对话框（与右键菜单等价）；文字条目、无选中或历史编辑状态不触发。`Ctrl+S` 不复制到剪贴板、不贴图、不关闭面板、不触发自动粘贴，也不改变当前选中项（右键未选中行仍先选中该行再执行菜单动作）。

2. **保存的是原始 PNG 字节。**
   - 触发时读取当前条目 `HistoryPng::load()` 的原始 PNG 压缩字节快照（受持久化单条 `8 MiB` 或当前会话临时 `16 MiB` 预算约束），交给固定 CPU 工作池写入；不解码后重新编码、不缩放、不包含阴影/窗口装饰/预览标注。
   - 文件对话框复用 `filedialog::save_png_dialog`，默认目录沿用 `last_save_dir`（若仍存在）否则 Pictures；默认文件名沿用 `Dimple_{本地时间戳}.png`。目标路径沿用 `normalize_png_destination` 归一为 `.png`，拒绝其他扩展名。
   - 后台工作使用现有相邻临时文件 + 崩溃恢复 marker 的写入方式；成功后 UI 线程原子重命名为目标并清除 marker，更新 `last_save_dir`，状态行提示“已保存图片{文件名}。”；失败提示“保存图片失败：{原因}”。取消对话框不改变历史、状态或上次目录。

3. **并发、取消与反馈。**
   - 同一时刻只允许一个历史图片保存任务；任务进行中再次从菜单/`Ctrl+S` 触发被忽略（菜单项置灰），避免重复对话框与无界后台任务。任务不占用或修改系统剪贴板，不改变历史条目、顺序和固定标记。
   - 一旦开始保存，历史面板关闭/隐藏、条目删除/清空或历史图片再次编辑不取消该保存任务（字节快照已取得），保存仍按用户所选目标完成；退出/关闭进程时取消并等待/清理临时文件与 marker。面板仍可见时成功/失败写入历史状态行；面板已隐藏时失败经托盘通知，成功只记录日志并更新上次目录。
   - 新增 `Effect::HistorySaveDialog { key }`、后台唤醒 `MSG_HISTORY_SAVE_READY` 与 `HistoryUiState.pending_save: Option<PendingHistorySave>`；按现有 `decode_app_message` 的随机 token 校验路由，不引入新的同步阻塞对话框调用点或 UI 线程文件写入。

4. **测试与文档。**
   - 对原始 PNG 字节临时写入做单测：写入字节逐字节保持、目标扩展名归一、临时文件/恢复 marker 清理；保留既有保存和剪贴板测试。
   - 更新交互规范/视觉规范（右键菜单顺序、`Ctrl+S`、状态文案与紧凑面板一致）、README ADR 索引、发布说明、手动测试和追踪矩阵。全量 fmt/clippy/workspace tests/MSRV/release 构建复核。

## 备选方案

- **把历史图片解码为 `Bitmap` 后复用 `save_image_to_temp_with_cancel` 重新编码。** 不采用：增加解码/编码开销，可能改变原始 PNG 字节/压缩元数据；直接保存原始压缩字节才符合“把剪贴板图片另存”的预期。
- **同步在 UI 线程写文件。** 不采用：文件对话框返回后的写入可能较大/磁盘慢，阻塞消息循环；使用固定 CPU 工作池与临时文件/崩溃标记是既有保存契约。
- **保存为 JPEG/BMP 等多种格式。** 不采用：当前产品保存对话框、命名与剪贴板历史均为 PNG（ADR-0012/0033/0049）；需求未要求其他格式。
- **只在全屏浮层提供入口，紧凑剪贴板不提供。** 不采用：用户明确说的是剪贴板，紧凑面板是纯剪贴板模式的主要界面，两者共用同一历史条目和菜单语义，必须同时支持。

## 影响

- 代码：`dimple-win::history_menu` 增加 `SaveAs`、`allow_save_as`；`dimple-app` 增加历史保存对话框 Effect、`PendingHistorySave`、`start_history_save`/`on_history_save_ready`/取消清理、`Ctrl+S`，以及 `save_png_bytes_to_temp_with_cancel`（复用现有临时文件/marker helpers）；`HistoryUiState` 增加一个保存任务字段；消息 ID 增加 `MSG_HISTORY_SAVE_READY`。不改窗口布局/按钮、不改持久化 schema、不引入运行时解码或新图像库。
- 资源：一次历史保存最多额外持有该条原始 PNG 字节（符合既有历史预算）与一个临时文件；队列/退出路径有界。文档：ADR-0074 及关联规范/发布/手测/追踪更新。
