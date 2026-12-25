//! Read-only reference list shared by the hotkey settings page and tray menu.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutItem {
    pub action: &'static str,
    pub keys: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutGroup {
    pub title: &'static str,
    pub items: &'static [ShortcutItem],
}

/// Fixed in-app shortcuts. The five configurable global hotkeys are supplied
/// from live application state instead of being duplicated here.
pub const FIXED_SHORTCUT_GROUPS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "截图与标注",
        items: &[
            ShortcutItem {
                action: "复制",
                keys: "Enter / Ctrl+C",
            },
            ShortcutItem {
                action: "保存",
                keys: "Ctrl+S",
            },
            ShortcutItem {
                action: "贴图并结束",
                keys: "Ctrl+T",
            },
            ShortcutItem {
                action: "撤销",
                keys: "Ctrl+Z",
            },
            ShortcutItem {
                action: "重做",
                keys: "Ctrl+Y / Ctrl+Shift+Z",
            },
            ShortcutItem {
                action: "删除选中标注",
                keys: "Delete",
            },
            ShortcutItem {
                action: "微移指针 1 像素",
                keys: "WASD / 方向键",
            },
            ShortcutItem {
                action: "微移指针 10 像素",
                keys: "Shift+WASD / 方向键",
            },
            ShortcutItem {
                action: "形状 / 角度约束",
                keys: "Shift 拖动",
            },
            ShortcutItem {
                action: "取消 / 返回",
                keys: "Esc",
            },
            ShortcutItem {
                action: "提交文本",
                keys: "Ctrl+Enter",
            },
            ShortcutItem {
                action: "全选文本",
                keys: "Ctrl+A",
            },
            ShortcutItem {
                action: "放大镜切换颜色格式",
                keys: "F（RGB/HEX/HSL/HSV）",
            },
            ShortcutItem {
                action: "复制放大镜颜色值",
                keys: "C",
            },
            ShortcutItem {
                action: "放大镜颜色设为标注色",
                keys: "I",
            },
            ShortcutItem {
                action: "放大镜倍率",
                keys: "滚轮",
            },
            ShortcutItem {
                action: "放大镜平移",
                keys: "Ctrl+滚轮 / Alt+滚轮",
            },
        ],
    },
    ShortcutGroup {
        title: "复制历史浮层",
        items: &[
            ShortcutItem {
                action: "选择条目",
                keys: "↑ / ↓",
            },
            ShortcutItem {
                action: "跳到首/尾条目",
                keys: "Home / End",
            },
            ShortcutItem {
                action: "贴图 / 删除",
                keys: "Enter / Delete",
            },
            ShortcutItem {
                action: "编辑选中文字",
                keys: "F2",
            },
            ShortcutItem {
                action: "取消确认 / 关闭",
                keys: "Esc",
            },
        ],
    },
    ShortcutGroup {
        title: "贴图窗口",
        items: &[
            ShortcutItem {
                action: "缩放 / 透明度",
                keys: "滚轮 / Ctrl+滚轮",
            },
            ShortcutItem {
                action: "复制",
                keys: "Ctrl+C",
            },
            ShortcutItem {
                action: "另存为",
                keys: "Ctrl+S",
            },
            ShortcutItem {
                action: "编辑图片贴图",
                keys: "Ctrl+E",
            },
            ShortcutItem {
                action: "重置 100% 缩放",
                keys: "Ctrl+0",
            },
            ShortcutItem {
                action: "关闭当前贴图",
                keys: "Alt+Shift+D",
            },
        ],
    },
    ShortcutGroup {
        title: "设置与录制",
        items: &[
            ShortcutItem {
                action: "切换控件焦点",
                keys: "Tab / Shift+Tab",
            },
            ShortcutItem {
                action: "激活当前控件",
                keys: "Enter / Space",
            },
            ShortcutItem {
                action: "取消录制",
                keys: "Esc",
            },
            ShortcutItem {
                action: "清空可选热键",
                keys: "Backspace / Delete",
            },
        ],
    },
];

/// Formats the fixed shortcut reference as grouped plain text for a native
/// message dialog (ADR-0048).
pub fn reference_text() -> String {
    let mut text = String::new();
    for (group_index, group) in FIXED_SHORTCUT_GROUPS.iter().enumerate() {
        if group_index > 0 {
            text.push('\n');
        }
        text.push_str(group.title);
        text.push('\n');
        for item in group.items {
            text.push_str("  ");
            text.push_str(item.action);
            text.push_str("    ");
            text.push_str(item.keys);
            text.push('\n');
        }
    }
    text.trim_end().to_owned()
}

/// Number of display rows when every group header and item is expanded.
pub fn fixed_shortcut_row_count() -> usize {
    FIXED_SHORTCUT_GROUPS
        .iter()
        .map(|group| 1 + group.items.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_groups_cover_the_documented_shortcuts() {
        assert!(!FIXED_SHORTCUT_GROUPS.is_empty());
        let mut rows = 0;
        for group in FIXED_SHORTCUT_GROUPS {
            assert!(!group.title.is_empty());
            assert!(!group.items.is_empty());
            for item in group.items {
                assert!(!item.action.is_empty());
                assert!(!item.keys.is_empty());
            }
            rows += 1 + group.items.len();
        }
        assert_eq!(fixed_shortcut_row_count(), rows);
        let text = reference_text();
        for group in FIXED_SHORTCUT_GROUPS {
            assert!(text.contains(group.title));
            for item in group.items {
                assert!(text.contains(item.action));
                assert!(text.contains(item.keys));
            }
        }
        let keys: Vec<&str> = FIXED_SHORTCUT_GROUPS
            .iter()
            .flat_map(|group| group.items.iter())
            .map(|item| item.keys)
            .collect();
        for expected in [
            "Enter / Ctrl+C",
            "Ctrl+S",
            "Ctrl+T",
            "Ctrl+Z",
            "Ctrl+Y / Ctrl+Shift+Z",
            "Delete",
            "WASD / 方向键",
            "Shift+WASD / 方向键",
            "Ctrl+Enter",
            "Ctrl+A",
            "F（RGB/HEX/HSL/HSV）",
            "Ctrl+滚轮 / Alt+滚轮",
            "↑ / ↓",
            "Home / End",
            "F2",
            "Ctrl+C",
            "Ctrl+E",
            "Ctrl+0",
            "Alt+Shift+D",
            "Tab / Shift+Tab",
            "Backspace / Delete",
        ] {
            assert!(
                keys.contains(&expected),
                "missing documented shortcut {expected}"
            );
        }
    }
}
