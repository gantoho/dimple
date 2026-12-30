//! Toolbar control layout and hit-testing helpers.

use dimple_core::{PointI, RectI};
use dimple_win::layered::LayeredWindowSurface;
use dimple_win::toolbar::ToolbarIcon;
use dimple_win::window::{Window, WindowHandle};

use crate::app::features::editor::{
    ANNOTATION_PRESET_COLORS, ANNOTATION_STROKE_WIDTH_MAX_DIP, ANNOTATION_STROKE_WIDTH_MIN_DIP,
    ANNOTATION_STROKE_WIDTH_PRESETS_DIP, AnnotationTool, StylePanelKind, ToolbarCommand,
    ToolbarHit,
};
use crate::app::scale_dip;

pub(in crate::app) const TOOLBAR_TITLE: &str = "Dimple 工具栏";

pub(in crate::app) const TOOLBAR_HEIGHT_DIP: i32 = 44;

pub(in crate::app) const TOOLBAR_PADDING_DIP: i32 = 6;

pub(in crate::app) const TOOLBAR_GAP_DIP: i32 = 2;

pub(in crate::app) const TOOLBAR_GROUP_GAP_DIP: i32 = 10;

pub(in crate::app) const TOOLBAR_BUTTON_SIZE_DIP: i32 = 32;

pub(in crate::app) const TOOLBAR_COLOR_WIDTH_DIP: i32 = 34;

pub(in crate::app) const TOOLBAR_STROKE_WIDTH_DIP: i32 = 38;

pub(in crate::app) const TOOLBAR_PANEL_GAP_DIP: i32 = 6;

pub(in crate::app) const TOOLBAR_PANEL_PADDING_DIP: i32 = 10;

pub(in crate::app) const TOOLBAR_PANEL_TOP_PADDING_DIP: i32 = 8;

pub(in crate::app) const TOOLBAR_PANEL_TITLE_HEIGHT_DIP: i32 = 16;

pub(in crate::app) const TOOLBAR_PANEL_TITLE_GAP_DIP: i32 = 4;

pub(in crate::app) const TOOLBAR_PANEL_ITEM_HEIGHT_DIP: i32 = 28;

pub(in crate::app) const TOOLBAR_PANEL_BOTTOM_PADDING_DIP: i32 = 8;

pub(in crate::app) const TOOLBAR_SWATCH_CELL_DIP: i32 = 26;

pub(in crate::app) const TOOLBAR_SWATCH_GAP_DIP: i32 = 6;

pub(in crate::app) const TOOLBAR_RECENT_ROW_GAP_DIP: i32 = 6;

pub(in crate::app) const TOOLBAR_STYLE_PANEL_WIDTH_DIP: i32 = 300;

pub(in crate::app) const TOOLBAR_STROKE_CELL_DIP: i32 = 64;

pub(in crate::app) const TOOLBAR_STROKE_GAP_DIP: i32 = 8;

pub(in crate::app) const TOOLBAR_STROKE_SLIDER_GAP_DIP: i32 = 12;

pub(in crate::app) const TOOLBAR_COLOR_PICKER_GAP_DIP: i32 = 10;

pub(in crate::app) const TOOLBAR_COLOR_AREA_HEIGHT_DIP: i32 = 120;

pub(in crate::app) const TOOLBAR_COLOR_HUE_GAP_DIP: i32 = 8;

pub(in crate::app) const TOOLBAR_COLOR_HUE_HEIGHT_DIP: i32 = 14;

pub(in crate::app) const TOOLBAR_COLOR_HUE_HIT_PADDING_DIP: i32 = 7;

pub(in crate::app) const TOOLBAR_SLIDER_TRACK_INSET_DIP: i32 = 9;

pub(in crate::app) const TOOLBAR_SLIDER_HIT_PADDING_DIP: i32 = 7;

pub(in crate::app) const TOOLBAR_GAP_FROM_SELECTION_DIP: i32 = 8;

