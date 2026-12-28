# ADR-0012：应用 Logo 资源与全局头部简化

- **状态**：已接受（头部 Tab 与窗口动作组整体居中、44 × 44 logo 与 `760 × 536` DIP 布局由 [ADR-0013](0013-compact-main-window-layout.md) 修订：窗口动作居右、Tab 靠品牌区，客户区收紧为 `760 × 400` DIP，logo 缩为 40 × 40 DIP；主窗口整体视觉样式由 [ADR-0014](0014-minimal-main-window-visual.md) 修订为极简风格；主窗口头部品牌 logo 与标题、启动时 logo 解码由 [ADR-0015](0015-strip-main-window-extra-content.md) 移除，logo 仅保留为 exe/窗口/托盘图标资源；客户区宽度由 [ADR-0016](0016-narrow-main-window-and-center-card-content.md) 收窄为 `520 × 320` DIP；客户区高度与双热键布局由 [ADR-0017](0017-compact-row-card-layout.md)、[ADR-0018](0018-main-window-dark-theme-and-dual-hotkey-layout.md) 调整为 `520 × 300` DIP；生成脚本 `tools/generate_icon.py` 已按仓库清理需求移除，提交的 `dimple.ico` 与 `assets/dimple_logo.png` 保留；品牌源文件与图标内容由 [ADR-0073](0073-ferris-app-logo-and-icon-refresh.md) 更换为 Ferris；其中 logo 图像内容由 [ADR-0075](0075-red-ferris-app-logo.md) 更新为红色平面 Ferris）
- **日期**：2026-12-19
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0008](0008-self-drawn-control-and-settings-windows.md)、[ADR-0010](0010-global-tabs-home-hotkey-settings.md)、[ADR-0011](0011-window-actions-in-global-header.md)
- **影响范围**：`assets/dimple_logo.png` 与 `tools/generate_icon.py`；`crates/dimple-app/windows/dimple.ico`；`dimple-render::image_io` 新增 PNG 解码；`dimple-win::app_ui` 全局头部布局与品牌 logo 合成；`dimple-win::window` 窗口类图标；`dimple-app::app` 启动时解码内置 logo；视觉规范 2.0；不改动交互语义、配置格式、热键、截图会话和最终输出

## 背景与问题

1. 全局头部右侧长期显示“截图热键  Alt+D” chip，但首页主操作卡、快捷键页都已展示当前生效热键，头部重复提示占用横向空间，并使 Tab 栏与窗口动作组偏左。
2. 品牌区此前使用几何自绘的蓝色圆角方块与白色取景角作为占位标识，应用可执行文件和托盘图标也沿用旧的占位图标。项目所有者提供了正式 app logo 图片，需要成为唯一的品牌资源来源并应用到窗口头部和应用图标。

## 决定

1. **品牌资源集中管理。** 正式 logo 保存在仓库 `assets/dimple_logo.png`（512 × 512 RGBA、已裁剪透明边距并优化体积）。`tools/generate_icon.py` 从该文件确定性地生成 `crates/dimple-app/windows/dimple.ico`（16/20/24/32/40/48/64/128/256 多尺寸），由既有 `build.rs` 以资源 ID 1 嵌入可执行文件。
2. **应用图标与窗口类共用资源 ID 1。** 托盘继续使用 `LoadIconW` 加载资源 ID 1；主窗口窗口类注册时同样加载资源 ID 1 作为 `hIcon`，资源不可用时回退到系统默认应用图标，不成为启动硬依赖。
3. **主窗口头部显示真实 logo。** 品牌区左侧 44 × 44 DIP（与 48 DIP 头部高度垂直居中）绘制内置 logo，替代原几何占位图标；“Dimple”标题与副标题位置不变。logo 图片在启动时于 UI 线程通过 `dimple-render::decode_png_scaled`（WIC 解码为预乘 BGRA，最大边 384 像素）解码一次并保存在 `App` 中，经 `HeaderSurface.brand_logo` 传入 `dimple-win::app_ui`；渲染时对超采样 DIB 做双线性插值与预乘 alpha 合成。WIC 转换继续留在 `dimple-render::image_io`，UI 模块不直接调用 WIC，`dimple-win` 不反向依赖 `dimple-render`。
4. **移除头部热键 chip，头部组居中。** 删除全局头部右侧的“截图热键” chip 绘制；首页主操作卡与快捷键页继续展示当前生效热键。Tab 栏与“隐藏到托盘”“退出”窗口动作组作为一个整体，在品牌区右侧（`28 + 150` DIP）到右侧 28 DIP 边距之间水平居中。96 DPI 下 Tab 栏约 `252–480 DIP`、隐藏按钮 `490–588 DIP`、退出按钮 `596–658 DIP`，两侧留白相等；DPI 变化按 DIP 等比换算。窗口动作与 Tab 的视觉区分、样式和交互语义不变。

