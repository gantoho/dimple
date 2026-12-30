//! Editor slice: annotation tools, toolbar, text input, undo/redo and image composition.

use dimple_core::{
    Annotation, AnnotationShape, AnnotationStyle, Bitmap, PointI, RectI, TextExtent,
    sample_mosaic_blocks,
};
use dimple_render::{measure_text, rasterize_annotations};
use dimple_win::layered::LayeredWindowSurface;
use dimple_win::text_input;
use dimple_win::toolbar::{
    ToolbarColorPicker, ToolbarItem, ToolbarPanel, ToolbarPanelEntry, ToolbarPanelItem,
    ToolbarSlider, ToolbarSurface, hsv_to_argb, render_toolbar,
};
use dimple_win::window::{
    CursorShape, Window, WindowConfig, WindowEvent, WindowEventKind, WindowHandle, WindowKind,
    set_cursor_shape,
};

use crate::app::ui::toolbar::{
    TOOLBAR_TITLE, ToolbarLayout, ToolbarPanelEntryLayout, ToolbarUi, argb_to_hsv,
    build_toolbar_layout, color_picker_hue, color_picker_sv, stroke_slider_fraction,
    stroke_slider_width,
};
use crate::app::{App, GraphicsFailure, Phase, VK_SHIFT, clamp_point, scale_dip};

use super::capture::{
    AdjustGesture, AdjustKind, CaptureState, DEFAULT_OVERLAY_HINT, SelectionHandle,
    adjust_annotation_bounds, adjust_selection_rect, drag_threshold_crossed,
    hit_test_selection_handle, overlay_canvas, selection_cursor_shape, selection_handle_rects,
    selection_handle_size, selection_hint, square_endpoint,
};
use super::shell::run_effect;

pub(in crate::app) const TEXT_FONT_SIZE_DIP: i32 = 18;

pub(in crate::app) const ANNOTATION_PRESET_COLORS: [u32; 5] =
    crate::config::ANNOTATION_COLOR_PRESETS;

pub(in crate::app) const ANNOTATION_STROKE_WIDTH_PRESETS_DIP: [i32; 4] = [2, 3, 5, 8];

pub(in crate::app) const ANNOTATION_STROKE_WIDTH_MIN_DIP: i32 =
    crate::config::ANNOTATION_WIDTH_MIN_DIP;

pub(in crate::app) const ANNOTATION_STROKE_WIDTH_MAX_DIP: i32 =
    crate::config::ANNOTATION_WIDTH_MAX_DIP;

pub(in crate::app) const HIGHLIGHTER_ALPHA: u32 = 0x66;

