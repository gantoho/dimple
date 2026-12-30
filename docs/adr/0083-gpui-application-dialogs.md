# ADR-0083：应用内消息、确认、快捷键一览与启动错误弹窗统一使用 GPUI

- **状态**：已接受
- **日期**：2026-12-31
- **决策者**：用户要求将关于弹窗之外的所有弹窗改为与关于弹窗一致的 GPUI 弹窗形式
- **相关文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性](../WINDOWS_COMPATIBILITY.md)、[ADR-0048](0048-native-reminders-immediate-settings-and-continuous-loupe.md)、[ADR-0082](0082-about-popup-and-gui-framework-decision.md)
- **影响范围**：`dimple-app` 新增 `features::dialog` GPUI 模态对话框实现；移除 `dimple-win::dialog` 与 `MessageBoxW` 包装；`Effect::Alert` 增加 `scrollable` 字段；快捷键一览、更新安装确认、全部 `queue_alert`/`queue_info` 提醒以及启动失败错误都改走同一 GPUI 对话框；`dimple-win::window::WindowHandle::set_enabled` 保留作 GPUI 退出后的安全兜底。

## 背景与问题

ADR-0082 按用户强制要求只把“关于”对话框改为 GPUI（`gpui 0.3.0` + `gpui_platform_windows 0.3.0`，D3D11 后端）实现，其余提醒仍使用 `dimple-win::dialog` 包装的 `MessageBoxW`。用户进一步要求把其他所有弹窗都改为与“关于”一致的弹窗形式，并使用 GPUI 重构。

现有非 About 弹窗包括：启动/设置/热键/更新失败等 `Effect::Alert` 提醒（`queue_alert`/`queue_info`）、快捷键页“快捷键一览”参考、更新下载完成后的立即安装确认（`Effect::ConfirmUpdateInstall`）以及 `main` 在托盘主窗口创建前的致命启动错误弹窗。它们目前外观、按钮文字与交互由系统 `MessageBoxW` 决定，与 GPUI About 对话框不一致。

## 决策

1. **所有应用内模态消息/确认弹窗统一由 GPUI 渲染，使用与 About 相同的原生 `WindowKind::Dialog` 形式。**
   - 新增 `crates/dimple-app/src/features/dialog.rs`：`DialogIcon::{Info, Warning, Question}`、`DialogRequest`、`DialogView`、`DialogPalette`、`dialog_geometry` 与 `show_message_dialog` / `show_confirm_dialog` / `show_startup_error_dialog`。
   - 窗口由 `gpui_platform_windows::WindowsPlatform::new(false)` + `gpui::Application::with_platform(...).with_quit_mode(QuitMode::LastWindowClosed)` 在 UI 线程嵌套运行；`WindowKind::Dialog` 提供系统标题栏/关闭按钮、所有者禁用与关闭后恢复，`Bounds::centered` 在主显示器工作区居中。
   - 视图使用 GPUI Flexbox 圆角卡片与现有浅/深调色板：纯色窗口底、`card_bg` 卡片、顶部圆形图标块（信息蓝/警告橙/确认紫）、居中标题、正文与底部胶囊按钮。按钮宽度由 GPUI 水平内边距自适应，带 hover/active 与手型光标；文本由 DirectWrite 绘制，D3D11 渲染，并带 AccessKit 辅助功能角色/标签。
   - 单按钮消息弹窗默认“确定”（快捷键一览等可滚动弹窗为“关闭”），确认弹窗提供“立即安装 / 稍后”两个按钮；`Enter`/`Space` 触发主按钮、`Esc`/标题栏关闭按钮取消或关闭。确认结果通过共享 `Rc<Cell<Option<bool>>>` 返回，关闭窗口或 GPUI 错误时默认视为未确认。
   - 正文超过紧凑上限（10 行）时固定卡片高度并在正文区纵向滚动；快捷键一览使用更宽的 `560 DIP` 外层宽度、最多 15 行高的可滚动正文与“滚轮滚动查看全部”提示，内容仍来自 `dimple_win::shortcuts::reference_text()`，与托盘只读子菜单同源。几何由 `dialog_geometry` 按字符估算并夹取，保证窗口不超出工作区常用尺寸。
2. **移除 `MessageBoxW` 弹窗包装，所有调用方改走 GPUI。**
   - 删除 `crates/dimple-win/src/dialog.rs` 与 `dimple-win` 的 `dialog` 模块导出；`dimple-app` 不再依赖 `dimple_win::dialog`。
   - `Effect::Alert` 新增 `scrollable` 字段；`queue_alert` 警告图标、`queue_info` 信息图标继续沿用原有语义，均 `scrollable: false`。
   - 快捷键页“快捷键一览”不再调用 `queue_info`，改为入队 `Effect::Alert { scrollable: true, icon: Info, title: "快捷键一览" }`。
   - `Effect::ConfirmUpdateInstall` 改用 `show_confirm_dialog(..., DialogIcon::Question, "立即安装", "稍后")`，取消或关闭返回 `false`。
   - 致命启动错误通过新增的 `dimple_app::show_startup_error_dialog(title, message)` 调用同一 GPUI 消息弹窗；GPUI 自身初始化失败只记录 stderr，不再回退 `MessageBoxW`。
   - 对话框仍在 `ModalScope::enter()` 内执行；`run_effect` 先释放 `App` 借用并跳过正在退出的状态。`run_with_owner` 在打开前激活 owner（使 GPUI `Dialog` 绑定正确所有者），返回后兜底 `owner.set_enabled(true)`、重新激活并聚焦 owner，防止任何失败路径留下被禁用的主界面。
   - 原生系统文件对话框（`IFileSaveDialog`/`IFileOpenDialog`）、托盘/贴图/历史右键菜单与主窗口/截图/工具栏/历史/贴图/设置页自绘界面保持不变，不迁移到 GPUI。
