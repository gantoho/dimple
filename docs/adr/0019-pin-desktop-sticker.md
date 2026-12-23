# ADR-0019：桌面贴图（Pin）实现

- **状态**：已接受
- **日期**：2026-12-19
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0004](0004-toolbar-visual-interaction-redesign.md)、[ADR-0018](0018-main-window-dark-theme-and-dual-hotkey-layout.md)
- **影响范围**：`dimple-win::pin`（新增）、`dimple-win::clipboard::read_image`、`dimple-render::image_io`（README/文档记录其已存在的 DIB 解码与缩放能力）、`dimple-app::app` 的 `PinState`/入口/菜单/Effect/后台任务；`dimple-win::window`、`layered`、`tray`、`hotkey`、`single_instance` 的贴图事件与命令路由；视觉规范、架构与实施计划；不改动截图会话语义、配置 schema 版本或 v1 范围

## 背景与问题

交互规范第 5 节与架构设计 6.3 已定义 v1 贴图语义：截图结果或剪贴板图片贴到桌面、置顶、不出现在任务栏/Alt-Tab、拖动、右键菜单、`Ctrl`+滚轮缩放、复制/另存为、多贴图与显示器变化回落。此前只有 `WindowKind::Pin` 与分层窗口提交基础，缺少实际贴图窗口管理、源图缩放/阴影帧生成、剪贴板图片解码、右键菜单、热键/托盘/命令行入口与 UI 通知。项目所有者要求继续完善功能并支持贴图。

## 决定

