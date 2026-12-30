# ADR-0043：会话级文本图元位图缓存

- **状态**：已接受
- **日期**：2026-12-24
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[ADR-0022](0022-text-rasterization-matches-native-edit.md)、[ADR-0023](0023-text-bounds-use-measured-extent.md)
- **影响范围**：`dimple-render::annotations`（新增 `TextBitmapCache` 与 `AnnotationTarget::text_bitmaps`）、`dimple-render::overlay`（`OverlayRenderer` 持有缓存并传入绘制目标）、`dimple-render::offscreen`（一次性栅格化传 `None`）、`text_raster::normalize_text` 可见性；架构与实施计划说明；不改变文本的字体、栅格化像素、颜色、位置与命中语义，也不改变复制/保存输出

## 背景与问题

1. 已提交文本图元在遮罩预览中每帧重绘：`draw_text` 每帧都调用 `rasterize_text`，再 `ID2D1DeviceContext::CreateBitmap` 把整张字形位图重新上传，最后 `DrawBitmap`。
2. `text_raster` 的进程级缓存只缓存 GDI 光栅结果（`Arc<TextRaster>`），缓存了像素转换，但**没有缓存 Direct2D 位图**。因此每次重绘、每个文本图元都会新建 D2D 位图、复制一遍像素并产生一次 GPU 表面分配，鼠标移动、麦克风/选框重绘都会重复这项成本，文本越多越明显。
3. 这些位图只在一次截图会话内有效（依赖该会话的 GPU 设备与 D2D 上下文），不适合放进进程级缓存：设备丢失重建、会话结束都必须释放，否则会保留过期设备对象和用户文本像素。

## 决定

1. **每个渲染器一份文本位图缓存**：`OverlayRenderer` 持有 `RefCell<TextBitmapCache>`，通过 `AnnotationTarget::text_bitmaps` 传给共用绘制函数；键为 `(规范化的文本, 字号像素, ARGB 颜色)`，命中直接复用 `ID2D1Bitmap`，不再每帧 `CreateBitmap`。
2. **生命周期与渲染器一致**：缓存随 `OverlayRenderer` 创建与释放；会话结束（`capture`/`gpu` 置空）、设备丢失重建（丢弃并新建渲染器）都会自然清空，无需额外失效调用。贴图编辑会话的遮罩渲染器同样各自持有。
3. **固定预算、超限整体清空**：单条位图超过 4 MiB 不入缓存；缓存条目达到 64 条或合计超过 16 MiB 时整体清空后再写入最新条目。不做 LRU，保持实现与既有 `text_raster` 全局缓存一致的简单策略。
4. **一次性栅格化不缓存**：最终图片栅格化（`rasterize_annotations`）每次调用创建临时上下文、每个文本只画一次，传入 `None` 跳过缓存，避免为一次绘制持有位图。
5. `normalize_text` 从 `text_raster` 私有提升为 crate 内可见，保证缓存键与 GDI 栅格化的文本规范化一致（`\r\n`/`\r` 归一）。

## 理由

- 复用 `ID2D1Bitmap` 才消除真正的重复成本：GDI 光栅结果原本已缓存，但每帧仍要分配 D2D 位图并复制像素。
- 缓存挂在渲染器而非进程级：文本像素包含用户内容，且位图绑定设备；跟随会话释放同时满足空闲内存与隐私边界（[ADR-0022](0022-text-rasterization-matches-native-edit.md) 的“会话结束不保留文本像素”）。
- 预算固定且策略简单，不需要在绘制热路径里维护访问顺序；文本图元通常很小，正常文档远低于预算。
- 键与 `rasterize_text` 使用同一规范化与同一字号/颜色，命中即等价于重新栅格化，预览与最终输出像素保持一致。

## 备选方案

- **把位图放进 `text_raster` 的进程级缓存**：不采用；位图绑定 GPU 设备与 D2D 上下文，跨会话留存会引用已释放设备，也违背空闲不保留文本像素的决定。
- **按 `Document` revision 失效缓存条目**：不采用；文本提交后不可变，删除图元后缓存仍受预算约束，无需跟文档版本联动，额外状态反而容易漏失效。
- **LRU / 按条目淘汰**：不采用；文本条目数量小，整体清空已足够，且避免热路径上的顺序维护。
- **继续每帧 `CreateBitmap`**：不采用；这是当前每帧重复上传的根因，文本越多掉帧越明显。

## 影响

- `dimple-render`：`annotations::AnnotationTarget` 新增 `text_bitmaps: Option<&RefCell<TextBitmapCache>>`；`draw_text` 拆出 `create_text_bitmap`；`OverlayRenderer` 新增 `text_bitmaps` 字段并初始化；`offscreen::rasterize_annotations` 传 `None`；`text_raster::normalize_text` 改为 `pub(crate)`。
- 线程与资源：缓存与位图都在渲染器所属的 UI 线程创建与释放；上限 16 MiB/64 条，超限清空；不新增线程、不改变 GPU 设备生命周期。
- 用户可见行为：文本像素、位置、颜色、选中框、命中区域与复制/保存输出不变；仅减少预览重绘时的位图创建与上传。
- 兼容性：只用既有 Direct2D 接口，不新增依赖或 Win32 API；Windows 10 1809 与 Windows 11 行为一致。
- 测试：新增缓存准入策略的纯函数单测（预算内写入、单条超限跳过、条目/字节超限清空）；既有文本栅格与坐标测试保持通过。

## 验证方式

- 单元测试：`text_bitmap_admission` 覆盖预算内、单条超限、条目上限与字节上限边界；`dimple-render` 既有文本栅格、度量与坐标平移测试继续通过。
- 本机桌面：含多个文本图元的选区反复移动/缩放时预览不掉帧、无闪烁；撤销/删除文本后继续正常绘制；设备丢失重建后文本仍正确显示（缓存清空后重新创建位图）；复制与保存结果与预览一致。
- 回归：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建通过；空闲内存不新增常驻（会话结束释放渲染器即释放缓存）。

## 回滚或迁移

无配置或数据迁移。若需回滚，删除 `TextBitmapCache` 与 `AnnotationTarget::text_bitmaps`，让 `draw_text` 恢复每帧 `CreateBitmap`；渲染输出不变，仅恢复原有的重复上传成本。