3. **资源、依赖与兼容边界沿用 ADR-0082，不新增依赖。**
   - 复用已引入的 `gpui 0.3.0` / `gpui_platform_windows 0.3.0`、workspace MSRV 1.89、`embed_resource::compile_for_everything` 清单与 ≤10 MiB release 预算。
   - 每次打开任意 GPUI 对话框都新建 Application，关闭即释放 GPU/Vsync 与平台资源；ADR-0082 的打开峰值（≤90 MiB private / ≤80 线程）与关闭后稳态（≤40 MiB / ≤12 线程）例外预算同样覆盖应用内对话框，因为弹窗路径复用同一 GPUI 运行时。启动到首次打开任意 GPUI 对话框前仍保持 ≤25 MiB / 固定 4 线程。
   - 对话框为模态期间主界面被禁用，全局热键经 `ModalScope` 忽略/排队；对话框不读写配置或历史，不新增配置字段与持久化。

## 理由

- 用户明确要求与“关于”相同的弹窗形式；统一 GPUI 实现后，标题栏、居中、卡片、图标、按钮、主题跟随与键盘处理不再分裂为两套视觉与行为。
- 复用 ADR-0082 已验证的嵌套模态运行方式，避免引入新的线程模型或 UI 框架扩散；主界面、截图、工具栏、历史与贴图继续使用原有的 Win32 + Direct2D 路径。
- 确认弹窗可自定义“立即安装 / 稍后”等按钮文案，快捷键一览可滚动展示全部快捷键，解决了 `MessageBoxW` 固定按钮与不可滚动的限制。
- 删除 `dimple-win::dialog` 后 `dimple-win` 不再封装消息弹窗 API，避免未来调用点再次回退到系统消息框。

## 备选方案

- **保留 `MessageBoxW` 仅替换外观**：系统消息框的按钮、布局与滚动无法由 Dimple 控制，不能与 About 弹窗一致，也不满足“使用 GPUI 重构”的要求。
- **为每个弹窗单独写 GPUI 视图**：重复实现窗口配置、模态运行、调色板与按钮样式；统一到 `features::dialog` 的参数化视图更易测试与保持视觉一致。
- **把文件对话框/右键菜单也迁移到 GPUI**：文件选择与托盘/右键菜单是 OS 拥有的模态控件，跨目录/右键菜单场景使用系统实现更可靠，也不在本轮“弹窗”范围内。

## 影响

- 代码：新增 `crates/dimple-app/src/features/dialog.rs`；修改 `features/mod.rs`、`app.rs`、`lib.rs`、`main.rs`、`features/shell.rs`、`dimple-win/src/lib.rs`、`dimple-win/src/window.rs`（注释）；删除 `crates/dimple-win/src/dialog.rs`。
- 用户可见行为：所有提醒、确认、快捷键一览和启动错误弹窗变为与 About 一致的 GPUI 模态对话框（系统标题栏、工作区居中、浅/深调色板、胶囊按钮、`Esc` 关闭、`Enter`/`Space` 确认）；快捷键一览可滚轮浏览完整列表；更新安装确认按钮为“立即安装 / 稍后”；主界面在任一对话框期间被禁用并在关闭后恢复焦点。
- 资源与兼容性：无新增依赖；改动后 release `dimple.exe` 实测 8,644,608 字节（约 8.24 MiB，仍低于 ADR-0082 修订后的 ≤10 MiB 预算）；维持 ADR-0082 的 MSRV 1.89 与 GPUI 内存/线程例外预算；Windows 10 1809 的 GPUI/ICU/D3D11 兼容性仍待实机验证。

## 验证方式

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`repo_checks` 与 `cargo build --release -p dimple-app --locked` 通过。
- 自动测试：`features::dialog::tests::{dialog_geometry_wraps_and_clamps_long_content, scrollable_dialog_uses_wider_layout_and_capped_body, dialog_palette_follows_system_appearance}` 覆盖几何估算/夹取、可滚动宽度与浅深调色板；现有 `Effect::Alert`/`ConfirmUpdateInstall` 状态测试回归通过。
- 实机 release 验证：快捷键一览打开 `560 × 551` 居中对话框，主界面禁用，深色截图确认标题栏/信息蓝图标/分组文本/滚动提示/“关闭”按钮，`Esc`、重新打开与标题栏 `WM_CLOSE` 均关闭并恢复主界面；日志目录不可写触发的启动提醒打开 `440 × 315` 居中警告对话框（“确定”按钮），`Esc` 关闭后主窗口继续显示且 About 弹窗复测正常。更新安装确认弹窗与真正致命启动错误路径、Windows 10 1809/多 DPI 仍待实机复核。

## 回滚与迁移

- 回滚需恢复 `crates/dimple-win/src/dialog.rs` 与 `dimple-win` 模块导出，将 `features::dialog` 调用点改回 `MessageBoxW`，恢复 `Effect::Alert` 无 `scrollable` 的字段与快捷键一览 `queue_info` 路径；GPUI 依赖与 MSRV/预算按 ADR-0082 保留或一并回滚。不涉及数据格式或用户配置迁移。
