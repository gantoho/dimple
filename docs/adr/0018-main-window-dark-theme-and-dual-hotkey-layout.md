# ADR-0018：主窗口跟随系统暗黑主题、双热键布局与 300 DIP 客户区

- **状态**：已接受
- **日期**：2026-12-19
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0008](0008-self-drawn-control-and-settings-windows.md)、[ADR-0012](0012-app-logo-resource-and-header-cleanup.md)、[ADR-0017](0017-compact-row-card-layout.md)
- **影响范围**：`dimple-win::theme`、`dimple-win::window`、`dimple-win::app_ui` 的调色板/布局/渲染与测试；`dimple-app::app` 的主题初始化、`WM_SETTINGCHANGE` 刷新、快捷键页双热键草稿与保存事务；`crates/dimple-app/src/config.rs` 中 `hotkeys.pin_clipboard` 的启用；视觉规范、架构与实施计划；不改动截图会话、标注模型和最终输出格式

## 背景与问题

1. 主窗口三页长期只有浅色配色，在系统使用深色模式时与原生标题栏、系统对话框和任务栏观感割裂。项目所有者要求支持暗黑主题。
2. 贴图能力接入后，贴图全局热键（默认 `Alt+P`，允许为空）成为可配置项；交互规范已把该字段归入快捷键页，但此前因贴图未接入而隐藏。
3. 快捷键页需要同时显示“截图热键”和“贴图热键”两行键帽字段。ADR-0017 将固定客户区收紧为 `520 × 280` DIP，单行热键卡片只占 66 DIP，无法在保持左右行式布局、状态区与底部按钮间距的前提下容纳两行，需要增加高度。

## 决定

1. **跟随系统应用主题，不新增应用内开关。** `dimple-win::theme` 读取 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` 的 `AppsUseLightTheme` DWORD：`0` 为 `Theme::Dark`，`1`、缺失或读取失败为 `Theme::Light`。启动时由 `App` 取得初始主题，不写入配置。
2. **主窗口标题栏按能力设置深色。** `theme::apply_title_bar_theme` 对主窗口调用 `DwmSetWindowAttribute`，依次尝试属性 `20`（Windows 10 2004+/Windows 11 的 `DWMWA_USE_IMMERSIVE_DARK_MODE`）与 `19`（早期 Windows 10）；任一成功即返回，全部失败则忽略，保留系统标题栏外观。该调用是视觉增强，不是启动、截图或贴图的前置条件。
3. **环境主题变化实时刷新。** `window.rs` 继续把 `WM_SETTINGCHANGE` 路由为 `WindowEventKind::SettingChanged`；`App::on_main_event` 收到后重新读取系统主题，仅在主题变化时更新 `self.theme`、重新应用标题栏主题并重绘主窗口。切换期间不重置当前页面、草稿、录制状态或焦点。
4. **主窗口三页与头部共用一套明/暗调色板。** `dimple-win::app_ui` 的 `Palette` 提供 `LIGHT`（保持现有浅色规范不变）与 `DARK` 两套颜色；`render_main_window`、`render_hotkey_window`、`render_settings_window` 入口按 `surface.theme` 设置当前调色板，所有背景、卡片、边框、文字、Tab/按钮/选项行/键帽悬停与按下、复选框、警告/危险色和焦点外圈统一取自调色板。暗色仍使用同一强调色 `#2F7CF6`，不改变任何布局、命中区域、字体尺寸与状态反馈逻辑。暗色取值见[视觉规范](../VISUAL_SPEC.md) 1.1 节。
5. **快捷键页改为双热键字段。** 热键卡片内纵向排列两行左右式布局：第一行标题“截图热键”、第二行标题“贴图热键”，每行右侧各一个键帽字段（`200 × 44` DIP，96 DPI 下 `280–480` DIP，行高 44 DIP，行间距 4 DIP，卡片上下内边距 4 DIP）。两个字段共享键帽状态视觉（当前/待保存/录制）与 `Tab` 焦点顺序；贴图热键为空时显示“未设置”。
6. **贴图热键配置与录制语义。** `config.hotkeys.pin_clipboard` 默认 `"Alt+P"`，可为 `null`；启动时分别注册截图热键与贴图热键（ID 1/2），单项失败不阻止另一项、托盘和设置。录制任一热键时暂停全部已注册热键，结束、取消、失去激活、切换 Tab 或隐藏到托盘时恢复；录制贴图热键时按 `Backspace`/`Delete` 清空草稿并结束录制，按 `Esc` 取消录制；截图热键不可清空；两项草稿相同则在保存前拒绝。保存时先校验再依次更新两项注册，任一步失败回滚到保存前的注册与生效值。托盘提示与菜单按是否配置贴图热键显示对应热键。
7. **固定客户区高度调整为 300 DIP。** 主窗口客户区由 `520 × 280` DIP 调整为 `520 × 300` DIP（修订 ADR-0017 第 3 条）。头部保持不变；快捷键页热键卡片 `74–174` DIP（高 100），第一行 `78–122` DIP、第二行 `126–170` DIP，状态区 `186–238` DIP，底部按钮 `250–284` DIP（距底部 16 DIP）；首页主操作卡仍为 `74–128` DIP、状态行 `140–166` DIP；设置页选项卡片仍为 `74–158` DIP、状态区 `170–222` DIP，底部按钮随窗口高度变为 `250–284` DIP。所有坐标按 DPI 等比缩放。
8. **测试与渲染覆盖。** 布局测试更新为 300 DIP（144 DPI 下 `780 × 450` 像素）；快捷键页布局与命中测试覆盖两个键帽字段与两个标题；三页离屏渲染尺寸断言为 `520 × 300`；增加暗色主题渲染测试，断言背景/卡片改用暗色、强调色按下/激活态仍正确；`theme` 单元测试覆盖注册表值到主题的映射。