#[derive(Clone, Debug)]
pub(in crate::app) struct ToolbarButton {
    pub(in crate::app) command: ToolbarCommand,
    pub(in crate::app) icon: ToolbarIcon,
    pub(in crate::app) label: &'static str,
    pub(in crate::app) bounds: RectI,
    pub(in crate::app) enabled: bool,
    pub(in crate::app) starts_group: bool,
    pub(in crate::app) primary: bool,
    pub(in crate::app) show_label: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) enum ToolbarPanelEntryLayout {
    Swatch(u32),
    Stroke(i32),
}

#[derive(Clone, Debug)]
pub(in crate::app) struct ToolbarSliderLayout {
    pub(in crate::app) track: RectI,
    pub(in crate::app) hit_bounds: RectI,
    pub(in crate::app) min_dip: i32,
    pub(in crate::app) max_dip: i32,
}

#[derive(Clone, Debug)]
pub(in crate::app) struct ToolbarColorPickerLayout {
    pub(in crate::app) area: RectI,
    pub(in crate::app) hue: RectI,
    pub(in crate::app) hue_hit: RectI,
}

#[derive(Clone, Debug)]
pub(in crate::app) struct ToolbarPanelItemLayout {
    pub(in crate::app) command: ToolbarCommand,
    pub(in crate::app) bounds: RectI,
    pub(in crate::app) entry: ToolbarPanelEntryLayout,
}

#[derive(Clone, Debug)]
pub(in crate::app) struct ToolbarPanelLayout {
    pub(in crate::app) kind: StylePanelKind,
    pub(in crate::app) title: &'static str,
    pub(in crate::app) bounds: RectI,
    pub(in crate::app) items: Vec<ToolbarPanelItemLayout>,
    pub(in crate::app) slider: Option<ToolbarSliderLayout>,
    pub(in crate::app) color_picker: Option<ToolbarColorPickerLayout>,
}

pub(in crate::app) struct BuiltPanelLayout {
    pub(in crate::app) title: &'static str,
    pub(in crate::app) items: Vec<ToolbarPanelItemLayout>,
    pub(in crate::app) slider: Option<ToolbarSliderLayout>,
    pub(in crate::app) color_picker: Option<ToolbarColorPickerLayout>,
    pub(in crate::app) width: i32,
    pub(in crate::app) height: i32,
}

pub(in crate::app) struct ToolbarUi {
    pub(in crate::app) _window: Window,
    pub(in crate::app) handle: WindowHandle,
    /// Reusable layered DIB for hover and drag repaints.
    pub(in crate::app) surface: LayeredWindowSurface,
    pub(in crate::app) buttons: Vec<ToolbarButton>,
    pub(in crate::app) panel: Option<ToolbarPanelLayout>,
    pub(in crate::app) pressed: Option<ToolbarHit>,
    pub(in crate::app) hovered: Option<ToolbarHit>,
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
}

pub(in crate::app) struct ToolbarLayout {
    pub(in crate::app) buttons: Vec<ToolbarButton>,
    pub(in crate::app) panel: Option<ToolbarPanelLayout>,
    pub(in crate::app) row_bounds: RectI,
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) dpi: u32,
    pub(in crate::app) bounds: RectI,
}

pub(in crate::app) type ToolbarButtonSpec = (
    ToolbarCommand,
    ToolbarIcon,
    &'static str,
    i32,
    bool,
    bool,
    bool,
    bool,
);

impl ToolbarUi {
    pub(in crate::app) fn hit_test(&self, point: PointI) -> Option<ToolbarHit> {
        hit_test_toolbar_controls(&self.buttons, self.panel.as_ref(), point)
    }

    pub(in crate::app) fn command_at(&self, hit: ToolbarHit) -> Option<ToolbarCommand> {
        match hit {
            ToolbarHit::Main(index) => self
                .buttons
                .get(index)
                .filter(|button| button.enabled)
                .map(|button| button.command),
            ToolbarHit::Panel(index) => self
                .panel
                .as_ref()?
                .items
                .get(index)
                .map(|item| item.command),
            ToolbarHit::Slider | ToolbarHit::ColorArea | ToolbarHit::HueBar => None,
        }
    }
}

