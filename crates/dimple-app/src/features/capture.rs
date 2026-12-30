//! Capture slice: screen capture session, overlay, selection, magnifier and output.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dimple_core::document::Document;
use dimple_core::{Annotation, Bitmap, PointI, RectI, SizeU};
use dimple_render::overlay::{
    clamp_loupe_offset, continuous_loupe_zoom, normalize_loupe_zoom, stepped_loupe_offset,
};
use dimple_render::{
    GpuContext, LoupeColorFormat, OverlayRenderer, OverlayScene, PointerAssist,
    clear_text_raster_cache, encode_png,
};
use dimple_win::app_ui::MainTab;
use dimple_win::capture_gdi::capture_monitor;
use dimple_win::clipboard::PublishError;
use dimple_win::monitor::{MonitorInfo, enumerate_monitors};
use dimple_win::os::{
    ComApartment, cursor_position, mouse_drag_threshold, set_cursor_position,
    settle_desktop_composition,
};
use dimple_win::window::{
    CursorShape, KeyModifiers, Window, WindowConfig, WindowEvent, WindowEventKind, WindowHandle,
    WindowKind, foreground_window_raw, set_cursor_shape, window_owner_raw,
};
use dimple_win::window_elements::window_subregions;
use dimple_win::window_regions::{WindowRegion, WindowRegionKind, top_level_window_regions};
use dimple_win::{clipboard, ime};

use crate::app::ui::toolbar::ToolbarUi;
use crate::app::{
    App, CopyPayload, Effect, GraphicsFailure, MSG_CAPTURE_READY, MSG_COPY_READY, MSG_SAVE_READY,
    MSG_WINDOW_REFINED, PendingSaveOwnership, Phase, SaveFailure, SavingState, VK_A, VK_C, VK_D,
    VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F, VK_I, VK_LEFT, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_T,
    VK_UP, VK_W, VK_Y, VK_Z, clamp_point, clear_pending_save_marker, discard_abandoned_save_result,
    io_error_summary, normalize_png_destination, path_label, save_image_to_temp_with_cancel,
    scale_dip,
};
use crate::jobs;
use crate::jobs::JobHandle;

use super::editor::{
    AnnotationAdjustGesture, StyleEditOrigin, StylePanelKind, annotation_handle_rects,
};
use super::history::{CopyHistoryEntry, bitmap_fingerprint};
use super::shell::run_effect;

pub(in crate::app) const DEFAULT_OVERLAY_HINT: &str =
    "拖动框选 · 移动鼠标识别窗口与面板，点击选中 · Esc 取消";

pub(in crate::app) const SELECTION_HANDLE_SIZE_DIP: i32 = 8;

pub(in crate::app) const SELECTION_HANDLE_MIN_HIT: i32 = 6;

/// A resize handle on the committed selection (corners and edge midpoints).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SelectionHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum AdjustKind {
    Move,
    Resize(SelectionHandle),
}

/// A move/resize gesture on the committed selection. Annotation lists and
/// command history are snapshotted as vector geometry only (never bitmaps);
/// each pointer move recomputes the result from the snapshot so the gesture
/// cannot drift, and `Esc` restores the exact pre-gesture state.
pub(in crate::app) struct AdjustGesture {
    pub(in crate::app) kind: AdjustKind,
    pub(in crate::app) anchor: PointI,
    pub(in crate::app) start_rect: RectI,
    pub(in crate::app) start_document: Document,
}

pub(in crate::app) struct CapturedMonitor {
    pub(in crate::app) info: MonitorInfo,
    pub(in crate::app) frame: Bitmap,
}

pub(in crate::app) struct CapturePayload {
    pub(in crate::app) monitors: Vec<CapturedMonitor>,
    pub(in crate::app) windows: Vec<WindowRegion>,
}

pub(in crate::app) type CaptureResult = Result<CapturePayload, String>;

pub(in crate::app) struct OverlaySlot {
    // Kept solely to own the native window until the capture session ends.
    pub(in crate::app) _window: Window,
    pub(in crate::app) handle: WindowHandle,
    pub(in crate::app) bounds: RectI,
    pub(in crate::app) work_area: RectI,
    pub(in crate::app) dpi: u32,
    pub(in crate::app) frame: Bitmap,
    pub(in crate::app) renderer: Option<OverlayRenderer>,
}

/// Cached UI Automation subregions for one top-level window (ADR-0030).
pub(in crate::app) enum WindowRefinement {
    Pending,
    Ready(Vec<RectI>),
    Unavailable,
}

pub(in crate::app) struct PendingRefinement {
    pub(in crate::app) capture_id: u64,
    pub(in crate::app) window: isize,
    pub(in crate::app) receiver: Receiver<Result<Vec<RectI>, String>>,
    pub(in crate::app) job: JobHandle,
}

pub(in crate::app) struct CaptureState {
    // Drop the toolbar before its owner overlay so its handler is unregistered
    // and the window is destroyed explicitly rather than by the owner.
    pub(in crate::app) toolbar: Option<ToolbarUi>,
    pub(in crate::app) capture_id: u64,
    pub(in crate::app) slots: Vec<OverlaySlot>,
    pub(in crate::app) selection: Option<RectI>,
    pub(in crate::app) anchor: Option<PointI>,
    pub(in crate::app) active_monitor: Option<usize>,
    pub(in crate::app) windows: Vec<WindowRegion>,
    pub(in crate::app) refinements: HashMap<isize, WindowRefinement>,
    pub(in crate::app) preview: Option<RectI>,
    pub(in crate::app) preview_monitor: Option<usize>,
    pub(in crate::app) press_region: Option<RectI>,
    pub(in crate::app) drag_started: bool,
    pub(in crate::app) selection_gesture_cancelled: bool,
    pub(in crate::app) drag_threshold: PointI,
    /// Last overlay-local cursor position and its monitor, for the pointer
    /// assist (crosshair + magnifier, ADR-0020).
    pub(in crate::app) cursor: Option<PointI>,
    pub(in crate::app) cursor_monitor: Option<usize>,
    /// Color value format for the magnifier info bar.
    pub(in crate::app) loupe_color_format: LoupeColorFormat,
    /// Session-only magnifier content zoom and pan offset (ADR-0032, ADR-0048).
    pub(in crate::app) loupe_zoom: f32,
    pub(in crate::app) loupe_offset: PointI,
    pub(in crate::app) hint: String,
    pub(in crate::app) document: Document,
    pub(in crate::app) mosaics_revision: u64,
    pub(in crate::app) selected_annotation: Option<usize>,
    pub(in crate::app) annotation_adjust: Option<AnnotationAdjustGesture>,
    pub(in crate::app) style_edit_origin: Option<StyleEditOrigin>,
    pub(in crate::app) draft: Option<Annotation>,
    pub(in crate::app) shape_anchor: Option<PointI>,
    pub(in crate::app) line_angle_lock: Option<(f32, f32)>,
    pub(in crate::app) mosaic_source: Option<Bitmap>,
    pub(in crate::app) adjust: Option<AdjustGesture>,
    pub(in crate::app) style_panel: Option<StylePanelKind>,
}

impl SelectionHandle {
    /// Corner handles come first so they win distance ties against edge
    /// midpoints on very small selections.
    const ALL: [SelectionHandle; 8] = [
        SelectionHandle::TopLeft,
        SelectionHandle::TopRight,
        SelectionHandle::BottomRight,
        SelectionHandle::BottomLeft,
        SelectionHandle::Top,
        SelectionHandle::Right,
        SelectionHandle::Bottom,
        SelectionHandle::Left,
    ];
}

pub(in crate::app) fn selection_endpoint(
    anchor: PointI,
    point: PointI,
    canvas: RectI,
    constrain: bool,
) -> PointI {
    if constrain {
        square_endpoint(anchor, point, canvas)
    } else {
        point
    }
}

pub(in crate::app) fn square_endpoint(anchor: PointI, point: PointI, bounds: RectI) -> PointI {
    let dx = point.x.saturating_sub(anchor.x);
    let dy = point.y.saturating_sub(anchor.y);
    let side = dx.saturating_abs().max(dy.saturating_abs());
    let max_x = bounds.right.saturating_sub(1).max(bounds.left);
    let max_y = bounds.bottom.saturating_sub(1).max(bounds.top);
    let horizontal: i32 = if dx < 0 {
        -1
    } else if dx > 0 {
        1
    } else {
        let right_room = max_x.saturating_sub(anchor.x);
        let left_room = anchor.x.saturating_sub(bounds.left);
        if right_room >= left_room && right_room > 0 {
            1
        } else if left_room > 0 {
            -1
        } else {
            1
        }
    };
    let vertical: i32 = if dy < 0 {
        -1
    } else if dy > 0 {
        1
    } else {
        let down_room = max_y.saturating_sub(anchor.y);
        let up_room = anchor.y.saturating_sub(bounds.top);
        if down_room >= up_room && down_room > 0 {
            1
        } else if up_room > 0 {
            -1
        } else {
            1
        }
    };
    let available_x = if horizontal > 0 {
        max_x.saturating_sub(anchor.x)
    } else {
        anchor.x.saturating_sub(bounds.left)
    }
    .max(0);
    let available_y = if vertical > 0 {
        max_y.saturating_sub(anchor.y)
    } else {
        anchor.y.saturating_sub(bounds.top)
    }
    .max(0);
    let side = side.min(available_x).min(available_y).max(0);
    PointI::new(
        anchor.x.saturating_add(horizontal.saturating_mul(side)),
        anchor.y.saturating_add(vertical.saturating_mul(side)),
    )
}

