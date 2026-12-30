# ADR-0082：关于弹窗使用 GPUI 实现及框架/资源边界

- **状态**：已接受
- **日期**：2026-12-31
- **决策者**：用户先要求以新的自绘弹窗实现“关于”界面并允许尝试最新 GPUI，随后要求像 Windows 原生弹窗一样弹出，最终明确要求**必须使用 GPUI 技术实现**；实现由编码代理完成
- **相关文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0008](0008-self-drawn-control-and-settings-windows.md)、[ADR-0026](0026-frameless-bottom-right-main-window.md)、[ADR-0048](0048-native-reminders-immediate-settings-and-continuous-loupe.md)、[ADR-0081](0081-tray-popup-main-interface.md)
- **影响范围**：`dimple-app` 新增 `gpui 0.3.0` 与 `gpui_platform_windows 0.3.0`（`d3d11`）依赖；`features::about` 改为 GPUI 视图与 GPUI 原生 `WindowKind::Dialog`；`dimple-win` 不再包含自绘 About 窗口或 `app_ui::about`；`build.rs` 将 Dimple 资源清单链接到所有测试/二进制目标；发布体积、运行内存、线程和 Rust MSRV 预算按本 ADR 修订；交互/视觉/兼容性文档同步

## 背景与问题

Dimple 已有首页 / 快捷键 / 设置三页和托盘弹出主界面，但没有集中展示应用身份、用途和当前版本的“关于”界面。用户先要求以新的自绘弹窗提供该界面并允许尝试最新 GPUI，随后要求它像 Windows 原生弹窗一样独立弹出，最终明确要求**必须使用 GPUI 技术实现**。

此前仓库架构（D2/D3）未经 ADR 不引入通用 Rust GUI 框架或异步运行时，并设置 Release exe ≤ 5 MiB、空闲内存 ≤ 25 MiB 预算。GPUI 0.3.0 是 Zed 的 GPU 加速 UI 框架，自带窗口后端、D3D11 渲染器、DirectWrite 文本、AccessKit 无障碍、图像解码、线程池/执行器与依赖（crates.io 源码约 5.4 MB）。用户最终指令优先于原预算；本 ADR 记录接受 GPUI 的明确范围例外、集成方式和实测资源代价。

## 决策

1. **仅“关于”模态对话框使用 `gpui 0.3.0` + `gpui_platform_windows 0.3.0`（`d3d11` 后端），不扩散到其他界面。**
   - 依赖声明在 workspace：`gpui = { version = "0.3.0", default-features = false }`，`gpui_platform_windows = { version = "0.3.0", default-features = false, features = ["d3d11"] }`；不使用 `gpui_platform` 聚合 crate，也不读取 `gpui-component` 等组件库。
   - 关闭 GPUI 默认 features（含 `windows-manifest`），继续使用 Dimple 自己的 `dimple.exe.manifest` 作为唯一嵌入清单，避免重复 RT_MANIFEST 资源；但 GPUI/AccessKit 导入 Common Controls v6 的 `TaskDialogIndirect`，因此 `crates/dimple-app/build.rs` 改用 `embed_resource::compile_for_everything`，让二进制与测试 harness 都携带 Dimple 清单（否则无清单测试进程会因 ComCtl32 v5 缺少该入口点而 `0xc0000139` 启动失败）。
   - 其余主界面、截图、工具栏、历史/剪贴板和贴图继续使用现有 Win32 + Direct2D/DirectWrite/WIC + `raster`/GDI 渲染，不迁移到 GPUI。
