# Dimple Windows 兼容性规范

| 项目 | 内容 |
| --- | --- |
| 状态 | v1 兼容性基线 |
| 更新日期 | 2026-12-25 |
| 支持平台 | Windows 10 1809（build 17763）及以上 x64；Windows 11 x64 |
| 构建目标 | `x86_64-pc-windows-msvc` |
| 上游文档 | [架构设计](ARCHITECTURE.md) 第 8 节 |

本文档回答两个问题：

1. 哪些 Windows API 可以直接在 v1 中静态使用？
2. Windows 10 与 Windows 11 的差异发生在哪里，如何探测、降级和验证？

API 最低版本以 Microsoft 官方文档和实机验证为准。若本文与实测冲突，先修正文档和实现判断，再合入代码。

---

## 1. 支持契约

| 级别 | 系统 | 说明 |
| --- | --- | --- |
| 主要支持 | Windows 11 x64、Windows 10 22H2 x64 | 每轮发布必须验证 |
| 最低支持 | Windows 10 1809 x64（含 LTSC 2019 同内核版本） | 必须能启动并完成主流程；每次发布做基础回归 |
| 不承诺 | Windows 10 1809 之前的 Windows 10、Windows 8.1 及更早系统、x86-32、ARM64、Windows Server | 不测试、不保证可用，也不为其增加分支 |

- 不支持以管理员权限运行才能完成主流程。需要提升权限才能使用的 UAC 安全桌面、受保护内容不属于支持范围。
- 不使用 MSIX、商店打包、后台服务、驱动或 WebView2。
- **不要把最低版本当作建议值。** 提升最低版本、增加 ARM64 支持或引入依赖新系统组件的能力都需要 ADR。

---

## 2. API 使用规则

将 Win32 API 分成三类：

1. **基线内 API**：Windows 10 1809 保证存在。可以直接链接和调用。
2. **基线之后才出现的 API**：v1 语义不依赖这类 API；如果未来为了增强功能使用，必须先探测再调用，并提供非 Windows 11 路径。
3. **Windows 11 才有的行为/属性**：必须是不影响功能的增强；调用失败时回到 Windows 10 外观或行为。

具体规则：

- 只用官方 `windows` crate 的按 feature 引入方式。`windows` crate 中包含较新接口的绑定，不代表目标系统存在这些导出，也不代表调用是安全的。
- 不要把最低系统以上才有的导出写进静态导入表。缺少导出会导致进程在加载阶段直接无法启动，来不及走到任何“版本检查”。
- 能力探测优先于版本号判断。例如圆角属性先调用，失败就采用普通窗口；只有确实无法通过探测区分的行为才集中做版本判断。
- 版本判断只能放在平台层的单一模块（概念上的 `dimple-win::os`），不能在遮罩、贴图、设置或核心逻辑里散落；集中模块必须有测试。
- 不要用 `GetVersionEx` 的返回值作为能力判断的唯一依据；它受应用清单和兼容性环境影响。也不要在业务代码中散落 `IsWindows10OrGreater` 之类的辅助函数。
- 未知/较新的 `DwmSetWindowAttribute` 属性在 Windows 10 上可能返回失败或无效值。调用方必须把失败当作“没有这个视觉增强”，不能视为致命错误。
- 显示与抓屏路径中，颜色、DPI 和坐标问题优先用实际查询（显示器矩形、DPI、帧尺寸）处理，不用版本号猜。
- 发布前做一次“最低系统导出表”检查：对 Windows 10 1809 做启动测试，并在代码评审中检查新增 API 的可用性。后续可在 CI 中增加静态检查，但不能替代真实 Windows 10 1809 的启动/主流程验证。

---

## 3. 功能与 API 兼容矩阵

“基线内”表示 Windows 10 1809 自带且可直接使用。