impl App {
    pub(in crate::app) fn start_capture(&mut self) {
        if self.phase != Phase::Idle
            || self.exiting
            || self
                .shell
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        if !main_handle.is_valid() {
            return;
        }
        let history_was_visible = self.history.visible || self.history.pending_backdrop.is_some();
        self.hide_history_panel();

        let hide_ui = self.context.config.hide_ui_on_capture;
        let restore_main = self.shell.main_visible && hide_ui;
        if restore_main {
            self.hide_main();
        }
        let wait_for_composition = restore_main || history_was_visible;
        self.restore_main = restore_main;
        self.phase = Phase::Capturing;
        let (sender, receiver) = mpsc::channel();
        self.pending_capture = Some(receiver);
        self.set_status("正在抓取屏幕。");
        log::info!("capture requested (restore main window: {restore_main})");

        let message_token = self.message_token;
        let job = match jobs::spawn_capture(move || {
            if wait_for_composition {
                // Wait until hidden Dimple windows have actually been composed
                // out of the desktop before BitBlt reads it (ADR-0003/ADR-0033).
                settle_desktop_composition();
            }
            let result = (|| -> Result<CapturePayload, String> {
                let monitors = enumerate_monitors().map_err(|error| error.to_string())?;
                let mut captured = Vec::with_capacity(monitors.len());
                for info in monitors {
                    let frame = capture_monitor(&info)
                        .map_err(|error| format!("{}: {error}", info.device_name))?;
                    captured.push(CapturedMonitor { info, frame });
                }
                let windows = match top_level_window_regions() {
                    Ok(windows) => windows,
                    Err(error) => {
                        log::warn!("window region snapshot unavailable: {error}");
                        Vec::new()
                    }
                };
                Ok(CapturePayload {
                    monitors: captured,
                    windows,
                })
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_CAPTURE_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after capture: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.report_failure(format!("无法启动抓屏工作线程：{error}"));
                return;
            }
        };
        self.pending_capture_job = Some(job);
    }

    pub(in crate::app) fn on_capture_ready(&mut self) {
        if self.phase != Phase::Capturing {
            return;
        }
        let Some(receiver) = self.pending_capture.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(captured)) => {
                if let Err(error) = self.start_overlay_session(captured) {
                    self.report_failure(format!("无法打开截图遮罩：{error}"));
                }
            }
            Ok(Err(error)) => self.report_failure(format!("截图失败：{error}")),
            Err(TryRecvError::Empty) => {
                self.pending_capture = Some(receiver);
            }
            Err(TryRecvError::Disconnected) => {
                self.report_failure("截图工作线程提前终止。".to_owned())
            }
        }
    }

    pub(in crate::app) fn start_overlay_session(
        &mut self,
        payload: CapturePayload,
    ) -> Result<(), String> {
        let CapturePayload {
            monitors: captured,
            windows,
        } = payload;
        if captured.is_empty() {
            return Err("没有可截图的显示器".to_owned());
        }
        let cursor = cursor_position().ok();
        let focus_index = cursor
            .and_then(|point| {
                captured
                    .iter()
                    .position(|monitor| monitor.info.bounds.contains_point(point))
            })
            .or_else(|| captured.iter().position(|monitor| monitor.info.is_primary))
            .unwrap_or(0);
        let focus_bounds = captured.get(focus_index).map(|monitor| monitor.info.bounds);
        let initial_hit = cursor.zip(focus_bounds).and_then(|(point, bounds)| {
            let window = window_region_at(&windows, bounds, point)?;
            let region = window
                .bounds
                .intersect(&bounds)?
                .offset(-bounds.left, -bounds.top);
            Some((region, window))
        });
        let preview = initial_hit.map(|(region, _)| region);
        let initial_window = initial_hit.map(|(_, window)| window);
        let preview_monitor = preview.map(|_| focus_index);

        let gpu = GpuContext::new().map_err(|error| format!("GPU 初始化失败：{error}"))?;
        let weak = self.this.clone();
        let mut slots = Vec::with_capacity(captured.len());
        for monitor in captured {
            let weak = weak.clone();
            let bounds = monitor.info.bounds;
            let work_area = monitor.info.work_area;
            let dpi = monitor.info.dpi;
            let window = Window::create(
                &WindowConfig {
                    title: "Dimple 截图",
                    bounds,
                    kind: WindowKind::Overlay,
                    visible: false,
                },
                move |event| {
                    if let Some(app) = weak.upgrade() {
                        let effects = {
                            let mut state = app.borrow_mut();
                            state.on_overlay_event(event);
                            state.take_effects()
                        };
                        for effect in effects {
                            run_effect(&app, effect);
                        }
                    }
                },
            )
            .map_err(|error| format!("创建遮罩失败：{error}"))?;
            let handle = window.handle();
            slots.push(OverlaySlot {
                _window: window,
                handle,
                bounds,
                work_area,
                dpi,
                frame: monitor.frame,
                renderer: None,
            });
        }

        self.gpu = Some(gpu);
        let capture_id = self.next_capture_id;
        self.next_capture_id = self.next_capture_id.wrapping_add(1);
        self.capture = Some(CaptureState {
            capture_id,
            slots,
            selection: None,
            anchor: None,
            active_monitor: None,
            windows,
            refinements: HashMap::new(),
            preview,
            preview_monitor,
            press_region: None,
            drag_started: false,
            selection_gesture_cancelled: false,
            cursor: None,
            cursor_monitor: None,
            loupe_color_format: LoupeColorFormat::Rgb,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom) as f32,
            loupe_offset: PointI::new(0, 0),
            drag_threshold: mouse_drag_threshold(),
            hint: DEFAULT_OVERLAY_HINT.to_owned(),
            document: Document::default(),
            mosaics_revision: 0,
            selected_annotation: None,
            annotation_adjust: None,
            style_edit_origin: None,
            draft: None,
            shape_anchor: None,
            line_angle_lock: None,
            mosaic_source: None,
            adjust: None,
            style_panel: None,
            toolbar: None,
        });
        self.phase = Phase::Selecting;
        if preview.is_some()
            && let Some(window) = initial_window
        {
            self.maybe_request_refinement(&window);
        }
        // A TSF IME would consume letter keys before any window sees them, so
        // the session closes the IME keyboard (ADR-0021).
        self.force_session_ime();

        let slot_count = self
            .capture
            .as_ref()
            .map_or(0, |capture| capture.slots.len());
        for index in 0..slot_count {
            self.render_overlay(index)
                .map_err(|error| format!("遮罩首帧失败：{error}"))?;
        }

