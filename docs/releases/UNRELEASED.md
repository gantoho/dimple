# Dimple 未发布变更

> 本文件只收集**尚未发布、尚未打 tag** 的用户可感知改动，不是 GitHub Release 正文，也不参与发布工作流。当前 `v0.1.11` 已发布，其发布说明 [v0.1.11 发布说明](v0.1.11.md) 已冻结，不得再修改；下一版本尚未准备发布说明。
>
> 发布下一版本时，再把本文件内容整理进新的 `docs/releases/v<next>.md`，并同步版本号与 README 当前版本链接；打 tag 发布后该版本文件同样立即冻结。

## 新功能

- **设置页“关于”与 GPUI 模态对话框（ADR-0082）**：设置页固定底栏左侧新增“关于”按钮（fit-content 宽度并参与 Tab 焦点循环），点击后由 **GPUI 0.3.0 + `gpui_platform_windows` 0.3.0（D3D11 后端）** 以原生 `WindowKind::Dialog` 打开模态对话框：系统标题栏“关于 Dimple”与系统关闭按钮、主显示器工作区居中，GPUI Flexbox 客户区 `360 × 304` DIP（外层 `376 × 343` DIP），包含嵌入的 Ferris PNG（经 GPUI 图像管线解码）、DirectWrite 中文标题/说明/版本、两行简介与 GPUI 悬停/按下“关闭”按钮。打开期间主界面保持可见但被 GPUI 禁用；切换到其他应用不自动关闭；支持系统标题栏关闭按钮、底部“关闭”、`Esc`、`Enter`/`Space` 与 `Alt+F4`，关闭后恢复主界面焦点/可用并支持重复打开。GPUI 的 D3D11/DirectWrite/线程池嵌套模态循环仅在对话框打开期间存在，关闭即释放 GPUI Application/GPU/Vsync；未将主界面/截图/工具栏/历史/贴图迁移到 GPUI，无新增配置与持久化。

- **应用内弹窗统一为 GPUI 模态对话框（ADR-0083）**：除 About 外，所有应用内消息/确认/快捷键一览/启动错误弹窗都改为与 About 同形式的 GPUI 0.3.0 `WindowKind::Dialog`：系统标题栏与关闭按钮、主显示器工作区居中、GPUI Flexbox 圆角卡片与浅/深调色板、圆形图标块（信息蓝/警告橙/确认紫）、DirectWrite 文本与自适应宽度胶囊按钮（“确定”/“关闭”/“立即安装 / 稍后”）。快捷键一览使用更宽窗口与可滚动正文及“滚轮滚动查看全部”提示；`Enter`/`Space` 触发主按钮，`Esc`/关闭按钮/标题栏关闭，关闭后恢复 owner 主界面或历史浮层的启用/焦点；`Effect::Alert` 新增 `scrollable` 标记，移除 `dimple-win::dialog` 的 `MessageBoxW` 包装。启动致命错误也通过同一 GPUI 消息弹窗呈现。原生系统文件对话框与托盘/贴图/历史菜单保持不变。

## 修复与改进

- 移除此前临时加入的 Win32 自绘 About 窗口/渲染代码（`WindowKind::About`、`app_ui::about` 与 `AboutUiState`），改由 GPUI 统一实现 About 窗口、布局、文本、图像、焦点与输入；同时移除 `crates/dimple-win/src/dialog.rs` 的 `MessageBoxW` 弹窗模块。
- `crates/dimple-app/build.rs` 改用 `embed_resource::compile_for_everything`，使所有二进制与测试 harness 都携带 Dimple v6 清单；GPUI/AccessKit 导入的 `TaskDialogIndirect` 依赖 Common Controls v6，缺少清单的测试进程会因入口点缺失无法启动。

## 构建与文档