| 功能 | 机制 / API | 最低要求或版本差异 | v1 用法与回退 |
| --- | --- | --- | --- |
| 进程 DPI 感知 | 应用清单 `PerMonitorV2`；`SetProcessDpiAwarenessContext` | PerMonitorV2 和 `SetProcessDpiAwarenessContext` 为 Windows 10 1703+；基线内 | 主路径使用清单声明的 PerMonitorV2；不在运行中混用旧 DPI 模式 |
| 按窗口查询/换算 DPI | `GetDpiForWindow`、`GetDpiForMonitor`、`GetSystemMetricsForDpi`、`AdjustWindowRectExForDpi` | 1607、8.1、1607、1607；均在基线内 | 窗口相关用 `GetDpiForWindow`；显示器相关用 `GetDpiForMonitor`；不要用 `GetDeviceCaps` 猜混合 DPI 的系统 DPI |
| DPI 变化 | `WM_DPICHANGED` | Windows 8.1+；基线内 | 主窗口/贴图按建议矩形调整并重绘；截图会话遇 DPI/拓扑变化直接取消 |
| 显示器枚举与物理坐标 | `EnumDisplayMonitors`、`GetMonitorInfoW`、`MonitorFromPoint`/`Window`/`Rect` | 早于基线 | 静态使用；在 PMv2 进程中核对物理像素坐标，M0 实机验证负坐标与多屏布局 |
| 抓屏 | GDI `BitBlt`/DIB 相关路径 | 早于基线 | 静态使用于抓屏线程；已知 UAC/DRM/部分 HDR 限制；复制历史浮层背景快照在工作线程复用同一抓屏路径并在 CPU 降采样模糊（ADR-0036） |
| GPU 与 2D 绘制 | D3D11、DXGI 1.2、Direct2D 1.1、DirectWrite | D3D11 为 Windows 7+；DXGI 1.2 和 Direct2D 1.1 为 Windows 8+；基线内 | 使用 DXGI flip-model 交换链和 D2D 1.1 设备上下文；失败时重试、回退 WARP 或结束当前会话 |
| 图像编解码 | WIC PNG 编码/解码 | Windows Vista+；基线内 | 静态使用；工作线程使用独立 COM 实例 |
| 板块自动识别 | UI Automation Core（`CUIAutomation`、`IUIAutomation` 控件视图） | UI Automation Core 自 Windows 7+；基线内 | 只在固定单线程后台工作池以 MTA COM 调用；`IUIAutomation2` 连接/事务超时设置作为能力探测，失败时依赖模块自身的元素/时间预算与回退；任何失败或超时只降级为顶层窗口识别（ADR-0030） |
| 剪贴板图片格式 | `CF_DIBV5`、`CF_DIB`、`RegisterClipboardFormatW("PNG")` | DIBV5 和注册格式机制早于基线 | 发布时同时提供 DIBV5 与 PNG、一次性写入且不覆盖已变化内容；贴图读取按注册 PNG、CF_DIBV5、CF_DIB 顺序，DIB 解码支持 24/32 位 BI_RGB、BI_BITFIELDS、V4/V5 alpha |
| 托盘图标 | `Shell_NotifyIconW`、`NOTIFYICON_VERSION_4`、`TaskbarCreated` | 通知区域版本 4 自 Windows Vista；基线内 | 使用版本 4；处理 Explorer 重启；v1 使用托盘通知而非 WinRT Toast |
| 全局热键 | `RegisterHotKey`、`MOD_NOREPEAT` | `MOD_NOREPEAT` 为 Windows 7+；基线内 | 不用低级键盘钩子；冲突时保留旧值并提示 |
| 前台输入锚点与紧凑剪贴板自动粘贴 | `GetForegroundWindow`、`GetWindowThreadProcessId`、`GetGUIThreadInfo`、`ClientToScreen`、`GetWindowRect`、`GetClientRect`、`GetClassNameW`、`GetCursorPos`、`SetForegroundWindow`、`SendInput`；MSAA `AccessibleObjectFromWindow`/`IAccessible::accLocation`/`OBJID_CARET` 与 UIA `GetFocusedElement`/`CurrentControlType`/`CurrentBoundingRectangle`/`GetCurrentPattern`（均仅在固定工作池，MTA COM） | 均早于基线；UIA Core 自 Windows 7+ | 先用目标线程的 `GetGUIThreadInfo` 光标矩形经 `ClientToScreen` 换算屏幕物理坐标，无光标时取聚焦输入控件/子控件矩形；Win32 无明确输入控件时在固定工作池（短连接/事务超时）先用 MSAA `OBJID_CARET` 读取文本光标屏幕矩形（Chromium/Electron 关闭辅助功能树时仍可用，跟随 Tab 等焦点变化；宽度 0 表示非文本焦点且不再用 UIA 整块矩形兜底），无信息再用 UIA 查询聚焦文本输入元素矩形并裁剪到目标窗口，查询期间不阻塞 UI；仍无信息才取鼠标位置，均失败回退主显示器右下角；不安装鼠标/键盘钩子；目标过滤与 `Ctrl+V` 注入失败回退为仅复制（ADR-0058、ADR-0061） |
| 分层贴图/工具栏/历史浮层窗口 | `WS_EX_LAYERED`、`WS_EX_TOOLWINDOW`、`UpdateLayeredWindow`/`UpdateLayeredWindowIndirect` | 早于基线 | 静态使用；预乘 alpha；贴图阴影帧与复制历史浮层（含模糊桌面背景与列表缩略图，ADR-0035、ADR-0036）均由 CPU 合成并提交预乘 BGRA，不依赖 DirectComposition、DWM Acrylic/Mica 或 Windows 11 圆角属性；背景模糊失败时回退纯黑半透明遮罩 |
| 现代文件对话框 | `IFileSaveDialog` / `IFileOpenDialog` | Windows Vista+；基线内 | 使用系统保存对话框；取消即不改状态 |
| 用户目录 | `SHGetKnownFolderPath` | Windows Vista+；基线内 | 获取 LocalAppData/Pictures 等，不手拼或展开环境变量 |
| 开机自启 | 当前用户 `Run` 注册表项 | 早于基线 | 只写 HKCU；失败可回滚；不需要管理员 |
| 单实例/IPC | 命名互斥量、命名管道或受控窗口消息 | 早于基线 | 命令集合固定且校验；不传递任意路径/脚本 |
| Unicode 路径与文本 | 以 `W` 结尾的 Win32 API；Rust `String`/`OsString` | 早于基线 | 进程不依赖系统 ANSI 代码页；`activeCodePage` 的 UTF-8 清单设置是 Windows 10 1903+，**低于 1809，不能依赖** |
| 普通窗口圆角/标题栏 | DWM 系统行为；`DWMWA_WINDOW_CORNER_PREFERENCE` | 圆角是 Windows 11 行为；该 DWM 属性在 Windows 10 上不保证生效 | 截图遮罩和贴图自己绘制/管理外观；主窗口使用无边框自绘客户区并停靠右下角（ADR-0026），Windows 11 圆角装饰可失败回退，不能影响功能 |
| 系统浅/深色主题 | 注册表 `AppsUseLightTheme`、`WM_SETTINGCHANGE`、`SetWindowTheme` | 主题读取和切换在基线内；`SetWindowTheme` 为 Vista+ 文档 API；应用内不提供强制主题开关 | 主窗口与截图工具栏跟随系统应用模式切换浅/深色自绘配色，系统主题变化时重绘（工具栏正在显示时立即重绘）；不依赖标题栏深色属性；GPUI 模态对话框按 `window.appearance()` 选择浅/深调色板（ADR-0082、ADR-0083）；托盘/贴图/历史原生菜单在每次显示前通过动态加载 `uxtheme.dll` 的 `SetPreferredAppMode`（ordinal 135，`ForceDark`/`ForceLight`）、`RefreshImmersiveColorPolicyState`（ordinal 104）、`AllowDarkModeForWindow`（ordinal 133）与 `FlushMenuThemes`（ordinal 136）刷新菜单主题，并对菜单宿主窗口调用 `SetWindowTheme("DarkMode_Explorer"/空)` 跟随主题，导出缺失或调用失败时回退系统默认菜单外观，不静态导入未文档化导出（ADR-0018、ADR-0048、ADR-0049、ADR-0050、ADR-0051） |
| GPUI 应用内模态对话框 | `gpui 0.3.0` + `gpui_platform_windows 0.3.0`（`d3d11`，关闭默认 features/`windows-manifest`）、D3D11、DirectWrite、AccessKit/UIA、Common Controls v6、`OleInitialize`/`OleUninitialize`、`icuuc.dll`（ICU 转发）、`WindowKind::Dialog`（`WS_POPUP | WS_CAPTION | WS_SYSMENU` + `WS_EX_DLGMODALFRAME`、`EnableWindow`） | GPUI 0.3.0 要求 Rust 1.89+（传递 crate `adler32furious`/`sirocco`/`smol_str`），workspace MSRV 已上调到 1.89；D3D11/DirectWrite/Common Controls v6 均在基线内；ICU/GPUI 在 Windows 10 1809 的可用性待实机验证；DirectComposition 可经 `GPUI_DISABLE_DIRECT_COMPOSITION=1` 回退 | 用于关于、消息/确认提醒、快捷键一览与启动错误弹窗（ADR-0082、ADR-0083），不再使用 `MessageBoxW`；仅在对话框打开期间于 UI 线程嵌套运行 GPUI 模态循环，创建 D3D11/DirectWrite/GPU 资源并使用系统线程池回调与 VSyncProvider 线程，关闭后释放 Application/GPU/Vsync（图像解码初始化的 rayon 线程池与分配器可能保留有界稳态）；启动到托盘不创建 GPUI/GPU 资源；`build.rs` 使用 `embed_resource::compile_for_everything` 让所有二进制/测试 harness 携带 Dimple v6 清单（Common Controls `TaskDialogIndirect` 需要）；不含 GPUI `windows-manifest` 以避免重复清单资源（ADR-0082、ADR-0083） |
| 窗口系统事件 | `WM_SETTINGCHANGE`、`WM_DISPLAYCHANGE`、`WM_DPICHANGED` | 早于基线 | 主窗口收到 `WM_SETTINGCHANGE` 时刷新系统主题；贴图收到 `WM_DISPLAYCHANGE` 时重算所有贴图位置，收到 `WM_DPICHANGED` 时仅更新该贴图 padding/位置；截图会话遇拓扑/DPI 变化直接取消 |
| 窗口截屏排除 | `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` | `WDA_EXCLUDEFROMCAPTURE` 为 Windows 10 2004+ | v1 不使用；贴图默认会被截入。若未来排除贴图，必须先探测并设计回退，不能破坏 1809 |
| 高级抓屏 | DXGI Desktop Duplication、Windows.Graphics.Capture | 前者 Windows 8+；后者 Windows 10 1803+（并受系统/策略影响） | 不在 v1；作为未来 `CaptureBackend` 方案单独 ADR，需要验证权限、隐私和失败路径 |
| WinRT Toast 通知 | Windows.UI.Notifications | Windows 10+，但超出 v1 的技术栈和打包范围，并依赖应用标识/系统通知设置 | v1 不使用；使用托盘通知 |
| 现代合成/视觉增强 | DirectComposition、Mica/Acrylic、Snap Layouts | DirectComposition 为 Windows 8+；Mica 等其余多数为 Windows 11 行为 | v1 不作为依赖；不因缺少这些能力而改变抓屏、贴图或热键行为 |

