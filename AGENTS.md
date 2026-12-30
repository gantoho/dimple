# 仓库工作约束

本文件是进入仓库后的最短规则摘要，适用于人、编码代理和后续会话。完整规则以 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 为准。

## 开始工作前

1. 阅读 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)、[docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md)、[docs/INTERACTION_SPEC.md](docs/INTERACTION_SPEC.md) 和 [docs/WINDOWS_COMPATIBILITY.md](docs/WINDOWS_COMPATIBILITY.md)。
2. 确认当前工作属于实施计划中的哪个里程碑。不要顺手实现后续里程碑或 v1 范围外功能。
3. 若任务会改变架构决定，先按 [docs/adr/TEMPLATE.md](docs/adr/TEMPLATE.md) 写 ADR，同步更新架构与实施计划，再写代码。改变用户可见行为前先对照交互规范；改变平台能力使用方式前先对照兼容性规范。

## 不可破坏的架构约束

- **平台**：只做 Windows，最低 Windows 10 1809 x64，兼容 Windows 11。不得引入跨平台 UI 抽象或未检查的 Win32 API。
- **技术栈**：Rust + Win32 + Direct2D/DirectWrite/WIC。未经 ADR 不引入 WebView、Qt、Electron、Tauri、通用 Rust GUI 框架或异步运行时。**唯一例外（ADR-0082、ADR-0083）**：仅“关于”及所有应用内消息/确认/快捷键一览/启动错误模态对话框使用 `gpui 0.3.0` + `gpui_platform_windows 0.3.0`（D3D11 后端）；不得扩散到主界面、截图、工具栏、历史或贴图，也不引入 Tokio。
- **范围**：v1 不支持跨显示器框选。不要实现跨屏交互；但不要把输出模型限制成永远只有一个区域。
- **进程/线程**：单进程；UI 线程拥有窗口、App 状态、Direct2D 和剪贴板操作；抓屏/编码在工作线程。不创建无界线程，不阻塞 UI 线程等待后台任务。
- **分层**：`dimple-core` 不依赖 Win32 或窗口句柄；原始 `unsafe` 和 Win32/COM 调用只放在 `dimple-win`、`dimple-render`。`dimple-win` 与 `dimple-render` 不互相依赖。
- **坐标**：图像像素永远使用物理像素；DPI/DIP 只影响窗口和界面外壳，不重新采样截图。选区是整数物理像素、半开区间。
- **弹性布局与原生覆盖控件**：自绘界面与其上的原生控件必须使用同一套实测弹性布局。文字按钮按当前 DPI 和当前标签以 fit-content 实测宽度，不得用固定宽度塞入会变化的文字；任何会改变布局的状态变化（二次确认文案、搜索过滤、条目数量、紧凑高度、DPI、主题等）都必须重新计算布局，并同步移动/缩放原生 EDIT 等覆盖窗口，不能只在首次打开时定位。窗口、页面、浮层、按钮及原生覆盖区域必须在相关状态切换和多 DPI 下有边界包含/不重叠回归测试，并实际启动 release 程序复核界面，不能再出现文字裁切、控件重叠或覆盖。
- **重入**：不持有 App 可变借用的同时进入菜单、文件对话框、输入法等 Win32 嵌套消息循环。通过事件队列/Effect 和显式模态模式处理。
- **资源**：启动到托盘不创建 GPU 设备；无截图会话时释放全屏位图和 GPU 资源；撤销栈不保存整图快照；空闲不保留截图历史。
- **范围与网络**：v1 无 OCR/录屏/云同步；除 ADR-0024 的更新通道外无网络功能。不要默认加入范围外功能。
- **剪贴板**：只由 UI 线程读写；一次发布 DIBV5 与 PNG；不使用延迟渲染；准备期间检查剪贴板是否被其他程序改写。
- **兼容性**：优先能力探测；Windows 11 专有视觉功能可失败回退；最低版本检查由集中的兼容层负责。API 最低版本、动态加载和禁止的静态导入以 Windows 兼容性规范为准。
- **交互**：默认截图 `Alt+Q`、剪贴板贴图 `Alt+E`、历史浮层 `Alt+V`、主窗口 `Alt+W`、关闭全部贴图 `Alt+D`、设置 `Alt+S`；截图模式下悬停识别并高亮顶层窗口、单击选中，拖动仍手动框选（不做窗口内控件识别或拖拽吸附）；截图会话期间重复触发热键被忽略；复制/保存只有在真正完成后才关闭截图，且不覆盖已变化的剪贴板。完整行为以交互规范为准。

## 交付要求

- 预期错误返回 `Result`，不通过 panic 或静默吞错处理。
- 资源和取消路径必须可释放；失败时不能留下半提交的数据。
- 改动需通过 `cargo fmt`、`cargo clippy`、测试和 release 构建；需要桌面环境的测试单独标记并在 Windows 上执行。
- 性能/体积/内存变化要有测量；不要用未经验证的假设让预算失效。
- 测试中需要临时文件时，优先写到 workspace 的 target 临时目录（如 `CARGO_TARGET_TMPDIR`）。如果构建产物或工作区继承了 `Low Mandatory Level`，Windows 会以低完整性运行它并拒绝写 Temp、AppData、桌面、图片、文档；需要验证真实用户目录时，把 exe 复制到普通用户目录（如 `%LOCALAPPDATA%\Programs\Dimple`）后运行。不要因此改变产品使用 Known Folder 的真实路径。
- 行为变化同步更新相关文档；架构变化必须有 ADR。不要先写代码再补架构说明。

## 发布说明规则

- **已经打了 tag（或已发布 GitHub Release）的版本说明绝对不可再修改**：`docs/releases/v<version>.md` 是对应 tag 的 GitHub Release 正文快照，发布后即冻结为只读历史记录。禁止任何写入或提交，包括补写后续修复/功能、更新测试数量/exe 大小/已知问题/交付物，以及错别字、格式、链接或换行整理；修改前必须先核对 `git tag --list "v<version>"` 与远端 tag/GitHub Release 状态，本地缺少 tag 不代表未发布；发现已冻结说明有误时只能在新版本说明或 `UNRELEASED.md` 记录勘误。例如 `v0.1.11`、`v0.1.10` 及更早的已发布版本都适用。
- 尚未发布的新功能、修复、改进和验证结论先写入 [docs/releases/UNRELEASED.md](docs/releases/UNRELEASED.md)，不要提前写进当前已发布版本。
- 准备发布新版本时，才把未发布内容整理进新的 `docs/releases/v<next>.md`，并同步 `Cargo.toml`/资源版本与 README 的当前版本链接；打 tag 发布后该版本文件同样立即冻结。

## 运行时注意

- 交互规范已经建立。实现功能前对照其中的默认热键、状态转换、复制/保存语义和贴图操作；不要自行选择与它冲突的默认行为。
- 视觉规范见 [docs/VISUAL_SPEC.md](docs/VISUAL_SPEC.md)；工具栏布局、配色、图标、字体等按该规范实现，不要改变交互规范和架构中的语义。遇到规范未覆盖的新行为，先补文档再固化实现。
