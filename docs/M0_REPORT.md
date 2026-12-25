# Dimple M0 验证记录

| 项目 | 内容 |
| --- | --- |
| 日期 | 2026-12-18 |
| 对应里程碑 | [实施计划](IMPLEMENTATION_PLAN.md) 的 M0 |
| 结论 | 工程基线与原生风险路径实现完成；部分环境相关验收项仍需人工或独立机器补齐 |

M0 的目标不是交付完整产品，而是验证决定后续架构的工程与平台路径。本报告记录实际实现、可重复的验证、测得的数据和仍未覆盖的部分；不要把“示例跑通”理解成“所有 Windows 组合已验收”。

---

## 1. 测试环境

| 项 | 值 |
| --- | --- |
| 系统 | Windows 11 家庭版，10.0.26300，x64 |
| CPU | Intel Core i5-13600K |
| 显卡 | NVIDIA GeForce GTX 1060 6GB（另有未驱动当前桌面的虚拟显示设备） |
| 显示 | 单显示器，1920×1080，位于 (0,0)，96 DPI |
| Rust | rustc/cargo 1.100.0（stable，x86_64-pc-windows-msvc） |
| Windows SDK | 10.0.22000.0 |
| 网络/依赖 | 开发环境无外网；使用本机 Cargo 缓存，`windows` 0.62.2 |

> 环境限制：本机只有一个 96 DPI 显示器，没有 Windows 10 1809/22H2 环境；DSH 开发沙箱还拒绝了 Rust 子进程对 Temp/AppData 的写操作。这三点直接影响下面的验证边界。只读显示探测显示当前仅有 1 条活动显示路径；环境中未找到可用的 VM/虚拟化命令行工具或 Windows 10 客户机，且无外网可用于下载镜像。

---

## 2. 已实现

### 2.1 工程基线

- Cargo workspace：`dimple-core`、`dimple-win`、`dimple-render`、`dimple-app`；
- `x86_64-pc-windows-msvc` 目标、静态 CRT、Rust 2024 edition；MSRV 声明已因后续 let-chains 用法从初始 1.85 上调为当前 `Cargo.toml` 中的 1.88；
- Release profile：`opt-level="s"`、fat LTO、单代码单元、strip、`panic="abort"`；
- PerMonitorV2 / longPathAware / asInvoker 清单、Windows 10+ 兼容声明、图标、版本资源；
- Release exe 当前 314,368 字节；`dumpbin /dependents` 未见 VCRUNTIME/UCRT 动态依赖；`mt.exe` 可读出清单；
- 本文件所在的机器上，`cargo build --release` 成功，manifest / version info 均已嵌入。

### 2.2 `dimple-core`

- 物理像素半开矩形、点与尺寸类型，含负坐标、边界、反向拖拽和选区裁剪测试；
- 唯一的 BGRA8 预乘 alpha、自上而下、紧密打包的 `Bitmap`；
- 尺寸溢出、缓冲长度校验、选区裁剪；当前 10 个单元测试通过。

### 2.3 `dimple-win`

- STA COM 生命周期守卫；
- Known Folder 路径解析：`%LOCALAPPDATA%\Dimple`；
- 显示器枚举、物理边界、工作区、逐显示器 DPI；
- GDI 抓屏：按显示器/按矩形抓取，抓取线程可用，输出不透明 BGRA；
- 原生窗口宿主：
  - 每窗口事件队列，窗口过程不调用应用处理器；
  - 支持遮罩、贴图、普通窗口；鼠标捕获、键盘、关闭和子控件命令事件；
  - 消息循环在处理后分派事件，避免在 Win32 窗口过程里重入 App 状态；
- 分层窗口：`UpdateLayeredWindow` + 预乘 alpha；
- 子控件：原生 EDIT（多行、IME 可用）与 BUTTON；
- 保留底层 GDI 对象 RAII 守卫；不使用未封装的 GDI 句柄。

### 2.4 `dimple-render`

