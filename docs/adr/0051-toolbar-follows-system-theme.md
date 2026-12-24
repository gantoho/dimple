# ADR-0051：截图工具栏跟随系统浅/深主题

- **状态**：已接受
- **日期**：2026-12-24
- **决策者**：用户反馈驱动（主窗口为浅色主题时截图工具栏仍固定深色，与主界面不一致）
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)、[Windows 兼容性规范](../WINDOWS_COMPATIBILITY.md)、[ADR-0004](0004-toolbar-visual-interaction-redesign.md)、[ADR-0018](0018-main-window-dark-theme-and-dual-hotkey-layout.md)、[ADR-0047](0047-mobile-os-style-main-window.md)、[ADR-0050](0050-native-menu-theme-refresh-and-toolbar-icon-actions.md)
- **影响范围**：`dimple-win::toolbar`（主题化调色板与渲染）、`dimple-app::features::editor`（传入当前主题）、`dimple-app::features::shell`（主题变化时重绘工具栏）

## 背景与问题

主窗口已按系统 `AppsUseLightTheme` 在浅色/深色主题间切换（ADR-0018、ADR-0047），但截图工具栏渲染器仍使用一组固定的深色颜色常量；当系统处于浅色主题时，遮罩上的工具栏与主窗口外观明显割裂。

## 决定

1. **工具栏调色板按主题选择**：`dimple-win::toolbar` 使用 `Theme`（`Light`/`Dark`）选择工具栏调色板。深色主题保留既有深色配色；浅色主题使用白底圆角卡片、浅灰边框/悬停底色、深色图标与次级文本、同一强调色与取消红色语义，与主窗口浅色配色保持一致。
2. **渲染接口显式携带主题**：`ToolbarSurface` 增加 `theme: Theme` 字段；`dimple-app` 在渲染截图工具栏时传入当前 `App.theme`。
3. **主题切换实时重绘**：`refresh_theme()` 更新 `App.theme` 后，如截图工具栏正在显示，立即重新渲染并提交工具栏位图，使已打开的截图会话无需等待重新进入编辑态。
4. 工具栏的尺寸、布局、按钮顺序、图标统一风格与交互语义不变（ADR-0049、ADR-0050）；复制历史浮层仍保持深色前景配色不变（ADR-0049）。

## 理由

- 工具栏属于应用自绘界面外壳，和主窗口一样跟随系统应用主题可消除浅色系统下的视觉割裂。
- 显式传入 `Theme` 而非在 `dimple-win::toolbar` 内读取注册表，保持渲染函数可测试、无隐式全局状态，并与 `app_ui` 的主题来源一致。
- 浅色主题仍使用足够对比度的文本/图标与强调色，工具栏在冻结截图之上保持清晰可辨。

## 备选方案

- **保持工具栏固定深色**：用户已明确反馈与主界面主题不一致，不采用。
- **工具栏始终半透明模糊取色**：需要 DWM 模糊/实时采样能力，Windows 10 1809 支持与性能/确定性风险高，不采用。
- **自定义应用内主题开关**：与主窗口只跟随系统主题的既有决定（ADR-0018）冲突，不采用。

## 影响

- 用户可见：浅色系统主题下截图工具栏显示为浅色圆角卡片与深色图标；深色系统主题保持原有深色外观；系统主题切换时可见工具栏立即更新。
- 模块：`toolbar` 以 `ToolbarColors` 替换固定颜色常量并按 `ToolbarSurface::theme` 渲染；`editor` 传入当前主题；`shell::refresh_theme` 触发工具栏重绘。
- 兼容性：无新增 Win32 API，主题来源仍为既有 `dimple_win::theme::system_theme()`，最低系统版本不变。

## 验证方式

- 单测：工具栏深/浅主题渲染（浅色卡片近白、图标为深色；既有深色渲染、样式面板、取色器与滑块测试保持通过）；应用布局测试保持通过。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建。
- 桌面手测：系统浅色/深色主题下进入截图编辑态观察工具栏主行与颜色/线宽面板；切换系统主题时观察已显示工具栏是否实时重绘。

## 回滚或迁移

- 无配置或数据格式变更。回滚需移除 `ToolbarSurface::theme` 与浅色调色板，并恢复固定深色常量及文档测试。
