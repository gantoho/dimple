# Dimple 未发布变更

> 本文件只收集**尚未发布、尚未打 tag** 的用户可感知改动，不是 GitHub Release 正文，也不参与发布工作流。当前 `Cargo.toml` 版本为 `v0.1.11`，已整理的待发布说明见 [v0.1.11 发布说明](v0.1.11.md)；`v0.1.10` 及更早的已发布说明已随 tag 冻结，不得再修改。
>
> `v0.1.11` 发布前的补充改动可继续纳入该版本说明；打 tag 发布后 `v0.1.11.md` 立即冻结，下一轮尚未发布的新功能、修复、改进和验证结论写回本文件。

## 修复与改进

- 发布版启动失败时显示原生错误提示框，不再只写入无控制台的 stderr。
- 修复自动更新器启动时 `STARTUPINFOW.cb` 未初始化导致 `CreateProcessW` 始终失败的问题；回退启动路径会重建被系统改写过的命令行缓冲区。
- 保存图片对话框改用系统现代 `IFileSaveDialog`，与兼容性规范一致。
- 自绘工具栏、主窗口与历史面板在 GDI 批量绘制与直接读写 DIB 像素之间同步刷新，避免偶发文字/圆角缺失；修复 DIB 创建失败路径上的位图句柄泄漏。
- 截图会话在复制/保存阶段失去焦点时按交互规范取消；历史图片编辑遇到条目删除、清空、保留策略淘汰或菜单切换时清理过期编辑状态。
- 历史图片编辑提交遇到预算淘汰时回滚到原条目，避免原图丢失和半提交状态；保留策略淘汰条目时取消对应的待处理复制/编辑任务。
- 修复取消保存时 UI 与工作线程竞态可能遗留临时 PNG 与恢复标记的问题，退出时也会等待历史保存任务完成清理。
- 改进文本输入子类安装/清理失败路径、Known Folder 空指针防护，并缓存单实例注册消息查询。
- 优化自绘 GUI 抗锯齿（ADR-0079）：新增 `dimple-win::raster` 解析覆盖率栅格器，为圆角卡片、胶囊按钮、边框、椭圆与矢量图标提供平滑边缘（包括 4K 历史浮层 1× 快速路径与紧凑剪贴板）；主窗口/快捷键/设置页文字改为降采样后按原生分辨率 ClearType 绘制，并按原生字体度量计算 fit-content 按钮宽度，避免标签裁切；工具栏、历史浮层等分层窗口继续使用超采样灰度抗锯齿文本，不增加常驻 GPU/COM 或线程。
- 优化截屏与贴图交互性能：GDI 抓屏直接使用 DIB section 并单次拷贝，去掉兼容位图与 `GetDIBits` 中间步骤；贴图、工具栏和历史浮层复用分层窗口 DIB/内存 DC，贴图透明度变化只更新 `UpdateLayeredWindow` 常量 alpha，不再重建位图或复制整帧；贴图拖动使用无尺寸变更的 `SetWindowPos` 并跳过重复位置；连续同窗口鼠标移动事件合并为最新位置；贴图阴影帧合成改为整行拷贝图像、仅对边缘环计算阴影，1:1 缩放路径避免整图克隆，并移除贴图状态中的重复整帧位图缓存（仅保留分层 DIB）。

## 构建与文档

- 将文档链接、发布说明/版本资源、crate 依赖方向和 `unsafe` 边界校验收敛为 `cargo test` 集成测试（`crates/dimple-app/tests/repo_checks.rs`），CI/Release 不再新增 PowerShell 脚本；Cargo 命令全部加 `--locked`，并新增并发控制与权限收敛。
- 修正 `AGENTS.md` 默认热键与视觉规范状态，修复 11 篇 ADR 中的失效相对链接。
- 本地校验通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`（314 passed / 25 ignored）、`cargo build --release -p dimple-app --locked`；另在交互式桌面执行了 `capture_gdi::tests::captures_each_monitor_with_matching_dimensions`（1 项 ignored 测试）验证新抓屏路径；`render_pin_frame` 1080p 微基准从 P50 2.79 ms / P95 2.92 ms 降至 P50 1.84 ms / P95 2.08 ms。