## 理由

- 单一 logo 源文件同时驱动窗口头部、exe/任务栏图标与托盘图标，避免多处资源漂移；生成脚本可重复执行且结果确定。
- 头部去掉重复热键信息后，Tab 与窗口动作组居中排列更均衡，品牌区与操作区之间留白一致。
- 解码一次并缓存预乘位图，绘制时仅在 4 倍超采样 DIB 上合成 44 DIP 小区域，启动后无额外文件 I/O 或网络/外部依赖，保持单 exe 独立运行。
- PNG 解码复用 `dimple-render::image_io` 的 WIC 路径，符合“图像转换只在边界”的架构约束。

## 备选方案

- **在 `dimple-win::app_ui` 内直接解码 PNG。** 不采用：`dimple-win` 不应依赖 `dimple-render`，且在 UI 模块重复 WIC 解码头违反架构中的边界转换规则。
- **运行时从磁盘读取 logo 文件。** 不采用：交付物是单 exe，运行时文件依赖会引入路径和安装布局问题；`include_bytes!` 使资源随可执行文件分发。
- **保留热键 chip 仅调整位置。** 不采用：信息与首页/快捷键页重复，用户明确要求移除。
- **继续使用几何占位图标。** 不采用：正式 logo 已提供，应统一应用标识。

## 影响

- `assets/dimple_logo.png`（新增）、根目录 `dimple_logo.png` 移除；`tools/generate_icon.py` 改为读取 `assets/dimple_logo.png` 并输出多尺寸 `dimple.ico`。
- `dimple-render::image_io`：新增 `decode_png_scaled(bytes, max_dimension)` 与对应单元测试；`dimple-render` 导出该函数。
- `dimple-win::app_ui`：`HeaderSurface` 增加 `brand_logo`；删除几何品牌图标与头部热键 chip；新增预乘 alpha 双线性 logo 合成；头部布局与测试坐标更新；渲染测试增加 logo 像素断言。
- `dimple-win::window`：窗口类注册设置应用图标资源并失败回退。
- `dimple-app`：`StartupError` 增加品牌 logo 解码错误；`App` 在启动时解码并缓存 logo；`App::new` 返回 `Result`。
- 文档：新增本 ADR；更新 ADR-0011 状态说明、视觉规范 2.0 与后续项目；同步架构与实施计划进度描述。
- 性能/内存：常驻一个最大边 384 像素的预乘位图（约 0.6 MB），无新增线程或后台任务。

## 验证方式

- 单元测试：`decode_png_scaled` 尺寸缩放与像素格式；头部布局坐标、DPI 缩放与命中；三页离屏渲染不透明且包含品牌 logo 像素。
- 离屏渲染检查：96 DPI 与 144 DPI 下三页头部显示真实 logo、无热键 chip、Tab 与窗口动作组居中且无裁切重叠。
- 图标检查：生成的 `dimple.ico` 各尺寸帧清晰可辨；release exe 资源包含新图标。
- 本机 UI 验证（真实鼠标/键盘）：主窗口标题栏/任务栏与托盘显示新图标；窗口头部 logo 清晰；Tab 与窗口动作点击、悬停、键盘循环与之前一致。
- 回归：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --release` 全部通过。

## 回滚或迁移

无配置或数据迁移。若需回滚，可恢复旧的自绘品牌图标与头部 chip 布局、旧 `dimple.ico`，并移除 `decode_png_scaled` 及 `HeaderSurface.brand_logo` 传递；截图输出和交互状态机不受影响。