        let handles: Vec<WindowHandle> = self
            .capture
            .as_ref()
            .map(|capture| capture.slots.iter().map(|slot| slot.handle).collect())
            .unwrap_or_default();
        for handle in &handles {
            handle.show();
        }
        if !handles
            .get(focus_index)
            .is_some_and(|handle| handle.activate())
        {
            return Err("无法激活截图遮罩；已取消本次截图。".to_owned());
        }
        Ok(())
    }

    pub(in crate::app) fn render_overlay(&mut self, index: usize) -> Result<(), GraphicsFailure> {
        self.sync_mosaics()?;
        let toolbar_screen = self.toolbar_layout().map(|layout| layout.bounds);
        let editing = self.phase == Phase::Editing;
        let phase = self.phase;
        let text_editing = self.text_edit.is_some();
        let editing_pin_id = self.editing_pin_id.is_some();
        let editing_history_image = self.editing_history_image.is_some();
        let image_edit_session = editing_pin_id || editing_history_image;
        let App { gpu, capture, .. } = self;
        let gpu = gpu
            .as_ref()
            .ok_or_else(|| GraphicsFailure::Message("GPU 上下文不可用".to_owned()))?;
        let capture = capture
            .as_mut()
            .ok_or_else(|| GraphicsFailure::Message("截图会话不可用".to_owned()))?;
        let selection = if capture.active_monitor == Some(index) {
            capture.selection
        } else {
            None
        };
        let preview = if capture.selection.is_none() && capture.preview_monitor == Some(index) {
            capture.preview
        } else {
            None
        };
        // Handles and the selected-annotation outline are overlay-only
        // affordances drawn just for the active monitor during editing. The
        // native text input is the visible editing element, so no outline or
        // handles are drawn while it is open.
        let selected_annotation = capture
            .selected_annotation
            .and_then(|index| capture.document.items.get(index));
        let hint = if editing_pin_id {
            "贴图编辑 · 选择工具继续标注 · Enter/Ctrl+C 更新并复制 · Ctrl+S 保存 · Esc 取消"
                .to_owned()
        } else if editing_history_image {
            "图片编辑 · 选择工具继续标注 · Enter/Ctrl+C 更新并复制 · Ctrl+S 保存 · Esc 取消"
                .to_owned()
        } else {
            capture.hint.clone()
        };
        let (handles, selected_outline): (Vec<RectI>, Option<RectI>) =
            if editing && !text_editing && capture.active_monitor == Some(index) {
                match selection {
                    Some(selection) => {
                        let dpi = capture.slots.get(index).map(|slot| slot.dpi).unwrap_or(96);
                        let size = selection_handle_size(dpi);
                        if let Some(annotation) = selected_annotation {
                            let handles = annotation_handle_rects(annotation, size)
                                .into_iter()
                                .map(|rect| rect.offset(selection.left, selection.top))
                                .collect();
                            (handles, annotation.bounds())
                        } else if image_edit_session {
                            (Vec::new(), None)
                        } else {
                            let handles = selection_handle_rects(selection, size)
                                .iter()
                                .map(|(_, rect)| *rect)
                                .collect();
                            (handles, None)
                        }
                    }
                    None => (Vec::new(), None),
                }
            } else {
                (Vec::new(), None)
            };
        let editing_hidden = self
            .text_edit
            .as_ref()
            .and_then(|edit| edit.edit_index)
            .filter(|hidden| *hidden < capture.document.items.len());
        let owned_annotations: Vec<Annotation>;
        let annotations: &[Annotation] = match editing_hidden {
            Some(hidden) => {
                // The primitive being re-edited is hidden while its text is
                // shown by the native text input (display and input are one).
                owned_annotations = capture
                    .document
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != hidden)
                    .map(|(_, annotation)| annotation.clone())
                    .collect();
                &owned_annotations
            }
            None => &capture.document.items,
        };
        let draft = capture.draft.as_ref();
        // Pointer assist (crosshair + magnifier): shown while framing and
        // while resizing the selection from its handles — its job is
        // pixel-precise selection geometry (ADR-0020). Hidden while moving
        // the selection as a whole, and during drawing, annotation edits and
        // text editing. It locks onto the effective selection endpoint pixel
        // rather than the raw cursor, which can sit inside a grabbed handle.
        let pointer = pointer_assist_target(phase, capture, index).map(|position| {
            let (origin, color) = match capture.slots.get(index) {
                Some(slot) => (
                    PointI::new(slot.bounds.left, slot.bounds.top),
                    slot.frame.rgb(position.x, position.y).unwrap_or([0, 0, 0]),
                ),
                None => (PointI::new(0, 0), [0, 0, 0]),
            };
            PointerAssist {
                position,
                screen_position: PointI::new(
                    origin.x.saturating_add(position.x),
                    origin.y.saturating_add(position.y),
                ),
                color,
                color_format: capture.loupe_color_format,
                zoom: capture.loupe_zoom,
                offset: capture.loupe_offset,
            }
        });
        let slot = capture
            .slots
            .get_mut(index)
            .ok_or_else(|| GraphicsFailure::Message("截图遮罩索引无效".to_owned()))?;
        let slot_bounds = slot.bounds;
        // The magnifier must not hide behind the toolbar window, so its
        // rectangle is handed to the overlay for placement avoidance.
        let toolbar_local =
            toolbar_screen.map(|rect| rect.offset(-slot_bounds.left, -slot_bounds.top));
        if slot.renderer.is_none() {
            let renderer = OverlayRenderer::new(
                gpu,
                slot.handle.raw_handle(),
                slot.frame.width(),
                slot.frame.height(),
            )
            .map_err(GraphicsFailure::Render)?;
            slot.renderer = Some(renderer);
        }
        let renderer = slot
            .renderer
            .as_mut()
            .ok_or_else(|| GraphicsFailure::Message("渲染器初始化失败".to_owned()))?;
        renderer.set_hint(&hint);
        renderer
            .ensure_frame(&slot.frame)
            .map_err(GraphicsFailure::Render)?;
        renderer
            .render_annotated(OverlayScene {
                selection,
                preview,
                annotations,
                draft,
                handles: &handles,
                selected_outline,
                pointer,
                toolbar: toolbar_local,
            })
            .map_err(GraphicsFailure::Render)
    }

    /// Paints an overlay, rebuilding the session GPU stack once if a device was
    /// removed/reset. The frozen frames and Document stay on the CPU, so the
    /// retry starts from the same model instead of asking the user to redo work.
    pub(in crate::app) fn paint_overlay_with_recovery(&mut self, index: usize) {
        for attempt in 0..2 {
            match self.render_overlay(index) {
                Ok(()) => return,
                Err(error) => {
                    let device_lost = matches!(
                        &error,
                        GraphicsFailure::Render(render_error) if render_error.is_device_lost()
                    );
                    match overlay_paint_action(device_lost, attempt) {
                        OverlayPaintAction::RetryAfterRebuild => {
                            log::warn!("overlay graphics device lost; rebuilding: {error}");
                            if let Err(recovery_error) = self.rebuild_gpu_after_loss() {
                                self.fail_capture_for_graphics_loss(&recovery_error);
                                return;
                            }
                        }
                        OverlayPaintAction::FailDeviceLost => {
                            log::warn!("overlay render failed: {error}");
                            self.fail_capture_for_graphics_loss(&error.to_string());
                            return;
                        }
                        OverlayPaintAction::ShowHint => {
                            log::warn!("overlay render failed: {error}");
                            self.show_capture_hint(
                                "遮罩绘制失败，请重试或按 Esc 取消。".to_owned(),
                            );
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Replaces the UI-thread device and drops every renderer tied to the old
    /// device. Each renderer lazily recreates its swap chain from the retained
    /// CPU frame on the next paint.
    pub(in crate::app) fn rebuild_gpu_after_loss(&mut self) -> Result<(), String> {
        let gpu = GpuContext::new().map_err(|error| error.to_string())?;
        self.gpu = Some(gpu);
        if let Some(capture) = self.capture.as_mut() {
            for slot in &mut capture.slots {
                slot.renderer = None;
            }
        }
        self.invalidate_overlays();
        log::info!("GPU stack rebuilt after device loss");
        Ok(())
    }

    pub(in crate::app) fn fail_capture_for_graphics_loss(&mut self, error: &str) {
        let message = format!("图形设备丢失且无法恢复，已结束本次截图：{error}");
        self.report_failure(message);
    }

    pub(in crate::app) fn on_overlay_event(&mut self, event: WindowEvent) {
        if self.exiting
            || !matches!(
                self.phase,
                Phase::Selecting | Phase::Editing | Phase::Copying | Phase::Saving
            )
        {
            return;
        }
        let Some(index) = self.capture.as_ref().and_then(|capture| {
            capture
                .slots
                .iter()
                .position(|slot| slot.handle == event.handle)
        }) else {
            return;
        };

        match event.kind {
            WindowEventKind::Paint => self.paint_overlay_with_recovery(index),
            WindowEventKind::MouseDown { x, y, .. } if self.phase == Phase::Selecting => {
                self.on_pointer_down(index, PointI::new(x, y));
            }
            WindowEventKind::MouseMove { x, y, modifiers } if self.phase == Phase::Selecting => {
                self.on_pointer_move(index, PointI::new(x, y), modifiers.shift);
            }
            WindowEventKind::MouseUp { x, y, modifiers } if self.phase == Phase::Selecting => {
                self.on_pointer_up(index, PointI::new(x, y), modifiers.shift);
            }
            WindowEventKind::MouseDown { x, y, modifiers: _ } if self.phase == Phase::Editing => {
                self.on_editing_pointer_down(index, PointI::new(x, y));
            }
            WindowEventKind::MouseDoubleClick { x, y, .. } if self.phase == Phase::Editing => {
                self.on_editing_double_click(index, PointI::new(x, y));
            }
            WindowEventKind::MouseMove { x, y, modifiers } if self.phase == Phase::Editing => {
                self.on_editing_pointer_move(index, PointI::new(x, y), modifiers.shift);
            }
            WindowEventKind::MouseUp { x, y, modifiers } if self.phase == Phase::Editing => {
                self.on_editing_pointer_up(index, PointI::new(x, y), modifiers.shift);
            }
            WindowEventKind::Activated { active: false } => self.on_session_deactivated(),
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
            _ => {}
        }
    }

    pub(in crate::app) fn on_pointer_down(&mut self, index: usize, point: PointI) {
        let mut repaint = false;
        let mut old_preview_monitor = None;
        let hovered_window;
        {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            if capture.selection.is_some() || capture.anchor.is_some() {
                return;
            }
            if capture.slots.get(index).is_none() {
                return;
            }
            let hit = preview_for_pointer(capture, index, point);
            let candidate = hit.as_ref().map(|(region, _)| *region);
            hovered_window = hit.map(|(_, window)| window);
            if capture.preview != candidate || capture.preview_monitor != candidate.map(|_| index) {
                old_preview_monitor = capture.preview_monitor;
                capture.preview = candidate;
                capture.preview_monitor = candidate.map(|_| index);
                repaint = true;
            }
            capture.active_monitor = Some(index);
            capture.anchor = Some(point);
            capture.drag_started = false;
            capture.selection_gesture_cancelled = false;
            capture.press_region = candidate;
            capture.cursor = Some(point);
            capture.cursor_monitor = Some(index);
        }
        if repaint {
            self.invalidate_preview_change(old_preview_monitor, index);
        }
        if let Some(window) = hovered_window {
            self.maybe_request_refinement(&window);
        }
    }

    pub(in crate::app) fn on_pointer_move(
        &mut self,
        index: usize,
        current: PointI,
        constrain: bool,
    ) {
        set_cursor_shape(CursorShape::Default);
        let mut repaint = false;
        let cursor_moved;
        let mut old_preview_monitor = None;
        let mut hovered_window = None;
        {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            cursor_moved = capture.cursor != Some(current);
            capture.cursor = Some(current);
            capture.cursor_monitor = Some(index);
            if capture.selection_gesture_cancelled {
                return;
            }
            if let Some(anchor) = capture.anchor {
                if capture.active_monitor != Some(index) {
                    return;
                }
                if capture.drag_started {
                    let Some(canvas) = overlay_canvas(capture, index) else {
                        return;
                    };
                    let endpoint = selection_endpoint(anchor, current, canvas, constrain);
                    let selection = RectI::from_inclusive_points(anchor, endpoint, canvas);
                    if capture.selection != selection {
                        capture.selection = selection;
                        capture.hint = framing_hint(selection);
                        repaint = true;
                    }
                } else if drag_threshold_crossed(anchor, current, capture.drag_threshold) {
                    let Some(canvas) = overlay_canvas(capture, index) else {
                        return;
                    };
                    capture.drag_started = true;
                    old_preview_monitor = capture.preview_monitor.take();
                    capture.preview = None;
                    capture.press_region = None;
                    let endpoint = selection_endpoint(anchor, current, canvas, constrain);
                    let selection = RectI::from_inclusive_points(anchor, endpoint, canvas);
                    capture.selection = selection;
                    capture.hint = framing_hint(selection);
                    repaint = true;
                }
            } else if capture.selection.is_none() && capture.slots.get(index).is_some() {
                let hit = preview_for_pointer(capture, index, current);
                let candidate = hit.as_ref().map(|(region, _)| *region);
                hovered_window = hit.map(|(_, window)| window);
                if capture.preview != candidate
                    || capture.preview_monitor != candidate.map(|_| index)
                {
                    old_preview_monitor = capture.preview_monitor;
                    capture.preview = candidate;
                    capture.preview_monitor = candidate.map(|_| index);
                    repaint = true;
                }
            }
        }
        // The pointer assist (crosshair + magnifier) tracks the cursor, so any
        // cursor movement repaints even when the preview region is unchanged.
        if repaint || cursor_moved {
            self.invalidate_preview_change(old_preview_monitor, index);
        }
        if let Some(window) = hovered_window {
            self.maybe_request_refinement(&window);
        }
    }

    /// Starts one bounded UIA subregion query for a hovered top-level window
    /// (ADR-0030). At most one query is in flight; results are cached per
    /// capture session and stale wakes are ignored by capture id.
    pub(in crate::app) fn maybe_request_refinement(&mut self, window: &WindowRegion) {
        if self.phase != Phase::Selecting || self.pending_refinement.is_some() {
            return;
        }
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let Some(capture) = self.capture.as_ref() else {
            return;
        };
        if capture.selection.is_some() || capture.refinements.contains_key(&window.window) {
            return;
        }
        let capture_id = capture.capture_id;
        let hwnd = window.window;
        let bounds = window.bounds;
        if let Some(capture) = self.capture.as_mut() {
            capture.refinements.insert(hwnd, WindowRefinement::Pending);
        }
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let job = match jobs::spawn_uia(move |token| {
            let result = window_subregions(hwnd, bounds, || token.is_cancelled())
                .map_err(|error| error.to_string());
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_WINDOW_REFINED, message_token, 0)
            {
                log::warn!("failed to wake UI after window refinement: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start UIA refinement worker: {error}");
                if let Some(capture) = self.capture.as_mut() {
                    capture
                        .refinements
                        .insert(hwnd, WindowRefinement::Unavailable);
                }
                return;
            }
        };
        self.pending_refinement = Some(PendingRefinement {
            capture_id,
            window: hwnd,
            receiver,
            job,
        });
    }

    pub(in crate::app) fn on_window_refined(&mut self) {
        let Some(pending) = self.pending_refinement.take() else {
            return;
        };
        let current_id = self.capture.as_ref().map(|capture| capture.capture_id);
        if current_id != Some(pending.capture_id) {
            return;
        }
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.pending_refinement = Some(pending);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                Err("window refinement worker disconnected".to_owned())
            }
        };
        let refinement = match result {
            Ok(regions) => WindowRefinement::Ready(regions),
            Err(error) => {
                log::warn!("window subregion detection unavailable: {error}");
                WindowRefinement::Unavailable
            }
        };
        let window = pending.window;
        if let Some(capture) = self.capture.as_mut() {
            capture.refinements.insert(window, refinement);
        }
        self.refresh_preview_after_refinement();
    }

    pub(in crate::app) fn refresh_preview_after_refinement(&mut self) {
        if self.phase != Phase::Selecting {
            return;
        }
        let Some((cursor, index)) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.cursor.zip(capture.cursor_monitor))
        else {
            return;
        };
        let mut repaint = false;
        let mut old_preview_monitor = None;
        let hovered_window;
        {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            if capture.selection.is_some()
                || capture.anchor.is_some()
                || capture.slots.get(index).is_none()
            {
                return;
            }
            let hit = preview_for_pointer(capture, index, cursor);
            let candidate = hit.as_ref().map(|(region, _)| *region);
            hovered_window = hit.map(|(_, window)| window);
            if capture.preview != candidate || capture.preview_monitor != candidate.map(|_| index) {
                old_preview_monitor = capture.preview_monitor;
                capture.preview = candidate;
                capture.preview_monitor = candidate.map(|_| index);
                repaint = true;
            }
        }
        if repaint {
            self.invalidate_preview_change(old_preview_monitor, index);
        }
        if let Some(window) = hovered_window {
            self.maybe_request_refinement(&window);
        }
    }

    pub(in crate::app) fn on_pointer_up(&mut self, index: usize, point: PointI, constrain: bool) {
        let (old_preview_monitor, selection_committed) = {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            if capture.selection_gesture_cancelled {
                capture.selection_gesture_cancelled = false;
                return;
            }
            let Some(anchor) = capture.anchor else {
                return;
            };
            if capture.active_monitor != Some(index) {
                return;
            }
            let Some(canvas) = overlay_canvas(capture, index) else {
                return;
            };
            capture.anchor = None;
            if capture.drag_started {
                let endpoint = selection_endpoint(anchor, point, canvas, constrain);
                capture.selection = RectI::from_inclusive_points(anchor, endpoint, canvas);
                capture.drag_started = false;
                capture.press_region = None;
            } else {
                let press_region = capture.press_region.take();
                capture.drag_started = false;
                if let Some(region) = press_region {
                    capture.selection = Some(region);
                    capture.active_monitor = Some(index);
                } else {
                    // A click on an empty area does not create a 1x1 selection
                    // and does not commit a window preview.
                    capture.active_monitor = None;
                }
            }
            capture.hint = selection_hint(capture.selection);
            let old_preview_monitor = capture.preview_monitor.take();
            capture.preview = None;
            (old_preview_monitor, capture.selection.is_some())
        };
        self.invalidate_preview_change(old_preview_monitor, index);
        if selection_committed {
            // A fresh selection always starts without a preselected tool so the
            // first gesture adjusts the selection (ADR-0002).
            self.annotation_tool = None;
            if let Some(capture) = self.capture.as_mut() {
                capture.style_panel = None;
            }
            self.phase = Phase::Editing;
            self.show_toolbar();
        }
    }

    pub(in crate::app) fn handle_session_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        if self.exiting {
            return;
        }
        // The text input owns the keyboard until it is committed or canceled;
        // Esc and Ctrl+Enter are routed by its own subclass. If focus happens
        // to sit on Dimple while editing (e.g. after a toolbar click), Esc
        // still cancels the edit.
        if self.text_edit.is_some() {
            if virtual_key == VK_ESCAPE {
                self.cancel_text_edit();
            }
            return;
        }
        match virtual_key {
            VK_ESCAPE => self.on_escape(),
            VK_RETURN if self.phase == Phase::Editing && !self.editing_gesture_in_progress() => {
                self.begin_copy();
            }
            VK_C if modifiers.control
                && ((self.phase == Phase::Editing && !self.editing_gesture_in_progress())
                    || self.phase == Phase::Selecting) =>
            {
                self.begin_copy();
            }
            VK_C if !modifiers.control && !modifiers.alt && self.loupe_visible() => {
                self.copy_loupe_color();
            }
            VK_F if !modifiers.control && !modifiers.alt && self.loupe_visible() => {
                self.toggle_loupe_color_format();
            }
            VK_I if !modifiers.control && !modifiers.alt && self.loupe_visible() => {
                self.apply_loupe_color();
            }
            VK_SHIFT => self.refresh_selection_constraint(true),
            VK_S if modifiers.control
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.queue_save_dialog();
            }
            VK_T if modifiers.control
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.pin_capture(false);
            }
            VK_Z if modifiers.control
                && modifiers.shift
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.redo_annotation();
            }
            VK_Z if modifiers.control
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.undo_annotation();
            }
            VK_Y if modifiers.control
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.redo_annotation();
            }
            VK_DELETE if self.phase == Phase::Editing && !self.editing_gesture_in_progress() => {
                self.delete_selected_annotation();
            }
            key @ (VK_W | VK_A | VK_S | VK_D | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN)
                if !modifiers.control && !modifiers.alt =>
            {
                self.nudge_cursor(key, modifiers.shift);
            }
            _ => {}
        }
    }

    pub(in crate::app) fn loupe_visible(&self) -> bool {
        let Some(capture) = self.capture.as_ref() else {
            return false;
        };
        let Some(index) = capture.cursor_monitor else {
            return false;
        };
        pointer_assist_target(self.phase, capture, index).is_some()
    }

    pub(in crate::app) fn handle_session_wheel(&mut self, delta: i32, modifiers: KeyModifiers) {
        if self.exiting || self.text_edit.is_some() || delta == 0 {
            return;
        }
        if modifiers.win {
            return;
        }
        let steps = delta / 120;
        if steps == 0 || !self.loupe_visible() {
            return;
        }
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        let changed = if modifiers.control {
            // Ctrl + wheel pans the sampled content vertically; wheel down
            // reveals content further down (standard scrolling direction).
            let next = stepped_loupe_offset(capture.loupe_offset, 0, -steps, capture.loupe_zoom);
            if next != capture.loupe_offset {
                capture.loupe_offset = next;
                true
            } else {
                false
            }
        } else if modifiers.alt {
            // Alt + wheel pans horizontally; Shift is reserved for the square
            // selection constraint, so it must not pan the magnifier.
            let next = stepped_loupe_offset(capture.loupe_offset, -steps, 0, capture.loupe_zoom);
            if next != capture.loupe_offset {
                capture.loupe_offset = next;
                true
            } else {
                false
            }
        } else {
            // Wheel zoom is continuous and does not snap to the settings
            // presets (ADR-0048).
            let next = continuous_loupe_zoom(capture.loupe_zoom, steps);
            if next != capture.loupe_zoom {
                capture.loupe_zoom = next;
                capture.loupe_offset = clamp_loupe_offset(capture.loupe_offset, next);
                true
            } else {
                false
            }
        };
        if changed && let Some(index) = capture.cursor_monitor {
            self.invalidate_capture_monitor(index);
        }
    }

    pub(in crate::app) fn toggle_loupe_color_format(&mut self) {
        let index = match self.capture.as_mut() {
            Some(capture) => {
                capture.loupe_color_format = capture.loupe_color_format.toggled();
                capture.cursor_monitor
            }
            None => None,
        };
        if let Some(index) = index {
            self.invalidate_capture_monitor(index);
        }
    }

    /// Re-shapes an active selection drag when Shift is pressed or released
    /// without waiting for the next mouse move.
    pub(in crate::app) fn refresh_selection_constraint(&mut self, constrain: bool) {
        if self.phase != Phase::Selecting {
            return;
        }
        let changed_monitor = {
            let Some(capture) = self.capture.as_mut() else {
                return;
            };
            let (Some(anchor), Some(current), Some(index)) =
                (capture.anchor, capture.cursor, capture.active_monitor)
            else {
                return;
            };
            if !capture.drag_started {
                return;
            }
            let Some(canvas) = overlay_canvas(capture, index) else {
                return;
            };
            let endpoint = selection_endpoint(anchor, current, canvas, constrain);
            let Some(selection) = RectI::from_inclusive_points(anchor, endpoint, canvas) else {
                return;
            };
            if capture.selection == Some(selection) {
                None
            } else {
                capture.selection = Some(selection);
                capture.hint = framing_hint(Some(selection));
                Some(index)
            }
        };
        if let Some(index) = changed_monitor {
            self.invalidate_capture_monitor(index);
        }
    }

    fn loupe_target_rgb(&self) -> Option<[u8; 3]> {
        let capture = self.capture.as_ref()?;
        let index = capture.cursor_monitor?;
        let position = pointer_assist_target(self.phase, capture, index)?;
        capture
            .slots
            .get(index)
            .and_then(|slot| slot.frame.rgb(position.x, position.y))
    }

    fn remember_picked_color(&mut self, color: u32) {
        let color = 0xFF00_0000 | (color & 0x00FF_FFFF);
        let mut colors = Vec::with_capacity(crate::config::RECENT_PICKED_COLORS_MAX);
        if !crate::config::ANNOTATION_COLOR_PRESETS.contains(&color) {
            colors.push(color);
        }
        for existing in self.context.config.recent_picked_colors.iter().copied() {
            if colors.len() >= crate::config::RECENT_PICKED_COLORS_MAX {
                break;
            }
            let existing = 0xFF00_0000 | (existing & 0x00FF_FFFF);
            if existing != color
                && !crate::config::ANNOTATION_COLOR_PRESETS.contains(&existing)
                && !colors.contains(&existing)
            {
                colors.push(existing);
            }
        }
        if colors != self.context.config.recent_picked_colors {
            self.context.config.recent_picked_colors = colors;
            if let Err(error) = self.context.config.save(&self.context.paths.settings_file) {
                log::warn!("failed to persist recent picked colors: {error}");
            }
        }
    }

    pub(in crate::app) fn copy_loupe_color(&mut self) {
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let Some(rgb) = self.loupe_target_rgb() else {
            return;
        };
        let Some(format) = self
            .capture
            .as_ref()
            .map(|capture| capture.loupe_color_format)
        else {
            return;
        };
        let text = format.format(rgb);
        let sequence = clipboard::sequence_number();
        match clipboard::publish_text(main_handle, sequence, &text) {
            Ok(()) => {
                self.mark_own_clipboard();
                self.record_copy_history(CopyHistoryEntry::text(text.clone(), None));
                self.remember_picked_color(
                    0xFF00_0000
                        | (u32::from(rgb[0]) << 16)
                        | (u32::from(rgb[1]) << 8)
                        | u32::from(rgb[2]),
                );
                self.show_capture_hint(format!("已复制颜色值 {text}"));
                if self.phase == Phase::Editing {
                    self.show_toolbar();
                }
                log::info!("loupe color copied to clipboard: {text}");
            }
            Err(PublishError::Changed) => {
                log::warn!("clipboard changed while copying loupe color; not overwritten");
            }
            Err(PublishError::Platform(error)) => {
                log::warn!("failed to copy loupe color to clipboard: {error}");
            }
        }
    }

    /// Applies the sampled loupe color as the current annotation color
    /// (ADR-0062); the session-only style rule of ADR-0053 still applies.
    pub(in crate::app) fn apply_loupe_color(&mut self) {
        let Some(rgb) = self.loupe_target_rgb() else {
            return;
        };
        let color =
            0xFF00_0000 | (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2]);
        self.set_annotation_color(color);
        self.finish_style_edit();
        self.remember_picked_color(color);
        let text = format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
        self.show_capture_hint(format!("标注颜色已设为 {text}"));
        if self.phase == Phase::Editing {
            self.show_toolbar();
        }
        log::info!("loupe color applied to annotation style: {text}");
    }

    /// Pixel-precision cursor movement with WASD/arrows ("moving the mouse"
    /// during the capture session). While dragging it moves the drag endpoint
    /// (the free framing corner, the active resize handle); the input system
    /// synthesizes the mouse move so every gesture follows naturally.
    pub(in crate::app) fn nudge_cursor(&mut self, key: u32, large_step: bool) {
        if !matches!(self.phase, Phase::Selecting | Phase::Editing) {
            return;
        }
        let step = if large_step { 10 } else { 1 };
        let (dx, dy) = match key {
            VK_W | VK_UP => (0, -step),
            VK_S | VK_DOWN => (0, step),
            VK_A | VK_LEFT => (-step, 0),
            VK_D | VK_RIGHT => (step, 0),
            _ => return,
        };
        let Ok(current) = cursor_position() else {
            return;
        };
        let target = PointI::new(current.x.saturating_add(dx), current.y.saturating_add(dy));
        // Keep the cursor on its current monitor so a drag can never cross
        // monitors (the selection is always single-monitor).
        let clamped = match self.capture.as_ref() {
            Some(capture) => {
                let monitor = capture
                    .cursor_monitor
                    .or(capture.active_monitor)
                    .and_then(|index| capture.slots.get(index));
                match monitor {
                    Some(slot) => clamp_point(
                        target,
                        RectI::new(
                            slot.bounds.left,
                            slot.bounds.top,
                            slot.bounds.right.saturating_sub(1),
                            slot.bounds.bottom.saturating_sub(1),
                        ),
                    ),
                    None => target,
                }
            }
            None => target,
        };
        if let Err(error) = set_cursor_position(clamped) {
            log::warn!("failed to move cursor: {error}");
        }
    }

    pub(in crate::app) fn on_escape(&mut self) {
        if self.phase == Phase::Editing {
            self.finish_style_edit();
        }
        if self.phase == Phase::Editing && self.close_style_panel() {
            return;
        }
        match self.phase {
            Phase::Saving => self.request_save_cancel(),
            Phase::Copying => self.request_copy_cancel(),
            Phase::Selecting
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.anchor.is_some()) =>
            {
                self.cancel_selection_gesture();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.adjust.is_some()) =>
            {
                self.cancel_selection_adjust();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.annotation_adjust.is_some()) =>
            {
                self.cancel_annotation_adjust();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.shape_anchor.is_some()) =>
            {
                self.cancel_shape_gesture();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.selected_annotation.is_some()) =>
            {
                self.deselect_annotation();
            }
            Phase::Selecting | Phase::Editing => self.cancel_capture(),
            _ => {}
        }
    }

    /// Right-click cancels any in-progress gesture and nothing else: no
    /// menus, and no effect when idle (interaction spec 3.6). Text input has
    /// its own right-button semantics (move / abandon) on its control.
    pub(in crate::app) fn on_right_click(&mut self) {
        if self.phase == Phase::Editing && self.text_edit.is_some() {
            self.cancel_text_edit();
            return;
        }
        match self.phase {
            Phase::Selecting
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.anchor.is_some()) =>
            {
                self.cancel_selection_gesture();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.adjust.is_some()) =>
            {
                self.cancel_selection_adjust();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.annotation_adjust.is_some()) =>
            {
                self.cancel_annotation_adjust();
            }
            Phase::Editing
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.shape_anchor.is_some()) =>
            {
                self.cancel_shape_gesture();
            }
            _ => {}
        }
    }

    /// Focus moved away from a session window: the session is cancelled
    /// unless the focus landed on another session window (interaction spec
    /// 3.1). It is released silently — nothing is written to the clipboard
    /// or disk.
    pub(in crate::app) fn on_session_deactivated(&mut self) {
        if !matches!(
            self.phase,
            Phase::Selecting | Phase::Editing | Phase::Copying | Phase::Saving
        ) {
            return;
        }
        // While the text input is open, its input-method windows may take
        // focus; the edit lifecycle (commit/cancel) governs it instead.
        if self.text_edit.is_some() {
            return;
        }
        if self.session_window_focused() {
            return;
        }
        log::info!("session cancelled: focus moved to another window");
        self.finish_capture("已取消截图。");
    }

    /// Monitor topology changed during a session: the frozen frames no longer
    /// match the desktop, so the session is cancelled silently (interaction
    /// spec 3.6). Tasks already derived from the frozen frames keep their own
    /// buffers, but their results are abandoned with the session.
    pub(in crate::app) fn on_session_display_changed(&mut self) {
        if !matches!(
            self.phase,
            Phase::Selecting | Phase::Editing | Phase::Copying | Phase::Saving
        ) {
            return;
        }
        log::info!("session cancelled: display configuration changed");
        self.finish_capture("已取消截图。");
    }

    /// Whether the foreground window belongs to the session: an overlay, the
    /// toolbar, the text input, or a dialog owned by one of them.
    pub(in crate::app) fn session_window_focused(&self) -> bool {
        let Some(capture) = self.capture.as_ref() else {
            return true;
        };
        let mut roots: Vec<isize> = capture
            .slots
            .iter()
            .map(|slot| slot.handle.raw_handle())
            .collect();
        if let Some(toolbar) = capture.toolbar.as_ref() {
            roots.push(toolbar.handle.raw_handle());
        }
        if let Some(edit) = self.text_edit.as_ref() {
            roots.push(edit.input.raw_hwnd());
        }
        let foreground = foreground_window_raw();
        let owner = window_owner_raw(foreground);
        roots.contains(&foreground) || roots.contains(&owner)
    }

    pub(in crate::app) fn cancel_selection_gesture(&mut self) {
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        if capture.anchor.is_none() {
            return;
        }
        capture.anchor = None;
        capture.drag_started = false;
        capture.press_region = None;
        capture.selection = None;
        capture.active_monitor = None;
        capture.preview = None;
        capture.preview_monitor = None;
        capture.hint = DEFAULT_OVERLAY_HINT.to_owned();
        capture.selection_gesture_cancelled = true;
        self.invalidate_overlays();
    }

    pub(in crate::app) fn active_monitor_index(&self) -> Option<usize> {
        self.capture
            .as_ref()
            .and_then(|capture| capture.active_monitor)
    }

    pub(in crate::app) fn active_dpi(&self) -> u32 {
        self.capture
            .as_ref()
            .and_then(|capture| {
                capture
                    .active_monitor
                    .and_then(|index| capture.slots.get(index).map(|slot| slot.dpi))
            })
            .unwrap_or(96)
    }

    pub(in crate::app) fn request_copy_cancel(&mut self) {
        if self.phase != Phase::Copying {
            return;
        }
        // Dropping the receiver makes the worker's send fail, so it can never
        // post a completion message or publish to the clipboard later.
        self.pending_copy = None;
        if let Some(job) = self.pending_copy_job.take() {
            job.cancel();
        }
        self.phase = Phase::Editing;
        let hint = self.current_editing_hint();
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = hint;
        }
        self.invalidate_overlays();
        log::info!("copy preparation canceled");
        self.show_toolbar();
    }

    fn finish_selection_for_copy(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            capture.anchor = None;
            capture.drag_started = false;
            capture.press_region = None;
            capture.preview = None;
            capture.preview_monitor = None;
            capture.style_panel = None;
            capture.hint = selection_hint(capture.selection);
        }
        self.annotation_tool = None;
        self.phase = Phase::Editing;
    }

    pub(in crate::app) fn invalidate_preview_change(
        &self,
        old_preview_monitor: Option<usize>,
        current: usize,
    ) {
        if let Some(old) = old_preview_monitor
            && old != current
        {
            self.invalidate_capture_monitor(old);
        }
        self.invalidate_capture_monitor(current);
    }

    pub(in crate::app) fn invalidate_capture_monitor(&self, index: usize) {
        if let Some(slot) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.slots.get(index))
        {
            let _ = slot.handle.invalidate();
        }
    }

    pub(in crate::app) fn begin_copy(&mut self) {
        if self.phase == Phase::Selecting {
            // A drag selection that has not been released yet can still be
            // copied directly with Ctrl+C; finalize it like a pointer release
            // before entering the shared copy flow.
            let has_selection = self.capture.as_ref().is_some_and(|capture| {
                capture.selection.is_some() && capture.active_monitor.is_some()
            });
            if !has_selection {
                return;
            }
            self.finish_selection_for_copy();
        }
        if self.phase != Phase::Editing {
            return;
        }
        self.clear_style_panel();
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let cropped = match self.final_image() {
            Ok(image) => image,
            Err(error) => {
                log::warn!("cannot rasterize final image for copy: {error}");
                self.show_capture_hint("无法生成最终图片，请重试。".to_owned());
                return;
            }
        };
        self.phase = Phase::Copying;
        self.hide_toolbar();
        self.focus_active_overlay();
        self.copy_sequence = clipboard::sequence_number();
        let (sender, receiver) = mpsc::channel();
        self.pending_copy = Some(receiver);
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = "正在复制。".to_owned();
        }
        self.invalidate_overlays();

        let message_token = self.message_token;
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<CopyPayload, String> {
                // WIC and COM are initialized on this worker thread; the UI
                // thread only opens the clipboard once both formats are ready.
                let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                let dib = clipboard::dibv5_bytes(&cropped).map_err(|error| error.to_string())?;
                if cancel.is_cancelled() {
                    return Err("复制已取消".to_owned());
                }
                let png = encode_png(&cropped).map_err(|error| error.to_string())?;
                Ok(CopyPayload {
                    dib,
                    png,
                    fingerprint: bitmap_fingerprint(&cropped),
                })
            })();
            if sender.send(result).is_ok()
                && let Err(error) = main_handle.post_app_message(MSG_COPY_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after clipboard encoding: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.copy_failed(
                    &format!("无法启动图像编码工作线程：{error}"),
                    "复制失败，按 Enter 重试，Esc 取消。",
                );
                return;
            }
        };
        self.pending_copy_job = Some(job);
    }

    pub(in crate::app) fn on_copy_ready(&mut self) {
        if self.phase != Phase::Copying {
            return;
        }
        let Some(receiver) = self.pending_copy.take() else {
            return;
        };
        let payload = match receiver.try_recv() {
            Ok(Ok(payload)) => payload,
            Ok(Err(error)) => {
                self.copy_failed(
                    &format!("复制准备失败：{error}"),
                    "复制失败，按 Enter 重试，Esc 取消。",
                );
                return;
            }
            Err(TryRecvError::Empty) => {
                self.pending_copy = Some(receiver);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.copy_failed(
                    "复制工作线程提前终止",
                    "复制失败，按 Enter 重试，Esc 取消。",
                );
                return;
            }
        };

        let Some(main_handle) = self.shell.main_handle else {
            self.copy_failed("主窗口不可用", "复制失败，按 Enter 重试，Esc 取消。");
            return;
        };
        match clipboard::publish_image(main_handle, self.copy_sequence, &payload.dib, &payload.png)
        {
            Ok(()) => {
                self.mark_own_clipboard();
                self.record_copy_history(CopyHistoryEntry::image(
                    Arc::new(payload.png),
                    payload.fingerprint,
                ));
            }
            Err(PublishError::Changed) => {
                self.copy_failed(
                    "剪贴板已被其他程序修改，未覆盖用户新内容",
                    "剪贴板已变化，未覆盖；按 Enter 重试，Esc 取消。",
                );
                return;
            }
            Err(PublishError::Platform(error)) => {
                self.copy_failed(
                    &format!("写入剪贴板失败：{error}"),
                    "写入剪贴板失败，按 Enter 重试，Esc 取消。",
                );
                return;
            }
        }

        let dimensions = self
            .capture
            .as_ref()
            .and_then(|capture| capture.selection)
            .map(|selection| (selection.width(), selection.height()));
        let hotkey = self.hotkeys.capture.to_string();
        let status = match dimensions {
            Some((width, height)) => {
                format!("已复制{width}×{height} 到剪贴板。按 {hotkey} 可再次截图。")
            }
            None => "已复制到剪贴板。".to_owned(),
        };
        self.finish_capture_success(&status);
    }

    pub(in crate::app) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub(in crate::app) fn queue_save_dialog(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        self.clear_style_panel();
        let Some(owner) = self.active_overlay_handle() else {
            return;
        };
        if !self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.selection.is_some())
        {
            return;
        }
        self.effects.push(Effect::SaveDialog { owner });
    }

    pub(in crate::app) fn start_save(&mut self, path: PathBuf) {
        if self.phase != Phase::Editing {
            return;
        }
        let destination = match normalize_png_destination(path) {
            Ok(destination) => destination,
            Err(summary) => {
                self.show_capture_hint(format!("{summary}；按 Ctrl+S 重试。"));
                self.show_toolbar();
                return;
            }
        };
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let cropped = match self.final_image() {
            Ok(image) => image,
            Err(error) => {
                log::warn!("cannot rasterize final image for save: {error}");
                self.show_capture_hint("无法生成最终图片；按 Ctrl+S 重试。".to_owned());
                self.show_toolbar();
                return;
            }
        };

        self.phase = Phase::Saving;
        self.hide_toolbar();
        let worker_destination = destination.clone();
        let (sender, receiver) = mpsc::channel();
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = "正在保存。".to_owned();
        }
        self.invalidate_overlays();
        log::info!("save requested");

        let message_token = self.message_token;
        let pending_root = self.context.paths.data_dir.clone();
        let ownership = PendingSaveOwnership::new();
        let worker_ownership = ownership.clone();
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = save_image_to_temp_with_cancel(
                &cropped,
                &worker_destination,
                Some(&cancel),
                Some(&pending_root),
            );
            let temporary = result.as_ref().ok().cloned();
            if sender.send(result).is_ok() && worker_ownership.worker_accepted() {
                if let Err(error) = main_handle.post_app_message(MSG_SAVE_READY, message_token, 0) {
                    log::warn!("failed to wake UI after saving: {error}");
                }
            } else if let Some(temporary) = temporary {
                // The UI abandoned this save before receiving the result.
                let _ = fs::remove_file(&temporary);
                clear_pending_save_marker(&pending_root, &temporary);
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.save_failed(SaveFailure::new(
                    "无法启动保存工作线程".to_owned(),
                    format!("failed to spawn save worker: {error}"),
                ));
                return;
            }
        };
        self.pending_save = Some(SavingState {
            receiver,
            job,
            ownership,
            destination,
            cancel_requested: false,
            close_after_save: false,
        });
    }

    pub(in crate::app) fn on_save_ready(&mut self) {
        if self.phase != Phase::Saving {
            return;
        }
        let Some(saving) = self.pending_save.take() else {
            return;
        };
        let result = match saving.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.pending_save = Some(saving);
                return;
            }
            Err(TryRecvError::Disconnected) => Err(SaveFailure::new(
                "保存任务提前终止",
                "save worker disconnected before sending a result",
            )),
        };
        let SavingState {
            receiver: _,
            job: _,
            ownership: _,
            destination,
            cancel_requested,
            close_after_save,
        } = saving;

        if cancel_requested {
            match result {
                Ok(temporary) => {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                }
                Err(failure) => log::info!("save ended while canceling: {}", failure.detail),
            }
            if close_after_save {
                self.cancel_capture();
            } else {
                self.return_to_editing();
            }
            return;
        }

        match result {
            Ok(temporary) => {
                if let Err(error) = fs::rename(&temporary, &destination) {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                    let summary = io_error_summary(&error).to_owned();
                    let detail = format!(
                        "failed to commit save {} -> {}: {error}",
                        path_label(&temporary),
                        path_label(&destination)
                    );
                    self.save_failed(SaveFailure::new(summary, detail));
                    return;
                }
                clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                self.last_save_dir = destination.parent().map(Path::to_path_buf);
                let file_name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                let hotkey = self.hotkeys.capture.to_string();
                let status = format!("已保存{file_name}。按 {hotkey} 可再次截图。");
                self.finish_capture_success(&status);
            }
            Err(failure) => self.save_failed(failure),
        }
    }

    pub(in crate::app) fn request_save_cancel(&mut self) {
        if self.phase != Phase::Saving {
            return;
        }
        let Some(saving) = self.pending_save.as_mut() else {
            return;
        };
        if saving.cancel_requested {
            return;
        }
        saving.cancel_requested = true;
        saving.job.cancel();
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = "正在取消保存。".to_owned();
        }
        self.invalidate_overlays();
        log::info!("save cancellation requested");
    }

    pub(in crate::app) fn return_to_editing(&mut self) {
        if self.phase != Phase::Saving {
            return;
        }
        self.phase = Phase::Editing;
        let hint = self.current_editing_hint();
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = hint;
        }
        self.invalidate_overlays();
        log::info!("save canceled; returned to editing");
        self.show_toolbar();
    }

    pub(in crate::app) fn refresh_selection_hint(&mut self) {
        if !matches!(self.phase, Phase::Selecting | Phase::Editing) {
            return;
        }
        let hint = self.current_editing_hint();
        self.show_capture_hint(hint);
    }

    pub(in crate::app) fn show_capture_hint(&mut self, hint: String) {
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = hint;
        }
        self.invalidate_overlays();
    }

    pub(in crate::app) fn save_failed(&mut self, failure: SaveFailure) {
        log::warn!("save failed: {}", failure.detail);
        if self.phase == Phase::Saving {
            self.phase = Phase::Editing;
        }
        self.pending_save = None;
        self.show_capture_hint(format!(
            "保存失败：{}。按 Ctrl+S 重试，Esc 取消。",
            failure.summary
        ));
        self.show_toolbar();
    }

    pub(in crate::app) fn cancel_capture(&mut self) {
        if self.phase == Phase::Idle {
            return;
        }
        self.finish_capture("已取消截图。");
    }

    /// Keeps the capture session alive when clipboard publication fails, so the
    /// selected region is not discarded and the user can retry with Enter.
    pub(in crate::app) fn copy_failed(&mut self, log_message: &str, hint: &str) {
        log::warn!("copy failed: {log_message}");
        self.pending_copy = None;
        self.pending_copy_job = None;
        if !matches!(self.phase, Phase::Copying | Phase::Editing) {
            return;
        }
        self.phase = Phase::Editing;
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = hint.to_owned();
        }
        self.invalidate_overlays();
        self.show_toolbar();
    }

    pub(in crate::app) fn invalidate_overlays(&self) {
        if let Some(capture) = self.capture.as_ref() {
            for slot in &capture.slots {
                let _ = slot.handle.invalidate();
            }
        }
    }

    /// Closes the IME keyboard for the capture session so letter keys reach
    /// the application instead of pinyin composition (ADR-0021).
    pub(in crate::app) fn force_session_ime(&mut self) {
        if self.ime_modes.is_some() {
            return;
        }
        if let Some(handle) = self.shell.main_handle {
            self.ime_modes = ime::force_english(handle);
        }
    }

    /// Restores the input-method state saved when the session started.
    pub(in crate::app) fn restore_session_ime(&mut self) {
        if let (Some(state), Some(handle)) = (self.ime_modes.take(), self.shell.main_handle) {
            ime::restore(handle, state);
        }
    }

    /// Re-closes the IME keyboard after every key event so a mid-session
    /// input-method toggle (for example a bare Shift tap on Microsoft Pinyin)
    /// cannot start eating letter keys again (ADR-0021). In-place text
    /// editing keeps the IME open on purpose.
    pub(in crate::app) fn reassert_session_ime(&self) {
        if self.text_edit.is_some() {
            return;
        }
        if let Some(state) = self.ime_modes.as_ref() {
            ime::close_keyboard(state);
        }
    }

    pub(in crate::app) fn discard_pending_save(&mut self) {
        if let Some(saving) = self.pending_save.take() {
            saving.job.cancel();
            if saving.ownership.abandon() {
                discard_abandoned_save_result(
                    &saving.receiver,
                    &self.context.paths.data_dir,
                    "capture save",
                );
            }
        }
    }

    /// Gives an in-flight save a short bounded window to publish its temporary
    /// path so this thread can remove it before process teardown. A queued task
    /// is cancelled and returns immediately through a disconnected channel.
    pub(in crate::app) fn drain_pending_saves_for_exit(&mut self) {
        const EXIT_SAVE_GRACE: Duration = Duration::from_secs(2);
        if let Some(saving) = self.pending_save.take() {
            saving.job.cancel();
            match saving.receiver.recv_timeout(EXIT_SAVE_GRACE) {
                Ok(Ok(temporary)) => {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!("save worker did not finish cleanup within the exit grace period");
                }
            }
        }
        if let Some(saving) = self.pin_ui.pending_save.take() {
            saving.job.cancel();
            match saving.receiver.recv_timeout(EXIT_SAVE_GRACE) {
                Ok(Ok(temporary)) => {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!(
                        "pin save worker did not finish cleanup within the exit grace period"
                    );
                }
            }
        }
        if let Some(saving) = self.history.pending_save.take() {
            saving.job.cancel();
            match saving.receiver.recv_timeout(EXIT_SAVE_GRACE) {
                Ok(Ok(temporary)) => {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!(
                        "history save worker did not finish cleanup within the exit grace period"
                    );
                }
            }
        }
    }

    pub(in crate::app) fn cancel_capture_jobs(&mut self) {
        if let Some(job) = self.pending_capture_job.take() {
            job.cancel();
        }
        self.pending_capture = None;
        if let Some(pending) = self.pending_refinement.take() {
            pending.job.cancel();
        }
        if let Some(job) = self.pending_copy_job.take() {
            job.cancel();
        }
        self.pending_copy = None;
        self.discard_pending_save();
    }

    pub(in crate::app) fn cancel_all_background_jobs(&mut self) {
        self.cancel_capture_jobs();
        if let Some(job) = self.update.pending_job.take() {
            job.cancel();
        }
        self.update.pending = None;
        if let Some(job) = self.pin_ui.pending_request_job.take() {
            job.cancel();
        }
        self.pin_ui.pending_request = None;
        if let Some(job) = self.pin_ui.pending_copy_job.take() {
            job.cancel();
        }
        self.pin_ui.pending_copy = None;
        for (_, pending) in self.pin_ui.pending_zoom.drain() {
            pending.job.cancel();
        }
        self.discard_pending_pin_save();
        self.discard_pending_history_save();
        self.cancel_history_preview();
        self.cancel_history_backdrop();
        self.cancel_history_thumbnails();
        self.cancel_home_recent_thumbnails();
    }

    /// Called only for successful Copy/Save completion paths. On a pin-edit
    /// session, rasterize the edited document once more and write it back to
    /// the original pin before releasing the overlay.
    pub(in crate::app) fn finish_capture_success(&mut self, status: &str) {
        if let Some(state) = self.editing_history_image.clone() {
            let committed = match self.final_image() {
                Ok(image) => self.commit_history_image_edit(&state, image),
                Err(error) => Err(error),
            };
            self.reopen_history_after_edit = Some(state);
            if let Err(error) = committed {
                log::warn!("history image edit commit failed after output completed: {error}");
                self.queue_alert("Dimple 复制历史", &format!("更新复制历史图片失败：{error}"));
                self.finish_capture(&format!("{status} 但更新复制历史图片失败：{error}"));
                return;
            }
            self.finish_capture(status);
            return;
        }
        if let Some(pin_id) = self.editing_pin_id {
            let committed = match self.final_image() {
                Ok(image) => self.commit_pin_edit_image(pin_id, image),
                Err(error) => Err(error),
            };
            if let Err(error) = committed {
                log::warn!("pin edit commit failed after output completed: {error}");
                self.restore_hidden_edit_pin();
                self.finish_capture(&format!("{status} 但更新贴图失败：{error}"));
                return;
            }
        }
        self.finish_capture(status);
    }

    pub(in crate::app) fn finish_capture(&mut self, status: &str) {
        set_cursor_shape(CursorShape::Default);
        self.drop_text_edit();
        self.restore_session_ime();
        self.restore_hidden_edit_pin();
        let restore_main = self.restore_main;
        self.cancel_capture_jobs();
        self.capture = None;
        self.gpu = None;
        clear_text_raster_cache();
        self.phase = Phase::Idle;
        self.restore_main = false;
        if restore_main {
            self.show_main();
        }
        self.set_status(status);
        self.reopen_history_after_image_edit();
    }

    pub(in crate::app) fn report_failure(&mut self, message: String) {
        log::error!("{message}");
        set_cursor_shape(CursorShape::Default);
        self.drop_text_edit();
        self.restore_session_ime();
        self.restore_hidden_edit_pin();
        let restore_main = self.restore_main;
        self.cancel_capture_jobs();
        self.capture = None;
        self.gpu = None;
        clear_text_raster_cache();
        self.phase = Phase::Idle;
        self.restore_main = false;
        if restore_main || self.shell.active_tab == MainTab::Home {
            self.show_main();
        }
        self.queue_alert("Dimple 截图", &message);
        self.reopen_history_after_image_edit();
    }

    pub(in crate::app) fn selection_drag_in_progress(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.anchor.is_some() && capture.drag_started && capture.selection.is_some()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum OverlayPaintAction {
    RetryAfterRebuild,
    FailDeviceLost,
    ShowHint,
}

/// Recovery policy for one failed overlay paint: device loss rebuilds once,
/// a second consecutive device loss ends the session, and ordinary render
/// errors keep the session with a retry hint.
pub(in crate::app) fn overlay_paint_action(device_lost: bool, attempt: u32) -> OverlayPaintAction {
    if device_lost {
        if attempt == 0 {
            OverlayPaintAction::RetryAfterRebuild
        } else {
            OverlayPaintAction::FailDeviceLost
        }
    } else {
        OverlayPaintAction::ShowHint
    }
}

pub(in crate::app) fn overlay_canvas(capture: &CaptureState, index: usize) -> Option<RectI> {
    let slot = capture.slots.get(index)?;
    Some(RectI::from_origin_size(
        PointI::new(0, 0),
        SizeU::new(slot.frame.width(), slot.frame.height()),
    ))
}

/// Returns the topmost snapshot window under `pointer`, clipped to `monitor`.
pub(in crate::app) fn window_region_at(
    regions: &[WindowRegion],
    monitor: RectI,
    pointer: PointI,
) -> Option<WindowRegion> {
    if !monitor.contains_point(pointer) {
        return None;
    }
    for region in regions {
        if !region.bounds.contains_point(pointer) {
            continue;
        }
        match region.kind {
            WindowRegionKind::Candidate => {
                region.bounds.intersect(&monitor)?;
                return Some(*region);
            }
            WindowRegionKind::Blocker => return None,
            WindowRegionKind::Ignored => {}
        }
    }
    None
}

/// Resolves the preview rectangle for a hit top-level window: the smallest
/// cached UIA subregion containing `pointer`, or the window itself, clipped to
/// the monitor and converted to overlay-local physical pixels.
pub(in crate::app) fn refined_preview_rect(
    window: &WindowRegion,
    refinement: Option<&WindowRefinement>,
    monitor: RectI,
    pointer: PointI,
) -> Option<RectI> {
    let base = window.bounds.intersect(&monitor)?;
    let selected = match refinement {
        Some(WindowRefinement::Ready(regions)) => regions
            .iter()
            .filter(|region| region.contains_point(pointer))
            .filter_map(|region| region.intersect(&window.bounds)?.intersect(&monitor))
            .min_by_key(|region| {
                i64::from(region.width()).saturating_mul(i64::from(region.height()))
            })
            .unwrap_or(base),
        _ => base,
    };
    Some(selected.offset(-monitor.left, -monitor.top))
}

/// Full hover hit for a monitor: overlay-local preview rect plus the hit
/// top-level window (whose handle keys refinement requests).
pub(in crate::app) fn preview_for_pointer(
    capture: &CaptureState,
    index: usize,
    point: PointI,
) -> Option<(RectI, WindowRegion)> {
    let slot = capture.slots.get(index)?;
    let monitor = slot.bounds;
    let screen = PointI::new(
        monitor.left.saturating_add(point.x),
        monitor.top.saturating_add(point.y),
    );
    let window = window_region_at(&capture.windows, monitor, screen)?;
    let rect = refined_preview_rect(
        &window,
        capture.refinements.get(&window.window),
        monitor,
        screen,
    )?;
    Some((rect, window))
}

pub(in crate::app) fn drag_threshold_crossed(
    anchor: PointI,
    current: PointI,
    threshold: PointI,
) -> bool {
    let dx = (current.x - anchor.x).unsigned_abs();
    let dy = (current.y - anchor.y).unsigned_abs();
    dx >= threshold.x as u32 || dy >= threshold.y as u32
}

/// Side length of a selection resize handle and its hit radius, in physical
/// pixels scaled from DIP with a small-screen floor.
pub(in crate::app) fn selection_handle_size(dpi: u32) -> i32 {
    scale_dip(SELECTION_HANDLE_SIZE_DIP, dpi).max(SELECTION_HANDLE_MIN_HIT)
}

/// Cursor shape matching a selection resize handle (interaction spec 3.3).
pub(in crate::app) fn selection_cursor_shape(handle: SelectionHandle) -> CursorShape {
    match handle {
        SelectionHandle::TopLeft | SelectionHandle::BottomRight => CursorShape::SizeNwse,
        SelectionHandle::TopRight | SelectionHandle::BottomLeft => CursorShape::SizeNesw,
        SelectionHandle::Top | SelectionHandle::Bottom => CursorShape::SizeNs,
        SelectionHandle::Left | SelectionHandle::Right => CursorShape::SizeWe,
    }
}

pub(in crate::app) fn handle_center(selection: RectI, handle: SelectionHandle) -> PointI {
    let mid_x = selection.left + (selection.width().saturating_sub(1)) / 2;
    let mid_y = selection.top + (selection.height().saturating_sub(1)) / 2;
    let right = selection.right.saturating_sub(1).max(selection.left);
    let bottom = selection.bottom.saturating_sub(1).max(selection.top);
    match handle {
        SelectionHandle::TopLeft => PointI::new(selection.left, selection.top),
        SelectionHandle::Top => PointI::new(mid_x, selection.top),
        SelectionHandle::TopRight => PointI::new(right, selection.top),
        SelectionHandle::Right => PointI::new(right, mid_y),
        SelectionHandle::BottomRight => PointI::new(right, bottom),
        SelectionHandle::Bottom => PointI::new(mid_x, bottom),
        SelectionHandle::BottomLeft => PointI::new(selection.left, bottom),
        SelectionHandle::Left => PointI::new(selection.left, mid_y),
    }
}

/// The 8 handle rectangles centered on the selection border points.
pub(in crate::app) fn selection_handle_rects(
    selection: RectI,
    size: i32,
) -> [(SelectionHandle, RectI); 8] {
    let half = size / 2;
    SelectionHandle::ALL.map(|handle| {
        let center = handle_center(selection, handle);
        (
            handle,
            RectI::from_xywh(center.x - half, center.y - half, size, size),
        )
    })
}

/// Returns the handle whose center is nearest to `point` within `radius`
/// (Chebyshev distance). Corner handles win distance ties.
pub(in crate::app) fn hit_test_selection_handle(
    selection: RectI,
    point: PointI,
    radius: i32,
) -> Option<SelectionHandle> {
    let mut best: Option<(i32, SelectionHandle)> = None;
    for handle in SelectionHandle::ALL {
        let center = handle_center(selection, handle);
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

/// Pixel the magnifier and crosshair lock onto during a capture session
/// (ADR-0020). While framing this is the raw cursor; while resizing the
/// committed selection it is the effective endpoint of the active handle, so
/// a grab offset inside the handle never shifts the magnifier off the pixel
/// being positioned.
pub(in crate::app) fn pointer_assist_target(
    phase: Phase,
    capture: &CaptureState,
    index: usize,
) -> Option<PointI> {
    let resize = capture
        .adjust
        .as_ref()
        .and_then(|adjust| match adjust.kind {
            AdjustKind::Resize(handle) => Some((handle, adjust.start_rect)),
            AdjustKind::Move => None,
        });
    pointer_assist_position(
        phase,
        capture.cursor_monitor,
        capture.cursor,
        resize,
        capture.selection,
        index,
    )
}

pub(in crate::app) fn pointer_assist_position(
    phase: Phase,
    cursor_monitor: Option<usize>,
    cursor: Option<PointI>,
    resize: Option<(SelectionHandle, RectI)>,
    selection: Option<RectI>,
    index: usize,
) -> Option<PointI> {
    if cursor_monitor != Some(index) {
        return None;
    }
    let cursor = cursor?;
    match phase {
        Phase::Selecting => Some(cursor),
        Phase::Editing => {
            let (handle, start) = resize?;
            let selection = selection?;
            let (flip_x, flip_y) = selection_resize_flips(selection, start, handle);
            Some(selection_resize_endpoint(
                selection, handle, cursor, flip_x, flip_y,
            ))
        }
        _ => None,
    }
}

fn selection_resize_flips(selection: RectI, start: RectI, handle: SelectionHandle) -> (bool, bool) {
    let flip_x = match handle {
        SelectionHandle::TopLeft | SelectionHandle::Left | SelectionHandle::BottomLeft => {
            selection.left >= start.right
        }
        SelectionHandle::TopRight | SelectionHandle::Right | SelectionHandle::BottomRight => {
            selection.right <= start.left
        }
        _ => false,
    };
    let flip_y = match handle {
        SelectionHandle::TopLeft | SelectionHandle::Top | SelectionHandle::TopRight => {
            selection.top >= start.bottom
        }
        SelectionHandle::BottomLeft | SelectionHandle::Bottom | SelectionHandle::BottomRight => {
            selection.bottom <= start.top
        }
        _ => false,
    };
    (flip_x, flip_y)
}

pub(in crate::app) fn selection_resize_endpoint(
    selection: RectI,
    handle: SelectionHandle,
    cursor: PointI,
    flip_x: bool,
    flip_y: bool,
) -> PointI {
    if selection.is_empty() {
        return cursor;
    }
    let max_x = selection.right.saturating_sub(1);
    let max_y = selection.bottom.saturating_sub(1);
    let min_x = if flip_x { max_x } else { selection.left };
    let max_edge_x = if flip_x { selection.left } else { max_x };
    let min_y = if flip_y { max_y } else { selection.top };
    let max_edge_y = if flip_y { selection.top } else { max_y };
    match handle {
        SelectionHandle::TopLeft => PointI::new(min_x, min_y),
        SelectionHandle::Top => PointI::new(cursor.x.clamp(selection.left, max_x), min_y),
        SelectionHandle::TopRight => PointI::new(max_edge_x, min_y),
        SelectionHandle::Right => PointI::new(max_edge_x, cursor.y.clamp(selection.top, max_y)),
        SelectionHandle::BottomRight => PointI::new(max_edge_x, max_edge_y),
        SelectionHandle::Bottom => PointI::new(cursor.x.clamp(selection.left, max_x), max_edge_y),
        SelectionHandle::BottomLeft => PointI::new(min_x, max_edge_y),
        SelectionHandle::Left => PointI::new(min_x, cursor.y.clamp(selection.top, max_y)),
    }
}

fn resize_axis_min(
    moving: i32,
    anchor: i32,
    canvas_min: i32,
    canvas_max: i32,
    allow_flip: bool,
) -> (i32, i32) {
    if allow_flip && moving > anchor {
        if anchor < canvas_max {
            (anchor, moving.clamp(anchor.saturating_add(1), canvas_max))
        } else {
            (anchor.saturating_sub(1), anchor)
        }
    } else {
        (moving.clamp(canvas_min, anchor.saturating_sub(1)), anchor)
    }
}

fn resize_axis_max(
    moving: i32,
    anchor: i32,
    canvas_min: i32,
    canvas_max: i32,
    allow_flip: bool,
) -> (i32, i32) {
    if allow_flip && moving < anchor {
        if anchor > canvas_min {
            (moving.clamp(canvas_min, anchor.saturating_sub(1)), anchor)
        } else {
            (anchor, anchor.saturating_add(1))
        }
    } else {
        (anchor, moving.clamp(anchor.saturating_add(1), canvas_max))
    }
}

fn resize_rect(
    start: RectI,
    kind: AdjustKind,
    delta: PointI,
    canvas: RectI,
    allow_flip: bool,
) -> RectI {
    match kind {
        AdjustKind::Move => {
            let dx = delta
                .x
                .clamp(canvas.left - start.left, canvas.right - start.right);
            let dy = delta
                .y
                .clamp(canvas.top - start.top, canvas.bottom - start.bottom);
            start.offset(dx, dy)
        }
        AdjustKind::Resize(handle) => {
            let mut left = start.left;
            let mut top = start.top;
            let mut right = start.right;
            let mut bottom = start.bottom;
            match handle {
                SelectionHandle::TopLeft | SelectionHandle::Left | SelectionHandle::BottomLeft => {
                    (left, right) = resize_axis_min(
                        start.left.saturating_add(delta.x),
                        start.right,
                        canvas.left,
                        canvas.right,
                        allow_flip,
                    );
                }
                SelectionHandle::TopRight
                | SelectionHandle::Right
                | SelectionHandle::BottomRight => {
                    (left, right) = resize_axis_max(
                        start.right.saturating_add(delta.x),
                        start.left,
                        canvas.left,
                        canvas.right,
                        allow_flip,
                    );
                }
                _ => {}
            }
            match handle {
                SelectionHandle::TopLeft | SelectionHandle::Top | SelectionHandle::TopRight => {
                    (top, bottom) = resize_axis_min(
                        start.top.saturating_add(delta.y),
                        start.bottom,
                        canvas.top,
                        canvas.bottom,
                        allow_flip,
                    );
                }
                SelectionHandle::BottomLeft
                | SelectionHandle::Bottom
                | SelectionHandle::BottomRight => {
                    (top, bottom) = resize_axis_max(
                        start.bottom.saturating_add(delta.y),
                        start.top,
                        canvas.top,
                        canvas.bottom,
                        allow_flip,
                    );
                }
                _ => {}
            }
            RectI::new(left, top, right, bottom)
        }
    }
}

/// Computes the updated selection for a move/resize gesture from its snapshot,
/// clamped to the monitor canvas with a minimum size of 1×1 physical pixels.
/// Resize gestures may cross the opposite edge and flip to the other side
/// (ADR-0038); every pointer move recomputes from `start` so dragging across
/// and back cannot drift or collapse the gesture.
pub(in crate::app) fn adjust_selection_rect(
    start: RectI,
    kind: AdjustKind,
    delta: PointI,
    canvas: RectI,
) -> RectI {
    resize_rect(start, kind, delta, canvas, true)
}

/// Bounding-box resize for annotations (ADR-0002): minimum 1×1, clamped to the
/// canvas, and never flipped past the opposite edge.
pub(in crate::app) fn adjust_annotation_bounds(
    start: RectI,
    kind: AdjustKind,
    delta: PointI,
    canvas: RectI,
) -> RectI {
    resize_rect(start, kind, delta, canvas, false)
}

pub(in crate::app) fn selection_hint(selection: Option<RectI>) -> String {
    match selection {
        Some(selection) => format!(
            "{}×{} · 拖动调整选区，工具栏选择工具标注 · Enter/Ctrl+C 复制 · Ctrl+S 保存 · Esc 取消",
            selection.width(),
            selection.height()
        ),
        None => DEFAULT_OVERLAY_HINT.to_owned(),
    }
}

/// Hint shown while the user is still dragging out the initial selection:
/// live width/height replace the hover instructions as soon as a selection
/// exists.
pub(in crate::app) fn framing_hint(selection: Option<RectI>) -> String {
    match selection {
        Some(selection) => format!(
            "{}×{} · 松开完成选区 · Esc 取消",
            selection.width(),
            selection.height()
        ),
        None => DEFAULT_OVERLAY_HINT.to_owned(),
    }
}