## 理由

- 直接读取系统应用模式并监听 `WM_SETTINGCHANGE` 与 Windows 设置应用保持一致，不引入配置项、设置界面开关或额外的主题状态机。
- 自绘客户区继续使用 GDI 超采样路径，暗色只需替换调色板常量，不增加依赖、GPU 资源或线程，也不改变命中与交互逻辑。
- DWM 标题栏属性调用失败在最低支持的 Windows 10 1809 上只会保留系统标题栏，不会阻塞启动或功能；符合兼容性规范“能力探测优先于版本判断”。
- 双热键字段复用同一键帽控件与现有保存事务，避免两套设置入口；`520 × 300` DIP 只增加 20 DIP，即可让卡片保持紧凑左右行式而不挤压状态区与按钮点击区域。

## 备选方案

- **在设置页增加“外观：浅色/深色/跟随系统”选项。** 不采用：用户需求是与系统一致的暗黑主题；增加开关需要配置迁移、保存事务和更多视觉状态，v1 不需要。
- **用 `DwmSetWindowAttribute` 版本判断决定属性 ID。** 不采用：属性 ID 随 Windows 10 更新变化，按返回值探测并回退更稳健，也不散落版本判断。
- **自绘标题栏以完全控制深色外观。** 不采用：需要自行实现拖动、关闭/最小化、系统菜单、DPI 与任务栏行为，复杂度和回归风险高（同 ADR-0008）。
- **把贴图热键放到单独卡片或设置页。** 不采用：两项都是全局热键，同页同卡片的两行布局最直接，也符合交互规范“剪贴贴图热键归入快捷键页”。
- **保持 280 DIP 并压缩键帽或状态区。** 不采用：键帽需要两行文字与稳定点击区域，状态区需要容纳多行错误提示；压缩会降低可用性。

## 影响

- `dimple-win::theme`（新增模块，并加入 `lib.rs` 导出）：`Theme`、`system_theme()`、`theme_from_light_value()`、`apply_title_bar_theme()` 及单元测试。
- `dimple-win::window`：`WindowEventKind::SettingChanged` 事件继续由 `WM_SETTINGCHANGE` 产生；无需新增 API 分组。
- `dimple-win::app_ui`：`MAIN_CLIENT_HEIGHT_DIP`/`SETTINGS_CLIENT_HEIGHT_DIP` 改为 300；`Palette` 增加 `DARK`；三套 surface 增加 `theme: Theme`；`HotkeyLayout` 与 `HotkeyWindowSurface` 增加贴图热键字段与标题矩形；快捷键页渲染改为双行；相关布局/渲染测试更新。
- `dimple-app::app`：保存初始主题并在设置变化时刷新；处理 `HOTKEY_PIN` 热键；快捷键页草稿、录制目标、双热键暂停/恢复、保存校验与回滚、托盘提示文案；默认配置启用 `hotkeys.pin_clipboard = "Alt+P"`；旧配置无该字段时经 `serde(default)` 得到默认值，显式 `null` 表示未设置。
- 文档：新增本 ADR；ADR-0017 的 280 DIP 与单行热键卡片由本 ADR 修订；同步视觉规范、交互规范 7.1/7.2、架构设计与实施计划。
- 性能/内存：主窗口超采样临时缓冲从 `520 × 280 × 4 倍 × 4 字节` 增至 `520 × 300 × 4 倍 × 4 字节`（仍小于 10 MB）；无新增常驻位图、线程或 GPU 资源。

## 验证方式

- 单元测试：`theme_from_light_value` 映射；96/144 DPI 下 300 DIP 客户区及三页控件坐标/命中；快捷键页双键帽字段布局与标题；三页离屏渲染尺寸与不透明；暗色渲染背景/卡片/强调色断言。
- 本机 UI 验证：在 Windows“设置 → 个性化 → 颜色”切换浅/深色后主窗口即时刷新（含标题栏在支持的系统上变深）；录制/保存/清空贴图热键与冲突回滚；窗口隐藏/恢复与页面草稿保持。
- 回归：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、桌面 `--ignored` 测试、`cargo build --release` 全部通过。

## 回滚或迁移

无配置迁移：`hotkeys.pin_clipboard` 字段在 ADR 前已按 `Option<String>` 与默认 `Alt+P` 存在，读取旧配置保持兼容。若需回滚主题，可移除 `theme` 模块调用并固定使用 `Palette::LIGHT`；若需回滚布局，恢复单热键卡片与 280 DIP 高度，并隐藏贴图热键字段（但需同步评估贴图热键配置与托盘菜单显示）。