---

## 4. Windows 10 与 Windows 11 的差异处理

### 4.1 必须一致的核心行为

以下行为在两个系统上使用同一实现路径，不按版本复制两套业务代码：

- 抓屏结果（在 GDI 能力范围内）及其像素坐标/DPI 语义；
- 截图遮罩窗口、单显示器框选、选区物理像素契约；
- D2D/DXGI 渲染、设备丢失恢复、WARP 回退；
- 剪贴板 DIBV5 + PNG 发布、剪贴板序号保护；
- 分层贴图窗口的透明度、阴影、置顶和 1:1 像素语义；
- 热键注册、单实例和配置格式。

### 4.2 只在增强层分叉的行为

- 系统绘制的标题栏/窗口角落外观，以及标题栏深色属性 20/19 的能力回退；
- 文件对话框、GPUI 模态对话框、托盘通知、主窗口各 Tab 页（首页/快捷键/设置）随系统浅/深色的视觉配色；
- 托盘与贴图原生菜单的深浅外观（依赖 uxtheme 动态导出，Windows 10 1809 等系统缺失导出时回退系统默认外观）；
- 后续是否启用 Win11 才有的视觉属性；
- 测试中可观察到的任务栏/通知中心 UI 差异。

这些差异不得改变键盘快捷键、默认动作、数据保存位置、错误回退或资源预算。

