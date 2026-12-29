# ADR-0077：首页最近复制展示真实文字摘要与图片缩略图

- **状态**：已接受
- **日期**：2026-12-29
- **决策者**：用户要求“首页的最近复制栏，要显示出来具体内容，而不能只显示提示信息”；编码代理实施
- **关联文档**：[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[架构设计](../ARCHITECTURE.md)、[ADR-0067](0067-home-quick-actions-and-recent-copies.md)、[ADR-0069](0069-history-persistence-active-monitor-and-edit-writeback.md)、[ADR-0070](0070-history-retention-and-lazy-payloads.md)
- **影响范围**：首页最近复制视图模型/行绘制、`dimple-app` 首页图片缩略图解码缓存与刷新；不改变主窗口 `400 × 580` DIP 尺寸、行布局、点击命中、Tab 顺序、历史存储/淘汰规则或配置格式

## 背景与问题

ADR-0067 为避免首页成为第二套历史界面、控制解码开销，决定最近复制条目只显示类型元数据（`文字 · N 字` / `图片 · W × H`），不显示文字正文或图片缩略图。用户现在明确要求首页最近复制栏“显示出来具体内容，而不能只显示提示信息”。因此需要让首页直接呈现真实文字摘要和图片缩略图，同时保持轻量：不加载完整文字载荷，不在 UI 线程解码图片，不新增持久化或改变历史语义。

## 决定

1. **首页最近复制载入真实内容视图（最多 3 条）。**
   - `RecentCopyView` 增加 `subtitle: String` 与 `thumbnail: Option<Arc<Bitmap>>`，不再是仅类型的视图。
   - 文字条目：主标题直接从已常驻的 `HistoryText::summary()`（单行、空白折叠、最多 120 字符，不加载完整 `TextPayload`）取得；空摘要显示“（空白文字）”；副标题保留类型与元数据 `文字 · N 字 · M 行`，固定条目前加 `已固定 · `。行内单行、尾部省略，不换行、不提供复制/编辑按钮。
   - 图片条目：主标题保持 `图片 · W × H`，副标题显示 `PNG · 大小`（固定条目前加 `已固定 · `）；左侧 `30 × 30` DIP 图标块替换为真实图片缩略图，保持比例居中（不拉伸）。缩略图未就绪或解码失败时回退到原蓝色截图图标块，仍可看到标题/尺寸元数据，不遗留空白或破图。
   - 文字条目仍用琥珀色剪贴板图标块；行高、标题/副标题字体、布局和整行命中区域不变。最近条目仍只作为鼠标快捷入口，点击打开既有复制历史面板并选中该条；不新增 Tab 焦点、按钮、持久化或配置。

2. **首页专用的小型缩略图缓存与后台解码。**
   - `HistoryUiState` 新增 `home_thumbnails: Vec<HomeRecentThumbnailEntry>`（键为 `ImageFingerprint`，状态 `Loading/Ready(Arc<Bitmap>)/Failed`）与 `pending_home_thumbnails`。专用缓存独立于历史面板的 `thumbnails`，隐藏历史面板时不清空首页已解码预览；最多保留当前最近 3 个图片条目的键，按指纹去重并复用已就绪位图。
   - `paint_main_window`（改为 `&mut self`）在 Home 页触发 `sync_home_recent_thumbnails()`：只取历史队列前 3 条图片，清理不再属于当前最近 3 条的 entry/pending 并取消陈旧任务；缺少的图片以历史原始 PNG 字节提交给既有固定 CPU 工作池 `jobs::spawn_cpu`，`decode_png_scaled` 最大边限制为 `256` 物理像素（只用于首页小缩略图，不改变历史面板自己的 1024 上限）。不新增线程、消息或 crate 依赖。
   - 完成后复用既有带随机 token 的 `MSG_HISTORY_THUMBNAIL_READY` 唤醒；`on_history_thumbnail_ready` 分别收敛历史面板与首页两组 pending。只有仍属于当前最近 3 条且对应缓存 entry 仍存在的结果才写入 `Ready(Arc<Bitmap>)` 或 `Failed`，陈旧/已淘汰结果丢弃；缓存有变化时 `invalidate_main()` 重绘首页。图片仍可在于 UI 线程之外解码，首页绘制线程只做小图 GDI 合成。
   - 退出/关闭时 `cancel_home_recent_thumbnails()` 取消 pending 并清空首页缓存（纳入 `cancel_all_background_jobs`）。记录、删除、清空、编辑后主窗口会重绘，下一次 Home 绘制自动同步最近 3 条。

3. **绘制与回归测试。**
   - 新增 `draw_recent_copy_row`：保留既有行高亮/焦点、图标块和双行文字布局；图片有无缩略图分别绘制真实预览或类型图标，缩略图绘制使用现有 `draw_scaled_bitmap_ss` 的等比适配，不引入图片裁剪/拉伸。`draw_list_row` 继续服务设置页等行。
   - `dimple-win app_ui::tests::renders_home_quick_actions_and_up_to_three_recent_copies` 更新为提供真实文字标题/元数据与带绿色缩略图的图片视图，并断言图片行左侧图标块区域显示绿色缩略图；`dimple-app app::tests::home_recent_views_show_text_summary_and_thumbnail_for_newest_three_entries` 验证文字标题为实际摘要、副标题元数据正确、空缩略图回退及 Ready 缩略图暴露。
   - 文档同步交互规范首页条款、视觉规范 §2.1、架构首页现状、ADR-0067 状态、README、手动测试、追踪矩阵和 `docs/releases/UNRELEASED.md`。按“已发布版本说明不可变”规则，不写入已冻结的 v0.1.10 发布说明。

## 备选方案

- **保持元数据-only（ADR-0067 原方案）。** 不采用：用户明确要求看到具体内容。
- **文字加载完整 TextPayload 并在首页多行显示。** 不采用：增加读取/内存曝光，且 48 DIP 行高只能容纳有限文本；使用历史索引中已有的单行 `summary` 已能显示真实内容，点击后仍进入完整历史。
- **同步在绘制线程解码图片。** 不采用：大图 PNG 解码会阻塞主窗口消息循环；复用固定 CPU 工作池并限制 256 px，避免影响绘制帧率。
- **直接复用历史面板的大缩略图缓存。** 不采用：历史面板隐藏时会取消任务并清空缓存（解码上限 1024），首页在其隐藏时常驻；独立的小缓存（最多 3 条）生命周期更清晰、内存更小，也避免历史面板滚动范围左右首页内容。
- **把首页行扩大到多行/整张缩略图列表，或新增复制按钮。** 不采用：破坏固定 `400 × 580` 布局和既有快捷入口语义；用户只要求显示具体内容。

## 影响

- 代码：`dimple-win::app_ui::RecentCopyView` 增加副标题/缩略图字段；新增 `rows::draw_recent_copy_row`；`app_ui/history.rs` 的 `draw_scaled_bitmap_ss` 提升为 `pub(super)` 供首页行复用。`dimple-app` 新增首页缩略图状态、同步/取消方法、`on_history_thumbnail_ready` 双缓存处理与 `paint_main_window(&mut self)`。不改变 `CopyHistory`、历史持久化/保留/淘汰、主窗口布局尺寸、命中测试或动作语义。
- 资源：最多 3 个首页图片缩略图（解码最大边 256 px）+ 最多 2 个独立 pending 任务/活跃工作池受控；典型占用远小于历史面板大缩略图缓存。所有任务在退出时取消，陈旧结果按当前最近 3 条过滤。
- 隐私/交互：首页现在可直接显示最近文字片段和图片内容；不新增复制/编辑入口，点击仍打开完整历史。关闭 `record_copy_history` 后首页随历史为空而清空。
- 文档：新增本 ADR；更新 ADR-0067、交互/视觉、README、架构、手动测试与追踪矩阵；未发布说明写入 `UNRELEASED.md`。

## 回滚

回退可移除首页专用缩略图缓存/同步/解码，把 `RecentCopyView` 恢复为仅 kind/title 并让首页重新显示类型元数据；不改变历史存储、热键、持久化或配置，无需数据迁移。