1. **UI 线程持有 `PinManager` 状态。** `App` 维护 `pins: Vec<PinState>` 与自增 `id`。每个 `PinState` 保存：贴图窗口（所有权随状态释放）、`WindowHandle`、`Arc<Bitmap>` 源图、`zoom_percent`、显示尺寸、图像左上角屏幕物理像素坐标、当前 DPI、阴影 padding 与拖动起点快照。创建前按源图 `Arc` 指针或 `Bitmap` 尺寸/像素内容查重，同一图片同时只保留一个贴图，重复创建返回已有 `id` 并提示“该图片已在贴图中。”；关闭后可再次贴出。贴图只由 UI 线程创建、移动、缩放、复制/保存调度与关闭；抓屏/编码在 worker 中进行，结果通过 `MSG_PIN_*` 应用消息回到 UI 线程。
2. **贴图窗口为逐像素 alpha 分层窗口。** 复用 `WindowKind::Pin`（`WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`），不出现在任务栏和 Alt-Tab；窗口无标题栏/边框，使用 `UpdateLayeredWindow` 提交预乘 BGRA 帧，创建后 `show_inactive` 不抢焦点。窗口不持有 D3D 交换链或长期 GPU 资源，v1 不使用 DirectComposition。
3. **贴图帧由源图缩放 + CPU 阴影合成。** `dimple-win::pin::render_pin_frame(scaled, shadow_px)` 生成预乘 BGRA 帧：缩放后的图像原样复制到帧内 `(padding, padding)`，四周填充黑色阴影，按到图像边的欧氏距离平方衰减，近边最大 alpha 约 `0.38`；缩放 frame 使用 `dimple-render::image_io::scale_bitmap`（WIC HighQualityCubic 输出预乘 BGRA），同尺寸时直接 `clone` 源图。此路径不修改源图内容。圆角、旋转、透明度控制不在 v1 范围内。
4. **位置与几何语义。** `PinState.position` 语义为图像左上角屏幕物理像素，窗口/帧外框左上角为 `position - shadow_padding`，尺寸为显示尺寸加两倍 padding。阴影 padding 为 `scale_dip(12, dpi).max(2)` 物理像素（96 DPI 为 12 px，144 DPI 为 18 px）。缩放后的显示尺寸按 `(source_dim * zoom + 50) / 100` 取整且最小 1 像素；单边超过 `16384` 像素或总像素超过 `40_000_000` 时拒绝该缩放并提示错误。100% 始终表示 1 图像像素 = 1 屏幕物理像素，跨 DPI 移动不重采样源图。
5. **缩放与背景。** 缩放范围 `10%–800%`，默认 `100%`；`Ctrl`+滚轮每 120 delta 调整 10 个百分点，仅在指针位于该贴图窗口且该窗口是前台窗口时生效；`delta` 不足一格的滚轮事件忽略。缩放时从源图重新缩放、重渲染帧并 `UpdateLayeredWindow`，随后把图像矩形限制到最近的可见工作区。`reset zoom` 等同设置 100%。
6. **拖动与窗口事件。** 左键按下记录光标与图像位置起点并激活/聚焦贴图窗口；鼠标移动只以光标位移更新 `position` 并 `SetWindowPos` 移动窗口，不重新缩放或重渲染源图；松开清除拖动状态。左键双击关闭该贴图；关闭请求（包括 `WM_SYSKEYDOWN` 的 `Alt+F4` 与 `WM_CLOSE`）同样只关闭该贴图而不退出应用。窗口类启用 `CS_DBLCLKS`，贴图窗口收到 `WM_LBUTTONDBLCLK` 时产生双击事件；其他窗口收到该消息时按普通 `WM_LBUTTONDOWN` 处理以保持既有交互不变。`DisplayChanged`（`WM_DISPLAYCHANGE`）重算所有贴图的 padding 与位置；`DpiChanged`（`WM_DPICHANGED`，仅贴图窗口返回处理）只更新该贴图。
7. **显示器回落。** `nearest_pin_work_area` 计算图像矩形到每台显示器工作区的 `i64` 平方距离并选择最近工作区；`clamp_pin_position` 把图像左上角限制在该工作区内（显示尺寸大于工作区时贴在工作区左上）。创建剪贴板贴图时以光标所在显示器（无光标回退主显示器/第一台）为目标，位置为光标加 `12 DIP` 偏移后 clamp；截图贴图不做自动 clamp，保持选区原位。
8. **右键菜单与模态边界。** `dimple-win::pin::show_pin_menu(owner, allow_reset)` 在 UI 线程创建并 `TrackPopupMenuEx` 原生菜单：`复制`、`另存为…`、`重置为 100% 缩放`（当前 100% 时 `MF_GRAYED`）、分隔线、`关闭`（ID 201–204）。菜单由 `Effect::PinMenu` 在释放 `App` 可变借用后执行，返回选择后再分派到复制、另存对话框、重置缩放或关闭；菜单取消不改变任何状态，并尽力恢复之前的非贴图前台窗口。
9. **复制与另存为使用源图原分辨率。** 复制在 worker 中从 `Arc<Bitmap>` 生成 `CF_DIBV5` 与注册 `PNG`（不含阴影/缩放），UI 线程在开始任务时记录剪贴板序号，完成时若序号变化则放弃发布并提示用户重试，否则一次性发布并显示状态。另存为经 UI 线程系统保存对话框（默认上次目录或图片文件夹、`Dimple_<时间戳>.png`、仅 PNG）后由 worker 编码写入目标目录临时文件并原子替换，失败清理临时文件。每类任务同一时间最多一个待完成（复制与另存为各自独立）；错误通过 `pin_operation_failed` 记录日志、托盘通知与主窗口状态提示。
10. **剪贴板图片读取与解码。** `dimple-win::clipboard::read_image(window)` 在 UI 线程按顺序读取：注册的 `PNG` 格式优先，其次 `CF_DIBV5`，最后 `CF_DIB`；返回 `ClipboardImageData::{Png, Dib}` 的字节副本，不持有剪贴板句柄。worker 初始化 STA COM 后解码：PNG 用 `decode_png_scaled(&bytes, 0)`，DIB 用 `decode_dib(&bytes)`（支持 24/32 位 `BI_RGB`、`BI_BITFIELDS`、V4/V5 头部 alpha，并预乘 alpha）。剪贴板没有图片时托盘通知“剪贴板中没有图片。”，不创建空窗口。
11. **入口统一走同一路径。**
    - 截图：编辑态 `Ctrl+T` 或工具栏“贴图”按钮（17 个按钮，主行宽 708 DIP，192 DPI 为 1416；插在“复制”之后、`72 DIP` 宽、带文字、primary 样式），最终图片以 100% 对齐选区左上角创建贴图，成功后结束截图会话；失败保留选区并提示可用 `Ctrl+T` 重试。
    - 热键/托盘/CLI：空闲状态下全局贴图热键（默认 `Alt+P`，注册 ID 2）、托盘菜单“将剪贴板图片贴图”（显示已配置热键）与 `--pin-clipboard`（转发命令 `COMMAND_PIN_CLIPBOARD`）均调用剪贴板贴图；截图编辑态下同一全局贴图热键改为提交当前选区（等同 `Ctrl+T`），不读取剪贴板，并在创建贴图后复用贴图复制任务把最终图片写入剪贴板，便于贴图关闭后继续按贴图热键从剪贴板贴出同一图片（不覆盖准备期间被其他程序改写的内容）。`Ctrl+T` 与工具栏“贴图”不自动写入剪贴板。托盘提示在配置了贴图热键时附加“，{hotkey} 贴图”。
    - 截图取景/尚未选区、编辑手势或复制/保存准备进行中、保存/热键录制等模态状态或退出中，贴图热键按上述规则忽略；截图热键与剪贴板贴图命令始终不能中断或并行于截图会话。
    - 托盘“退出”与主窗口“退出”清空待完成的贴图任务、关闭全部贴图并注销两项热键；关闭最后一个贴图不退出应用。