pub(in crate::app) fn toolbar_buttons(
    can_undo: bool,
    can_redo: bool,
    can_delete: bool,
    dpi: u32,
) -> (Vec<ToolbarButton>, u32, u32) {
    let height = scale_dip(TOOLBAR_HEIGHT_DIP, dpi).max(1);
    let padding = scale_dip(TOOLBAR_PADDING_DIP, dpi).max(0);
    let gap = scale_dip(TOOLBAR_GAP_DIP, dpi).max(0);
    let group_gap = scale_dip(TOOLBAR_GROUP_GAP_DIP, dpi).max(0);
    let button_height = (height - padding * 2).max(1);
    let top = padding;
    let mut x = padding;
    let mut buttons = Vec::new();
    let specs: [ToolbarButtonSpec; 18] = [
        (
            ToolbarCommand::Selection,
            ToolbarIcon::Selection,
            "选区调整",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Rectangle),
            ToolbarIcon::Rectangle,
            "矩形",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            true,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Ellipse),
            ToolbarIcon::Ellipse,
            "椭圆",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Line),
            ToolbarIcon::Line,
            "直线",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Arrow),
            ToolbarIcon::Arrow,
            "箭头",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Pen),
            ToolbarIcon::Pen,
            "画笔",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Highlighter),
            ToolbarIcon::Highlighter,
            "荧光笔",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Mosaic),
            ToolbarIcon::Mosaic,
            "马赛克",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Tool(AnnotationTool::Text),
            ToolbarIcon::Text,
            "文本",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::ToggleStylePanel(StylePanelKind::Color),
            ToolbarIcon::Color,
            "颜色",
            TOOLBAR_COLOR_WIDTH_DIP,
            true,
            true,
            false,
            false,
        ),
        (
            ToolbarCommand::ToggleStylePanel(StylePanelKind::StrokeWidth),
            ToolbarIcon::StrokeWidth,
            "线宽",
            TOOLBAR_STROKE_WIDTH_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Undo,
            ToolbarIcon::Undo,
            "撤销",
            TOOLBAR_BUTTON_SIZE_DIP,
            can_undo,
            true,
            false,
            false,
        ),
        (
            ToolbarCommand::Redo,
            ToolbarIcon::Redo,
            "重做",
            TOOLBAR_BUTTON_SIZE_DIP,
            can_redo,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Delete,
            ToolbarIcon::Delete,
            "删除",
            TOOLBAR_BUTTON_SIZE_DIP,
            can_delete,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Save,
            ToolbarIcon::Save,
            "保存",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            true,
            false,
            false,
        ),
        (
            ToolbarCommand::Pin,
            ToolbarIcon::Pin,
            "贴图",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Copy,
            ToolbarIcon::Copy,
            "复制",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
        (
            ToolbarCommand::Cancel,
            ToolbarIcon::Cancel,
            "取消",
            TOOLBAR_BUTTON_SIZE_DIP,
            true,
            false,
            false,
            false,
        ),
    ];

    for (index, (command, icon, label, width_dip, enabled, starts_group, primary, show_label)) in
        specs.into_iter().enumerate()
    {
        if index > 0 {
            x = x.saturating_add(if starts_group { group_gap } else { gap });
        }
        let button_width = scale_dip(width_dip, dpi).max(1);
        let bounds = RectI::new(x, top, x.saturating_add(button_width), top + button_height);
        buttons.push(ToolbarButton {
            command,
            icon,
            label,
            bounds,
            enabled,
            starts_group,
            primary,
            show_label,
        });
        x = x.saturating_add(button_width);
    }
    x = x.saturating_add(padding);
    (
        buttons,
        u32::try_from(x.max(1)).unwrap_or(u32::MAX),
        u32::try_from(height.max(1)).unwrap_or(u32::MAX),
    )
}

#[cfg(test)]
pub(in crate::app) fn build_panel_layout(kind: StylePanelKind, dpi: u32) -> BuiltPanelLayout {
    build_panel_layout_with_recent(kind, dpi, &[])
}