pub(in crate::app) const MOSAIC_BLOCK_DIP: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum AnnotationTool {
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Pen,
    Text,
    Highlighter,
    Mosaic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum AnnotationHandle {
    Box(SelectionHandle),
    LineStart,
    LineEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum AnnotationAdjustKind {
    Move,
    Resize(AnnotationHandle),
}

pub(in crate::app) struct AnnotationAdjustGesture {
    pub(in crate::app) index: usize,
    pub(in crate::app) kind: AnnotationAdjustKind,
    pub(in crate::app) anchor: PointI,
    pub(in crate::app) canvas: RectI,
    pub(in crate::app) start_annotation: Annotation,
    pub(in crate::app) started: bool,
    pub(in crate::app) mosaic_source: Option<Bitmap>,
}

pub(in crate::app) struct StyleEditOrigin {
    pub(in crate::app) index: usize,
    pub(in crate::app) before: Annotation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum StylePanelKind {
    Color,
    StrokeWidth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum ToolbarCommand {
    Selection,
    Tool(AnnotationTool),
    ToggleStylePanel(StylePanelKind),
    SelectColor(u32),
    SelectStrokeWidth(i32),
    Undo,
    Redo,
    Delete,
    Copy,
    Pin,
    Save,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum ToolbarHit {
    Main(usize),
    Panel(usize),
    Slider,
    ColorArea,
    HueBar,
}

/// State for the native text input (interaction spec 3.5): a color-keyed
/// EDIT popup carries the typing — including the input method's own
/// composition preview and candidate panel — while the text primitive being
/// re-edited stays hidden until the edit is done.
pub(in crate::app) struct TextEditInfo {
    pub(in crate::app) input: text_input::TextInput,
    /// Selection-local anchor of the text.
    pub(in crate::app) anchor: PointI,
    pub(in crate::app) size: i32,
    pub(in crate::app) style: AnnotationStyle,
    /// Index of the text primitive being re-edited (hidden while editing).
    pub(in crate::app) edit_index: Option<usize>,
    /// Current screen rectangle of the native input window.
    pub(in crate::app) screen: RectI,
}

impl ToolbarHit {
    pub(in crate::app) fn is_drag_control(self) -> bool {
        matches!(
            self,
            ToolbarHit::Slider | ToolbarHit::ColorArea | ToolbarHit::HueBar
        )
    }
}

impl App {
    pub(in crate::app) fn editing_gesture_in_progress(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.shape_anchor.is_some()
                || capture.adjust.is_some()
                || capture.annotation_adjust.is_some()
        })
    }

    pub(in crate::app) fn clear_style_panel(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            capture.style_panel = None;
        }
    }

    /// Closes an open style panel; returns whether a panel was open.
    pub(in crate::app) fn close_style_panel(&mut self) -> bool {
        let changed = self
            .capture
            .as_mut()
            .and_then(|capture| capture.style_panel.take())
            .is_some();
        if changed {
            self.show_toolbar();
        }
        changed
    }

    pub(in crate::app) fn cancel_shape_gesture(&mut self) {
        let active = if let Some(capture) = self.capture.as_mut() {
            if capture.shape_anchor.take().is_none() {
                return;
            }
            capture.draft = None;
            capture.line_angle_lock = None;
            capture.mosaic_source = None;
            capture.active_monitor
        } else {
            return;
        };
        if let Some(active) = active {
            self.invalidate_capture_monitor(active);
        }
    }

    /// Cancels an in-progress selection move/resize gesture and restores the
    /// selection and annotation positions from the gesture snapshot.
    pub(in crate::app) fn cancel_selection_adjust(&mut self) {
        let active = if let Some(capture) = self.capture.as_mut() {
            let Some(adjust) = capture.adjust.take() else {
                return;
            };
            capture.selection = Some(adjust.start_rect);
            capture.document = adjust.start_document;
            capture.hint = selection_hint(capture.selection);
            capture.active_monitor
        } else {
            return;
        };
        if let Some(active) = active {
            self.invalidate_capture_monitor(active);
        }
        self.reposition_toolbar();
    }

    pub(in crate::app) fn cancel_annotation_adjust(&mut self) {
        let active = if let Some(capture) = self.capture.as_mut() {
            let Some(adjust) = capture.annotation_adjust.take() else {
                return;
            };
            if let Some(annotation) = capture.document.items.get_mut(adjust.index) {
                *annotation = adjust.start_annotation;
            }
            capture.hint = editing_hint(capture.selection, true);
            capture.active_monitor
        } else {
            return;
        };
        if let Some(active) = active {
            self.invalidate_capture_monitor(active);
        }
    }

    pub(in crate::app) fn finish_style_edit(&mut self) -> bool {
        let Some(capture) = self.capture.as_mut() else {
            return false;
        };
        let Some(origin) = capture.style_edit_origin.take() else {
            return false;
        };
        let Some(edit) = style_edit_from_origin(origin, &capture.document.items) else {
            return false;
        };
        capture.document.record_replace(edit.0, edit.1, edit.2);
        true
    }

    pub(in crate::app) fn write_annotation_color(&mut self, color: u32) {
        let (hue, saturation, value) = argb_to_hsv(color);
        if saturation > 0.0001 {
            self.annotation_hue = hue;
        }
        self.annotation_saturation = saturation;
        self.annotation_value = value;
        self.annotation_color = color;
    }

    pub(in crate::app) fn sync_style_from_annotation(
        &mut self,
        tool: AnnotationTool,
        style: AnnotationStyle,
    ) {
        if tool == AnnotationTool::Mosaic {
            return;
        }
        self.write_annotation_color(opaque_annotation_color(style.color));
        self.annotation_width_dip =
            style_width_dip_from_stroke(tool, style.effective_stroke_width(), self.active_dpi());
    }

    pub(in crate::app) fn update_selected_annotation_style(&mut self) -> bool {
        let Some(index) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.selected_annotation)
        else {
            return false;
        };
        let Some(tool) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.document.items.get(index))
            .and_then(|annotation| annotation_tool_for_shape(&annotation.shape))
        else {
            return false;
        };
        if tool == AnnotationTool::Mosaic {
            return false;
        }
        let style = annotation_style(
            tool,
            self.current_annotation_color(),
            self.current_annotation_width_dip(),
            self.active_dpi(),
        );
        let changed = if let Some(capture) = self.capture.as_mut() {
            let Some(annotation) = capture.document.items.get_mut(index) else {
                return false;
            };
            if annotation.style == style {
                false
            } else {
                if capture
                    .style_edit_origin
                    .as_ref()
                    .is_none_or(|origin| origin.index != index)
                {
                    capture.style_edit_origin = Some(StyleEditOrigin {
                        index,
                        before: annotation.clone(),
                    });
                }
                annotation.style = style;
                true
            }
        } else {
            false
        };
        if changed && let Some(active) = self.active_monitor_index() {
            self.invalidate_capture_monitor(active);
        }
        changed
    }

    pub(in crate::app) fn set_selected_annotation(&mut self, index: Option<usize>) {
        self.finish_style_edit();
        let index = index.filter(|index| {
            self.capture
                .as_ref()
                .is_some_and(|capture| *index < capture.document.items.len())
        });
        if self
            .capture
            .as_ref()
            .and_then(|capture| capture.selected_annotation)
            == index
        {
            return;
        }
        let style_info = index
            .and_then(|index| {
                self.capture
                    .as_ref()
                    .and_then(|capture| capture.document.items.get(index))
            })
            .and_then(|annotation| {
                annotation_tool_for_shape(&annotation.shape).map(|tool| (tool, annotation.style))
            });
        if let Some(capture) = self.capture.as_mut() {
            capture.selected_annotation = index;
            capture.hint = editing_hint(capture.selection, index.is_some());
        }
        if let Some((tool, style)) = style_info
            && tool != AnnotationTool::Mosaic
        {
            self.sync_style_from_annotation(tool, style);
        }
        if let Some(active) = self.active_monitor_index() {
            self.invalidate_capture_monitor(active);
        }
    }

    pub(in crate::app) fn deselect_annotation(&mut self) {
        self.set_selected_annotation(None);
        self.show_toolbar();
    }

    pub(in crate::app) fn delete_selected_annotation(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        self.finish_style_edit();
        let active = if let Some(capture) = self.capture.as_mut() {
            if capture.shape_anchor.is_some()
                || capture.adjust.is_some()
                || capture.annotation_adjust.is_some()
            {
                return;
            }
            let Some(index) = capture.selected_annotation else {
                return;
            };
            if index >= capture.document.items.len() {
                capture.selected_annotation = None;
                capture.style_edit_origin = None;
                capture.hint = selection_hint(capture.selection);
                capture.active_monitor
            } else {
                capture.document.remove(index);
                capture.selected_annotation = None;
                capture.style_edit_origin = None;
                capture.hint = selection_hint(capture.selection);
                capture.active_monitor
            }
        } else {
            return;
        };
        if let Some(active) = active {
            self.invalidate_capture_monitor(active);
        }
        self.show_toolbar();
    }

    pub(in crate::app) fn current_editing_hint(&self) -> String {
        self.capture
            .as_ref()
            .map(|capture| editing_hint(capture.selection, capture.selected_annotation.is_some()))
            .unwrap_or_else(|| DEFAULT_OVERLAY_HINT.to_owned())
    }

    /// Shows the matching cursor while adjusting the selection: directional
    /// resize cursors on the handles, a move cursor inside the selection
    /// (interaction spec 3.3).
    pub(in crate::app) fn update_selection_cursor(&mut self, point: PointI) {
        let shape = match self.capture.as_ref() {
            Some(capture) => {
                if let Some(adjust) = capture.adjust.as_ref() {
                    match adjust.kind {
                        AdjustKind::Move => CursorShape::Move,
                        AdjustKind::Resize(handle) => selection_cursor_shape(handle),
                    }
                } else if let Some(adjust) = capture.annotation_adjust.as_ref() {
                    match adjust.kind {
                        AnnotationAdjustKind::Move => CursorShape::Move,
                        AnnotationAdjustKind::Resize(handle) => {
                            annotation_handle_cursor_shape(handle)
                        }
                    }
                } else if self.text_edit.is_some() {
                    CursorShape::Default
                } else {
                    let dpi = capture
                        .active_monitor
                        .and_then(|index| capture.slots.get(index))
                        .map(|slot| slot.dpi)
                        .unwrap_or(96);
                    let handle_size = selection_handle_size(dpi);
                    let selected_annotation = capture
                        .selected_annotation
                        .and_then(|index| capture.document.items.get(index));
                    let selection_cursor = |selection: RectI| {
                        if let Some(handle) =
                            hit_test_selection_handle(selection, point, handle_size)
                        {
                            selection_cursor_shape(handle)
                        } else if selection.contains_point(point) {
                            CursorShape::Move
                        } else {
                            CursorShape::Default
                        }
                    };
                    if let (Some(annotation), Some(selection)) =
                        (selected_annotation, capture.selection)
                    {
                        let local = point.offset(-selection.left, -selection.top);
                        if let Some(handle) =
                            hit_test_annotation_handle(annotation, local, handle_size)
                        {
                            annotation_handle_cursor_shape(handle)
                        } else if annotation
                            .hit_test(local, annotation_hit_tolerance(&annotation.style, dpi))
                        {
                            CursorShape::Move
                        } else if self.annotation_tool.is_none()
                            && !self.image_edit_session_active()
                        {
                            selection_cursor(selection)
                        } else {
                            CursorShape::Default
                        }
                    } else if self.annotation_tool.is_none() && !self.image_edit_session_active() {
                        match capture.selection {
                            Some(selection) => selection_cursor(selection),
                            None => CursorShape::Default,
                        }
                    } else {
                        CursorShape::Default
                    }
                }
            }
            None => CursorShape::Default,
        };
        set_cursor_shape(shape);
    }

    pub(in crate::app) fn on_editing_pointer_down(&mut self, index: usize, point: PointI) {
        if self.phase != Phase::Editing {
            return;
        }
        self.update_selection_cursor(point);
        if let Some(capture) = self.capture.as_mut() {
            capture.cursor = Some(point);
            capture.cursor_monitor = Some(index);
        }
        // In-place text editing: clicks on the input itself go to the native
        // control. If a transparent corner reaches the overlay, keep editing
        // and place the caret there instead of committing. A click outside
        // commits the text and consumes the click (interaction spec 3.5).
        if let Some(info) = self.text_edit.as_ref() {
            let screen_point = self
                .capture
                .as_ref()
                .and_then(|capture| capture.slots.get(index))
                .map(|slot| {
                    PointI::new(
                        slot.bounds.left.saturating_add(point.x),
                        slot.bounds.top.saturating_add(point.y),
                    )
                });
            if let Some(screen_point) = screen_point
                && info.screen.contains_point(screen_point)
            {
                info.input.focus_at_screen(screen_point);
                return;
            }
            self.commit_text_edit();
            return;
        }
        // A click outside an open style panel only dismisses the panel; it
        // must not start a selection gesture or an annotation.
        if self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.style_panel.is_some())
        {
            self.finish_style_edit();
            self.clear_style_panel();
            self.show_toolbar();
            return;
        }
        self.finish_style_edit();
        let (selection, dpi, selected) = match self.capture.as_ref() {
            Some(capture) if capture.active_monitor == Some(index) => {
                let Some(selection) = capture.selection else {
                    return;
                };
                let Some(dpi) = capture.slots.get(index).map(|slot| slot.dpi) else {
                    return;
                };
                (selection, dpi, capture.selected_annotation)
            }
            _ => return,
        };
        let tool = self.annotation_tool;

        // Selection resize handles win over moving and drawing when no
        // annotation is selected; a selected annotation uses its own handles.
        if selected.is_none()
            && !self.image_edit_session_active()
            && let Some(handle) =
                hit_test_selection_handle(selection, point, selection_handle_size(dpi))
        {
            if let Some(capture) = self.capture.as_mut() {
                capture.adjust = Some(AdjustGesture {
                    kind: AdjustKind::Resize(handle),
                    anchor: point,
                    start_rect: selection,
                    start_document: capture.document.clone(),
                });
            }
            self.invalidate_capture_monitor(index);
            return;
        }

        let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
        let local = point.offset(-selection.left, -selection.top);
        if !local_bounds.contains_point(local) {
            return;
        }
        // A selected annotation stays immediately adjustable while the
        // drawing tool remains active after a commit (ADR-0059).
        if tool.is_some()
            && let Some(selected_index) = selected
        {
            let action = self
                .capture
                .as_ref()
                .and_then(|capture| capture.document.items.get(selected_index))
                .and_then(|annotation| {
                    selected_annotation_pointer_action(
                        annotation,
                        local,
                        dpi,
                        selection_handle_size(dpi),
                    )
                });
            if let Some(kind) = action {
                self.begin_annotation_adjust(selected_index, kind, local, local_bounds);
                return;
            }
        }
        if tool.is_none() {
            if let Some(selected_index) = selected {
                let handle = self
                    .capture
                    .as_ref()
                    .and_then(|capture| capture.document.items.get(selected_index))
                    .and_then(|annotation| {
                        hit_test_annotation_handle(annotation, local, selection_handle_size(dpi))
                    });
                if let Some(handle) = handle {
                    self.begin_annotation_adjust(
                        selected_index,
                        AnnotationAdjustKind::Resize(handle),
                        local,
                        local_bounds,
                    );
                    return;
                }
            }
            let hit_index = self
                .capture
                .as_ref()
                .and_then(|capture| hit_test_annotation(&capture.document.items, local, dpi));
            if let Some(hit_index) = hit_index {
                // Selection mode selects and moves text on drag like any other
                // annotation; a double-click re-opens it for editing.
                if selected != Some(hit_index) {
                    self.set_selected_annotation(Some(hit_index));
                    self.show_toolbar();
                }
                self.begin_annotation_adjust(
                    hit_index,
                    AnnotationAdjustKind::Move,
                    local,
                    local_bounds,
                );
                return;
            }
            if selected.is_some() {
                self.deselect_annotation();
                return;
            }
            if self.image_edit_session_active() {
                // A pin-edit canvas has a fixed full-image selection: only
                // annotation creation/selection is allowed here.
                return;
            }
            // No annotation tool selected and nothing hit: dragging inside the
            // selection moves it without changing its size.
            if let Some(capture) = self.capture.as_mut() {
                capture.adjust = Some(AdjustGesture {
                    kind: AdjustKind::Move,
                    anchor: point,
                    start_rect: selection,
                    start_document: capture.document.clone(),
                });
            }
            self.invalidate_capture_monitor(index);
            return;
        }
        if selected.is_some() {
            self.set_selected_annotation(None);
            self.show_toolbar();
        }
        let Some(tool) = tool else {
            return;
        };
        let style = annotation_style(
            tool,
            self.current_annotation_color(),
            self.current_annotation_width_dip(),
            dpi,
        );
        let draft = match tool {
            AnnotationTool::Rectangle => {
                let bounds = RectI::from_inclusive_points(local, local, local_bounds)
                    .unwrap_or_else(|| RectI::new(local.x, local.y, local.x, local.y));
                Annotation::rectangle(bounds, style)
            }
            AnnotationTool::Ellipse => {
                let bounds = RectI::from_inclusive_points(local, local, local_bounds)
                    .unwrap_or_else(|| RectI::new(local.x, local.y, local.x, local.y));
                Annotation::ellipse(bounds, style)
            }
            AnnotationTool::Line => Annotation::line(local, local, style),
            AnnotationTool::Arrow => Annotation::arrow(local, local, style),
            AnnotationTool::Pen => Annotation::pen(vec![local], style),
            AnnotationTool::Highlighter => Annotation::highlight(vec![local], style),
            AnnotationTool::Text => {
                // With the text tool active, clicking an existing text
                // primitive edits it instead of stacking a new input on top.
                if let Some(hit_index) = self
                    .capture
                    .as_ref()
                    .and_then(|capture| hit_test_annotation(&capture.document.items, local, dpi))
                    .filter(|hit_index| {
                        self.capture
                            .as_ref()
                            .and_then(|capture| capture.document.items.get(*hit_index))
                            .is_some_and(|annotation| {
                                matches!(annotation.shape, AnnotationShape::Text { .. })
                            })
                    })
                {
                    self.open_text_editor(hit_index, Some(local));
                    return;
                }
                self.open_text_input(local, dpi);
                return;
            }
            AnnotationTool::Mosaic => {
                let source = match self.final_image() {
                    Ok(image) => image,
                    Err(error) => {
                        log::warn!("cannot prepare mosaic preview: {error}");
                        self.show_capture_hint("无法生成马赛克预览，请重试。".to_owned());
                        return;
                    }
                };
                let block_size = mosaic_block_size(dpi);
                let bounds = RectI::from_inclusive_points(local, local, local_bounds)
                    .unwrap_or_else(|| RectI::new(local.x, local.y, local.x, local.y));
                let blocks = sample_mosaic_blocks(&source, bounds, block_size);
                if let Some(capture) = self.capture.as_mut() {
                    capture.mosaic_source = Some(source);
                }
                Annotation::mosaic(bounds, block_size, blocks)
            }
        };
        if let Some(capture) = self.capture.as_mut() {
            capture.shape_anchor = Some(local);
            capture.line_angle_lock = None;
            capture.draft = Some(draft);
        }
        self.invalidate_capture_monitor(index);
    }

    /// Re-opens an existing text primitive on double-click in selection mode
    /// (the normal press already selected it and may have started a move).
    pub(in crate::app) fn on_editing_double_click(&mut self, index: usize, point: PointI) {
        if self.phase != Phase::Editing || self.text_edit.is_some() {
            return;
        }
        let Some(capture) = self.capture.as_ref() else {
            return;
        };
        if self.annotation_tool.is_some() {
            return;
        }
        if capture.active_monitor != Some(index)
            || capture.adjust.is_some()
            || capture.style_panel.is_some()
        {
            return;
        }
        let Some(selection) = capture.selection else {
            return;
        };
        let Some(dpi) = capture.slots.get(index).map(|slot| slot.dpi) else {
            return;
        };
        let local = point.offset(-selection.left, -selection.top);
        let Some(hit_index) = hit_test_annotation(&capture.document.items, local, dpi) else {
            return;
        };
        let is_text = capture
            .document
            .items
            .get(hit_index)
            .is_some_and(|annotation| matches!(annotation.shape, AnnotationShape::Text { .. }));
        if !is_text {
            return;
        }
        let restore = self
            .capture
            .as_mut()
            .and_then(|capture| capture.annotation_adjust.take());
        if let Some(adjust) = restore {
            if let Some(capture) = self.capture.as_mut() {
                if let Some(annotation) = capture.document.items.get_mut(adjust.index) {
                    *annotation = adjust.start_annotation;
                }
                capture.hint =
                    editing_hint(capture.selection, capture.selected_annotation.is_some());
            }
            self.invalidate_capture_monitor(index);
        }
        self.open_text_editor(hit_index, Some(local));
    }

    pub(in crate::app) fn begin_annotation_adjust(
        &mut self,
        annotation_index: usize,
        kind: AnnotationAdjustKind,
        anchor: PointI,
        canvas: RectI,
    ) {
        let is_mosaic = self
            .capture
            .as_ref()
            .and_then(|capture| capture.document.items.get(annotation_index))
            .is_some_and(|annotation| matches!(annotation.shape, AnnotationShape::Mosaic { .. }));
        let mosaic_source = if is_mosaic {
            match self.mosaic_source_image(annotation_index) {
                Ok(image) => Some(image),
                Err(error) => {
                    log::warn!("cannot prepare mosaic edit source: {error}");
                    self.show_capture_hint("无法编辑马赛克，请重试。".to_owned());
                    return;
                }
            }
        } else {
            None
        };
        let active = if let Some(capture) = self.capture.as_mut() {
            let Some(start_annotation) = capture.document.items.get(annotation_index).cloned()
            else {
                return;
            };
            capture.annotation_adjust = Some(AnnotationAdjustGesture {
                index: annotation_index,
                kind,
                anchor,
                canvas,
                start_annotation,
                started: false,
                mosaic_source,
            });
            capture.active_monitor
        } else {
            return;
        };
        if let Some(active) = active {
            self.invalidate_capture_monitor(active);
        }
    }

    pub(in crate::app) fn on_editing_pointer_move(
        &mut self,
        index: usize,
        point: PointI,
        constrain: bool,
    ) {
        if self.text_edit.is_some() {
            return;
        }
        self.update_selection_cursor(point);
        let mut reposition_toolbar = false;
        {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            capture.cursor = Some(point);
            capture.cursor_monitor = Some(index);
            if capture.active_monitor != Some(index) {
                return;
            }
            if capture.adjust.is_some() {
                let Some(canvas) = overlay_canvas(capture, index) else {
                    return;
                };
                let Some(adjust) = capture.adjust.as_mut() else {
                    return;
                };
                let delta = PointI::new(point.x - adjust.anchor.x, point.y - adjust.anchor.y);
                let rect = adjust_selection_rect(adjust.start_rect, adjust.kind, delta, canvas);
                if capture.selection != Some(rect) {
                    // Annotations stay anchored to frozen screenshot pixels,
                    // so their selection-local coordinates shift with the
                    // origin. Recomputed only when the rectangle changes.
                    let dx = adjust.start_rect.left - rect.left;
                    let dy = adjust.start_rect.top - rect.top;
                    let mut document = adjust.start_document.clone();
                    document.translate(dx, dy);
                    capture.selection = Some(rect);
                    capture.document = document;
                    capture.hint = selection_hint(capture.selection);
                    reposition_toolbar = true;
                }
            } else if capture.annotation_adjust.is_some() {
                let Some(selection) = capture.selection else {
                    return;
                };
                let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
                let local =
                    clamp_point(point.offset(-selection.left, -selection.top), local_bounds);
                let threshold = capture.drag_threshold;
                let CaptureState {
                    annotation_adjust,
                    document,
                    ..
                } = capture;
                let Some(adjust) = annotation_adjust.as_mut() else {
                    return;
                };
                if !adjust.started && !drag_threshold_crossed(adjust.anchor, local, threshold) {
                    return;
                }
                adjust.started = true;
                let delta = PointI::new(local.x - adjust.anchor.x, local.y - adjust.anchor.y);
                let updated = adjust_annotation(
                    &adjust.start_annotation,
                    adjust.kind,
                    delta,
                    adjust.canvas,
                    adjust.mosaic_source.as_ref(),
                );
                if let Some(annotation) = document.items.get_mut(adjust.index)
                    && *annotation != updated
                {
                    *annotation = updated;
                }
            } else {
                let Some(anchor) = capture.shape_anchor else {
                    return;
                };
                let Some(selection) = capture.selection else {
                    return;
                };
                let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
                let local =
                    clamp_point(point.offset(-selection.left, -selection.top), local_bounds);
                let source = capture.mosaic_source.as_ref();
                let Some(draft) = capture.draft.as_mut() else {
                    return;
                };
                update_draft_shape(
                    draft,
                    anchor,
                    local,
                    local_bounds,
                    source,
                    constrain,
                    &mut capture.line_angle_lock,
                );
            }
        }
        self.invalidate_capture_monitor(index);
        if reposition_toolbar {
            self.reposition_toolbar();
        }
    }

    pub(in crate::app) fn on_editing_pointer_up(
        &mut self,
        index: usize,
        point: PointI,
        constrain: bool,
    ) {
        if self.text_edit.is_some() {
            return;
        }
        let mut committed = false;
        let mut adjusted = false;
        let mut committed_index = None;
        {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            if capture.active_monitor != Some(index) {
                return;
            }
            if capture.adjust.take().is_some() {
                capture.hint = selection_hint(capture.selection);
                adjusted = true;
            } else if capture.annotation_adjust.is_some() {
                let Some(selection) = capture.selection else {
                    capture.annotation_adjust = None;
                    return;
                };
                let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
                let local =
                    clamp_point(point.offset(-selection.left, -selection.top), local_bounds);
                let threshold = capture.drag_threshold;
                let Some(adjust) = capture.annotation_adjust.take() else {
                    return;
                };
                if adjust.started || drag_threshold_crossed(adjust.anchor, local, threshold) {
                    let delta = PointI::new(local.x - adjust.anchor.x, local.y - adjust.anchor.y);
                    let updated = adjust_annotation(
                        &adjust.start_annotation,
                        adjust.kind,
                        delta,
                        adjust.canvas,
                        adjust.mosaic_source.as_ref(),
                    );
                    if let Some(annotation) = capture.document.items.get_mut(adjust.index) {
                        let changed = updated != adjust.start_annotation;
                        *annotation = updated.clone();
                        if changed {
                            capture.document.record_replace(
                                adjust.index,
                                adjust.start_annotation,
                                updated,
                            );
                            committed = true;
                        }
                    }
                }
                capture.hint =
                    editing_hint(capture.selection, capture.selected_annotation.is_some());
                adjusted = true;
            } else {
                let Some(anchor) = capture.shape_anchor.take() else {
                    capture.draft = None;
                    capture.line_angle_lock = None;
                    capture.mosaic_source = None;
                    return;
                };
                let Some(selection) = capture.selection else {
                    capture.draft = None;
                    capture.line_angle_lock = None;
                    capture.mosaic_source = None;
                    return;
                };
                let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
                let local =
                    clamp_point(point.offset(-selection.left, -selection.top), local_bounds);
                let source = capture.mosaic_source.as_ref();
                if let Some(draft) = capture.draft.as_mut() {
                    update_draft_shape(
                        draft,
                        anchor,
                        local,
                        local_bounds,
                        source,
                        constrain,
                        &mut capture.line_angle_lock,
                    );
                }
                capture.line_angle_lock = None;
                capture.mosaic_source = None;
                if drag_threshold_crossed(anchor, local, capture.drag_threshold) {
                    if let Some(draft) = capture.draft.take() {
                        let new_index = capture.document.items.len();
                        capture.document.commit(draft);
                        committed_index = Some(new_index);
                        committed = true;
                    }
                } else {
                    capture.draft = None;
                }
            }
        }
        self.invalidate_capture_monitor(index);
        if let Some(selected) = committed_index {
            self.set_selected_annotation(Some(selected));
        }
        if adjusted || committed {
            self.show_toolbar();
        }
    }

    pub(in crate::app) fn undo_annotation(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        self.finish_style_edit();
        let changed = if let Some(capture) = self.capture.as_mut() {
            if capture.shape_anchor.is_some()
                || capture.adjust.is_some()
                || capture.annotation_adjust.is_some()
            {
                return;
            }
            if !capture.document.undo() {
                return;
            }
            capture.selected_annotation = None;
            capture.style_edit_origin = None;
            capture.hint = selection_hint(capture.selection);
            true
        } else {
            false
        };
        if changed {
            self.invalidate_overlays();
            self.show_toolbar();
        }
    }

    pub(in crate::app) fn redo_annotation(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        self.finish_style_edit();
        let changed = if let Some(capture) = self.capture.as_mut() {
            if capture.shape_anchor.is_some()
                || capture.adjust.is_some()
                || capture.annotation_adjust.is_some()
            {
                return;
            }
            if !capture.document.redo() {
                return;
            }
            capture.selected_annotation = None;
            capture.style_edit_origin = None;
            capture.hint = selection_hint(capture.selection);
            true
        } else {
            false
        };
        if changed {
            self.invalidate_overlays();
            self.show_toolbar();
        }
    }

    pub(in crate::app) fn on_toolbar_event(&mut self, event: WindowEvent) {
        if self.exiting
            || !matches!(
                self.phase,
                Phase::Selecting | Phase::Editing | Phase::Copying | Phase::Saving
            )
        {
            return;
        }
        let Some(toolbar_handle) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .map(|toolbar| toolbar.handle)
        else {
            return;
        };
        if event.handle != toolbar_handle {
            return;
        }

        match event.kind {
            WindowEventKind::Paint => {}
            WindowEventKind::Activated { active: false } => self.on_session_deactivated(),
            WindowEventKind::Activated { .. } => {}
            WindowEventKind::DisplayChanged | WindowEventKind::DpiChanged { .. } => {
                self.on_session_display_changed();
            }
            WindowEventKind::MouseRightUp { .. } => self.on_right_click(),
            WindowEventKind::MouseWheel { delta, modifiers } => {
                self.handle_session_wheel(delta, modifiers);
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.handle_session_key(virtual_key, modifiers),
            WindowEventKind::KeyUp { virtual_key, .. } => {
                if virtual_key == VK_SHIFT {
                    self.refresh_selection_constraint(false);
                }
                self.reassert_session_ime();
            }
            WindowEventKind::Close if self.phase == Phase::Saving => {
                if let Some(saving) = self.pending_save.as_mut() {
                    saving.close_after_save = true;
                }
                self.request_save_cancel();
            }
            WindowEventKind::Close => self.cancel_capture(),
            WindowEventKind::MouseLeave => {
                if self.phase != Phase::Editing {
                    return;
                }
                let changed = if let Some(toolbar) = self
                    .capture
                    .as_mut()
                    .and_then(|capture| capture.toolbar.as_mut())
                {
                    let mut changed = toolbar.hovered.is_some();
                    toolbar.hovered = None;
                    if toolbar.pressed.is_some_and(|hit| !hit.is_drag_control()) {
                        toolbar.pressed = None;
                        changed = true;
                    }
                    changed
                } else {
                    false
                };
                if changed {
                    self.show_toolbar();
                }
            }
            WindowEventKind::MouseMove { x, y, .. } => {
                if self.phase != Phase::Editing {
                    return;
                }
                let point = PointI::new(x, y);
                let pressed_control = self
                    .capture
                    .as_ref()
                    .and_then(|capture| capture.toolbar.as_ref())
                    .and_then(|toolbar| toolbar.pressed)
                    .filter(|hit| hit.is_drag_control());
                if let Some(control) = pressed_control {
                    if self.apply_toolbar_control(control, point) {
                        self.show_toolbar();
                    }
                } else {
                    self.update_toolbar_hover(point);
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if self.phase != Phase::Editing {
                    return;
                }
                let point = PointI::new(x, y);
                let hit = self
                    .capture
                    .as_ref()
                    .and_then(|capture| capture.toolbar.as_ref())
                    .and_then(|toolbar| toolbar.hit_test(point));
                let changed = if let Some(toolbar) = self
                    .capture
                    .as_mut()
                    .and_then(|capture| capture.toolbar.as_mut())
                {
                    let changed = toolbar.pressed != hit || toolbar.hovered != hit;
                    toolbar.pressed = hit;
                    toolbar.hovered = hit;
                    changed
                } else {
                    false
                };
                let control_changed = hit.is_some_and(|control| {
                    control.is_drag_control() && self.apply_toolbar_control(control, point)
                });
                if changed || control_changed {
                    self.show_toolbar();
                }
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                if self.phase != Phase::Editing {
                    return;
                }
                let point = PointI::new(x, y);
                let (pressed_control, command) = if let Some(toolbar) = self
                    .capture
                    .as_mut()
                    .and_then(|capture| capture.toolbar.as_mut())
                {
                    let pressed = toolbar.pressed.take();
                    let hit = toolbar.hit_test(point);
                    let pressed_control = pressed.filter(|hit| hit.is_drag_control());
                    let command = if pressed_control.is_some() {
                        None
                    } else {
                        match pressed {
                            Some(previous) if Some(previous) == hit => toolbar.command_at(previous),
                            _ => None,
                        }
                    };
                    toolbar.hovered = hit;
                    (pressed_control, command)
                } else {
                    (None, None)
                };
                if let Some(control) = pressed_control {
                    self.apply_toolbar_control(control, point);
                    self.finish_style_edit();
                }
                if let Some(command) = command {
                    self.execute_toolbar_command(command);
                } else if self.phase == Phase::Editing {
                    self.show_toolbar();
                }
            }
            _ => {}
        }
    }

    pub(in crate::app) fn update_toolbar_hover(&mut self, point: PointI) {
        if self.phase != Phase::Editing {
            return;
        }
        let hit = match self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
        {
            Some(toolbar) => toolbar.hit_test(point),
            None => return,
        };
        let changed = if let Some(toolbar) = self
            .capture
            .as_mut()
            .and_then(|capture| capture.toolbar.as_mut())
        {
            if toolbar.hovered == hit {
                false
            } else {
                toolbar.hovered = hit;
                true
            }
        } else {
            false
        };
        if changed {
            self.show_toolbar();
        }
    }

    pub(in crate::app) fn execute_toolbar_command(&mut self, command: ToolbarCommand) {
        if self.phase != Phase::Editing {
            return;
        }
        // An open text edit commits before any toolbar action, and switching
        // tools ends the edit; Cancel abandons the typed text, and Delete
        // while editing removes the whole text primitive.
        if self.text_edit.is_some() {
            if command == ToolbarCommand::Cancel {
                self.cancel_text_edit();
            } else if command == ToolbarCommand::Delete {
                let index = self.text_edit.as_ref().and_then(|edit| edit.edit_index);
                self.cancel_text_edit();
                if let Some(index) = index {
                    self.remove_text_annotation(index);
                }
            } else {
                self.commit_text_edit();
            }
        }
        self.finish_style_edit();
        match command {
            ToolbarCommand::Selection => {
                self.annotation_tool = None;
                self.set_selected_annotation(None);
                self.clear_style_panel();
                self.show_toolbar();
            }
            ToolbarCommand::Tool(tool) => {
                // Clicking the active tool deselects it and returns to
                // selection adjustment (ADR-0002).
                self.annotation_tool = next_annotation_tool(self.annotation_tool, tool);
                self.set_selected_annotation(None);
                self.clear_style_panel();
                self.show_toolbar();
            }
            ToolbarCommand::ToggleStylePanel(kind) => {
                if let Some(capture) = self.capture.as_mut() {
                    capture.style_panel = if capture.style_panel == Some(kind) {
                        None
                    } else {
                        Some(kind)
                    };
                }
                self.show_toolbar();
            }
            ToolbarCommand::SelectColor(color) => {
                self.set_annotation_color(color);
                self.finish_style_edit();
                self.clear_style_panel();
                self.show_toolbar();
            }
            ToolbarCommand::SelectStrokeWidth(width) => {
                self.annotation_width_dip = width.clamp(
                    ANNOTATION_STROKE_WIDTH_MIN_DIP,
                    ANNOTATION_STROKE_WIDTH_MAX_DIP,
                );
                self.update_selected_annotation_style();
                self.finish_style_edit();
                self.clear_style_panel();
                self.show_toolbar();
            }
            ToolbarCommand::Undo => {
                self.clear_style_panel();
                self.undo_annotation();
                self.show_toolbar();
            }
            ToolbarCommand::Redo => {
                self.clear_style_panel();
                self.redo_annotation();
                self.show_toolbar();
            }
            ToolbarCommand::Delete => {
                self.clear_style_panel();
                self.delete_selected_annotation();
            }
            ToolbarCommand::Copy => {
                self.clear_style_panel();
                self.begin_copy();
                if self.phase == Phase::Editing {
                    self.show_toolbar();
                }
            }
            ToolbarCommand::Pin => {
                self.clear_style_panel();
                self.pin_capture(false);
                if self.phase == Phase::Editing {
                    self.show_toolbar();
                }
            }
            ToolbarCommand::Save => {
                self.clear_style_panel();
                self.queue_save_dialog();
                if self.phase == Phase::Editing {
                    self.show_toolbar();
                }
            }
            ToolbarCommand::Cancel => {
                self.clear_style_panel();
                self.cancel_capture();
            }
        }
    }

    pub(in crate::app) fn current_annotation_color(&self) -> u32 {
        self.annotation_color
    }

    pub(in crate::app) fn current_annotation_width_dip(&self) -> i32 {
        self.annotation_width_dip.clamp(
            ANNOTATION_STROKE_WIDTH_MIN_DIP,
            ANNOTATION_STROKE_WIDTH_MAX_DIP,
        )
    }

    pub(in crate::app) fn apply_toolbar_control(
        &mut self,
        control: ToolbarHit,
        point: PointI,
    ) -> bool {
        match control {
            ToolbarHit::Slider => self.apply_stroke_slider(point),
            ToolbarHit::ColorArea => self.apply_color_area(point),
            ToolbarHit::HueBar => self.apply_hue_bar(point),
            ToolbarHit::Main(_) | ToolbarHit::Panel(_) => false,
        }
    }

    pub(in crate::app) fn set_annotation_color(&mut self, color: u32) {
        self.write_annotation_color(color);
        self.update_selected_annotation_style();
    }

    pub(in crate::app) fn apply_stroke_slider(&mut self, point: PointI) -> bool {
        let width = match self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .and_then(|toolbar| toolbar.panel.as_ref())
            .and_then(|panel| panel.slider.as_ref())
        {
            Some(slider) => stroke_slider_width(slider, point),
            None => return false,
        };
        if self.annotation_width_dip == width {
            false
        } else {
            self.annotation_width_dip = width;
            self.update_selected_annotation_style();
            true
        }
    }

    pub(in crate::app) fn apply_color_area(&mut self, point: PointI) -> bool {
        let area = match self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .and_then(|toolbar| toolbar.panel.as_ref())
            .and_then(|panel| panel.color_picker.as_ref())
        {
            Some(picker) => picker.area,
            None => return false,
        };
        let (saturation, value) = color_picker_sv(area, point);
        if self.annotation_saturation == saturation && self.annotation_value == value {
            return false;
        }
        self.annotation_saturation = saturation;
        self.annotation_value = value;
        self.annotation_color = hsv_to_argb(self.annotation_hue, saturation, value);
        self.update_selected_annotation_style();
        true
    }

    pub(in crate::app) fn apply_hue_bar(&mut self, point: PointI) -> bool {
        let hue_track = match self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .and_then(|toolbar| toolbar.panel.as_ref())
            .and_then(|panel| panel.color_picker.as_ref())
        {
            Some(picker) => picker.hue,
            None => return false,
        };
        let hue = color_picker_hue(hue_track, point);
        if self.annotation_hue == hue {
            return false;
        }
        self.annotation_hue = hue;
        self.annotation_color = hsv_to_argb(hue, self.annotation_saturation, self.annotation_value);
        self.update_selected_annotation_style();
        true
    }

    pub(in crate::app) fn active_overlay_handle(&self) -> Option<WindowHandle> {
        let capture = self.capture.as_ref()?;
        let active = capture.active_monitor?;
        capture.slots.get(active).map(|slot| slot.handle)
    }

    pub(in crate::app) fn hide_toolbar(&mut self) {
        if let Some(handle) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .map(|toolbar| toolbar.handle)
        {
            handle.hide();
        }
    }

    pub(in crate::app) fn focus_active_overlay(&self) {
        if let Some(handle) = self.active_overlay_handle() {
            let _ = handle.activate();
            let _ = handle.focus();
        }
    }

    pub(in crate::app) fn final_image(&mut self) -> Result<Bitmap, String> {
        self.selection_image(None)
    }

    pub(in crate::app) fn mosaic_source_image(
        &mut self,
        mosaic_index: usize,
    ) -> Result<Bitmap, String> {
        self.selection_image(Some(mosaic_index))
    }

    pub(in crate::app) fn selection_image(
        &mut self,
        mosaic_index: Option<usize>,
    ) -> Result<Bitmap, String> {
        match self
            .sync_mosaics()
            .and_then(|()| self.selection_image_once(mosaic_index))
        {
            Ok(image) => Ok(image),
            Err(GraphicsFailure::Render(error)) if error.is_device_lost() => {
                log::warn!("graphics device lost while composing image; rebuilding: {error}");
                if let Err(recovery_error) = self.rebuild_gpu_after_loss() {
                    let message = format!("图形设备丢失且无法恢复：{recovery_error}");
                    self.report_failure(message.clone());
                    return Err(message);
                }
                match self
                    .sync_mosaics()
                    .and_then(|()| self.selection_image_once(mosaic_index))
                {
                    Ok(image) => Ok(image),
                    Err(GraphicsFailure::Render(error)) if error.is_device_lost() => {
                        self.fail_capture_for_graphics_loss(&error.to_string());
                        Err(format!("无法生成图片：{error}"))
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
            Err(error) => Err(error.to_string()),
        }
    }

    /// Re-samples baked mosaic blocks after content changes below them. Earlier
    /// mosaics are refreshed first, so a later mosaic observes the same
    /// composited layers that the final rasterizer will draw.
    pub(in crate::app) fn sync_mosaics(&mut self) -> Result<(), GraphicsFailure> {
        let (revision, mosaics) = {
            let Some(capture) = self.capture.as_ref() else {
                return Ok(());
            };
            let revision = capture.document.revision();
            if revision == capture.mosaics_revision {
                return Ok(());
            }
            let mosaics: Vec<(usize, RectI, i32)> = capture
                .document
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, annotation)| match &annotation.shape {
                    AnnotationShape::Mosaic {
                        bounds, block_size, ..
                    } => Some((index, *bounds, *block_size)),
                    _ => None,
                })
                .collect();
            (revision, mosaics)
        };
        for (index, bounds, block_size) in mosaics {
            let source = self.selection_image_once(Some(index))?;
            let blocks = sample_mosaic_blocks(&source, bounds, block_size);
            if let Some(capture) = self.capture.as_mut()
                && let Some(annotation) = capture.document.items.get_mut(index)
                && let AnnotationShape::Mosaic {
                    blocks: existing, ..
                } = &mut annotation.shape
            {
                *existing = blocks;
            }
        }
        if let Some(capture) = self.capture.as_mut() {
            capture.mosaics_revision = revision;
        }
        Ok(())
    }

    pub(in crate::app) fn selection_image_once(
        &self,
        mosaic_index: Option<usize>,
    ) -> Result<Bitmap, GraphicsFailure> {
        let gpu = self
            .gpu
            .as_ref()
            .ok_or_else(|| GraphicsFailure::Message("GPU 上下文不可用".to_owned()))?;
        let capture = self
            .capture
            .as_ref()
            .ok_or_else(|| GraphicsFailure::Message("截图会话不可用".to_owned()))?;
        let selection = capture
            .selection
            .ok_or_else(|| GraphicsFailure::Message("没有选区".to_owned()))?;
        let active = capture
            .active_monitor
            .ok_or_else(|| GraphicsFailure::Message("没有活动显示器".to_owned()))?;
        let slot = capture
            .slots
            .get(active)
            .ok_or_else(|| GraphicsFailure::Message("截图遮罩不可用".to_owned()))?;
        let base = slot
            .frame
            .crop(selection)
            .map_err(|error| GraphicsFailure::Message(format!("无法截取选区：{error}")))?;
        if let Some(mosaic_index) = mosaic_index {
            // A mosaic resamples only the layers below it. Including layers
            // above would bake their pixels into the blocks and then draw them
            // again, producing double blending and ghost pixels.
            let below = capture
                .document
                .items
                .get(..mosaic_index.min(capture.document.items.len()))
                .unwrap_or_default();
            if below.is_empty() {
                return Ok(base);
            }
            return rasterize_annotations(gpu, &base, below).map_err(GraphicsFailure::Render);
        }
        if capture.document.items.is_empty() {
            return Ok(base);
        }
        rasterize_annotations(gpu, &base, &capture.document.items).map_err(GraphicsFailure::Render)
    }

    pub(in crate::app) fn toolbar_layout(&self) -> Option<ToolbarLayout> {
        if self.phase != Phase::Editing {
            return None;
        }
        let capture = self.capture.as_ref()?;
        let selection = capture.selection?;
        let active = capture.active_monitor?;
        let slot = capture.slots.get(active)?;
        let selection_screen = selection.offset(slot.bounds.left, slot.bounds.top);
        Some(build_toolbar_layout(
            capture.document.can_undo(),
            capture.document.can_redo(),
            capture.selected_annotation.is_some(),
            capture.style_panel,
            &self.context.config.recent_picked_colors,
            selection_screen,
            slot.work_area,
            slot.dpi,
        ))
    }

    pub(in crate::app) fn show_toolbar(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        let Some(layout) = self.toolbar_layout() else {
            return;
        };
        if let Err(error) = self.show_toolbar_layout(layout) {
            log::warn!("toolbar unavailable: {error}");
            self.show_capture_hint("无法显示工具栏；可使用快捷键操作。".to_owned());
        }
    }

    pub(in crate::app) fn show_toolbar_layout(
        &mut self,
        layout: ToolbarLayout,
    ) -> Result<(), String> {
        let active_tool = self.annotation_tool;
        let color = self.current_annotation_color();
        let width_dip = self.current_annotation_width_dip();
        let panel_kind = layout.panel.as_ref().map(|panel| panel.kind);
        let existing = self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref());
        let existing_handle = existing.map(|toolbar| toolbar.handle);
        let existing_panel_kind =
            existing.and_then(|toolbar| toolbar.panel.as_ref().map(|p| p.kind));
        let existing_hovered = existing.and_then(|toolbar| toolbar.hovered);
        let existing_pressed = existing.and_then(|toolbar| toolbar.pressed);
        let preserve_pointer = existing_panel_kind == panel_kind;
        let hovered = if preserve_pointer {
            existing_hovered
        } else {
            None
        };
        let pressed = if preserve_pointer {
            existing_pressed
        } else {
            None
        };
        let items: Vec<ToolbarItem<'_>> = layout
            .buttons
            .iter()
            .enumerate()
            .map(|(index, button)| {
                let active = match button.command {
                    ToolbarCommand::Selection => active_tool.is_none(),
                    ToolbarCommand::Tool(tool) => active_tool == Some(tool),
                    _ => false,
                };
                let open = matches!(
                    button.command,
                    ToolbarCommand::ToggleStylePanel(kind) if Some(kind) == panel_kind
                );
                ToolbarItem {
                    bounds: button.bounds,
                    icon: button.icon,
                    label: button.show_label.then_some(button.label),
                    active,
                    enabled: button.enabled,
                    hovered: hovered == Some(ToolbarHit::Main(index)),
                    pressed: pressed == Some(ToolbarHit::Main(index)),
                    open,
                    primary: button.primary,
                    starts_group: button.starts_group,
                    color: matches!(
                        button.command,
                        ToolbarCommand::ToggleStylePanel(StylePanelKind::Color)
                    )
                    .then_some(color),
                }
            })
            .collect();
        let panel_items: Vec<ToolbarPanelItem> = layout
            .panel
            .as_ref()
            .map(|panel| {
                panel
                    .items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let entry = match item.entry {
                            ToolbarPanelEntryLayout::Swatch(color) => {
                                ToolbarPanelEntry::Swatch { color }
                            }
                            ToolbarPanelEntryLayout::Stroke(width_dip) => {
                                ToolbarPanelEntry::Stroke { width_dip }
                            }
                        };
                        let selected = match item.command {
                            ToolbarCommand::SelectColor(swatch) => swatch == color,
                            ToolbarCommand::SelectStrokeWidth(option) => option == width_dip,
                            _ => false,
                        };
                        ToolbarPanelItem {
                            bounds: item.bounds,
                            entry,
                            selected,
                            hovered: hovered == Some(ToolbarHit::Panel(index)),
                            pressed: pressed == Some(ToolbarHit::Panel(index)),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let panel_value = layout.panel.as_ref().map(|panel| match panel.kind {
            StylePanelKind::Color => format!("#{:06X}", color & 0x00FF_FFFF),
            StylePanelKind::StrokeWidth => format!("{width_dip} px"),
        });
        let panel_surface = layout.panel.as_ref().map(|panel| ToolbarPanel {
            bounds: panel.bounds,
            title: panel.title,
            value: panel_value.as_deref(),
            items: &panel_items,
            slider: panel.slider.as_ref().map(|slider| ToolbarSlider {
                track: slider.track,
                fraction: stroke_slider_fraction(slider, width_dip),
                hovered: hovered == Some(ToolbarHit::Slider),
                pressed: pressed == Some(ToolbarHit::Slider),
            }),
            color_picker: panel
                .color_picker
                .as_ref()
                .map(|picker| ToolbarColorPicker {
                    area: picker.area,
                    hue_track: picker.hue,
                    hue: self.annotation_hue,
                    saturation: self.annotation_saturation,
                    value: self.annotation_value,
                    area_hovered: hovered == Some(ToolbarHit::ColorArea),
                    area_pressed: pressed == Some(ToolbarHit::ColorArea),
                    hue_hovered: hovered == Some(ToolbarHit::HueBar),
                    hue_pressed: pressed == Some(ToolbarHit::HueBar),
                }),
        });
        let bitmap = render_toolbar(&ToolbarSurface {
            width: layout.width,
            height: layout.height,
            dpi: layout.dpi,
            theme: self.shell.theme,
            row: layout.row_bounds,
            items: &items,
            panel: panel_surface,
        })
        .map_err(|error| format!("无法渲染工具栏：{error}"))?;
        let position = PointI::new(layout.bounds.left, layout.bounds.top);
        let mut new_surface = None;
        let (handle, new_window) = if let Some(handle) = existing_handle {
            let Some(toolbar) = self
                .capture
                .as_mut()
                .and_then(|capture| capture.toolbar.as_mut())
            else {
                return Err("工具栏不可用".to_owned());
            };
            toolbar
                .surface
                .set_frame(&bitmap)
                .and_then(|()| toolbar.surface.present(handle, position, 255))
                .map_err(|error| format!("更新工具栏窗口失败：{error}"))?;
            (handle, None)
        } else {
            let weak = self.this.clone();
            let owner = self
                .active_overlay_handle()
                .ok_or_else(|| "截图遮罩不可用".to_owned())?;
            let window = Window::create_owned(
                &WindowConfig {
                    title: TOOLBAR_TITLE,
                    bounds: layout.bounds,
                    kind: WindowKind::Toolbar,
                    visible: false,
                },
                owner,
                move |event| {
                    if let Some(app) = weak.upgrade() {
                        let effects = {
                            let mut state = app.borrow_mut();
                            state.on_toolbar_event(event);
                            state.take_effects()
                        };
                        for effect in effects {
                            run_effect(&app, effect);
                        }
                    }
                },
            )
            .map_err(|error| format!("创建工具栏失败：{error}"))?;
            let handle = window.handle();
            let surface =
                LayeredWindowSurface::from_frame(&bitmap).map_err(|error| error.to_string())?;
            surface
                .present(handle, position, 255)
                .map_err(|error| error.to_string())?;
            new_surface = Some(surface);
            (handle, Some(window))
        };
        handle.show_inactive();

        let Some(capture) = self.capture.as_mut() else {
            return Err("截图会话不可用".to_owned());
        };
        if let Some(window) = new_window {
            let Some(surface) = new_surface else {
                return Err("工具栏显示表面不可用".to_owned());
            };
            capture.toolbar = Some(ToolbarUi {
                _window: window,
                handle,
                surface,
                buttons: layout.buttons,
                panel: layout.panel,
                pressed,
                hovered,
                width: layout.width,
                height: layout.height,
            });
        } else if let Some(toolbar) = capture.toolbar.as_mut() {
            toolbar.buttons = layout.buttons;
            toolbar.panel = layout.panel;
            toolbar.hovered = hovered;
            toolbar.pressed = pressed;
            toolbar.width = layout.width;
            toolbar.height = layout.height;
        }
        Ok(())
    }

    /// Moves the toolbar to follow the selection without re-rendering its
    /// bitmap; used during selection move/resize gestures.
    pub(in crate::app) fn reposition_toolbar(&self) {
        let Some(toolbar) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
        else {
            return;
        };
        let Some(layout) = self.toolbar_layout() else {
            return;
        };
        if let Err(error) = toolbar.handle.move_to(layout.bounds) {
            log::warn!("failed to follow selection with toolbar: {error}");
        }
    }

    /// Opens the native text input at `local` (selection-local anchor).
    pub(in crate::app) fn open_text_input(&mut self, local: PointI, dpi: u32) {
        let size = scale_dip(TEXT_FONT_SIZE_DIP, dpi).max(8);
        let style = AnnotationStyle::new(
            self.current_annotation_color(),
            self.current_annotation_width_dip(),
        );
        self.begin_text_edit(local, size, style, String::new(), None, None);
    }

    /// Re-opens an existing text primitive for editing (hidden while editing).
    /// `click_local` is the selection-local click point, used to place the
    /// caret where the user clicked.
    pub(in crate::app) fn open_text_editor(
        &mut self,
        annotation_index: usize,
        click_local: Option<PointI>,
    ) {
        let Some((local, size, style, text)) = self.capture.as_ref().and_then(|capture| {
            let annotation = capture.document.items.get(annotation_index)?;
            match &annotation.shape {
                AnnotationShape::Text {
                    position,
                    text,
                    size,
                    ..
                } => Some((*position, *size, annotation.style, text.clone())),
                _ => None,
            }
        }) else {
            return;
        };
        let caret_offset = click_local.map(|click| click.offset(-local.x, -local.y));
        self.begin_text_edit(
            local,
            size,
            style,
            text,
            Some(annotation_index),
            caret_offset,
        );
    }

    pub(in crate::app) fn begin_text_edit(
        &mut self,
        local: PointI,
        size: i32,
        style: AnnotationStyle,
        text: String,
        edit_index: Option<usize>,
        caret_offset: Option<PointI>,
    ) {
        self.drop_text_edit();
        self.set_selected_annotation(None);
        let padding = text_input::TEXT_PADDING;
        let Some((overlay, anchor_screen, screen)) = self.capture.as_ref().and_then(|capture| {
            let slot = capture.slots.get(capture.active_monitor?)?;
            let selection = capture.selection?;
            let anchor_screen = PointI::new(
                slot.bounds.left + selection.left + local.x,
                slot.bounds.top + selection.top + local.y,
            );
            let screen = RectI::from_xywh(
                anchor_screen.x - padding,
                anchor_screen.y - padding,
                size.max(1) * 2 + padding * 2,
                size.max(1) * 2 + padding * 2,
            );
            Some((slot.handle, anchor_screen, screen))
        }) else {
            return;
        };
        let Some(main) = self.shell.main_handle else {
            return;
        };
        let input = match text_input::TextInput::create(
            overlay,
            screen,
            size,
            style.color,
            main,
            self.message_token,
        ) {
            Ok(input) => input,
            Err(error) => {
                log::warn!("failed to open text input: {error}");
                return;
            }
        };
        if !text.is_empty()
            && let Err(error) = input.set_text(&text)
        {
            log::warn!("failed to pre-fill text input: {error}");
        }
        // Typing text is the one moment the user's input method is wanted
        // (ADR-0021), so the session keyboard closure is lifted here. The
        // native EDIT owns its input-method behavior, including the real
        // composition preview and candidate panel.
        self.restore_session_ime();
        match caret_offset {
            Some(offset) => {
                input.focus_at_screen(anchor_screen.offset(offset.x, offset.y));
            }
            None => input.focus(),
        }
        let screen = input.bounds().unwrap_or(screen);
        self.text_edit = Some(TextEditInfo {
            input,
            anchor: local,
            size,
            style,
            edit_index,
            screen,
        });
        self.invalidate_overlays();
    }

    /// Commits the text input (spec 3.5): empty text produces no primitive —
    /// and removes an existing one when it was being re-edited.
    pub(in crate::app) fn commit_text_edit(&mut self) {
        let Some(info) = self.text_edit.as_ref() else {
            return;
        };
        let text = info.input.text();
        let extent = if text.trim().is_empty() {
            None
        } else {
            match measure_text(&text, info.size) {
                Ok((width, height)) => Some(TextExtent::new(width, height)),
                Err(error) => {
                    log::warn!("failed to measure text annotation: {error}");
                    // Keep the native EDIT alive so the user can shorten the
                    // text. Never commit an estimated box for a primitive that
                    // the renderer will reject on every later frame.
                    self.show_capture_hint(
                        "文本过大，无法生成标注；请缩短文本或减少换行。".to_owned(),
                    );
                    return;
                }
            }
        };
        let Some(info) = self.text_edit.take() else {
            return;
        };
        if let Err(error) = info.input.destroy() {
            log::warn!("failed to destroy text input: {error}");
        }
        self.force_session_ime();
        self.annotation_tool = None;
        if text.trim().is_empty() {
            if let Some(edit_index) = info.edit_index {
                self.remove_text_annotation(edit_index);
            }
            self.invalidate_overlays();
            self.show_toolbar();
            return;
        }
        let extent = extent.unwrap_or_else(|| TextExtent::new(0, 0));
        let after = Annotation::text(info.anchor, text, info.size, extent, info.style);
        let mut selected_index = None;
        if let Some(capture) = self.capture.as_mut() {
            match info.edit_index {
                Some(edit_index) => {
                    let is_text =
                        capture
                            .document
                            .items
                            .get(edit_index)
                            .is_some_and(|annotation| {
                                matches!(annotation.shape, AnnotationShape::Text { .. })
                            });
                    if is_text {
                        capture.document.replace(edit_index, after);
                        selected_index = Some(edit_index);
                    }
                }
                None => {
                    let new_index = capture.document.items.len();
                    capture.document.commit(after);
                    selected_index = Some(new_index);
                }
            }
        }
        self.invalidate_overlays();
        if let Some(selected) = selected_index {
            self.set_selected_annotation(Some(selected));
        }
        self.show_toolbar();
    }

    /// Removes a text primitive, recorded as one reversible delete.
    pub(in crate::app) fn remove_text_annotation(&mut self, index: usize) {
        if let Some(capture) = self.capture.as_mut() {
            capture.document.remove(index);
        }
        self.invalidate_overlays();
        self.show_toolbar();
    }

    /// Abandons the text input without producing a primitive.
    pub(in crate::app) fn cancel_text_edit(&mut self) {
        self.drop_text_edit();
        self.annotation_tool = None;
        self.force_session_ime();
        self.invalidate_overlays();
    }

    /// Recomputes the text anchor after the input was right-dragged, so the
    /// committed primitive lands exactly where the input now sits.
    pub(in crate::app) fn on_text_input_moved(&mut self, screen_x: i32, screen_y: i32) {
        if let Some(info) = self.text_edit.as_mut() {
            let dx = screen_x - info.screen.left;
            let dy = screen_y - info.screen.top;
            info.anchor = PointI::new(info.anchor.x + dx, info.anchor.y + dy);
            info.screen = info.input.bounds().unwrap_or_else(|_| {
                RectI::from_xywh(
                    screen_x,
                    screen_y,
                    info.screen.width(),
                    info.screen.height(),
                )
            });
        }
        self.invalidate_overlays();
    }

    /// Destroys the text control without touching the IME or annotations.
    pub(in crate::app) fn drop_text_edit(&mut self) {
        if let Some(info) = self.text_edit.take()
            && let Err(error) = info.input.destroy()
        {
            log::warn!("failed to destroy text input: {error}");
        }
    }

    pub(in crate::app) fn restore_hidden_edit_pin(&mut self) {
        if let Some(pin_id) = self.editing_pin_id.take()
            && let Some(pin) = self.pin_ui.pins.iter().find(|pin| pin.id == pin_id)
        {
            pin.handle.show_inactive();
            log::info!("pin edit cancelled; restored pin {pin_id}");
        }
        if let Some(state) = self.editing_history_image.take() {
            self.reopen_history_after_edit = Some(state);
            log::info!("history image edit ended without commit");
        }
    }
}

pub(in crate::app) fn annotation_style(
    tool: AnnotationTool,
    color: u32,
    width_dip: i32,
    dpi: u32,
) -> AnnotationStyle {
    let base_width = scale_dip(width_dip.max(1), dpi).max(1);
    match tool {
        AnnotationTool::Highlighter => AnnotationStyle::new(
            (color & 0x00FF_FFFF) | (HIGHLIGHTER_ALPHA << 24),
            scale_dip(width_dip.max(1).saturating_mul(4), dpi).max(1),
        ),
        _ => AnnotationStyle::new(color, base_width),
    }
}

pub(in crate::app) fn opaque_annotation_color(color: u32) -> u32 {
    (color & 0x00FF_FFFF) | 0xFF00_0000
}

pub(in crate::app) fn style_width_dip_from_stroke(
    tool: AnnotationTool,
    stroke_width: i32,
    dpi: u32,
) -> i32 {
    let dpi = i64::from(dpi.max(96));
    let multiplier = if tool == AnnotationTool::Highlighter {
        4
    } else {
        1
    };
    let denominator = dpi * multiplier;
    let numerator = i64::from(stroke_width.max(1)) * 96;
    let width_dip = ((numerator + denominator / 2) / denominator).clamp(
        i64::from(ANNOTATION_STROKE_WIDTH_MIN_DIP),
        i64::from(ANNOTATION_STROKE_WIDTH_MAX_DIP),
    );
    width_dip as i32
}

pub(in crate::app) fn mosaic_block_size(dpi: u32) -> i32 {
    scale_dip(MOSAIC_BLOCK_DIP, dpi).max(2)
}

pub(in crate::app) fn update_draft_shape(
    draft: &mut Annotation,
    anchor: PointI,
    point: PointI,
    bounds: RectI,
    mosaic_source: Option<&Bitmap>,
    constrain: bool,
    line_angle_lock: &mut Option<(f32, f32)>,
) {
    if !constrain {
        *line_angle_lock = None;
    }
    match &mut draft.shape {
        AnnotationShape::Rectangle { bounds: rect } | AnnotationShape::Ellipse { bounds: rect } => {
            let end = if constrain {
                square_endpoint(anchor, point, bounds)
            } else {
                point
            };
            if let Some(updated) = RectI::from_inclusive_points(anchor, end, bounds) {
                *rect = updated;
            }
        }
        AnnotationShape::Line { end, .. } | AnnotationShape::Arrow { end, .. } => {
            let previous = *end;
            *end = if constrain {
                locked_line_endpoint(anchor, previous, point, bounds, line_angle_lock)
            } else {
                point
            };
        }
        AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
            if constrain {
                points.clear();
                points.push(anchor);
                if point != anchor {
                    points.push(point);
                }
            } else if points.last() != Some(&point) {
                points.push(point);
            }
        }
        AnnotationShape::Text { .. } => {
            // Text primitives are not drag-shaped; they are placed with the
            // native input control and committed as whole units.
        }
        AnnotationShape::Mosaic {
            bounds: rect,
            block_size,
            blocks,
        } => {
            if let Some(updated) = RectI::from_inclusive_points(anchor, point, bounds) {
                *rect = updated;
                if let Some(source) = mosaic_source {
                    *blocks = sample_mosaic_blocks(source, updated, *block_size);
                }
            }
        }
    }
}

pub(in crate::app) fn locked_line_endpoint(
    anchor: PointI,
    previous: PointI,
    point: PointI,
    bounds: RectI,
    line_angle_lock: &mut Option<(f32, f32)>,
) -> PointI {
    let direction = match *line_angle_lock {
        Some(direction) => direction,
        None => {
            // Freeze the visible line's angle on the first constrained sample.
            let source = if previous != anchor { previous } else { point };
            let dx = source.x.saturating_sub(anchor.x) as f32;
            let dy = source.y.saturating_sub(anchor.y) as f32;
            let length = (dx * dx + dy * dy).sqrt();
            if length <= f32::EPSILON {
                return anchor;
            }
            let direction = (dx / length, dy / length);
            *line_angle_lock = Some(direction);
            direction
        }
    };
    let dx = point.x.saturating_sub(anchor.x) as f32;
    let dy = point.y.saturating_sub(anchor.y) as f32;
    let mut along = (dx * direction.0 + dy * direction.1).max(0.0);
    let max_x = bounds
        .right
        .saturating_sub(1)
        .saturating_sub(anchor.x)
        .max(0);
    let max_y = bounds
        .bottom
        .saturating_sub(1)
        .saturating_sub(anchor.y)
        .max(0);
    let min_x = anchor.x.saturating_sub(bounds.left).max(0);
    let min_y = anchor.y.saturating_sub(bounds.top).max(0);
    if direction.0 > 0.0 {
        along = along.min(max_x as f32 / direction.0);
    } else if direction.0 < 0.0 {
        along = along.min(min_x as f32 / -direction.0);
    }
    if direction.1 > 0.0 {
        along = along.min(max_y as f32 / direction.1);
    } else if direction.1 < 0.0 {
        along = along.min(min_y as f32 / -direction.1);
    }
    let along = along.max(0.0);
    let end = PointI::new(
        anchor
            .x
            .saturating_add((direction.0 * along).round() as i32),
        anchor
            .y
            .saturating_add((direction.1 * along).round() as i32),
    );
    clamp_point(end, bounds)
}

/// Clicking the selected tool deselects it and returns to selection
/// adjustment; clicking another tool switches to it.
pub(in crate::app) fn next_annotation_tool(
    current: Option<AnnotationTool>,
    clicked: AnnotationTool,
) -> Option<AnnotationTool> {
    if current == Some(clicked) {
        None
    } else {
        Some(clicked)
    }
}

pub(in crate::app) fn annotation_tool_for_shape(shape: &AnnotationShape) -> Option<AnnotationTool> {
    match shape {
        AnnotationShape::Rectangle { .. } => Some(AnnotationTool::Rectangle),
        AnnotationShape::Ellipse { .. } => Some(AnnotationTool::Ellipse),
        AnnotationShape::Line { .. } => Some(AnnotationTool::Line),
        AnnotationShape::Arrow { .. } => Some(AnnotationTool::Arrow),
        AnnotationShape::Pen { .. } => Some(AnnotationTool::Pen),
        AnnotationShape::Highlight { .. } => Some(AnnotationTool::Highlighter),
        AnnotationShape::Text { .. } => Some(AnnotationTool::Text),
        AnnotationShape::Mosaic { .. } => Some(AnnotationTool::Mosaic),
    }
}

pub(in crate::app) fn point_handle_rect(center: PointI, size: i32) -> RectI {
    let half = size / 2;
    RectI::from_xywh(center.x - half, center.y - half, size, size)
}

pub(in crate::app) fn annotation_handle_rects(annotation: &Annotation, size: i32) -> Vec<RectI> {
    match &annotation.shape {
        AnnotationShape::Line { start, end } | AnnotationShape::Arrow { start, end } => {
            vec![
                point_handle_rect(*start, size),
                point_handle_rect(*end, size),
            ]
        }
        _ => annotation
            .bounds()
            .map(|bounds| {
                selection_handle_rects(bounds, size)
                    .iter()
                    .map(|(_, rect)| *rect)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Pointer action on the currently selected annotation: handles win over moving
/// the body, matching the selection-mode priority (ADR-0007、ADR-0059).
pub(in crate::app) fn selected_annotation_pointer_action(
    annotation: &Annotation,
    point: PointI,
    dpi: u32,
    handle_size: i32,
) -> Option<AnnotationAdjustKind> {
    if let Some(handle) = hit_test_annotation_handle(annotation, point, handle_size) {
        return Some(AnnotationAdjustKind::Resize(handle));
    }
    annotation
        .hit_test(point, annotation_hit_tolerance(&annotation.style, dpi))
        .then_some(AnnotationAdjustKind::Move)
}

pub(in crate::app) fn annotation_handle_cursor_shape(handle: AnnotationHandle) -> CursorShape {
    match handle {
        AnnotationHandle::Box(handle) => selection_cursor_shape(handle),
        AnnotationHandle::LineStart | AnnotationHandle::LineEnd => CursorShape::Move,
    }
}

pub(in crate::app) fn hit_test_annotation_handle(
    annotation: &Annotation,
    point: PointI,
    radius: i32,
) -> Option<AnnotationHandle> {
    match &annotation.shape {
        AnnotationShape::Line { start, end } | AnnotationShape::Arrow { start, end } => {
            let mut best: Option<(i32, AnnotationHandle)> = None;
            for (handle, center) in [
                (AnnotationHandle::LineStart, *start),
                (AnnotationHandle::LineEnd, *end),
            ] {
                let distance = (point.x - center.x).abs().max((point.y - center.y).abs());
                if distance > radius {
                    continue;
                }
                if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                    best = Some((distance, handle));
                }
            }
            best.map(|(_, handle)| handle)
        }
        _ => {
            let bounds = annotation.bounds()?;
            hit_test_selection_handle(bounds, point, radius).map(AnnotationHandle::Box)
        }
    }
}

pub(in crate::app) fn annotation_hit_tolerance(style: &AnnotationStyle, dpi: u32) -> i32 {
    style
        .effective_stroke_width()
        .saturating_add(1)
        .saturating_div(2)
        .saturating_add(scale_dip(4, dpi).max(2))
}

pub(in crate::app) fn hit_test_annotation(
    annotations: &[Annotation],
    point: PointI,
    dpi: u32,
) -> Option<usize> {
    annotations
        .iter()
        .enumerate()
        .rev()
        .find(|(_, annotation)| {
            annotation.hit_test(point, annotation_hit_tolerance(&annotation.style, dpi))
        })
        .map(|(index, _)| index)
}

pub(in crate::app) fn clamp_translation(delta: PointI, bounds: RectI, canvas: RectI) -> PointI {
    let dx = if bounds.width() > canvas.width() {
        0
    } else {
        let min = canvas.left.saturating_sub(bounds.left);
        let max = canvas.right.saturating_sub(bounds.right);
        delta.x.clamp(min, max.max(min))
    };
    let dy = if bounds.height() > canvas.height() {
        0
    } else {
        let min = canvas.top.saturating_sub(bounds.top);
        let max = canvas.bottom.saturating_sub(bounds.bottom);
        delta.y.clamp(min, max.max(min))
    };
    PointI::new(dx, dy)
}

pub(in crate::app) fn resize_stroke_points(points: &mut [PointI], start: RectI, updated: RectI) {
    let map_axis = |value: i32, start_min: i32, start_len: i32, new_min: i32, new_len: i32| {
        if start_len <= 1 {
            return new_min;
        }
        let start_span = i64::from(start_len - 1);
        let new_span = i64::from(new_len - 1);
        let offset = i64::from(value.saturating_sub(start_min));
        let scaled = (offset * new_span + start_span / 2) / start_span;
        new_min.saturating_add(i32::try_from(scaled).unwrap_or(i32::MAX))
    };
    for point in points.iter_mut() {
        *point = PointI::new(
            map_axis(
                point.x,
                start.left,
                start.width(),
                updated.left,
                updated.width(),
            ),
            map_axis(
                point.y,
                start.top,
                start.height(),
                updated.top,
                updated.height(),
            ),
        );
    }
}

pub(in crate::app) fn adjust_annotation(
    start: &Annotation,
    kind: AnnotationAdjustKind,
    delta: PointI,
    canvas: RectI,
    mosaic_source: Option<&Bitmap>,
) -> Annotation {
    match kind {
        AnnotationAdjustKind::Move => {
            let Some(bounds) = start.bounds() else {
                return start.clone();
            };
            let delta = clamp_translation(delta, bounds, canvas);
            let mut annotation = start.clone();
            annotation.translate(delta.x, delta.y);
            if let AnnotationShape::Mosaic {
                bounds,
                block_size,
                blocks,
            } = &mut annotation.shape
                && let Some(source) = mosaic_source
            {
                let block_size = *block_size;
                *blocks = sample_mosaic_blocks(source, *bounds, block_size);
            }
            annotation
        }
        AnnotationAdjustKind::Resize(AnnotationHandle::LineStart) => {
            let mut annotation = start.clone();
            match &mut annotation.shape {
                AnnotationShape::Line {
                    start: line_start, ..
                }
                | AnnotationShape::Arrow {
                    start: line_start, ..
                } => {
                    *line_start = clamp_point(line_start.offset(delta.x, delta.y), canvas);
                }
                _ => return start.clone(),
            }
            annotation
        }
        AnnotationAdjustKind::Resize(AnnotationHandle::LineEnd) => {
            let mut annotation = start.clone();
            match &mut annotation.shape {
                AnnotationShape::Line { end, .. } | AnnotationShape::Arrow { end, .. } => {
                    *end = clamp_point(end.offset(delta.x, delta.y), canvas);
                }
                _ => return start.clone(),
            }
            annotation
        }
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(handle)) => {
            let Some(start_bounds) = start.bounds() else {
                return start.clone();
            };
            let updated_bounds =
                adjust_annotation_bounds(start_bounds, AdjustKind::Resize(handle), delta, canvas);
            let mut annotation = start.clone();
            match &mut annotation.shape {
                AnnotationShape::Rectangle { bounds } | AnnotationShape::Ellipse { bounds } => {
                    *bounds = updated_bounds;
                }
                AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                    resize_stroke_points(points, start_bounds, updated_bounds);
                }
                AnnotationShape::Mosaic {
                    bounds,
                    block_size,
                    blocks,
                } => {
                    *bounds = updated_bounds;
                    if let Some(source) = mosaic_source {
                        let block_size = *block_size;
                        *blocks = sample_mosaic_blocks(source, updated_bounds, block_size);
                    }
                }
                AnnotationShape::Line { .. }
                | AnnotationShape::Arrow { .. }
                | AnnotationShape::Text { .. } => {
                    return start.clone();
                }
            }
            annotation
        }
    }
}

pub(in crate::app) fn style_edit_from_origin(
    origin: StyleEditOrigin,
    annotations: &[Annotation],
) -> Option<(usize, Annotation, Annotation)> {
    let after = annotations.get(origin.index)?.clone();
    if after == origin.before {
        None
    } else {
        Some((origin.index, origin.before, after))
    }
}

pub(in crate::app) fn editing_hint(selection: Option<RectI>, selected: bool) -> String {
    if selected && selection.is_some() {
        "已选中标注 · 拖动移动，拖动手柄调整· 修改样式后同步选中标注 · Delete 删除 · 点击空白处Esc 取消选中"
            .to_owned()
    } else {
        selection_hint(selection)
    }
}