12. **资源释放。** 关闭贴图即从 `pins` 移除并 `Drop` 窗口，同时释放该贴图的缩放/帧位图与 `source`（无其他引用时）。退出时释放全部贴图和待完成接收端；空闲不保留贴图缓存或 GPU 设备。创建失败不保留半初始化窗口状态。

## 理由

- CPU 阴影合成 + `UpdateLayeredWindow` 与现有 `WindowKind::Pin`/`layered.rs` 路径一致，不把 Direct2D 交换链生命周期引入一个可多开的轻量窗口，符合“无会话释放 GPU 资源”的约束。
- 源图保留为不可变 `Arc<Bitmap>`，缩放/显示帧与源图分离，保证复制/另存与缩放显示一致，且关闭贴图即可释放全部像素内存。
- 复用已有裁剪式后台任务模型（UI 线程碰剪贴板/菜单/对话框，worker 做 COM 编解码）避免阻塞 UI 和重入系统模态循环。
- 所有入口（截图、热键、托盘、CLI）共用剪贴板读取与 Pin 创建逻辑，减少行为分叉；复制/另存复用截图保存的临时文件与序列号保护策略。
- 仍只使用最低 Windows 10 1809 可用的 API：分层窗口、`TrackPopupMenuEx`、剪贴板格式、WIC 解码均在基线内。

## 备选方案

- **用 DirectComposition 或 Direct2D swapchain 渲染贴图窗口。** 不采用：每个贴图将持有 GPU 表面与设备生命周期，缩放/移动时需处理设备丢失，且 `UpdateLayeredWindow` 足以承载静态图像与柔和阴影。
- **在创建贴图时就用 CPU 给源图加阴影并作为唯一位图保存。** 不采用：复制/另存会带入阴影，跨 DPI 调整 padding 也需要重新生成；保留独立源图更符合“输出不含窗口装饰”。
- **贴图窗口显示缩放后的位图并把它当作源图继续缩放。** 不采用：多次缩放会累积重采样误差，违反“100% 与源图像素 1:1”和“缩放不修改源图”。
- **贴图只支持 DIB 或只支持 PNG 读取。** 不采用：不同应用复制图片的格式不一；PNG 保留 alpha，DIBV5/DIB 覆盖传统消费方，三者顺序兼容常见剪贴板内容。
- **为贴图使用独立进程或线程窗口。** 不采用：违反单进程与 UI 线程拥有窗口/剪贴板的架构约束。
- **在 `TrackPopupMenuEx` 调用点直接操作 `App`。** 不采用：菜单是 Win32 模态循环，必须通过 Effect 返回后执行。

## 影响