2. **About 由 GPUI 负责窗口、布局、文本、图像、焦点与输入，不再是 Win32 自绘窗口。**
   - 使用 GPUI `WindowKind::Dialog` 创建由当前活动窗口（先激活主托盘弹出层）拥有的原生模态对话框：系统标题栏“关于 Dimple”、系统关闭按钮、`WS_POPUP | WS_CAPTION | WS_SYSMENU` 与 `WS_EX_DLGMODALFRAME`（GPUI 还会按 D3D11 渲染需要加入 `WS_EX_NOREDIRECTIONBITMAP`/`WS_EX_TOPMOST` 等标志）。GPUI 在创建对话框时对 owner 调用 `EnableWindow(false)`，窗口销毁时恢复并 `SetForegroundWindow`。
   - 客户区由 GPUI Flexbox 视图渲染：`360 × 304` DIP 客户区（GPUI `window_bounds` 按外层窗口尺寸解释，因此申请 `376 × 343` DIP 外层尺寸，96 DPI 下实测客户区 `360 × 304`、外框 `376 × 343`）；`Bounds::centered(None, ...)` 在主显示器工作区居中。GPUI 布局包含 `64 × 64` DIP 应用 logo（`include_bytes!` 的 Ferris PNG 经 `gpui::Image::from_bytes` + `to_image_data` 同步解码为 `RenderImage`，失败时 GPUI 元素回退蓝色 `D` 方块）、标题“Dimple”、说明、版本号、两行简介与底部 GPUI 关闭按钮（fit-content 水平内边距与 hover/active 反馈）。
   - 调色板按 GPUI `window.appearance()` 选择系统浅/深色（沿用 Dimple 调色板：浅色 `#F2F3F6`/`#FFFFFF`，深色 `#0C0D0F`/`#1C1D21`，强调色 `#2F7CF6` 等）；系统标题栏由 `gpui_platform_windows` 深色标题栏/系统外观处理。GPUI Windows 布局/尺寸以逻辑像素（DIP）计并由平台按 DPI 缩放。
   - 键盘：通过 GPUI `KeyBinding` 绑定 `escape` / `enter` / `space` 到 `CloseAboutDialog` action，root `track_focus` 处理；鼠标：GPUI 按钮 `on_click` 调用 `window.remove_window()`；系统标题栏 X/`Alt+F4` 触发 GPUI 的窗口关闭路径；不自动因失活关闭。对话框打开时不持有 `App` 可变借用。
3. **生命周期与主界面联动。**
   - 设置页“关于”点击时只入队 `Effect::ShowAboutDialog` 并释放 `App` 借用；`run_effect` 中执行 GPUI。
   - GPUI 在当前 UI 线程上以嵌套模态循环运行（`WindowsPlatform::new(false)` + `Application::run`）；打开前激活主窗口，使 GPUI `Dialog` 的 `GetActiveWindow()` 绑定主界面并禁用主界面；GPUI 的 `GetMessageW` 循环在本线程分发消息，禁用期间主界面的消息排队到 Dimple 事件队列，待对话框关闭后由原有消息循环处理。
   - 对话框关闭后 GPUI 因 `QuitMode::LastWindowClosed` 退出嵌套循环并释放 `Application`/`WindowsPlatform`（停止 VSyncProvider、释放 GPU 会话）；`run_about_effect` 再确保主界面 `set_enabled(true)`、激活/聚焦、同步 `main_activated` 并重绘。每次打开创建新的 GPUI Application；已验证同一 UI 线程可连续打开/关闭/再打开多次。
   - GPUI 的 `cx.activate(true)` 在 Windows 后端为空操作，打开后在视图构建时调用 `window.activate_window()` 确保对话框获得前台/焦点；`window.appearance()` 随系统主题变化触发 GPUI 重绘。
   - 不新增配置字段或持久化；隐藏主界面/开始截图/退出仍由既有路径关闭主窗口，GPUI 对话框在主界面禁用期间不会收到这些操作，阻塞消息在关闭后按既有状态机处理。