- 新增 workspace/crate 依赖 `gpui 0.3.0`（关闭默认 features）与 `gpui_platform_windows 0.3.0`（`d3d11`）；`Cargo.lock` 更新包含 GPUI/D3D11/DirectWrite/AccessKit/image/rayon 等传递依赖。
- Rust 最低版本（`Cargo.toml` `rust-version`）与 CI MSRV 任务由 1.88 上调为 **1.89**（GPUI 传递依赖要求）；README 技术栈与构建说明同步。
- ADR-0082 重写为 GPUI 决策记录，新增 ADR-0083 记录应用内弹窗统一使用 GPUI；同步架构设计（D2/D3/D9、性能预算、当前实现、Shell 章节）、实施计划、交互规范（7.5）、视觉规范（2.4/2.6）、Windows 兼容性规范、规范追溯表与未发布说明；不修改已冻结的 `v0.1.11` 发布说明。
- 仓库级规范已固化：已经打 tag 或已发布 GitHub Release 的版本说明绝对只读不可修改，编辑前必须核对本地/远端 tag 状态；`repo_checks` 新增 `tagged_release_notes_match_their_tags` 检查本地已打 tag 的发布说明不可变。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`（`dimple-app` 142、`dimple-core` 34、`dimple-render` 53、`dimple-win` 93、`repo_checks` 6，共 328 passed / 25 ignored）与 release 构建通过。
- 资源/预算实测（release）：`dimple.exe` 8,644,608 字节（约 8.24 MiB，预算由 ≤5 MiB 修订为 ≤10 MiB）；托盘启动空闲 private 3.9 MiB / 4 线程；首次打开 About 峰值 private 79.9 MiB / working set 59.3 MiB / 78 线程；关闭后 private 34.9 MiB / 9 线程（DPI 96）。ADR-0082 新增例外预算：About 打开 ≤90 MiB private/≤80 线程，关闭后稳态 ≤40 MiB private/≤12 线程；启动到首次打开前仍 ≤25 MiB。
- 实际启动 release 验证（关于弹窗）：设置页点击“关于”打开 `Zed::Window` GPUI 对话框，外框 `(772,345)-(1148,688)`、外层 `376 × 343`、客户区 `360 × 304`，在 `1920 × 1032` 工作区居中；前台为对话框、主界面可见且 `IsWindowEnabled=false`；截图确认系统标题栏“关于 Dimple”、嵌入 Ferris 图标、中文文本与 GPUI“关闭”按钮；模拟失活后保持打开且主界面仍禁用；`Esc`、底部“关闭”按钮、系统标题栏 `WM_CLOSE` 均关闭并恢复主界面启用/前台焦点；连续第三次打开仍正常。
- 应用内 GPUI 弹窗自动验证：`features::dialog::tests` 覆盖正文换行/高度夹取、快捷键一览可滚动宽度与浅深调色板；既有 `Effect::Alert`/更新确认/快捷键文本/模态事件过滤测试全部回归通过。
- 实际启动 release 验证（应用内弹窗）：快捷键页底栏“快捷键一览”打开 `Zed::Window` GPUI 对话框，外层 `560 × 551`、在 `1920 × 1032` 工作区居中（`(680,241)-(1240,792)`），主界面可见且 `IsWindowEnabled=false`、对话框为前台；深色主题截图确认标题栏“快捷键一览”、信息蓝圆形图标、标题、分组快捷键文本、滚动提示与“关闭”按钮；`Esc`、重新打开及标题栏 `WM_CLOSE` 均关闭并恢复主界面启用/可见。制造日志目录不可写后启动验证 `Effect::Alert`：`Zed::Window` 对话框外层 `440 × 315` 居中（`(740,359)-(1180,674)`），标题“Dimple 启动”、警告橙感叹号、3 行居中正文与“确定”按钮，`Esc` 关闭后主窗口继续正常显示。
- 已知待复核：Windows 10 1809 上 GPUI/ICU（`icuuc.dll`）/D3D11 兼容性、多 DPI 与浅深主题实机界面、Rust 1.89 MSRV CI 验证及安装包冒烟测试；GPUI 仅要求 Rust 最新稳定跟踪，无官方 MSRV 承诺；普通提醒与快捷键一览已完成 release 实机验证；更新安装确认弹窗（“立即安装 / 稍后”）与真正致命启动失败路径的 release 点击/滚动实机验证待补。