- 硬件 D3D11 优先、失败回退 WARP 的 `GpuContext`；
- DXGI 1.2 swap chain（`DXGI_SWAP_EFFECT_FLIP_DISCARD`、BGRA8）；
- Direct2D 1.1 设备上下文、像素单位模式、DirectWrite 工厂；
- 遮罩渲染器：上传冻结帧、绘制截图、暗化、选区重绘、2px 边框、Present、resize、设备丢失判定；
- 单位测试含 WARP 设备栈创建、DXGI/D2D 设备丢失错误分类（通过）；
- 集成验证：在隐藏窗口上建立完整 GPU 栈、上传并 Present 一帧，释放全部 GPU 对象，再仅凭 CPU 帧重建 GPU 栈并重新 Present（通过，0.29 秒）。该测试覆盖“设备丢失后从 CPU 状态重建”的资源路径，但不是实际 TDR 注入。

### 2.5 `dimple-app` 基础

- JSON 配置：默认组合热键、缺失字段容错、原子写入、损坏文件备份后回退；
- 大小轮转文件日志（1 MiB、3 个历史文件），不记录截图数据；
- 日志初始化失败为非致命：应用仍能启动，错误存入 `AppContext.logging_error` 并输出到 stderr；尚未有 UI 可展示它；
- 当前 `dimple.exe` 是 M0 诊断入口，初始化后退出；托盘/热键/截图尚未接入；
- 配置与日志单元测试共 6 个，使用 workspace 内临时目录，避开开发沙箱对 Temp 的写入限制。

---

## 3. 技术验证结果

### 3.1 Spike A/C：每显示器冻结遮罩 + D3D11/DXGI/D2D

> 历史说明：原验证示例 `crates/dimple-app/examples/overlay_spike.rs` 已按仓库清理要求移除；下列结果为当时的验证记录，遮罩与 GPU 路径现已接入产品截图会话。

示例：`crates/dimple-app/examples/overlay_spike.rs`（已移除）。

历史运行步骤（示例已移除，仅作记录；本机使用 `--offline` 仅为绕过无外网）：

```text
cargo run -p dimple-app --example overlay_spike --offline
```

当时设置 `DIMPLE_SPIKE_HOLD_MS=1500` 可自动关闭，否则等待 Esc 或关闭请求。

本机实际结果：

- 枚举到 1 台显示器：`1920x1080 at (0,0), dpi=96`；
- 抓屏帧与显示器物理尺寸相等；
- 创建 D3D11 设备成功，使用硬件路径；
- 每个显示器建立独立遮罩，显示冻结帧；
- 至少成功 Present 一帧（自动关闭前 `rendered frames: 1`）；
- WARP 设备栈由单元测试建立成功；
- 设备丢失错误分类单元测试通过；
- 隐藏窗口上的完整 GPU 栈“渲染 → 释放 → 仅凭 CPU 帧重建并重新 Present”集成测试通过。

测得耗时（单机、单显示器、空载、从进程内计时开始）：

| 构建 | 抓屏 | GPU 设备创建 | 进程内到首帧 | 进程总时间（含 1500ms 保持） |
| --- | --- | --- | --- | --- |
| Debug | 52 ms | 145 ms | 226 ms | 1711 ms |
| Release | 30 ms | 144 ms | 207 ms | 1691 ms |

这些数值只说明路径可用，用来建立后续性能基线；它们**不是**热键到遮罩指标，也不包含 M1 托盘、热键注册和空闲状态下的设备重建区别。M0 尚未实现托盘常驻，因此还没有空闲 GPU 释放后内存数据，也没有真正的热键计时。

未覆盖：

- 多显示器、混合 DPI、负坐标布局 —— 本机只有一台 96 DPI 显示器；
- 用真实鼠标完成选区拖拽 —— 选区几何的单像素点击、反向拖拽、越界裁剪和越界点击已有单元测试，但本环境的自动化 GUI 注入不可靠，实际鼠标链路仍需人工按测试矩阵复核；
- 真实设备丢失/TDR 时的在线自动切换 —— 错误分类和完整 GPU 栈重建已验证；把重建流程实时接入多窗口遮罩会话并在设备丢失后恢复当前选区尚未实现（计划在 M2 完成故障注入与自动重建验证）；
- 设备创建失败时实际回退 WARP 的端到端路径 —— 硬件正常时无法自然触发，仅验证了 WARP 设备本身可创建。

### 3.2 Spike B：分层贴图窗口