4. **接受并记录 GPUI 带来的资源与兼容性变化。**
   - **Rust MSRV**：传递依赖 `adler32furious 0.1.2`、`sirocco 0.4.3`、`smol_str 0.3.7` 要求 Rust 1.89；workspace `rust-version` 与 CI MSRV 从 1.88 上调到 **1.89**（本地使用 Rust 1.99.1 验证，1.89 MSRV 由 CI 任务验证）。
   - **构建体积**：release `dimple.exe` 实测 **8,613,888 字节（约 8.21 MiB）**，较 ADR 前 1,473,024 字节增加约 7.14 MB；将 Release 可执行文件预算从 ≤ 5 MiB 修订为 **≤ 10 MiB**（仅因 About 使用 GPUI；其他代码仍尽量控制体积）。
   - **内存与线程**：启动到托盘仍不创建 GPU/GPUI 资源（实测空闲 private 3.9 MiB / 4 threads）；首次打开 About（GPUI D3D11 + DirectWrite + 图像解码）实测峰值 private **79.9 MiB**、working set 59.3 MiB、**78 threads**；关闭后实测 private **34.9 MiB**、9 threads（GPUI/WindowsPlatform 已释放 D3D/Vsync，残余为图像解码初始化的 rayon 全局线程池与分配器保留）。新增预算例外：About 打开期间 private ≤ 90 MiB / threads ≤ 80；关闭后若本次进程曾打开过 About，稳态 private ≤ 40 MiB / threads ≤ 12；启动到首次打开 About 前仍遵守原 25 MiB / 固定 4 线程预算。
   - **Windows 兼容性**：GPUI 使用 D3D11、DirectWrite、AccessKit/UIA、Common Controls v6、OLE（`OleInitialize`/`OleUninitialize`）与 ICU（`icuuc.dll`）；Windows 10 1809 基线可用性须在实机/CI 验证，DirectComposition 不可用时可通过 `GPUI_DISABLE_DIRECT_COMPOSITION=1` 回退。GPUI 会启动自己的 VSyncProvider 线程并使用系统线程池回调（仅在 About 生命期）；不引入 Tokio 等通用异步运行时，不新增常驻线程。
   - **许可证/安全**：GPUI 及其依赖均为 crates.io 发行包，进入 `Cargo.lock`；GPUI 通过 `#[cfg(windows)]` 在目标平台编译，Dimple 其余 crate 的依赖方向约束不变（`dimple-core` 仍仅依赖 `thiserror`；GPUI 仅在 `dimple-app` 中使用）。

## 理由

- 用户明确要求 About 必须使用 GPUI 技术实现；接受 GPUI 的原生 `WindowKind::Dialog`、Flexbox 布局、DirectWrite 文本、D3D11 渲染和输入/焦点处理，可获得原生模态窗口行为并避免维护第二套 About 绘制与窗口生命周期代码。
- 仅限 About 对话框，把体积/内存/线程影响限制在用户主动打开“关于”之后；主界面、截图、历史、贴图继续沿用现有轻量原生栈，启动和日常抓图路径不承担 GPUI 资源。
- 在 UI 线程运行嵌套 GPUI 模态循环，不新增持久线程，主窗口消息排队到对话框结束后处理，满足单 UI 线程状态机与重入约束；每次关闭后释放 GPUI Application 与 GPU/Vsync 资源。

## 备选方案

- **继续使用 Win32 自绘 About**：被否决。用户最终要求必须使用 GPUI 技术实现。
- **GPUI 放在独立线程并用 channel 通信**：被否决。会新增线程并让 About 拥有独立窗口线程，与单 UI 线程窗口所有权和模态 `EnableWindow` 语义更复杂；当前同线程嵌套模态循环可行且已验证。
- **使用 `gpui_platform` 聚合 crate 或 `gpui-component`**：被否决/未采用。`gpui_platform` 默认启用 `gpui/windows-manifest` 会与 Dimple 清单资源冲突；`gpui-component` 为单个只读对话框带来额外组件/资产依赖。直接依赖 `gpui` + `gpui_platform_windows` 并关闭默认 features 足够。
- **把整个主界面迁移到 GPUI**：被否决。用户仅要求 About 弹窗使用 GPUI；主界面/截图/贴图已有完整 Win32 + D2D 测试与资源模型，不在本次范围。

## 影响