pub(in crate::app) fn build_panel_layout_with_recent(
    kind: StylePanelKind,
    dpi: u32,
    recent_colors: &[u32],
) -> BuiltPanelLayout {
    let padding = scale_dip(TOOLBAR_PANEL_PADDING_DIP, dpi).max(0);
    let top_padding = scale_dip(TOOLBAR_PANEL_TOP_PADDING_DIP, dpi).max(0);
    let title_height = scale_dip(TOOLBAR_PANEL_TITLE_HEIGHT_DIP, dpi).max(0);
    let title_gap = scale_dip(TOOLBAR_PANEL_TITLE_GAP_DIP, dpi).max(0);
    let item_height = scale_dip(TOOLBAR_PANEL_ITEM_HEIGHT_DIP, dpi).max(1);
    let bottom_padding = scale_dip(TOOLBAR_PANEL_BOTTOM_PADDING_DIP, dpi).max(0);
    let items_top = top_padding
        .saturating_add(title_height)
        .saturating_add(title_gap);
    let width = scale_dip(TOOLBAR_STYLE_PANEL_WIDTH_DIP, dpi).max(1);
    let content_right = width
        .saturating_sub(padding)
        .max(padding.saturating_add(1))
        .min(width);

    match kind {
        StylePanelKind::Color => {
            let cell = scale_dip(TOOLBAR_SWATCH_CELL_DIP, dpi).max(1);
            let gap = scale_dip(TOOLBAR_SWATCH_GAP_DIP, dpi).max(0);
            let mut items: Vec<ToolbarPanelItemLayout> = ANNOTATION_PRESET_COLORS
                .iter()
                .enumerate()
                .map(|(index, color)| {
                    let x = padding
                        .saturating_add((index as i32).saturating_mul(cell.saturating_add(gap)));
                    ToolbarPanelItemLayout {
                        command: ToolbarCommand::SelectColor(*color),
                        bounds: RectI::new(
                            x,
                            items_top,
                            x.saturating_add(cell),
                            items_top.saturating_add(cell),
                        ),
                        entry: ToolbarPanelEntryLayout::Swatch(*color),
                    }
                })
                .collect();
            let mut controls_bottom = items_top.saturating_add(cell);
            let recent: Vec<u32> = recent_colors
                .iter()
                .copied()
                .take(crate::config::RECENT_PICKED_COLORS_MAX)
                .collect();
            if !recent.is_empty() {
                let recent_gap = scale_dip(TOOLBAR_RECENT_ROW_GAP_DIP, dpi).max(0);
                let recent_top = controls_bottom.saturating_add(recent_gap);
                for (index, color) in recent.into_iter().enumerate() {
                    let x = padding
                        .saturating_add((index as i32).saturating_mul(cell.saturating_add(gap)));
                    items.push(ToolbarPanelItemLayout {
                        command: ToolbarCommand::SelectColor(color),
                        bounds: RectI::new(
                            x,
                            recent_top,
                            x.saturating_add(cell),
                            recent_top.saturating_add(cell),
                        ),
                        entry: ToolbarPanelEntryLayout::Swatch(color),
                    });
                }
                controls_bottom = recent_top.saturating_add(cell);
            }
            let picker_gap = scale_dip(TOOLBAR_COLOR_PICKER_GAP_DIP, dpi).max(0);
            let area_top = controls_bottom.saturating_add(picker_gap);
            let area_height = scale_dip(TOOLBAR_COLOR_AREA_HEIGHT_DIP, dpi).max(1);
            let area = RectI::new(
                padding,
                area_top,
                content_right,
                area_top.saturating_add(area_height),
            );
            let hue_gap = scale_dip(TOOLBAR_COLOR_HUE_GAP_DIP, dpi).max(0);
            let hue_top = area.bottom.saturating_add(hue_gap);
            let hue_height = scale_dip(TOOLBAR_COLOR_HUE_HEIGHT_DIP, dpi).max(1);
            let hue = RectI::new(
                padding,
                hue_top,
                content_right,
                hue_top.saturating_add(hue_height),
            );
            let height = hue.bottom.saturating_add(bottom_padding).max(1);
            let hit_padding = scale_dip(TOOLBAR_COLOR_HUE_HIT_PADDING_DIP, dpi).max(0);
            let hue_hit = RectI::new(
                padding,
                hue_top.saturating_sub(hit_padding).max(area.bottom),
                content_right,
                hue.bottom.saturating_add(hit_padding).min(height),
            );
            BuiltPanelLayout {
                title: "颜色",
                items,
                slider: None,
                color_picker: Some(ToolbarColorPickerLayout { area, hue, hue_hit }),
                width,
                height,
            }
        }
        StylePanelKind::StrokeWidth => {
            let cell = scale_dip(TOOLBAR_STROKE_CELL_DIP, dpi).max(1);
            let gap = scale_dip(TOOLBAR_STROKE_GAP_DIP, dpi).max(0);
            let items = ANNOTATION_STROKE_WIDTH_PRESETS_DIP
                .iter()
                .enumerate()
                .map(|(index, width_dip)| {
                    let x = padding
                        .saturating_add((index as i32).saturating_mul(cell.saturating_add(gap)));
                    ToolbarPanelItemLayout {
                        command: ToolbarCommand::SelectStrokeWidth(*width_dip),
                        bounds: RectI::new(
                            x,
                            items_top,
                            x.saturating_add(cell),
                            items_top.saturating_add(item_height),
                        ),
                        entry: ToolbarPanelEntryLayout::Stroke(*width_dip),
                    }
                })
                .collect();
            let slider_gap = scale_dip(TOOLBAR_STROKE_SLIDER_GAP_DIP, dpi).max(0);
            let track_top = items_top
                .saturating_add(item_height)
                .saturating_add(slider_gap);
            let track_bottom = track_top.saturating_add(item_height);
            let height = track_bottom.saturating_add(bottom_padding).max(1);
            let inset = scale_dip(TOOLBAR_SLIDER_TRACK_INSET_DIP, dpi).max(0);
            let track_left = padding.saturating_add(inset);
            let track_right = content_right.saturating_sub(inset).max(track_left);
            let hit_padding = scale_dip(TOOLBAR_SLIDER_HIT_PADDING_DIP, dpi).max(0);
            BuiltPanelLayout {
                title: "线条粗细",
                items,
                slider: Some(ToolbarSliderLayout {
                    track: RectI::new(track_left, track_top, track_right, track_bottom),
                    hit_bounds: RectI::new(
                        track_left.saturating_sub(hit_padding).max(0),
                        track_top,
                        track_right.saturating_add(hit_padding).min(width),
                        track_bottom,
                    ),
                    min_dip: ANNOTATION_STROKE_WIDTH_MIN_DIP,
                    max_dip: ANNOTATION_STROKE_WIDTH_MAX_DIP,
                }),
                color_picker: None,
                width,
                height,
            }
        }
    }
}