> 历史说明：原验证示例 `crates/dimple-app/examples/pin_spike.rs` 已按仓库清理要求移除；下列结果为当时的验证记录，贴图窗口、阴影帧、菜单与剪贴板入口现已按 ADR-0019 接入产品路径。

示例：`crates/dimple-app/examples/pin_spike.rs`（已移除）。

- 生成带圆角、阴影和透明边缘的预乘 BGRA 示例图；
- 使用 `WindowKind::Pin` 建立 `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` 窗口；
- `UpdateLayeredWindow` 返回成功，示例可自动关闭并正常退出；
- 鼠标拖动通过 UI 线程移动窗口，不重新采样源图。

未覆盖：

- 人工目视确认透明边缘、阴影、不出现在任务栏/Alt-Tab 以及拖动时无鬼影；
- 从截图结果创建贴图的 D2D 离屏合成路径（生产 M4 实现；当前 spike 的示例图是 CPU 生成的，用来隔离分层窗口风险）；
- 生产要求的贴图右键菜单、缩放与资源回收。

### 3.3 Spike D：原生 EDIT 与中文 IME 输入基础

> 历史说明：原验证示例 `crates/dimple-app/examples/ime_spike.rs` 已按仓库清理要求移除；原生 EDIT 控件封装保留在 `dimple-win::controls`，文本工具仍待接入。

示例：`crates/dimple-app/examples/ime_spike.rs`（已移除）。

- 创建标准窗口、原生多行 EDIT 和“提交”按钮；
- 示例可启动、接收窗口事件并正常退出；
- 提交动作从 EDIT 读取 Unicode 文本并打印为 UTF-8；
- 原生控件 Unicode 往返单元测试通过（中文与 Emoji），按钮标签读取通过；
- 没有自行实现 IME，输入法组合、候选窗和文本选区由系统 EDIT 承担（与架构一致）。

未覆盖：

- 在真实中文输入法下实际完成组合输入并点击提交 —— 需要人工测试；Unicode 往返测试不能替代 IME 组合验证；
- 自动化的窗口查找/输入注入在本开发环境中不稳定，因此没有把“能启动”当成“IME 已验证”。

---

## 4. M0 退出条件对照

| M0 条件 | 状态 |
| --- | --- |
| Windows 10 1809 与 Windows 11 上 release 构建启动 | 只在 Windows 11 26300 上完成；Windows 10 待独立机器验证 |
| A–D 有可运行最小证明 | 原示例均已验证并在清理中移除；A/B/D 对应基础已进入产品路径（截图会话、贴图、原生控件保留）；A 的真实鼠标选区、B 的目视透明、C 的在线 TDR 自动恢复、D 的真实中文 IME 及文本工具仍有手工/环境缺口 |
| 记录 GPU 上下文释放后内存与热键到遮罩初步耗时 | 尚未达成；需要 M1 常驻外壳后才能测空闲/热键路径 |
| 记录 DPI、版本、贴图 alpha 的已知坑和测试方法 | 已记录方法与环境边界；多屏混合 DPI 尚未实机覆盖 |
| 不引入永久调试面板、开关和额外运行时依赖 | 原示例使用过的 `DIMPLE_SPIKE_HOLD_MS` 已随示例一起移除；应用本身无该开关 |

当前自动化测试汇总（包含后续产品切片新增的裁剪、DIBV5、WIC PNG、NOTIFYICONDATAW 布局、热键解析与默认组合、命令行、单实例、开机自启命令格式、顶层窗口命中与分类、保存提示/路径/worker、标注图元、最终图栅格化、工具栏布局/渲染、窗口 owner 关系、选区移动/缩放手柄与图元锚定以及隐藏界面/配置字段测试）：默认测试 67 项通过、6 项标记为需要交互式 Windows 桌面的测试（`-- --ignored`）单独运行全部通过。详细命令见 [README](../README.md)。

因此：**M0 的工程实现已完成，但还不能宣布 M0 验收全部通过。** 在进入 M1 之前，至少应在一台多屏混合 DPI 的 Windows 10 和 Windows 11 机器上按 [Windows 兼容性规范](WINDOWS_COMPATIBILITY.md) 的矩阵重跑 A/B/D，并做文档补记。

---

## 5. 已知环境问题

