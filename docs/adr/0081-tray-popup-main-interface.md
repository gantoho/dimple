# ADR-0081：主界面改为不占任务栏的托盘弹出层

- **状态**：已接受
- **日期**：2026-12-30
- **决策者**：用户要求主界面像 JetBrains Toolbox 一样由系统托盘直接弹出，不作为普通软件窗口出现，点击空白处隐藏；编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0026](0026-frameless-bottom-right-main-window.md)、[ADR-0046](0046-exit-button-action-setting.md)、[ADR-0065](0065-window-height-and-single-status-source.md)、[ADR-0080](0080-history-selection-memory-and-search.md)
- **影响范围**：`dimple-win::window::WindowKind::Canvas` 的窗口扩展样式；`dimple-app` 的主界面显示/隐藏、托盘左键切换与失活判定、窗口激活状态跟踪；主界面交互与视觉语义；不改变主界面布局、尺寸、页面、配置字段、历史存储或线程/GPU 资源模型

## 背景与问题

主界面目前虽然使用 `WS_POPUP` 无边框窗口并停靠在主工作区右下角（ADR-0026），但仍以普通顶层窗口身份运行：会在任务栏出现按钮并进入 Alt-Tab，失去激活时也不会隐藏。用户期望它更像 JetBrains Toolbox 的托盘弹出层——从系统托盘直接弹出，不表现为普通软件窗口，点击界面外的空白处或其他窗口即收起。

“不是窗口”在 Win32 下不能理解为销毁 HWND：主界面仍承担全局热键注册宿主、剪贴板监听与自绘内容承载。需要改变的是它的**窗口呈现身份与生命周期**。

## 决定

1. **`WindowKind::Canvas` 改为不占任务栏的置顶工具弹出窗口。**
   - 样式保持 `WS_POPUP`（无系统标题栏、无系统按钮、不可拖动），扩展样式从 `0` 改为 `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`：不再出现在任务栏和 Alt-Tab，显示时保持在普通窗口之上。
   - 继续沿用现有底栏右下角停靠、固定 `400 × 580` DIP 客户区、DWM 圆角能力探测与普通窗口阴影降级（ADR-0026、ADR-0047、ADR-0065）；窗口文本仍为 `Dimple` 但只作内部标识，不再用于任务栏/Alt-Tab 展示。
   - `ShowWindow`/激活/焦点流程和托盘菜单宿主窗口保持不变；隐藏后仍可被全局热键、托盘左键与托盘菜单重新弹出。
2. **主界面是瞬态弹出层：真实失活时隐藏，初始/模态瞬态失活不隐藏。**
   - `ShellUiState` 新增 `main_activated` 与 `main_dismissed_at`。`show_main` 在隐藏状态重新弹出时先清零 `main_activated`；收到主窗口 `Activated { active: true }` 后置真；只有真 → 假的真实激活边沿且主界面可见时才执行隐藏（`hide_main` 并记录隐藏时刻）。
   - 原生模态对话框、文件对话框和菜单仍由 `ModalScope` 过滤激活事件，不因打开这些窗口而把主界面收起；主界面内的单击、输入、切换页面、快捷键录制与滚动不会失活窗口。
   - 真实失活时仍先清理悬停/按下/滚动拖拽状态并取消正在进行的快捷键录制（恢复原生效热键），与既有失活语义一致。
3. **托盘左键单击切换主界面显示，且不让导致关闭的那次点击立即重开。**
   - 托盘左键回调改走 `on_tray_activate`：先按 400 ms 去重连续按钮消息；主界面可见时直接隐藏；主界面因点击托盘先发生失活隐藏时，300 ms 内的同一轮回调视为已由失活完成收起并抑制重开；其余情况显示主界面。
   - 托盘菜单“显示主窗口”、全局 `Alt+W` 切换、头部“隐藏到托盘”和 `Alt+F4` 的既有显示/隐藏语义保留；头部的“退出/最小化到托盘”设置（ADR-0046）不变。
   - 点击主界面外的任意位置或切换到其他应用会触发真实失活，主界面自动隐藏但不退出进程、不注销热键、不删除托盘图标。