pub(in crate::app) fn stroke_slider_fraction(slider: &ToolbarSliderLayout, width_dip: i32) -> f32 {
    let span = slider.max_dip.saturating_sub(slider.min_dip).max(1);
    ((width_dip - slider.min_dip) as f32 / span as f32).clamp(0.0, 1.0)
}

pub(in crate::app) fn stroke_slider_width(slider: &ToolbarSliderLayout, point: PointI) -> i32 {
    let min = slider.min_dip.min(slider.max_dip);
    let max = slider.min_dip.max(slider.max_dip);
    let span = slider.track.right.saturating_sub(slider.track.left);
    let fraction = if span <= 0 {
        0.0
    } else {
        (point.x.saturating_sub(slider.track.left) as f32 / span as f32).clamp(0.0, 1.0)
    };
    let width = min.saturating_add(((max - min) as f32 * fraction).round() as i32);
    width.clamp(min, max)
}

pub(in crate::app) fn color_picker_sv(area: RectI, point: PointI) -> (f32, f32) {
    let width = area.width().max(1) as f32;
    let height = area.height().max(1) as f32;
    let saturation = (point.x.saturating_sub(area.left) as f32 / width).clamp(0.0, 1.0);
    let value = (1.0 - point.y.saturating_sub(area.top) as f32 / height).clamp(0.0, 1.0);
    (saturation, value)
}