- 当前工作区（本仓库目录）及其构建产物曾带有 `Low Mandatory Level`，因此从 `target` 直接启动的 `dimple.exe` 进程是 Low integrity（token `S-1-16-4096`），即使通过 Explorer、CMD 或 DSH 启动也一样；这些目录的 ACL 正常（当前用户拥有完全控制），Explorer 和用户 PowerShell 本身为 Medium integrity。将 release exe 复制到普通用户目录（例如 `%LOCALAPPDATA%\Programs\Dimple`）后，新文件不再继承该低完整性标签，进程变为 Medium，桌面 PNG 保存和 `settings.json` 保存均已实测成功。因此：
  - 生产代码仍使用 Known Folder，不改变数据位置；
  - 单元测试把文件写到 workspace 的 `target/test-tmp`；
  - 从 `target` 启动时文件日志不可用，但继续运行；以 Medium 副本运行时数据目录和配置写入正常；
  - 真实构建/安装环境仍需按 Windows 完整性标签验证；不要把修改产品数据路径当作绕过手段。
- 本机只有一个活动显示输出（`QueryDisplayConfig` 返回 1 条活动路径），无法构造多屏混合 DPI 环境；没有可用的 Windows 10 客户机/VM 环境。未通过修改显示拓扑、注册表或虚拟机配置来强行制造环境。
- 输入法探测只发现一个键盘布局（0x08040804，中文）。原生 EDIT/Unicode 往返已验证，但跨进程、后台窗口的键盘输入无法可靠模拟真实中文输入法的前台组合输入；因此真实 IME 组合验证仍需人工在交互桌面上完成。
- M0 的可执行程序很小，是因为还没有链接产品界面与托盘；**314 KB 不能当作 v1 最终体积**。

---

## 6. 下一步

1. 在具备 Windows 10 1809 / Windows 11 和多屏混合 DPI 的环境完成 M0 手工矩阵，补记结果；
2. 按计划进入 M1：托盘、单实例、全局热键、设置持久化和开机自启；
3. 在 M2 把遮罩会话、截图、剪贴板发布和 GPU 资源生命周期接入真实应用，并补设备丢失/重建测试；
4. 在后续阶段用最终产品而不是已移除的 spike 示例复核性能预算和空闲内存。

---

## 7. 外部环境验收清单

以下项目无法在当前单显示器 Windows 11 开发环境完成，需在至少一台 Windows 10 1809 x64、一台 Windows 10 22H2 x64 和一台 Windows 11 x64 机器上执行。多屏机器应包含不同缩放比例（如 100% + 150%）。

| 检查 | 步骤 | 通过标准 |
| --- | --- | --- |
| 最低系统启动 | 运行 `cargo build --release` 后启动 `target\release\dimple.exe` | 正常启动/退出，不出现缺失导出或加载失败；有可用 AppData 时生成诊断日志 |
| 多屏遮罩 | 在多屏混合 DPI 机器启动产品并触发 `Alt+D` 截图 | 每屏显示冻结帧；显示尺寸与物理分辨率一致；在任一台显示器内拖拽时选区不跨屏；负坐标屏不偏移 |
| 选区显示 | 在遮罩中用鼠标框选一块区域 | 选择框只出现在起始显示器内，选区内图像不暗化、选区外暗化 |
| 贴图透明 | 用产品创建贴图（截图 `Ctrl+T` 或剪贴板图片 `Alt+P`）并观察、拖动 | 阴影平滑、无方角黑边；贴图置顶；不出现在任务栏/Alt-Tab；拖动无残影；复制/另存为不含阴影 |
| 中文输入法 | 文本工具接入后，用系统中文输入法输入一段中文并提交 | 已提交文本与输入一致，包括 IME 组合后的中文 |
| 真实日志/配置路径 | 在没有 DSH 文件沙箱限制的真实用户桌面运行 release 程序 | `%LOCALAPPDATA%\Dimple\logs\dimple.log` 可用；后续 M1 再验证设置持久化 |
| 显卡回退与丢失 | 在可禁用独立显卡/强制 WARP 的测试机或 M2 故障注入中运行遮罩示例 | 设备创建失败能回退 WARP；设备丢失后能从 CPU 帧重建并继续显示 |

完成这些项目后，把系统版本、显示器拓扑、缩放比例、输入法名称和结果补记到本文件；M0 的结论才可从“工程实现完成”提升为“验收通过”。