## 理由

- 复用现有无边框自绘主界面和右下角停靠，只改变扩展窗口样式与显示生命周期，可在不重写页面绘制/命中测试的前提下获得 Toolbox 式托盘弹出层体验。
- `WS_EX_TOOLWINDOW` 是 Win32 隐藏任务栏与 Alt-Tab 的标准能力；`WS_EX_TOPMOST` 保证弹出层不被普通窗口盖住，和既有历史浮层/贴图/工具栏的置顶属性一致。
- 仅依赖 `Activated` 真假边沿会把显示窗口时的初始 `WA_INACTIVE` 或托盘点击引发的先失活后回调误判为需要重开/立刻关闭；用 `main_activated` 与短时 `main_dismissed_at` 守卫可同时满足“点击外部隐藏”“点击托盘切换”和“原生模态不被误关”。

## 备选方案

- **删除主窗口 HWND，每次点击托盘临时创建窗口。** 不采用：主窗口承载全局热键注册、剪贴板监听与大量交互状态，重建窗口会打断这些生命周期并增加闪烁；保留常驻隐藏 HWND、按需显示已是托盘弹出层做法。
- **只加 `WS_EX_TOOLWINDOW` 不加 `WS_EX_TOPMOST`。** 不采用：主界面可能被置顶贴图或普通前台窗口盖住，不符合弹出层保持可见的预期；置顶与现有历史/贴图窗口一致，且仍不进入任务栏。
- **用低级鼠标钩子判断点击是否在窗口外。** 不采用：项目已有“不安装鼠标/键盘钩子”的约束；窗口失活已可靠表示用户点击了其他窗口/桌面/任务栏，配合托盘切换守卫即可。
- **点击外部后真正销毁并重新创建整个 App。** 不采用：会丢失正在录制的快捷键、未完成的后台任务与界面状态；隐藏窗口保留当前页面与冲突记录更符合既有托盘语义。

## 影响

- 代码：`crates/dimple-win/src/window.rs` 的 `Canvas` 样式与窗口类型说明；`crates/dimple-app/src/app.rs` 的 `ShellUiState` 主界面激活/收起时间字段；`crates/dimple-app/src/features/shell.rs` 的主界面失活隐藏、初始失活过滤、托盘左键切换及去重守卫。
- 用户行为：主界面不再显示任务栏按钮、不出现在 Alt-Tab；点击托盘左键显示/收起，点击界面外自动隐藏；全局 `Alt+W`、托盘菜单、头部隐藏/退出按钮、设置页与关闭规则不变。
- 数据与兼容性：不新增配置、不迁移数据、不改变历史 v2 格式；无新增 Win32 API 或最低版本要求，不新增线程、COM 或 GPU 对象。
- 测试：新增 `Canvas` 扩展样式单元测试（toolwindow + topmost + 非 layered）、托盘切换/去重/失活抑制决策单测、主界面真实失活隐藏与初始失活忽略单测；并实际启动 release 程序验证窗口样式、点击外部隐藏、`Alt+W` 重新打开与再次点击外部隐藏。

## 验证方式

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo build --release -p dimple-app --locked` 全部通过。
- 自动化桌面验证：启动 release 程序后通过 Win32 查询主界面 `GWL_EXSTYLE` 包含 `WS_EX_TOOLWINDOW` 与 `WS_EX_TOPMOST` 且不包含 `WS_EX_APPWINDOW`；点击主界面外坐标后窗口不可见；`Alt+W` 再次显示；再次点击外部隐藏；托盘左键与真实桌面托盘图标交互建议人工复核一次。

## 回滚或迁移

- 回滚可将 `WindowKind::Canvas` 扩展样式恢复为 `0`，删除 `main_activated`/`main_dismissed_at` 守卫和托盘切换分支，并移除 `on_main_deactivated` 的隐藏调用；不涉及配置、持久化数据或文件格式迁移。