pub(in crate::app) fn color_picker_hue(track: RectI, point: PointI) -> f32 {
    let width = track.width().max(1) as f32;
    let fraction = (point.x.saturating_sub(track.left) as f32 / width).clamp(0.0, 1.0);
    fraction * 360.0
}

pub(in crate::app) fn argb_to_hsv(color: u32) -> (f32, f32, f32) {
    let red = ((color >> 16) & 0xFF) as f32 / 255.0;
    let green = ((color >> 8) & 0xFF) as f32 / 255.0;
    let blue = (color & 0xFF) as f32 / 255.0;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let hue = if delta <= f32::EPSILON {
        0.0
    } else if max == red {
        60.0 * (((green - blue) / delta).rem_euclid(6.0))
    } else if max == green {
        60.0 * ((blue - red) / delta + 2.0)
    } else {
        60.0 * ((red - green) / delta + 4.0)
    };
    let hue = hue.rem_euclid(360.0);
    let saturation = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    (hue, saturation, max)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn build_toolbar_layout(
    can_undo: bool,
    can_redo: bool,
    can_delete: bool,
    panel_kind: Option<StylePanelKind>,
    recent_colors: &[u32],
    selection_screen: RectI,
    work_area: RectI,
    dpi: u32,
) -> ToolbarLayout {
    let (mut buttons, row_width, row_height) = toolbar_buttons(can_undo, can_redo, can_delete, dpi);
    let row_screen = toolbar_position(selection_screen, work_area, row_width, row_height, dpi);
    let row_width_i = i32::try_from(row_width).unwrap_or(i32::MAX);
    let row_height_i = i32::try_from(row_height).unwrap_or(i32::MAX);
    let Some(kind) = panel_kind else {
        return ToolbarLayout {
            buttons,
            panel: None,
            row_bounds: RectI::new(0, 0, row_width_i, row_height_i),
            width: row_width,
            height: row_height,
            dpi,
            bounds: row_screen,
        };
    };

    let built = build_panel_layout_with_recent(kind, dpi, recent_colors);
    let BuiltPanelLayout {
        title,
        items: mut panel_items,
        slider: panel_slider,
        color_picker: panel_color_picker,
        width: panel_width,
        height: panel_height,
    } = built;
    let panel_gap = scale_dip(TOOLBAR_PANEL_GAP_DIP, dpi).max(0);
    let work_gap = scale_dip(TOOLBAR_GAP_FROM_SELECTION_DIP, dpi).max(0);
    let below_available = work_area
        .bottom
        .saturating_sub(work_gap)
        .saturating_sub(row_screen.bottom)
        .saturating_sub(panel_gap);
    let above_available = row_screen
        .top
        .saturating_sub(panel_gap)
        .saturating_sub(work_area.top.saturating_add(work_gap));
    let place_above = below_available < panel_height
        && (above_available >= panel_height || above_available > below_available);
    let surface_height = row_height_i
        .saturating_add(panel_gap)
        .saturating_add(panel_height);
    let (row_in_block, panel_in_block) = if place_above {
        (panel_height.saturating_add(panel_gap), 0)
    } else {
        (0, row_height_i.saturating_add(panel_gap))
    };
    let desired_top = row_screen.top.saturating_sub(row_in_block);
    let min_top = work_area.top.saturating_add(work_gap);
    let max_top = work_area
        .bottom
        .saturating_sub(work_gap)
        .saturating_sub(surface_height)
        .max(min_top);
    let surface_top = desired_top.clamp(min_top, max_top);
    let surface_left = row_screen.left;
    let trigger_center_x = buttons
        .iter()
        .find(|button| matches!(button.command, ToolbarCommand::ToggleStylePanel(k) if k == kind))
        .map(|button| button.bounds.left.saturating_add(button.bounds.width() / 2))
        .unwrap_or(row_width_i / 2);
    let panel_left = (trigger_center_x - panel_width / 2)
        .clamp(0, row_width_i.saturating_sub(panel_width).max(0));

    for button in &mut buttons {
        button.bounds = button.bounds.offset(0, row_in_block);
    }
    for item in &mut panel_items {
        item.bounds = item.bounds.offset(panel_left, panel_in_block);
    }
    let panel_slider = panel_slider.map(|mut slider| {
        slider.track = slider.track.offset(panel_left, panel_in_block);
        slider.hit_bounds = slider.hit_bounds.offset(panel_left, panel_in_block);
        slider
    });
    let panel_color_picker = panel_color_picker.map(|mut picker| {
        picker.area = picker.area.offset(panel_left, panel_in_block);
        picker.hue = picker.hue.offset(panel_left, panel_in_block);
        picker.hue_hit = picker.hue_hit.offset(panel_left, panel_in_block);
        picker
    });
    let panel_bounds = RectI::new(
        panel_left,
        panel_in_block,
        panel_left.saturating_add(panel_width),
        panel_in_block.saturating_add(panel_height),
    );
    ToolbarLayout {
        buttons,
        panel: Some(ToolbarPanelLayout {
            kind,
            title,
            bounds: panel_bounds,
            items: panel_items,
            slider: panel_slider,
            color_picker: panel_color_picker,
        }),
        row_bounds: RectI::new(
            0,
            row_in_block,
            row_width_i,
            row_in_block.saturating_add(row_height_i),
        ),
        width: row_width,
        height: u32::try_from(surface_height.max(1)).unwrap_or(u32::MAX),
        dpi,
        bounds: RectI::new(
            surface_left,
            surface_top,
            surface_left.saturating_add(row_width_i),
            surface_top.saturating_add(surface_height),
        ),
    }
}

pub(in crate::app) fn hit_test_toolbar_controls(
    buttons: &[ToolbarButton],
    panel: Option<&ToolbarPanelLayout>,
    point: PointI,
) -> Option<ToolbarHit> {
    if let Some(panel) = panel
        && panel.bounds.contains_point(point)
    {
        if panel
            .slider
            .as_ref()
            .is_some_and(|slider| slider.hit_bounds.contains_point(point))
        {
            return Some(ToolbarHit::Slider);
        }
        if let Some(picker) = panel.color_picker.as_ref() {
            if picker.hue_hit.contains_point(point) {
                return Some(ToolbarHit::HueBar);
            }
            if picker.area.contains_point(point) {
                return Some(ToolbarHit::ColorArea);
            }
        }
        return panel
            .items
            .iter()
            .position(|item| item.bounds.contains_point(point))
            .map(ToolbarHit::Panel);
    }
    buttons
        .iter()
        .position(|button| button.enabled && button.bounds.contains_point(point))
        .map(ToolbarHit::Main)
}

pub(in crate::app) fn toolbar_position(
    selection_screen: RectI,
    work_area: RectI,
    width: u32,
    height: u32,
    dpi: u32,
) -> RectI {
    let width_i32 = i32::try_from(width).unwrap_or(i32::MAX);
    let height_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    let gap = scale_dip(TOOLBAR_GAP_FROM_SELECTION_DIP, dpi).max(0);

    let min_x = work_area.left.saturating_add(gap);
    let max_x = work_area
        .right
        .saturating_sub(gap)
        .saturating_sub(width_i32)
        .max(min_x);
    let x = selection_screen.left.clamp(min_x, max_x);

    let min_y = work_area.top.saturating_add(gap);
    let max_y = work_area
        .bottom
        .saturating_sub(gap)
        .saturating_sub(height_i32)
        .max(min_y);
    let below = selection_screen.bottom.saturating_add(gap);
    let above = selection_screen
        .top
        .saturating_sub(gap)
        .saturating_sub(height_i32);
    let y = if below <= max_y {
        below
    } else if above >= min_y {
        above
    } else {
        below.clamp(min_y, max_y)
    };
    RectI::new(
        x,
        y,
        x.saturating_add(width_i32),
        y.saturating_add(height_i32),
    )
}