- 依赖/构建：`Cargo.toml` 新增 workspace 依赖与 `dimple-app` 依赖；`Cargo.lock` 新增 GPUI/D3D11/DirectWrite/AccessKit/image/rayon 等传递依赖；`build.rs` 使用 `compile_for_everything`；CI MSRV 从 1.88 升到 1.89（并需同步 `README.md`）。release 构建时间明显增加（本地约 2 分钟首次构建），exe 8,613,888 字节。
- 代码：新增 `crates/dimple-app/src/features/about.rs`（GPUI 视图、调色板、原生 Dialog 配置、UI 线程嵌套运行、资源错误回退）；删除之前临时实现的 `crates/dimple-win/src/app_ui/about.rs` 与 `WindowKind::About`/相关自绘测试；保留设置页“关于”按钮与 `SettingsEntry::About` 入口；`App` 移除 `AboutUiState`，改用 `Effect::ShowAboutDialog` 推迟到释放借用的 `run_effect`；`WindowHandle::set_enabled(true)` 作为 GPUI 退出后的安全兜底保留。
- 用户可见行为：About 变成 GPUI 渲染的模态原生对话框，系统标题栏与关闭按钮、GPUI 布局/字体/图像/悬停/按下/焦点，行为与交互规范 7.4 一致（见更新后的规范）；打开期间主界面禁用、失活不自动关闭，关闭后恢复焦点/可用；`Esc`/`Enter`/`Space`/按钮/标题栏 X/`Alt+F4` 均可关闭，支持重复打开。
- 资源/兼容性：如上预算修订；Windows 10 1809 的 ICU/GPUI 兼容性、1.89 MSRV 与安装包冒烟待 CI/实机复核。

## 验证方式

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`repo_checks`、release 构建通过；`cargo +1.89.0 check` 由 CI MSRV 任务验证（本地 stable 1.99.1）。
- 自动测试：`features::about::tests::{about_logo_is_an_embedded_png, about_window_options_use_native_gpui_dialog_and_fixed_size, about_palette_follows_system_appearance}` 校验 GPUI 原生 Dialog 配置、固定外层/客户区尺寸、嵌入 logo 与浅深色调色板；设置页按钮命中/Tab 顺序与既有布局测试保持通过。
- 实机 release 验证（临时隔离单实例名/数据目录的 release 测试构建，源码已还原后重建最终 release）：96 DPI 下点击设置页“关于”打开 GPUI 对话框，`Zed::Window` 外框 `(772,345)-(1148,688)`、外层 `376 × 343`、客户区 `360 × 304`，在工作区 `(0,0)-(1920,1032)` 居中；前台为对话框、主界面可见且 `IsWindowEnabled=false`；截图确认系统标题栏“关于 Dimple”、嵌入的 Ferris 图片、中文 DirectWrite 文本与 GPUI 关闭按钮；模拟失活后对话框和禁用主界面保持打开；`Esc`、底部“关闭”按钮、系统标题栏 `WM_CLOSE` 均关闭并恢复主界面前台/可用；连续第三次打开仍正常。资源实测见上。
- 真实桌面的鼠标/键盘、多 DPI、浅深主题、输入法与安装包冒烟仍需按 `docs/MANUAL_TESTING.md` 复核；Windows 10 1809 的 ICU/GPUI 可用性待实机验证。

## 回滚与迁移

- 回滚可移除 `features::about` 的 GPUI 依赖与实现、恢复之前的 Win32 自绘 About 方案（已在本 ADR 历史决策中记录）、删除 `Cargo.lock` 中新增依赖并还原 `rust-version`/CI MSRV 与体积/内存预算；不涉及配置、历史、文件格式或用户数据迁移。
- 已发布说明的冻结规则不变：`v0.1.11` 已发布，`docs/releases/v0.1.11.md` 已冻结不得修改；本次更新属于未发布变更，先记入 `docs/releases/UNRELEASED.md`，准备下一版本发布时再整理进新的 `docs/releases/v<next>.md`，打 tag 发布后冻结。