- `dimple-win::pin`（新增，导出 `PinMenuChoice`、`show_pin_menu`、`render_pin_frame`）：原生右键菜单和阴影帧渲染，附单元测试（像素保留、阴影 alpha、零 padding 复制）。
- `dimple-win::clipboard`：新增 `ClipboardImageData`、`read_image`、格式字节读取与释放路径；`publish_image` 继续同时写 `CF_DIBV5` 与 `PNG`。
- `dimple-win::hotkey`：新增 `DEFAULT_PIN_HOTKEY = "Alt+P"`，应用注册 ID 2；`dimple-win::tray` 菜单增加“将剪贴板图片贴图”及热键显示；`dimple-win::single_instance` 增加 `COMMAND_PIN_CLIPBOARD`；`window.rs` 路由托盘/滚轮/右键/`Alt+F4`/显示变化/DPI 变化事件。
- `dimple-app::app`：新增 `PinState`、`PinDrag`、`PinCopyState`、`PendingPinSave`、`Effect::{PinMenu, PinSaveDialog}`、三个应用消息；贴图创建/移动/缩放/回退/复制/保存/关闭、`pin_capture`/`try_pin_from_clipboard`、辅助函数 `pin_display_dimensions`/`pin_auto_fit_zoom`/`pin_frame_bounds`/`clamp_pin_position`/`pin_monitor_at`/`nearest_pin_work_area`/`pin_shadow_padding` 与单元测试；工具栏增加 Pin 按钮及布局/命中测试。
- 配置：`hotkeys.pin_clipboard` 正式生效（见 ADR-0018）；schema 版本不变。
- 文档：新增本 ADR；同步架构 6.3/6.4/6.5、视觉规范工具栏与贴图视觉、交互规范快捷键页、实施计划 M4 进度、README 操作说明与兼容性规范（剪贴板图片读取与事件）。
- 性能/内存：每个贴图常驻一份源图与一份显示帧（显示帧含阴影边距），100% 时显示帧为源图的阴影扩展副本；关闭即释放。缩放与阴影原在 UI 线程同步执行（大图时由尺寸上限约束，最大 40M 像素），已按 [ADR-0042](0042-async-pin-zoom-rendering.md) 改为在既有有界 CPU 工作池渲染并由 UI 线程应用结果；剪贴板解码、复制编码、PNG 保存编码同样在 worker 执行。

## 验证方式

- 单元测试：`render_pin_frame` 图像像素原样保留、阴影 alpha 衰减与零 padding；`clipboard::read_image`/`dibv5_bytes` 与 `image_io::decode_dib` 的 24 位、32 位 bitfields/alpha 与 PNG 往返/缩放；`pin_display_dimensions` 取整、上下限与超大尺寸拒绝；`pin_auto_fit_zoom`；`clamp_pin_position`、`pin_frame_bounds`、`pin_shadow_padding`、`nearest_pin_work_area`/`pin_monitor_at`；托盘提示包含可选贴图热键；工具栏 17 按钮布局与 Pin 按钮状态。
- 本机 UI 验证：`Alt+D` 框选后 `Ctrl+T`/工具栏贴图/按全局贴图热键，确认均以 100% 对齐选区、不含工具栏/选区框并结束会话，且未选区或手势进行中按贴图热键不生效；编辑态按全局贴图热键后关闭贴图，再按同一热键可从剪贴板再次贴出相同图片（`Ctrl+T`/工具栏贴图不写剪贴板），贴图未关闭时重复按热键不产生第二个相同贴图并提示；空闲时 `Alt+P` 贴剪贴板中的透明 PNG、DIBV5 与 DIB 图片；拖动、左键双击关闭、右键菜单四项、`Ctrl`+滚轮 10%–800% 与 100% 重置、非前台滚轮不缩放、`Alt+F4` 只关闭当前贴图；多贴图独立移动/关闭；跨 DPI 移动与显示器分辨率变化后贴图仍在可见工作区；复制后粘贴到记事本/浏览器与源图一致且无阴影；另存为 PNG 与源图一致；空剪贴板、损坏图片、保存失败提示；退出关闭全部贴图并注销两项热键。
- 单元测试补充：贴图热键动作映射覆盖空闲（剪贴板贴图）、编辑态（贴当前选区并复制到剪贴板）、选择中/手势进行中/复制/保存（忽略）；同一图片源查重匹配相同尺寸/像素内容并拒绝不同像素；贴图窗口 `WM_LBUTTONDBLCLK` 产生双击事件关闭当前贴图，其他窗口双击仍按普通按下处理。
- 回归：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、桌面 `cargo test -p dimple-win -- --ignored`、`cargo build --release` 全部通过。

## 回滚或迁移

无配置迁移；若需停用贴图，可隐藏快捷键页贴图热键字段与托盘/热键/CLI 入口并停止创建贴图，保留 `hotkeys.pin_clipboard` 字段以兼容已保存配置；关闭现有贴图窗口与释放源图的逻辑可独立保留。如需回退阴影/分层实现，可改为直接提交源图帧但需保持“复制/另存为不含阴影、100% 为源图像素 1:1”的语义。
