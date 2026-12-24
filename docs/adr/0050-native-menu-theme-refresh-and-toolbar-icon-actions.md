# ADR-0050：原生菜单主题刷新补全与工具栏动作图标统一

- **状态**：已接受
- **日期**：2026-12-24
- **决策者**：用户反馈驱动（原生菜单主题仍与主界面不一致；工具栏“保存/贴图/复制/取消”风格不统一）
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性规范](../WINDOWS_COMPATIBILITY.md)、[ADR-0019](0019-pin-desktop-sticker.md)、[ADR-0048](0048-native-reminders-immediate-settings-and-continuous-loupe.md)、[ADR-0049](0049-history-thumbnail-list-preview-zoom-and-copy-menu.md)
- **影响范围**：`dimple-win::theme`（uxtheme 调用序列与宿主窗口主题）、`dimple-win::{tray,pin,history_menu}`（显示前准备主题）、`dimple-app::ui::toolbar`（动作按钮样式与布局）

## 背景与问题

1. ADR-0048 通过 `SetPreferredAppMode` + `FlushMenuThemes` 尝试让原生菜单跟随系统主题，但实际在 Windows 11 上仍未生效：切换主题后菜单缓存不会自动刷新，且 uxtheme 依据菜单宿主窗口的视觉样式绘制菜单，仅设置进程模式不足以让托盘、贴图、复制历史菜单与主界面深浅主题保持一致。
2. ADR-0019/ADR-0049 让“贴图”“复制”使用带文字的 primary 按钮，“保存”“取消”为纯图标次级按钮，导致动作组视觉不统一；用户要求统一使用图标。

## 决定

1. **原生菜单主题补全**：
   - `theme::apply_menu_theme` 在调用 `SetPreferredAppMode` 后调用 `RefreshImmersiveColorPolicyState`（uxtheme ordinal 104）再调用 `FlushMenuThemes`（ordinal 136）；切入 `ForceLight` 前先切到 `AllowDark` 并刷新一次，规避部分 Windows 构建直接切换浅色失效的问题。
   - 新增 `theme::prepare_menu_theme(owner)`：每次显示托盘、贴图、复制历史原生菜单前重新读取系统主题，应用进程菜单模式并对宿主窗口调用 `AllowDarkModeForWindow`（ordinal 133）与 `SetWindowTheme("DarkMode_Explorer"/空)`，随后再创建并弹出菜单。
   - 所有未文档化导出继续通过 `GetProcAddress` 动态解析并进程级缓存，导出缺失或调用失败时回退系统默认菜单外观；`SetWindowTheme` 为 Vista+ 文档 API，静态使用。
2. **工具栏动作图标统一**：
   - 动作组“保存、贴图、复制、取消”四个按钮统一为 `32 × 32 DIP` 纯图标次级按钮：不显示文字、不使用 primary 强调填充，悬停/按下使用通用按钮底色。
   - 顺序保持 ADR-0049 后续调整后的“保存、贴图、复制、取消”；主行总宽 96 DPI 为 `662 DIP`（192 DPI 为 `1324 DIP`）。

## 理由

- `RefreshImmersiveColorPolicyState` 驱动 uxtheme 重新评估主题策略，`SetWindowTheme` 让菜单宿主窗口进入暗色视觉样式；二者与 `FlushMenuThemes` 组合才能覆盖主题切换与不同宿主窗口。
- 托盘、贴图、历史菜单共用同一准备函数，避免各入口主题行为漂移；保留原生菜单与系统键盘/辅助功能。
- 图标统一后动作组不再混用带文字主按钮与纯图标次级按钮，工具栏更紧凑且风格一致。

## 备选方案

- **改回自绘菜单或 owner-draw 菜单**：失去系统原生菜单行为、主题与可访问性，且不符合 ADR-0048 的原生菜单方向，不采用。
- **仅在启动/收到 `WM_SETTINGCHANGE` 时更新全局模式**：主窗口隐藏或未收到广播时菜单仍可能使用旧主题，改为每次弹出前准备更可靠。
- **仅保留“贴图/复制”文字并给“保存”也加文字**：会显著加宽工具栏且仍与纯图标工具按钮不统一，不采用。

## 影响

- 用户可见：原生菜单在浅/深主题切换后与主界面保持一致；工具栏动作组四个按钮统一为纯图标风格，主行宽由 `742 DIP` 收窄为 `662 DIP`。
- 模块：`dimple-win::theme` 增加 ordinal 104 与宿主窗口主题处理；`tray`/`pin`/`history_menu` 在显示前调用准备函数；`toolbar` 移除“贴图/复制”文字宽度常量与 primary 标记。
- 兼容性：`SetPreferredAppMode` 等仍为动态能力探测；最低系统版本不变；Windows 10 1809 的 ordinal 135 语义差异回退为跟随系统模式。

## 验证方式

- 单测：`theme` 模式映射、工具栏按钮顺序/尺寸/无文字/无 primary、宽度断言。
- `cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建。
- 桌面手测：系统浅/深主题下打开托盘、贴图、复制历史右键菜单观察菜单背景与文字颜色；切换主题后再次打开菜单；工具栏动作组图标样式与悬停/按下反馈。

## 回滚或迁移

- 无配置或数据格式变更。回滚需恢复主题准备函数调用、工具栏文字/primary 标记与文档测试。