### 4.3 禁止的做法

- 为了 Win11 圆角/Mica 等装饰，给截图遮罩或贴图增加依赖 DWM 的启动前提。
- 在 Windows 10 上调用 Windows 11 专有属性却不检查失败；或把属性数字写死在业务代码里。
- 在 Windows 11 上为了视觉效果改变截图选区坐标或贴图缩放比例。
- 用操作系统版本号决定是否执行剪贴板、DPI、热键或文件保存逻辑，而不是用实际能力与返回值。
- 为了让“新旧系统看起来一样”而关闭系统文件对话框或系统输入法，改用自绘控件。

---

## 5. DPI 与坐标：实现契约

- 进程从清单获得 PerMonitorV2；所有窗口（包括隐藏的 shell 窗口、遮罩、工具栏、贴图、主窗口）共享该进程上下文。
- 显示器矩形、遮罩窗口、选区、抓屏帧、贴图位置统一使用物理像素；界面外壳用 DIP，并在对应窗口的 DPI 下布局。
- 需要缩放系统度量时使用 DPI-aware 的 API（如 `GetSystemMetricsForDpi`），不要用 96 DPI 常量或固定像素猜测。
- 冻结帧的尺寸必须等于对应显示器的物理像素尺寸。若发现不相等，必须视为错误并中止会话，而不是拉伸位图凑尺寸。
- 贴图的 100% 语义是 1 图像像素 = 1 屏幕物理像素；DPI 改变不得重新采样源图。阴影 padding 按 DIP 换算并随贴图 DPI 更新（ADR-0019）。界面外壳（若未来添加）另按 DIP 缩放。
- 多屏坐标可能为负；所有屏幕坐标运算使用有符号类型并测试负值布局。
- 禁止混用 `SetProcessDpiAwarenessContext`/清单之外不一致的 DPI 感知策略；禁止为部分窗口单独启用 DPI 虚拟化来“修复”错位。

---

## 6. 最低版本之外的 API 与动态探测

如果未来功能必须使用最低版本之后才提供的导出：

1. 在平台层增加一个集中、可审查的能力入口（版本相关放 `dimple-win::os`，外观增强如 `dimple-win::theme::apply_menu_theme`）；
2. 通过系统模块的 `GetProcAddress` 一类机制获取地址，使用正确的调用约定和签名；
3. 不存在或调用失败时走完整的降级路径，不能只是隐藏按钮；
4. 用 Windows 10 1809 上的启动和主流程测试证明没有静态导入问题；
5. 如果该能力改变用户体验、性能预算或最低版本，写 ADR。

v1 不为了“以后可能需要”预先加载一批新 API。能力入口按实际功能添加，避免产生一套没有调用方的兼容层。

---

## 7. 验证方案

### 7.1 自动检查

- 对所有 `windows` crate feature 和新 API 调用做代码评审；关注是否属于基线内 API。
- 单元测试覆盖版本/能力判断的集中模块（使用可注入的“能力/失败”结果，而不是修改真实系统）。
- 设备创建失败、设备丢失、WARP 回退通过测试用注入或专用构建开关验证；这些开关不进入正式发布路径。
- Release 构建在 Windows 10 1809 x64 与 Windows 11 x64 上启动；任何加载期失败都视为阻塞问题。

### 7.2 实机与手测矩阵

至少覆盖：

| 类别 | 组合 |
| --- | --- |
| 系统 | Windows 10 1809 x64、Windows 10 22H2 x64、Windows 11 当前测试版本（以及必要时 Windows 11 初始版本） |
| 缩放 | 100%、125%、150%、175%，以及不同缩放比例的多显示器 |
| 布局 | 负坐标显示器、不同主显示器、任务栏在不同屏幕/自动隐藏 |
| 输入 | 默认中文输入法、英文输入法、Office/记事本/浏览器/聊天的剪贴板粘贴 |
| 生命周期 | 显示器热插拔、分辨率变化、Explorer 重启、系统锁屏/切换用户 |
| 图形 | 正常 GPU、强制 WARP、设备丢失恢复、无独立显卡 |
| 主题 | 系统浅色/深色切换（`WM_SETTINGCHANGE`）、Windows 10 无深色标题栏属性时的回退、混合主题多显示器 |
| 受保护场景 | UAC 安全桌面、DRM/受保护内容黑屏——记录为已知限制，不作为 v1 缺陷 |

### 7.3 兼容性缺陷的处理

- 属于支持契约内的系统/版本：阻塞发布，修复或调整实现。
- 属于不支持的系统/硬件/权限场景：记录为已知限制，在发布说明中写明，不通过增加静默崩溃路径处理。
- 发现最低系统缺少某个已使用 API：降低对它的依赖或移除，而不是把最低版本悄悄抬高；确实需要抬高时走 ADR。

---

## 8. 官方参考

- [SetProcessDpiAwarenessContext](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-setprocessdpiawarenesscontext)
- [GetDpiForWindow](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-getdpiforwindow)
- [GetDpiForMonitor](https://learn.microsoft.com/windows/win32/api/shellscalingapi/nf-shellscalingapi-getdpiformonitor)
- [Apply rounded corners in desktop apps](https://learn.microsoft.com/windows/apps/desktop/modernize/ui/apply-rounded-corners)
- [SetWindowDisplayAffinity](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-setwindowdisplayaffinity)
- [Use the UTF-8 code page in Windows apps](https://learn.microsoft.com/windows/apps/design/globalizing/use-utf8-code-page)
- [Notification area](https://learn.microsoft.com/windows/win32/shell/notification-area)
