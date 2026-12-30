//! Pin slice: pin windows, placement, zoom, copy, save and image re-editing.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, mpsc};

use dimple_core::document::Document;
use dimple_core::{Bitmap, PointI, RectI, RichTextDoc, SizeU};
use dimple_render::overlay::normalize_loupe_zoom;
use dimple_render::{
    GpuContext, LoupeColorFormat, MAX_TEXT_PIN_CHARS, MAX_TEXT_PIN_LINES, decode_dib,
    decode_png_scaled, encode_png, render_rich_text_pin, render_text_pin, scale_bitmap,
};
use dimple_win::clipboard::{ClipboardContent, ClipboardImageData, PublishError};
use dimple_win::layered::LayeredWindowSurface;
use dimple_win::monitor::{MonitorInfo, enumerate_monitors};
use dimple_win::os::{ComApartment, cursor_position, mouse_drag_threshold};
use dimple_win::window::{
    CursorShape, Window, WindowConfig, WindowEvent, WindowEventKind, WindowHandle, WindowKind,
    set_cursor_shape,
};
use dimple_win::{clipboard, pin};

use crate::app::{
    App, CopyPayload, CopyResult, Effect, MSG_PIN_CLIPBOARD_READY, MSG_PIN_COPY_READY,
    MSG_PIN_SAVE_READY, MSG_PIN_ZOOM_READY, PendingSaveOwnership, Phase, SaveFailure, SaveResult,
    VK_0, VK_C, VK_D, VK_E, VK_S, clamp_point, clear_pending_save_marker,
    discard_abandoned_save_result, io_error_summary, normalize_png_destination,
    save_image_to_temp_with_cancel, scale_dip,
};
use crate::jobs;
use crate::jobs::{JobHandle, JobToken};

use super::capture::{
    CaptureState, OverlaySlot, SelectionHandle, overlay_canvas, selection_cursor_shape,
    selection_hint,
};
use super::history::{
    CopyHistoryEntry, HISTORY_TRANSIENT_MAX_BYTES, HistoryImageEditState, HistoryKey,
    ImageFingerprint, TextPayload, bitmap_fingerprint, now_unix_seconds, preferred_history_monitor,
    text_fingerprint,
};
use super::shell::run_effect;

pub(in crate::app) const PIN_SHADOW_PADDING_DIP: i32 = 12;

pub(in crate::app) const PIN_PLACEMENT_OFFSET_DIP: i32 = 12;

pub(in crate::app) const PIN_ZOOM_MIN: i32 = 25;

pub(in crate::app) const PIN_ZOOM_MAX: i32 = 800;

pub(in crate::app) const PIN_ZOOM_STEP: i32 = 10;

pub(in crate::app) const PIN_DEFAULT_ZOOM: i32 = 100;

/// Pin opacity bounds (interaction spec 5): the floor keeps a pin visible.
pub(in crate::app) const PIN_OPACITY_MIN: i32 = crate::config::PIN_OPACITY_MIN;

pub(in crate::app) const PIN_OPACITY_MAX: i32 = crate::config::PIN_OPACITY_MAX;

pub(in crate::app) const PIN_OPACITY_STEP: i32 = crate::config::PIN_OPACITY_STEP;

pub(in crate::app) const PIN_MAX_DIMENSION: u32 = 16_384;

pub(in crate::app) const PIN_MAX_PIXEL_COUNT: i64 = 40_000_000;

pub(in crate::app) const PIN_MAX_COUNT: usize = 64;

pub(in crate::app) const PIN_MAX_TOTAL_SOURCE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PinHotkeyAction {
    Ignore,
    PinCapture,
    PinLiveSelection,
    PinClipboard,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct PinDrag {
    pub(in crate::app) cursor_origin: PointI,
    pub(in crate::app) position_origin: PointI,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct PinResize {
    pub(in crate::app) handle: SelectionHandle,
    pub(in crate::app) anchor: PointI,
    pub(in crate::app) start_zoom: i32,
    pub(in crate::app) start_rect: RectI,
}

pub(in crate::app) struct PinState {
    pub(in crate::app) id: u64,
    pub(in crate::app) _window: Window,
    pub(in crate::app) handle: WindowHandle,
    pub(in crate::app) source: Arc<Bitmap>,
    /// Original Unicode text for a text/code pin. Image pins leave this `None`.
    pub(in crate::app) text: Option<Arc<String>>,
    /// Parsed rich styling used when re-copying a text pin (ADR-0056).
    pub(in crate::app) rich_text: Option<Arc<RichTextDoc>>,
    /// Pixel identity for image pins; used to skip already-pinned history items.
    pub(in crate::app) fingerprint: Option<ImageFingerprint>,
    /// Reusable layered DIB holding the shadow-composited frame. Opacity and
    /// position updates present through it without allocating a new DIB or
    /// copying the frame again.
    pub(in crate::app) surface: LayeredWindowSurface,
    pub(in crate::app) zoom_percent: i32,
    pub(in crate::app) opacity_percent: i32,
    pub(in crate::app) display_size: SizeU,
    /// Image top-left in screen physical pixels; the shadow frame extends
    /// `shadow_padding` pixels around it.
    pub(in crate::app) position: PointI,
    pub(in crate::app) dpi: u32,
    pub(in crate::app) shadow_padding: i32,
    pub(in crate::app) drag: Option<PinDrag>,
    pub(in crate::app) resize: Option<PinResize>,
}

pub(in crate::app) struct PinCopyState {
    pub(in crate::app) pin_id: u64,
    pub(in crate::app) receiver: Receiver<CopyResult>,
    pub(in crate::app) sequence: u32,
    pub(in crate::app) pending_clipboard_pin: bool,
}

/// Result of reading/decoding one clipboard pin request on a worker.
pub(in crate::app) enum PreparedClipboardPin {
    Image {
        image: Bitmap,
        png: Option<Vec<u8>>,
    },
    Text {
        text: String,
        rich: Option<Arc<RichTextDoc>>,
        image: Bitmap,
    },
}

pub(in crate::app) enum PinPrepareInput {
    Clipboard(ClipboardContent),
    History(CopyHistoryEntry),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PinRequestSource {
    Clipboard,
    History,
    HistoryChoice,
}

pub(in crate::app) struct PendingPinRequest {
    pub(in crate::app) receiver: Receiver<Result<PreparedClipboardPin, String>>,
    pub(in crate::app) source: PinRequestSource,
    pub(in crate::app) tried: Vec<HistoryKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PinCreateOutcome {
    Created(u64),
    AlreadyExists(u64),
}

pub(in crate::app) struct PendingPinSave {
    pub(in crate::app) receiver: Receiver<SaveResult>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) ownership: PendingSaveOwnership,
    pub(in crate::app) destination: PathBuf,
}

/// Geometry a pending zoom will apply once its frame is rendered. It is stored
/// so a request that arrives while the frame is rendering can be composed on
/// top of the pending state instead of the stale on-screen state.
#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct PinZoomTarget {
    pub(in crate::app) zoom_percent: i32,
    pub(in crate::app) display_size: SizeU,
    pub(in crate::app) shadow_padding: i32,
    /// Image top-left after the zoom, before any drag that happened meanwhile.
    pub(in crate::app) position: PointI,
    /// Position the target was computed from, used to carry over drags.
    pub(in crate::app) base_position: PointI,
}

/// Shadow-composited frame rendered by a CPU worker for one pin zoom.
pub(in crate::app) struct PinZoomFrame {
    pub(in crate::app) frame: Bitmap,
    pub(in crate::app) padding: i32,
}

pub(in crate::app) struct PendingPinZoom {
    pub(in crate::app) receiver: Receiver<Result<PinZoomFrame, String>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) target: PinZoomTarget,
    /// Latest target accumulated while `target` renders; it is submitted as
    /// soon as the current frame is applied.
    pub(in crate::app) queued: Option<PinZoomTarget>,
}

impl PinCreateOutcome {
    pub(in crate::app) fn pin_id(self) -> u64 {
        match self {
            Self::Created(id) | Self::AlreadyExists(id) => id,
        }
    }
}

impl App {
    pub(in crate::app) fn on_pin_hotkey(&mut self) {
        let gesture_in_progress = if self.phase == Phase::Selecting {
            self.selection_drag_in_progress()
        } else {
            self.editing_gesture_in_progress()
        };
        match pin_hotkey_action(self.phase, gesture_in_progress) {
            PinHotkeyAction::Ignore => {}
            PinHotkeyAction::PinCapture => {
                self.clear_style_panel();
                self.pin_capture(true);
            }
            PinHotkeyAction::PinLiveSelection => self.pin_live_selection(),
            PinHotkeyAction::PinClipboard => self.try_pin_from_clipboard(),
        }
    }

    /// The global pin hotkey during an active selection drag commits the
    /// current mouse rectangle immediately, creates the pin, copies that final
    /// image to the clipboard as in editing mode, and ends the capture session
    /// without waiting for the physical mouse-up.
    pub(in crate::app) fn pin_live_selection(&mut self) {
        let Some((index, canvas, anchor, mut current)) =
            self.capture.as_ref().and_then(|capture| {
                let index = capture.active_monitor?;
                capture.slots.get(index)?;
                let anchor = capture.anchor?;
                let canvas = overlay_canvas(capture, index)?;
                Some((index, canvas, anchor, capture.cursor?))
            })
        else {
            return;
        };
        // Sample the real cursor now instead of relying on the last queued
        // mouse-move event: the hotkey can arrive after the final movement but
        // before that movement has been painted.
        if let Ok(cursor) = cursor_position()
            && let Some(capture) = self.capture.as_ref()
            && let Some(slot) = capture.slots.get(index)
        {
            current = PointI::new(
                cursor.x.saturating_sub(slot.bounds.left),
                cursor.y.saturating_sub(slot.bounds.top),
            );
        }
        current = clamp_point(current, canvas);
        let Some(selection) = RectI::from_inclusive_points(anchor, current, canvas) else {
            return;
        };
        let old_preview_monitor = if let Some(capture) = self.capture.as_mut() {
            capture.selection = Some(selection);
            capture.selected_annotation = None;
            capture.anchor = None;
            capture.drag_started = false;
            capture.press_region = None;
            capture.preview = None;
            capture.hint = selection_hint(Some(selection));
            capture.preview_monitor.take()
        } else {
            return;
        };
        self.phase = Phase::Editing;
        self.annotation_tool = None;
        self.invalidate_preview_change(old_preview_monitor, index);
        self.pin_capture(true);
    }

    pub(in crate::app) fn try_pin_from_clipboard(&mut self) {
        if self.exiting
            || self.phase != Phase::Idle
            || self
                .shell
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
            || self.pin_ui.pending_request.is_some()
        {
            return;
        }
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        if let Some(copy) = self.pin_ui.pending_copy.as_mut()
            && clipboard::sequence_number() == copy.sequence
        {
            copy.pending_clipboard_pin = true;
            self.set_status("正在准备剪贴板内容。");
            return;
        }
        let content = match clipboard::read_content(main_handle) {
            Ok(Some(content)) => content,
            Ok(None) => {
                log::info!("pin clipboard requested but clipboard has no image or text");
                if self.history.store.is_empty() {
                    self.notify_tray("Dimple 贴图", "剪贴板中没有可贴图的图片或文字。");
                    self.set_status("剪贴板中没有可贴图的图片或文字。");
                } else if !self.try_pin_next_history(Vec::new()) {
                    let message = "复制历史中的内容均已贴出。";
                    self.notify_tray("Dimple 贴图", message);
                    self.set_status(message);
                }
                return;
            }
            Err(error) => {
                self.pin_operation_failed(&format!("读取剪贴板内容失败：{error}"));
                return;
            }
        };
        if !self.start_pin_preparation(
            PinPrepareInput::Clipboard(content),
            PinRequestSource::Clipboard,
            Vec::new(),
        ) {
            self.pin_operation_failed("无法开始准备贴图。");
        }
    }

    pub(in crate::app) fn pin_text_dpi(&self) -> u32 {
        cursor_position()
            .ok()
            .and_then(|point| {
                let monitors = enumerate_monitors().ok()?;
                pin_monitor_at(point, &monitors).map(|monitor| monitor.dpi.max(96))
            })
            .unwrap_or(96)
    }

    pub(in crate::app) fn start_pin_preparation(
        &mut self,
        input: PinPrepareInput,
        source: PinRequestSource,
        tried: Vec<HistoryKey>,
    ) -> bool {
        let Some(main_handle) = self.shell.main_handle else {
            return false;
        };
        let text_dpi = self.pin_text_dpi();
        let (sender, receiver) = mpsc::channel();
        self.pin_ui.pending_request = Some(PendingPinRequest {
            receiver,
            source,
            tried,
        });
        let message_token = self.message_token;
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = prepare_pin_input(input, text_dpi, &cancel);
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_PIN_CLIPBOARD_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after clipboard preparation: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start pin preparation worker: {error}");
                self.pin_ui.pending_request = None;
                return false;
            }
        };
        self.pin_ui.pending_request_job = Some(job);
        true
    }

    pub(in crate::app) fn try_pin_next_history(&mut self, tried: Vec<HistoryKey>) -> bool {
        let Some(entry) = self
            .history
            .store
            .next_unpinned(&tried, |entry| self.copy_history_entry_pinned(entry))
            .cloned()
        else {
            return false;
        };
        let mut next_tried = tried;
        next_tried.push(entry.key());
        log::info!("pin clipboard falling back to copy history");
        self.set_status("正在读取复制历史内容。");
        if !self.start_pin_preparation(
            PinPrepareInput::History(entry),
            PinRequestSource::History,
            next_tried,
        ) {
            self.pin_operation_failed("无法开始准备贴图。");
        }
        true
    }

    pub(in crate::app) fn copy_history_entry_pinned(&self, entry: &CopyHistoryEntry) -> bool {
        match entry {
            CopyHistoryEntry::Image { fingerprint, .. } => self
                .pin_ui
                .pins
                .iter()
                .any(|pin| pin.text.is_none() && pin.fingerprint == Some(*fingerprint)),
            CopyHistoryEntry::Text { text, .. } => self.pin_ui.pins.iter().any(|pin| {
                text.load().ok().is_some_and(|payload| {
                    pin.text.as_deref().map(String::as_str) == Some(payload.text.as_str())
                })
            }),
        }
    }

    pub(in crate::app) fn pin_content_key(&self, pin_id: u64) -> Option<HistoryKey> {
        self.pin_ui
            .pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .and_then(pin_content_key)
    }

    pub(in crate::app) fn report_pin_exhausted(
        &mut self,
        source: PinRequestSource,
        is_text: bool,
        current_key: Option<&HistoryKey>,
    ) {
        let history_exhausted = match source {
            PinRequestSource::History => true,
            PinRequestSource::HistoryChoice => false,
            PinRequestSource::Clipboard => {
                current_key.is_some_and(|key| self.history.store.has_entry_other_than(key))
            }
        };
        let message = if history_exhausted {
            "复制历史中的内容均已贴出。"
        } else if is_text {
            "该文字已在贴图中。"
        } else {
            "该图片已在贴图中。"
        };
        self.notify_tray("Dimple 贴图", message);
        self.set_status(message);
    }

    pub(in crate::app) fn on_pin_clipboard_ready(&mut self) {
        let Some(state) = self.pin_ui.pending_request.take() else {
            return;
        };
        let prepared = match state.receiver.try_recv() {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(error)) => {
                self.pin_ui.pending_request_job = None;
                let message = match state.source {
                    PinRequestSource::Clipboard => format!("无法读取剪贴板内容：{error}"),
                    PinRequestSource::History | PinRequestSource::HistoryChoice => {
                        format!("无法读取复制历史内容：{error}")
                    }
                };
                if state.source == PinRequestSource::HistoryChoice {
                    self.report_history_choice_failure(&message);
                } else {
                    self.pin_operation_failed(&message);
                }
                return;
            }
            Err(TryRecvError::Empty) => {
                self.pin_ui.pending_request = Some(state);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pin_ui.pending_request_job = None;
                let message = match state.source {
                    PinRequestSource::Clipboard => "无法读取剪贴板内容：工作线程提前结束，请重试。",
                    PinRequestSource::History | PinRequestSource::HistoryChoice => {
                        "无法读取复制历史内容：工作线程提前结束，请重试。"
                    }
                };
                if state.source == PinRequestSource::HistoryChoice {
                    self.report_history_choice_failure(message);
                } else {
                    self.pin_operation_failed(message);
                }
                return;
            }
        };
        self.pin_ui.pending_request_job = None;
        let source = state.source;

        match prepared {
            PreparedClipboardPin::Image { image, png } => {
                let outcome = match self.create_pin_from_clipboard(image, None, None) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        let message = format!("无法创建贴图：{error}");
                        if source == PinRequestSource::HistoryChoice {
                            self.report_history_choice_failure(&message);
                        } else {
                            self.pin_operation_failed(&message);
                        }
                        return;
                    }
                };
                let current_key = self.pin_content_key(outcome.pin_id());
                if source == PinRequestSource::Clipboard
                    && let (Some(png), Some(HistoryKey::Image(fingerprint))) =
                        (png, current_key.as_ref())
                {
                    self.record_copy_history(CopyHistoryEntry::image(Arc::new(png), *fingerprint));
                }
                if source == PinRequestSource::HistoryChoice {
                    match outcome {
                        PinCreateOutcome::Created(_) => {
                            self.hide_history_panel();
                            self.set_status("已贴出复制历史内容。");
                            log::info!("copy history choice pinned as a new image pin");
                        }
                        PinCreateOutcome::AlreadyExists(_) => {
                            self.report_history_choice_notice("该图片已在贴图中。");
                        }
                    }
                } else if let PinCreateOutcome::AlreadyExists(_) = outcome {
                    let mut next_tried = state.tried;
                    if source == PinRequestSource::Clipboard
                        && let Some(key) = current_key.clone()
                    {
                        next_tried.push(key);
                    }
                    if self.try_pin_next_history(next_tried) {
                        return;
                    }
                    self.report_pin_exhausted(source, false, current_key.as_ref());
                } else if source == PinRequestSource::History {
                    self.set_status("已贴出复制历史内容。");
                }
            }
            PreparedClipboardPin::Text { text, rich, image } => {
                let text = Arc::new(text);
                let outcome = match self.create_pin_from_clipboard(
                    image,
                    Some(Arc::clone(&text)),
                    rich.clone(),
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        let message = format!("无法创建贴图：{error}");
                        if source == PinRequestSource::HistoryChoice {
                            self.report_history_choice_failure(&message);
                        } else {
                            self.pin_operation_failed(&message);
                        }
                        return;
                    }
                };
                let current_key = self.pin_content_key(outcome.pin_id());
                if source == PinRequestSource::Clipboard {
                    self.record_copy_history(CopyHistoryEntry::from_text_payload(TextPayload {
                        text,
                        rich,
                    }));
                }
                if source == PinRequestSource::HistoryChoice {
                    match outcome {
                        PinCreateOutcome::Created(_) => {
                            self.hide_history_panel();
                            self.set_status("已贴出复制历史内容。");
                            log::info!("copy history choice pinned as a new text pin");
                        }
                        PinCreateOutcome::AlreadyExists(_) => {
                            self.report_history_choice_notice("该文字已在贴图中。");
                        }
                    }
                } else if let PinCreateOutcome::AlreadyExists(_) = outcome {
                    let mut next_tried = state.tried;
                    if source == PinRequestSource::Clipboard
                        && let Some(key) = current_key.clone()
                    {
                        next_tried.push(key);
                    }
                    if self.try_pin_next_history(next_tried) {
                        return;
                    }
                    self.report_pin_exhausted(source, true, current_key.as_ref());
                } else if source == PinRequestSource::History {
                    self.set_status("已贴出复制历史内容。");
                }
            }
        }
    }

    pub(in crate::app) fn create_pin_from_clipboard(
        &mut self,
        source: Bitmap,
        text: Option<Arc<String>>,
        rich: Option<Arc<RichTextDoc>>,
    ) -> Result<PinCreateOutcome, String> {
        let is_text = text.is_some();
        let source = Arc::new(source);
        let monitors = enumerate_monitors().unwrap_or_default();
        let cursor = cursor_position().ok();
        let monitor = cursor
            .and_then(|point| pin_monitor_at(point, &monitors))
            .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
            .or_else(|| monitors.first());
        let (work_area, dpi) = match monitor {
            Some(monitor) => (monitor.work_area, monitor.dpi.max(96)),
            None => (RectI::from_xywh(0, 0, 1920, 1080), 96),
        };
        let zoom = pin_auto_fit_zoom(&source, work_area);
        let (width, height) = pin_display_dimensions(&source, zoom)?;
        let display_size = SizeU::new(width, height);
        let offset = scale_dip(PIN_PLACEMENT_OFFSET_DIP, dpi);
        let base = cursor.unwrap_or(PointI::new(work_area.left, work_area.top));
        let raw_position =
            PointI::new(base.x.saturating_add(offset), base.y.saturating_add(offset));
        let position = clamp_pin_position(raw_position, display_size, work_area);
        let outcome = self.create_pin(source, zoom, position, text, rich)?;
        match outcome {
            PinCreateOutcome::Created(id) => {
                log::info!("pin created from clipboard (id {id}, zoom {zoom}%, text={is_text})");
            }
            PinCreateOutcome::AlreadyExists(id) => {
                log::info!("clipboard content already pinned (id {id}, text={is_text})");
            }
        }
        Ok(outcome)
    }

    pub(in crate::app) fn create_pin(
        &mut self,
        source: Arc<Bitmap>,
        zoom_percent: i32,
        position: PointI,
        text: Option<Arc<String>>,
        rich_text: Option<Arc<RichTextDoc>>,
    ) -> Result<PinCreateOutcome, String> {
        if self.exiting {
            return Err("程序正在退出".to_owned());
        }
        let duplicate = if let Some(text) = text.as_deref() {
            self.pin_ui
                .pins
                .iter()
                .find(|pin| pin.text.as_deref() == Some(text))
                .map(|pin| pin.id)
        } else {
            find_pin_with_source(
                self.pin_ui
                    .pins
                    .iter()
                    .filter(|pin| pin.text.is_none())
                    .map(|pin| (pin.id, &pin.source)),
                &source,
            )
        };
        if let Some(id) = duplicate {
            return Ok(PinCreateOutcome::AlreadyExists(id));
        }
        if self.pin_ui.pins.len() >= PIN_MAX_COUNT {
            return Err(format!(
                "贴图数量已达上限（{PIN_MAX_COUNT} 张），请关闭部分贴图后重试"
            ));
        }
        let used_source_bytes: usize = self
            .pin_ui
            .pins
            .iter()
            .map(|pin| pin.source.data().len())
            .fold(0usize, usize::saturating_add);
        if used_source_bytes.saturating_add(source.data().len()) > PIN_MAX_TOTAL_SOURCE_BYTES {
            return Err("贴图源图内存已达上限，请关闭部分贴图后重试".to_owned());
        }
        let zoom = zoom_percent.clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX);
        let (width, height) = pin_display_dimensions(&source, zoom)?;
        let monitors = enumerate_monitors().unwrap_or_default();
        let monitor = pin_monitor_at(position, &monitors)
            .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
            .or_else(|| monitors.first());
        let dpi = monitor.map(|monitor| monitor.dpi.max(96)).unwrap_or(96);
        let padding = pin_shadow_padding(dpi);
        let (frame, padding) =
            render_pin_frame_for_source(source.as_ref(), width, height, padding)?;
        let display_size = SizeU::new(width, height);
        let frame_pos = PointI::new(
            position.x.saturating_sub(padding),
            position.y.saturating_sub(padding),
        );
        let fingerprint = text.is_none().then(|| bitmap_fingerprint(&source));
        let id = self.pin_ui.next_id;
        self.pin_ui.next_id = self.pin_ui.next_id.wrapping_add(1).max(1);
        let weak = self.this.clone();
        let window = Window::create(
            &WindowConfig {
                title: "Dimple 贴图",
                bounds: pin_frame_bounds(position, display_size, padding),
                kind: WindowKind::Pin,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_pin_event(id, event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        )
        .map_err(|error| error.to_string())?;
        let handle = window.handle();
        let opacity = crate::config::normalize_pin_opacity(self.context.config.pin_opacity);
        let surface =
            LayeredWindowSurface::from_frame(&frame).map_err(|error| error.to_string())?;
        surface
            .present(handle, frame_pos, pin_constant_alpha(opacity))
            .map_err(|error| error.to_string())?;
        handle.show_inactive();
        self.pin_ui.pins.push(PinState {
            id,
            _window: window,
            handle,
            source,
            text,
            rich_text,
            fingerprint,
            surface,
            zoom_percent: zoom,
            opacity_percent: opacity,
            display_size,
            position,
            dpi,
            shadow_padding: padding,
            drag: None,
            resize: None,
        });
        log::info!("pin created (id {id}, zoom {zoom}%, dpi {dpi})");
        Ok(PinCreateOutcome::Created(id))
    }

    pub(in crate::app) fn close_pin(&mut self, pin_id: u64) {
        let before = self.pin_ui.pins.len();
        self.pin_ui.pins.retain(|pin| pin.id != pin_id);
        if self.pin_ui.pins.len() != before {
            self.cancel_pending_pin_zoom(pin_id);
            if self
                .pin_ui
                .pending_copy
                .as_ref()
                .is_some_and(|copy| copy.pin_id == pin_id)
            {
                if let Some(job) = self.pin_ui.pending_copy_job.take() {
                    job.cancel();
                }
                self.pin_ui.pending_copy = None;
                log::info!("canceled pending pin copy for closed pin (id {pin_id})");
            }
            set_cursor_shape(CursorShape::Default);
            log::info!("pin closed (id {pin_id})");
        }
    }

    pub(in crate::app) fn close_all_pins(&mut self) {
        if self.exiting || self.phase != Phase::Idle || self.pin_ui.pins.is_empty() {
            return;
        }
        if let Some(job) = self.pin_ui.pending_request_job.take() {
            job.cancel();
        }
        self.pin_ui.pending_request = None;
        let ids: Vec<u64> = self.pin_ui.pins.iter().map(|pin| pin.id).collect();
        for pin_id in &ids {
            self.close_pin(*pin_id);
        }
        self.set_status("已关闭全部贴图。");
        log::info!("closed all pins ({})", ids.len());
    }

    pub(in crate::app) fn on_pin_event(&mut self, pin_id: u64, event: WindowEvent) {
        if self.exiting {
            return;
        }
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        let window_handle = event.handle;
        match event.kind {
            WindowEventKind::MouseDown { .. } => {
                let cursor = cursor_position().ok();
                let pin = &mut self.pin_ui.pins[index];
                let _ = pin.handle.activate();
                let _ = pin.handle.focus();
                let resize_handle = cursor.and_then(|cursor| {
                    let rect = pin_image_rect(pin);
                    hit_test_pin_resize(rect, cursor, pin_resize_band(pin.dpi, rect))
                });
                if let Some(handle) = resize_handle {
                    let rect = pin_image_rect(pin);
                    pin.resize = Some(PinResize {
                        handle,
                        anchor: pin_resize_anchor(rect, handle),
                        start_zoom: pin.zoom_percent,
                        start_rect: rect,
                    });
                    pin.drag = None;
                    set_cursor_shape(selection_cursor_shape(handle));
                } else {
                    pin.resize = None;
                    pin.drag = cursor.map(|cursor| PinDrag {
                        cursor_origin: cursor,
                        position_origin: pin.position,
                    });
                }
            }
            WindowEventKind::MouseMove { .. } => {
                let Some(cursor) = cursor_position().ok() else {
                    return;
                };
                if let Some(resize) = self.pin_ui.pins[index].resize {
                    let zoom = pin_resize_target_zoom(resize, cursor);
                    if self.pin_target_zoom(pin_id) != Some(zoom) {
                        let _ = self.set_pin_zoom(pin_id, zoom, Some(resize.anchor));
                    }
                    set_cursor_shape(selection_cursor_shape(resize.handle));
                    return;
                }
                let pin = &mut self.pin_ui.pins[index];
                if let Some(drag) = pin.drag {
                    let new_position = PointI::new(
                        drag.position_origin
                            .x
                            .saturating_add(cursor.x.saturating_sub(drag.cursor_origin.x)),
                        drag.position_origin
                            .y
                            .saturating_add(cursor.y.saturating_sub(drag.cursor_origin.y)),
                    );
                    if new_position != pin.position {
                        pin.position = new_position;
                        let frame_position = PointI::new(
                            new_position.x.saturating_sub(pin.shadow_padding),
                            new_position.y.saturating_sub(pin.shadow_padding),
                        );
                        let _ = pin.handle.move_to_position(frame_position);
                    }
                    return;
                }
                let rect = pin_image_rect(pin);
                let handle = hit_test_pin_resize(rect, cursor, pin_resize_band(pin.dpi, rect));
                set_cursor_shape(
                    handle
                        .map(selection_cursor_shape)
                        .unwrap_or(CursorShape::Default),
                );
            }
            WindowEventKind::MouseUp { .. } => {
                self.pin_ui.pins[index].drag = None;
                self.pin_ui.pins[index].resize = None;
                if let Ok(cursor) = cursor_position() {
                    let pin = &self.pin_ui.pins[index];
                    let rect = pin_image_rect(pin);
                    let handle = hit_test_pin_resize(rect, cursor, pin_resize_band(pin.dpi, rect));
                    set_cursor_shape(
                        handle
                            .map(selection_cursor_shape)
                            .unwrap_or(CursorShape::Default),
                    );
                }
            }
            WindowEventKind::MouseLeave => {
                let pin = &self.pin_ui.pins[index];
                if pin.drag.is_none() && pin.resize.is_none() {
                    set_cursor_shape(CursorShape::Default);
                }
            }
            WindowEventKind::MouseDoubleClick { .. } => self.close_pin(pin_id),
            WindowEventKind::MouseRightUp { .. } => {
                let pin = &self.pin_ui.pins[index];
                self.effects.push(Effect::PinMenu {
                    pin_id,
                    owner: pin.handle,
                    allow_reset: pin.zoom_percent != PIN_DEFAULT_ZOOM,
                    allow_edit: pin.text.is_none() && self.phase == Phase::Idle,
                });
            }
            WindowEventKind::MouseWheel { delta, modifiers } => {
                if delta == 0 {
                    return;
                }
                let cursor = match cursor_position() {
                    Ok(cursor) => cursor,
                    Err(_) => return,
                };
                let (foreground, image_rect, current_opacity) = {
                    let pin = &self.pin_ui.pins[index];
                    let image_rect = RectI::from_xywh(
                        pin.position.x,
                        pin.position.y,
                        i32::try_from(pin.display_size.width).unwrap_or(0),
                        i32::try_from(pin.display_size.height).unwrap_or(0),
                    );
                    (pin.handle.is_foreground(), image_rect, pin.opacity_percent)
                };
                if !foreground {
                    return;
                }
                // Only while the pointer actually covers the pin image, not
                // just its shadow frame (interaction spec 5).
                if !image_rect.contains_point(cursor) {
                    return;
                }
                let steps = delta / 120;
                if steps == 0 {
                    return;
                }
                if modifiers.control {
                    // Ctrl+wheel: opacity, bounded so the pin stays visible.
                    let opacity = stepped_pin_value(
                        current_opacity,
                        steps,
                        PIN_OPACITY_STEP,
                        PIN_OPACITY_MIN,
                        PIN_OPACITY_MAX,
                    );
                    if opacity != current_opacity
                        && let Err(error) = self.set_pin_opacity(pin_id, opacity)
                    {
                        self.pin_operation_failed(&format!("无法调整贴图透明度：{error}"));
                    }
                } else {
                    // Wheel: zoom anchored at the cursor, bounded so the pin
                    // never shrinks to invisibility. Steps accumulate on the
                    // requested zoom so fast notches are not lost while a
                    // frame renders on a worker.
                    let Some(base) = self.pin_target_zoom(pin_id) else {
                        return;
                    };
                    let zoom =
                        stepped_pin_value(base, steps, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX);
                    if zoom != base
                        && let Err(error) = self.set_pin_zoom(pin_id, zoom, Some(cursor))
                    {
                        self.pin_operation_failed(&format!("无法缩放贴图：{error}"));
                    }
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => {
                // Alt+Shift+D closes the active pin (interaction spec 5.2,
                // ADR-0054).
                if modifiers.alt
                    && modifiers.shift
                    && !modifiers.control
                    && !modifiers.win
                    && virtual_key == VK_D
                {
                    self.close_pin(pin_id);
                    return;
                }
                // Other keyboard shortcuts mirror the pin context menu
                // actions (interaction spec 5.2, ADR-0053).
                if !modifiers.control || modifiers.alt || modifiers.shift || modifiers.win {
                    return;
                }
                match virtual_key {
                    VK_C => self.begin_pin_copy(pin_id),
                    VK_S => self.queue_pin_save_dialog(pin_id, window_handle),
                    VK_E => {
                        if self.pin_ui.pins[index].text.is_none() {
                            self.begin_pin_edit(pin_id);
                        }
                    }
                    VK_0 => {
                        if let Err(error) = self.set_pin_zoom(pin_id, PIN_DEFAULT_ZOOM, None) {
                            self.pin_operation_failed(&format!("无法重置贴图缩放：{error}"));
                        }
                    }
                    _ => {}
                }
            }
            WindowEventKind::Close => self.close_pin(pin_id),
            WindowEventKind::DisplayChanged => self.refresh_pins_after_display_change(),
            WindowEventKind::DpiChanged { dpi } => {
                self.refresh_pin_geometry(pin_id, Some(dpi));
            }
            _ => {}
        }
    }

    /// Requests a zoom rendered by a CPU worker; the layered window updates
    /// when the frame arrives, so large rescales never block the UI thread.
    /// A newer request while a frame renders only replaces the queued target.
    pub(in crate::app) fn set_pin_zoom(
        &mut self,
        pin_id: u64,
        zoom_percent: i32,
        anchor: Option<PointI>,
    ) -> Result<(), String> {
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("贴图已不存在".to_owned());
        };
        // A lost wake (failed post or a dead worker) must not strand the pin on
        // a target that never applies, so pending results are drained first.
        self.on_pin_zoom_ready();
        let zoom = zoom_percent.clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX);
        // Compose on the pending target when one exists, otherwise on the
        // on-screen state; chained requests must not drift from each other.
        let (base_zoom, base_position) = match self.pin_ui.pending_zoom.get(&pin_id) {
            Some(pending) => {
                let target = pending.queued.unwrap_or(pending.target);
                (target.zoom_percent, target.position)
            }
            None => {
                let pin = &self.pin_ui.pins[index];
                (pin.zoom_percent, pin.position)
            }
        };
        if zoom == base_zoom {
            return Ok(());
        }
        let source = Arc::clone(&self.pin_ui.pins[index].source);
        let (width, height) = pin_display_dimensions(&source, zoom)?;
        let display_size = SizeU::new(width, height);
        // A cursor-anchored zoom must not be clamped back into the work area:
        // the cursor is always on-screen, so the anchored image point stays
        // visible, while pulling the pin in would fight the user's intent when
        // part of it was deliberately moved off-screen. Unanchored changes
        // (menu reset) still clamp so the pin cannot get lost.
        let position = match anchor {
            Some(cursor) => anchored_zoom_position(base_position, cursor, base_zoom, zoom),
            None => {
                let monitors = enumerate_monitors().unwrap_or_default();
                nearest_pin_work_area(base_position, display_size, &monitors)
                    .map(|work_area| clamp_pin_position(base_position, display_size, work_area))
                    .unwrap_or(base_position)
            }
        };
        let target = PinZoomTarget {
            zoom_percent: zoom,
            display_size,
            shadow_padding: self.pin_ui.pins[index].shadow_padding,
            position,
            base_position,
        };
        if let Some(pending) = self.pin_ui.pending_zoom.get_mut(&pin_id) {
            pending.queued = Some(target);
            return Ok(());
        }
        self.spawn_pin_zoom_job(pin_id, source, target)
    }

    fn spawn_pin_zoom_job(
        &mut self,
        pin_id: u64,
        source: Arc<Bitmap>,
        target: PinZoomTarget,
    ) -> Result<(), String> {
        let Some(main_handle) = self.shell.main_handle else {
            return Err("主窗口不可用，无法缩放贴图。".to_owned());
        };
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let width = target.display_size.width;
        let height = target.display_size.height;
        let padding = target.shadow_padding;
        let job = jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<PinZoomFrame, String> {
                let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                let (frame, padding) = if width == source.width() && height == source.height() {
                    pin::render_pin_frame(source.as_ref(), padding)
                        .map_err(|error| error.to_string())?
                } else {
                    let scaled = scale_bitmap(source.as_ref(), width, height)
                        .map_err(|error| format!("无法缩放贴图：{error}"))?;
                    if cancel.is_cancelled() {
                        return Err("缩放已取消".to_owned());
                    }
                    pin::render_pin_frame(&scaled, padding).map_err(|error| error.to_string())?
                };
                Ok(PinZoomFrame { frame, padding })
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_PIN_ZOOM_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after pin zoom rendering: {error}");
            }
        })
        .map_err(|error| format!("无法开始贴图缩放：{error}"))?;
        self.pin_ui.pending_zoom.insert(
            pin_id,
            PendingPinZoom {
                receiver,
                job,
                target,
                queued: None,
            },
        );
        Ok(())
    }

    pub(in crate::app) fn on_pin_zoom_ready(&mut self) {
        let pin_ids: Vec<u64> = self.pin_ui.pending_zoom.keys().copied().collect();
        for pin_id in pin_ids {
            let Some(pending) = self.pin_ui.pending_zoom.get(&pin_id) else {
                continue;
            };
            let result = match pending.receiver.try_recv() {
                Ok(result) => result,
                // The wake can belong to another pin's frame.
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err("缩放工作线程提前结束，请重试。".to_owned()),
            };
            let Some(pending) = self.pin_ui.pending_zoom.remove(&pin_id) else {
                continue;
            };
            match result {
                Ok(frame) => self.apply_pin_zoom(pin_id, pending.target, frame),
                Err(error) => {
                    if self.pin_ui.pins.iter().any(|pin| pin.id == pin_id) {
                        self.pin_operation_failed(&format!("无法缩放贴图：{error}"));
                    }
                }
            }
            let Some(queued) = pending.queued else {
                continue;
            };
            let Some(source) = self
                .pin_ui
                .pins
                .iter()
                .find(|pin| pin.id == pin_id)
                .map(|pin| Arc::clone(&pin.source))
            else {
                continue;
            };
            if let Err(error) = self.spawn_pin_zoom_job(pin_id, source, queued) {
                self.pin_operation_failed(&format!("无法缩放贴图：{error}"));
            }
        }
    }

    fn apply_pin_zoom(&mut self, pin_id: u64, target: PinZoomTarget, frame: PinZoomFrame) {
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        // Carry over a drag that started while this frame was rendering so the
        // user's latest position wins over the request-time geometry.
        let position = pin_zoom_position_with_drift(
            target.position,
            target.base_position,
            self.pin_ui.pins[index].position,
        );
        let frame_pos = PointI::new(
            position.x.saturating_sub(frame.padding),
            position.y.saturating_sub(frame.padding),
        );
        let handle = self.pin_ui.pins[index].handle;
        let opacity = self.pin_ui.pins[index].opacity_percent;
        let result = {
            let pin = &mut self.pin_ui.pins[index];
            let result = pin.surface.set_frame(&frame.frame).and_then(|()| {
                pin.surface
                    .present(handle, frame_pos, pin_constant_alpha(opacity))
            });
            if result.is_err()
                && let Err(rollback) = rebuild_pin_surface_frame(pin)
            {
                log::warn!("failed to restore pin surface after zoom failure: {rollback}");
            }
            result
        };
        if let Err(error) = result {
            self.pin_operation_failed(&format!("无法缩放贴图：{error}"));
            return;
        }
        let pin = &mut self.pin_ui.pins[index];
        pin.zoom_percent = target.zoom_percent;
        pin.display_size = target.display_size;
        pin.shadow_padding = frame.padding;
        pin.position = position;
    }

    /// Zoom currently requested for a pin: the queued target wins over the
    /// target rendering, which wins over the on-screen state.
    pub(in crate::app) fn pin_target_zoom(&self, pin_id: u64) -> Option<i32> {
        if let Some(pending) = self.pin_ui.pending_zoom.get(&pin_id) {
            return Some(pending.queued.unwrap_or(pending.target).zoom_percent);
        }
        self.pin_ui
            .pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .map(|pin| pin.zoom_percent)
    }

    fn cancel_pending_pin_zoom(&mut self, pin_id: u64) {
        if let Some(pending) = self.pin_ui.pending_zoom.remove(&pin_id) {
            pending.job.cancel();
        }
    }

    /// Adjusts pin opacity (interaction spec 5); the presentation multiplies
    /// a constant alpha so no pixel data is re-rasterized by the change.
    pub(in crate::app) fn set_pin_opacity(
        &mut self,
        pin_id: u64,
        opacity_percent: i32,
    ) -> Result<(), String> {
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("贴图已不存在".to_owned());
        };
        let opacity = opacity_percent.clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        if opacity == self.pin_ui.pins[index].opacity_percent {
            return Ok(());
        }
        let (position, padding) = {
            let pin = &self.pin_ui.pins[index];
            (pin.position, pin.shadow_padding)
        };
        let frame_pos = PointI::new(
            position.x.saturating_sub(padding),
            position.y.saturating_sub(padding),
        );
        let pin = &mut self.pin_ui.pins[index];
        pin.surface
            .present(pin.handle, frame_pos, pin_constant_alpha(opacity))
            .map_err(|error| error.to_string())?;
        pin.opacity_percent = opacity;
        Ok(())
    }

    pub(in crate::app) fn refresh_pins_after_display_change(&mut self) {
        let ids: Vec<u64> = self.pin_ui.pins.iter().map(|pin| pin.id).collect();
        for id in ids {
            self.refresh_pin_geometry(id, None);
        }
    }

    pub(in crate::app) fn refresh_pin_geometry(&mut self, pin_id: u64, dpi_override: Option<u32>) {
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        // A pending zoom frame was rendered for the old padding/DPI; drop it
        // and rebuild from the applied state below.
        self.cancel_pending_pin_zoom(pin_id);
        let monitors = enumerate_monitors().unwrap_or_default();
        let dpi = dpi_override
            .map(|dpi| dpi.max(96))
            .unwrap_or_else(|| self.pin_ui.pins[index].handle.dpi().max(96));
        let current_padding = self.pin_ui.pins[index].shadow_padding;
        let new_padding = pin_shadow_padding(dpi);
        let position = self.pin_ui.pins[index].position;
        let display_size = self.pin_ui.pins[index].display_size;
        let new_position = nearest_pin_work_area(position, display_size, &monitors)
            .map(|work_area| clamp_pin_position(position, display_size, work_area))
            .unwrap_or(position);
        if new_padding == current_padding {
            let pin = &mut self.pin_ui.pins[index];
            pin.dpi = dpi;
            pin.position = new_position;
            pin.drag = None;
            pin.resize = None;
            let _ = pin.handle.move_to(pin_frame_bounds(
                new_position,
                pin.display_size,
                pin.shadow_padding,
            ));
            return;
        }
        let source = Arc::clone(&self.pin_ui.pins[index].source);
        let zoom = self.pin_ui.pins[index].zoom_percent;
        let (width, height) = match pin_display_dimensions(&source, zoom) {
            Ok(dimensions) => dimensions,
            Err(error) => {
                log::warn!("pin geometry refresh failed: {error}");
                return;
            }
        };
        let (frame, padding) =
            match render_pin_frame_for_source(source.as_ref(), width, height, new_padding) {
                Ok(frame) => frame,
                Err(error) => {
                    log::warn!("pin geometry refresh failed to render frame: {error}");
                    return;
                }
            };
        let frame_pos = PointI::new(
            new_position.x.saturating_sub(padding),
            new_position.y.saturating_sub(padding),
        );
        let handle = self.pin_ui.pins[index].handle;
        let opacity = pin_constant_alpha(self.pin_ui.pins[index].opacity_percent);
        let result = {
            let pin = &mut self.pin_ui.pins[index];
            let result = pin
                .surface
                .set_frame(&frame)
                .and_then(|()| pin.surface.present(handle, frame_pos, opacity));
            if result.is_err()
                && let Err(rollback) = rebuild_pin_surface_frame(pin)
            {
                log::warn!("failed to restore pin surface after geometry failure: {rollback}");
            }
            result
        };
        if let Err(error) = result {
            log::warn!("pin geometry refresh failed to update layered window: {error}");
            let _ = handle.move_to(pin_frame_bounds(
                new_position,
                display_size,
                current_padding,
            ));
            return;
        }
        let pin = &mut self.pin_ui.pins[index];
        pin.dpi = dpi;
        pin.position = new_position;
        pin.display_size = SizeU::new(width, height);
        pin.shadow_padding = padding;
        pin.drag = None;
        pin.resize = None;
    }

    /// Opens an image pin in the existing single-session annotation editor.
    /// The persisted source bitmap is the base layer (previous annotations are
    /// already baked into it); new annotations use a fresh Document.
    pub(in crate::app) fn begin_pin_edit(&mut self, pin_id: u64) {
        if self.exiting
            || self.phase != Phase::Idle
            || self
                .shell
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        if self.pin_ui.pins[index].text.is_some() {
            return;
        }
        // The edit session is based on the current on-screen zoom; a frame
        // still rendering would silently replace the edited result.
        self.cancel_pending_pin_zoom(pin_id);
        self.hide_history_panel();
        let source = Arc::clone(&self.pin_ui.pins[index].source);
        let pin_position = self.pin_ui.pins[index].position;
        let monitors = enumerate_monitors().unwrap_or_default();
        let Some(monitor) = pin_monitor_at(pin_position, &monitors) else {
            self.pin_operation_failed("无法编辑贴图：没有可用显示器。");
            return;
        };
        let max_width = u32::try_from(monitor.bounds.width()).unwrap_or(u32::MAX);
        let max_height = u32::try_from(monitor.bounds.height()).unwrap_or(u32::MAX);
        let (width, height) =
            fit_pin_edit_dimensions(source.width(), source.height(), max_width, max_height);
        let frame = if width == source.width() && height == source.height() {
            source.as_ref().clone()
        } else {
            match scale_bitmap(source.as_ref(), width, height) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    self.pin_operation_failed(&format!("无法准备贴图编辑画布：{error}"));
                    return;
                }
            }
        };
        let width_i32 = i32::try_from(width).unwrap_or(i32::MAX);
        let height_i32 = i32::try_from(height).unwrap_or(i32::MAX);
        let max_x = monitor
            .bounds
            .right
            .saturating_sub(width_i32)
            .max(monitor.bounds.left);
        let max_y = monitor
            .bounds
            .bottom
            .saturating_sub(height_i32)
            .max(monitor.bounds.top);
        let origin = PointI::new(
            pin_position.x.clamp(monitor.bounds.left, max_x),
            pin_position.y.clamp(monitor.bounds.top, max_y),
        );
        let bounds = RectI::from_xywh(origin.x, origin.y, width_i32, height_i32);
        let gpu = match GpuContext::new() {
            Ok(gpu) => gpu,
            Err(error) => {
                self.pin_operation_failed(&format!("无法初始化贴图编辑：{error}"));
                return;
            }
        };
        let weak = self.this.clone();
        let window = match Window::create(
            &WindowConfig {
                title: "Dimple 贴图编辑",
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
        ) {
            Ok(window) => window,
            Err(error) => {
                self.pin_operation_failed(&format!("无法创建贴图编辑窗口：{error}"));
                return;
            }
        };
        let handle = window.handle();
        let selection = RectI::from_origin_size(PointI::new(0, 0), SizeU::new(width, height));
        let restore_main = self.shell.main_visible;
        if restore_main {
            self.hide_main();
        }
        self.gpu = Some(gpu);
        self.capture = Some(CaptureState {
            toolbar: None,
            capture_id: 0,
            slots: vec![OverlaySlot {
                _window: window,
                handle,
                bounds,
                work_area: monitor.work_area,
                dpi: monitor.dpi.max(96),
                frame,
                renderer: None,
            }],
            selection: Some(selection),
            anchor: None,
            active_monitor: Some(0),
            windows: Vec::new(),
            refinements: HashMap::new(),
            preview: None,
            preview_monitor: None,
            press_region: None,
            drag_started: false,
            selection_gesture_cancelled: false,
            drag_threshold: mouse_drag_threshold(),
            cursor: None,
            cursor_monitor: None,
            loupe_color_format: LoupeColorFormat::Rgb,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom) as f32,
            loupe_offset: PointI::new(0, 0),
            hint: selection_hint(Some(selection)),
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
        });
        self.phase = Phase::Editing;
        self.editing_pin_id = Some(pin_id);
        self.annotation_tool = None;
        self.restore_main = restore_main;
        self.force_session_ime();
        self.pin_ui.pins[index].handle.hide();
        if let Err(error) = self.render_overlay(0) {
            self.report_failure(format!("无法绘制贴图编辑画布：{error}"));
            return;
        }
        handle.show();
        if !handle.activate() {
            self.report_failure("无法激活贴图编辑窗口；已取消本次编辑。".to_owned());
            return;
        }
        self.show_toolbar();
        log::info!("pin edit session started (pin {pin_id}, {width}x{height})");
    }

    pub(in crate::app) fn image_edit_session_active(&self) -> bool {
        self.editing_pin_id.is_some() || self.editing_history_image.is_some()
    }

    /// Opens the existing capture/annotation overlay with a history image as
    /// its source. Committing writes the edited bitmap back to the same
    /// history entry; cancelling leaves history unchanged (ADR-0064/ADR-0070).
    pub(in crate::app) fn begin_history_image_edit(&mut self, key: HistoryKey, image: Bitmap) {
        if self.exiting
            || self.phase != Phase::Idle
            || self
                .shell
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(index) = self.history.store.index_of(&key) else {
            return;
        };
        if !matches!(
            self.history.store.get(index),
            Some(CopyHistoryEntry::Image { .. })
        ) {
            return;
        }
        let source = Arc::new(image);
        let monitors = enumerate_monitors().unwrap_or_default();
        let Some(monitor) = preferred_history_monitor(&monitors, cursor_position().ok()).cloned()
        else {
            self.queue_alert("Dimple 复制历史", "无法编辑图片：没有可用显示器。");
            return;
        };
        let max_width = u32::try_from(monitor.work_area.width()).unwrap_or(u32::MAX);
        let max_height = u32::try_from(monitor.work_area.height()).unwrap_or(u32::MAX);
        let (width, height) =
            fit_pin_edit_dimensions(source.width(), source.height(), max_width, max_height);
        let frame = if width == source.width() && height == source.height() {
            source.as_ref().clone()
        } else {
            match scale_bitmap(source.as_ref(), width, height) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    self.queue_alert("Dimple 复制历史", &format!("无法准备图片编辑画布：{error}"));
                    return;
                }
            }
        };
        let width_i32 = i32::try_from(width).unwrap_or(i32::MAX);
        let height_i32 = i32::try_from(height).unwrap_or(i32::MAX);
        let origin = PointI::new(
            monitor
                .work_area
                .left
                .saturating_add(monitor.work_area.width().saturating_sub(width_i32) / 2),
            monitor
                .work_area
                .top
                .saturating_add(monitor.work_area.height().saturating_sub(height_i32) / 2),
        );
        let bounds = RectI::from_xywh(origin.x, origin.y, width_i32, height_i32);
        let gpu = match GpuContext::new() {
            Ok(gpu) => gpu,
            Err(error) => {
                self.queue_alert("Dimple 复制历史", &format!("无法初始化图片编辑：{error}"));
                return;
            }
        };
        let weak = self.this.clone();
        let window = match Window::create(
            &WindowConfig {
                title: "Dimple 历史图片编辑",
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
        ) {
            Ok(window) => window,
            Err(error) => {
                self.queue_alert("Dimple 复制历史", &format!("无法创建图片编辑窗口：{error}"));
                return;
            }
        };
        self.hide_history_panel();
        self.history.pending_image_edit = None;
        let handle = window.handle();
        let selection = RectI::from_origin_size(PointI::new(0, 0), SizeU::new(width, height));
        let restore_main = self.shell.main_visible;
        if restore_main {
            self.hide_main();
        }
        self.gpu = Some(gpu);
        self.capture = Some(CaptureState {
            toolbar: None,
            capture_id: 0,
            slots: vec![OverlaySlot {
                _window: window,
                handle,
                bounds,
                work_area: monitor.work_area,
                dpi: monitor.dpi.max(96),
                frame,
                renderer: None,
            }],
            selection: Some(selection),
            anchor: None,
            active_monitor: Some(0),
            windows: Vec::new(),
            refinements: HashMap::new(),
            preview: None,
            preview_monitor: None,
            press_region: None,
            drag_started: false,
            selection_gesture_cancelled: false,
            drag_threshold: mouse_drag_threshold(),
            cursor: None,
            cursor_monitor: None,
            loupe_color_format: LoupeColorFormat::Rgb,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom) as f32,
            loupe_offset: PointI::new(0, 0),
            hint: selection_hint(Some(selection)),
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
        });
        self.phase = Phase::Editing;
        self.editing_pin_id = None;
        self.editing_history_image = Some(HistoryImageEditState { key });
        self.annotation_tool = None;
        self.restore_main = restore_main;
        self.force_session_ime();
        if let Err(error) = self.render_overlay(0) {
            self.report_failure(format!("无法绘制图片编辑画布：{error}"));
            return;
        }
        handle.show();
        if !handle.activate() {
            self.report_failure("无法激活图片编辑窗口；已取消本次编辑。".to_owned());
            return;
        }
        self.show_toolbar();
        log::info!("history image edit session started ({width}x{height})");
    }

    pub(in crate::app) fn pin_capture(&mut self, copy_to_clipboard: bool) {
        if self.phase != Phase::Editing || self.exiting {
            return;
        }
        let position = {
            let Some(capture) = self.capture.as_ref() else {
                return;
            };
            let Some(selection) = capture.selection else {
                return;
            };
            let Some(active) = capture.active_monitor else {
                return;
            };
            let Some(slot) = capture.slots.get(active) else {
                return;
            };
            PointI::new(
                selection.left.saturating_add(slot.bounds.left),
                selection.top.saturating_add(slot.bounds.top),
            )
        };
        let image = match self.final_image() {
            Ok(image) => image,
            Err(error) => {
                log::warn!("cannot rasterize final image for pin: {error}");
                self.show_capture_hint("无法生成最终图片，请重试。".to_owned());
                return;
            }
        };
        if let Some(pin_id) = self.editing_pin_id {
            match self.commit_pin_edit_image(pin_id, image) {
                Ok(()) => {
                    let hotkey = self.hotkeys.capture.to_string();
                    let message = format!("已更新贴图。按 {hotkey} 可再次截图。");
                    if copy_to_clipboard {
                        self.begin_pin_copy(pin_id);
                    }
                    self.finish_capture(&message);
                }
                Err(error) => {
                    log::warn!("pin edit update failed: {error}");
                    self.show_capture_hint(format!("无法更新贴图：{error}。"));
                    self.show_toolbar();
                }
            }
            return;
        }
        if let Some(state) = self.editing_history_image.clone() {
            match self.commit_history_image_edit(&state, image) {
                Ok(()) => {
                    self.reopen_history_after_edit = Some(state);
                    self.finish_capture("已更新复制历史图片。");
                }
                Err(error) => {
                    log::warn!("history image edit update failed: {error}");
                    self.show_capture_hint(format!("无法更新复制历史图片：{error}。"));
                    self.show_toolbar();
                }
            }
            return;
        }
        match self.create_pin(Arc::new(image), PIN_DEFAULT_ZOOM, position, None, None) {
            Ok(outcome) => {
                let hotkey = self.hotkeys.capture.to_string();
                let message = match outcome {
                    PinCreateOutcome::Created(_) => {
                        format!("已创建贴图。按 {hotkey} 可再次截图。")
                    }
                    PinCreateOutcome::AlreadyExists(_) => {
                        format!("该图片已在贴图中。按 {hotkey} 可再次截图。")
                    }
                };
                if copy_to_clipboard {
                    self.begin_pin_copy(outcome.pin_id());
                }
                self.finish_capture(&message);
            }
            Err(error) => {
                log::warn!("pin capture creation failed: {error}");
                self.show_capture_hint(format!("无法创建贴图：{error}。按 Ctrl+T 重试。"));
                self.show_toolbar();
            }
        }
    }

    pub(in crate::app) fn begin_pin_copy(&mut self, pin_id: u64) {
        if self.exiting {
            return;
        }
        if let Some(pending) = self.pin_ui.pending_copy.as_ref() {
            if pending.pin_id == pin_id {
                return;
            }
            // The user asked to copy a different pin; abandon the stale encode
            // so it cannot publish or keep blocking this request.
            if let Some(job) = self.pin_ui.pending_copy_job.take() {
                job.cancel();
            }
            self.pin_ui.pending_copy = None;
        }
        let Some((source, text, rich)) =
            self.pin_ui
                .pins
                .iter()
                .find(|pin| pin.id == pin_id)
                .map(|pin| {
                    (
                        Arc::clone(&pin.source),
                        pin.text.clone(),
                        pin.rich_text.clone(),
                    )
                })
        else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            self.pin_operation_failed("主窗口不可用，无法复制贴图。");
            return;
        };
        let sequence = clipboard::sequence_number();
        if let Some(text) = text {
            match clipboard::publish_text_with_html(main_handle, sequence, &text, rich.as_deref()) {
                Ok(()) => {
                    self.mark_own_clipboard();
                    self.record_copy_history(CopyHistoryEntry::from_text_payload(TextPayload {
                        text,
                        rich,
                    }));
                    self.set_status("已复制文字到剪贴板。");
                    log::info!("pin text copied to clipboard");
                }
                Err(PublishError::Changed) => {
                    self.pin_operation_failed("剪贴板已变化，未覆盖；请重试复制文字。");
                }
                Err(PublishError::Platform(error)) => {
                    self.pin_operation_failed(&format!("写入剪贴板失败：{error}"));
                }
            }
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.pin_ui.pending_copy = Some(PinCopyState {
            pin_id,
            receiver,
            sequence,
            pending_clipboard_pin: false,
        });
        let message_token = self.message_token;
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<CopyPayload, String> {
                let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                let dib =
                    clipboard::dibv5_bytes(source.as_ref()).map_err(|error| error.to_string())?;
                if cancel.is_cancelled() {
                    return Err("复制已取消".to_owned());
                }
                let png = encode_png(source.as_ref()).map_err(|error| error.to_string())?;
                Ok(CopyPayload {
                    dib,
                    png,
                    fingerprint: bitmap_fingerprint(source.as_ref()),
                })
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_PIN_COPY_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after pin copy encoding: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.pin_ui.pending_copy = None;
                self.pin_ui.pending_copy_job = None;
                self.pin_operation_failed(&format!(
                    "复制贴图失败：无法启动图像编码工作线程：{error}"
                ));
                return;
            }
        };
        self.pin_ui.pending_copy_job = Some(job);
    }

    pub(in crate::app) fn on_pin_copy_ready(&mut self) {
        let Some(state) = self.pin_ui.pending_copy.take() else {
            return;
        };
        let pending_clipboard_pin = state.pending_clipboard_pin;
        let payload = match state.receiver.try_recv() {
            Ok(Ok(payload)) => {
                self.pin_ui.pending_copy_job = None;
                payload
            }
            Ok(Err(error)) => {
                self.pin_ui.pending_copy_job = None;
                self.pin_operation_failed(&format!("复制贴图失败：{error}"));
                return;
            }
            Err(TryRecvError::Empty) => {
                self.pin_ui.pending_copy = Some(state);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pin_ui.pending_copy_job = None;
                self.pin_operation_failed("复制贴图失败：工作线程提前结束，请重试。");
                return;
            }
        };
        let Some(main_handle) = self.shell.main_handle else {
            self.pin_operation_failed("主窗口不可用，无法复制贴图。");
            return;
        };
        match clipboard::publish_image(main_handle, state.sequence, &payload.dib, &payload.png) {
            Ok(()) => {}
            Err(PublishError::Changed) => {
                self.pin_operation_failed("剪贴板已变化，未覆盖；请重试复制贴图。");
                return;
            }
            Err(PublishError::Platform(error)) => {
                self.pin_operation_failed(&format!("写入剪贴板失败：{error}"));
                return;
            }
        }
        self.mark_own_clipboard();
        self.record_copy_history(CopyHistoryEntry::image(
            Arc::new(payload.png),
            payload.fingerprint,
        ));
        if let Some(pin) = self
            .pin_ui
            .pins
            .iter_mut()
            .find(|pin| pin.id == state.pin_id)
        {
            pin.fingerprint = Some(payload.fingerprint);
        }
        self.set_status("已复制贴图到剪贴板。");
        log::info!("pin image copied to clipboard");
        if pending_clipboard_pin {
            self.try_pin_from_clipboard();
        }
    }

    pub(in crate::app) fn queue_pin_save_dialog(&mut self, pin_id: u64, owner: WindowHandle) {
        if self.exiting || !self.pin_ui.pins.iter().any(|pin| pin.id == pin_id) {
            return;
        }
        self.effects.push(Effect::PinSaveDialog { pin_id, owner });
    }

    pub(in crate::app) fn start_pin_save(&mut self, pin_id: u64, path: PathBuf) {
        if self.exiting || self.pin_ui.pending_save.is_some() {
            return;
        }
        let destination = match normalize_png_destination(path) {
            Ok(destination) => destination,
            Err(summary) => {
                self.pin_operation_failed(&format!("保存贴图失败：{summary}"));
                return;
            }
        };
        let Some(source) = self
            .pin_ui
            .pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .map(|pin| Arc::clone(&pin.source))
        else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            self.pin_operation_failed("保存贴图失败：主窗口不可用。");
            return;
        };
        let worker_destination = destination.clone();
        let pending_root = self.context.paths.data_dir.clone();
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let ownership = PendingSaveOwnership::new();
        let worker_ownership = ownership.clone();
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = save_image_to_temp_with_cancel(
                source.as_ref(),
                &worker_destination,
                Some(&cancel),
                Some(&pending_root),
            );
            let temporary = result.as_ref().ok().cloned();
            if sender.send(result).is_ok() && worker_ownership.worker_accepted() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_PIN_SAVE_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after saving pin image: {error}");
                }
            } else if let Some(temporary) = temporary {
                let _ = fs::remove_file(&temporary);
                clear_pending_save_marker(&pending_root, &temporary);
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.pin_operation_failed(&format!("保存贴图失败：无法启动保存工作线程：{error}"));
                return;
            }
        };
        self.pin_ui.pending_save = Some(PendingPinSave {
            receiver,
            job,
            ownership,
            destination,
        });
    }

    pub(in crate::app) fn on_pin_save_ready(&mut self) {
        let Some(saving) = self.pin_ui.pending_save.take() else {
            return;
        };
        let result = match saving.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.pin_ui.pending_save = Some(saving);
                return;
            }
            Err(TryRecvError::Disconnected) => Err(SaveFailure::new(
                "保存任务提前终止",
                "pin save worker disconnected before sending a result",
            )),
        };
        self.pin_ui.pending_save = None;
        let PendingPinSave {
            receiver: _,
            job: _,
            ownership: _,
            destination,
        } = saving;
        match result {
            Ok(temporary) => {
                if let Err(error) = fs::rename(&temporary, &destination) {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                    let summary = io_error_summary(&error);
                    self.pin_operation_failed(&format!("保存贴图失败：{summary}"));
                    return;
                }
                clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                self.last_save_dir = destination.parent().map(Path::to_path_buf);
                let file_name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.set_status(&format!("已保存贴图{file_name}。"));
                log::info!("pin image saved");
            }
            Err(failure) => {
                self.pin_operation_failed(&format!("保存贴图失败：{}", failure.summary));
            }
        }
    }

    pub(in crate::app) fn pin_operation_failed(&mut self, message: &str) {
        self.queue_alert("Dimple 贴图", message);
    }

    /// Replaces a pin's source with the edited canvas at the edit canvas origin
    /// and 100% zoom. The visibility/opacity of the pin is preserved.
    pub(in crate::app) fn commit_pin_edit_image(
        &mut self,
        pin_id: u64,
        image: Bitmap,
    ) -> Result<(), String> {
        let Some(index) = self.pin_ui.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("原贴图已不存在".to_owned());
        };
        // The committed image replaces the source and resets the zoom, so a
        // frame still rendering for the old source must not be applied.
        self.cancel_pending_pin_zoom(pin_id);
        let Some(capture) = self.capture.as_ref() else {
            return Err("编辑画布不可用".to_owned());
        };
        let Some(slot) = capture.slots.first() else {
            return Err("编辑画布不可用".to_owned());
        };
        let position = PointI::new(slot.bounds.left, slot.bounds.top);
        let dpi = slot.dpi.max(96);
        let source = Arc::new(image);
        let display_size = SizeU::new(source.width(), source.height());
        let (_, _) = pin_display_dimensions(&source, PIN_DEFAULT_ZOOM)?;
        let padding = pin_shadow_padding(dpi);
        let (frame, padding) =
            pin::render_pin_frame(source.as_ref(), padding).map_err(|error| error.to_string())?;
        let frame_pos = PointI::new(
            position.x.saturating_sub(padding),
            position.y.saturating_sub(padding),
        );
        let handle = self.pin_ui.pins[index].handle;
        let opacity = self.pin_ui.pins[index].opacity_percent;
        let result = {
            let pin = &mut self.pin_ui.pins[index];
            let result = pin.surface.set_frame(&frame).and_then(|()| {
                pin.surface
                    .present(handle, frame_pos, pin_constant_alpha(opacity))
            });
            if result.is_err()
                && let Err(rollback) = rebuild_pin_surface_frame(pin)
            {
                log::warn!("failed to restore pin surface after edit failure: {rollback}");
            }
            result
        };
        result.map_err(|error| error.to_string())?;
        let pin = &mut self.pin_ui.pins[index];
        pin.source = source;
        pin.text = None;
        pin.rich_text = None;
        pin.fingerprint = Some(bitmap_fingerprint(&pin.source));
        pin.zoom_percent = PIN_DEFAULT_ZOOM;
        pin.display_size = display_size;
        pin.position = position;
        pin.dpi = dpi;
        pin.shadow_padding = padding;
        pin.drag = None;
        pin.resize = None;
        handle.show_inactive();
        self.editing_pin_id = None;
        log::info!("pin image updated from edit session (id {pin_id})");
        Ok(())
    }

    /// Writes the edited canvas back into its copy-history image entry,
    /// preserving pinned state and merging an existing identical image.
    pub(in crate::app) fn commit_history_image_edit(
        &mut self,
        state: &HistoryImageEditState,
        image: Bitmap,
    ) -> Result<(), String> {
        let Some(index) = self.history.store.index_of(&state.key) else {
            return Err("原复制历史图片已不存在".to_owned());
        };
        let store_snapshot = self.history.store.clone();
        let selected_snapshot = self.history.selected.clone();
        let png = encode_png(&image).map_err(|error| error.to_string())?;
        if png.len() > HISTORY_TRANSIENT_MAX_BYTES {
            return Err("编辑后的图片过大，超出当前会话临时内存预算。".to_owned());
        }
        let fingerprint = bitmap_fingerprint(&image);
        let new_key = HistoryKey::Image(fingerprint);
        let old_pinned = self
            .history
            .store
            .get(index)
            .is_some_and(CopyHistoryEntry::is_pinned);
        if let Some(other) = self.history.store.index_of(&new_key)
            && other != index
        {
            self.history.store.remove(index);
            let merged_index = if index < other { other - 1 } else { other };
            if old_pinned
                && let Some(entry) = self.history.store.get_mut(merged_index)
                && entry.is_persistable()
            {
                entry.set_pinned(true);
            }
            self.history.selected = Some(new_key.clone());
            self.ensure_history_index_visible(merged_index);
        } else if self
            .history
            .store
            .replace(index, CopyHistoryEntry::image(Arc::new(png), fingerprint))
        {
            self.history.selected = Some(new_key.clone());
            self.ensure_history_index_visible(index);
        } else {
            return Err("保存图片编辑失败".to_owned());
        }
        self.history.pending_image_edit = None;
        self.reset_history_preview_view();
        self.apply_copy_history_retention(now_unix_seconds());
        if self.history.store.index_of(&new_key).is_none() {
            self.history.store = store_snapshot;
            self.history.selected = selected_snapshot;
            self.reset_history_preview_view();
            if self.history.visible {
                self.start_history_preview();
            }
            self.invalidate_history_panel();
            return Err("编辑后的图片过大，超出当前会话临时预算，未保留".to_owned());
        }
        self.persist_copy_history();
        self.editing_history_image = None;
        self.invalidate_history_panel();
        self.invalidate_main();
        log::info!("copy history image edit committed");
        Ok(())
    }

    pub(in crate::app) fn discard_pending_pin_save(&mut self) {
        if let Some(saving) = self.pin_ui.pending_save.take() {
            saving.job.cancel();
            if saving.ownership.abandon() {
                discard_abandoned_save_result(
                    &saving.receiver,
                    &self.context.paths.data_dir,
                    "pin save",
                );
            }
        }
    }
}

pub(in crate::app) fn find_pin_with_source<'a>(
    pins: impl IntoIterator<Item = (u64, &'a Arc<Bitmap>)>,
    source: &Arc<Bitmap>,
) -> Option<u64> {
    pins.into_iter()
        .find(|(_, existing)| Arc::ptr_eq(existing, source) || existing.as_ref() == source.as_ref())
        .map(|(id, _)| id)
}

pub(in crate::app) fn text_pin_limit_error(text: &str) -> Option<String> {
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let chars = normalized.chars().count();
    let display = normalized.trim_end_matches('\n');
    let lines = if display.is_empty() {
        1
    } else {
        display.split('\n').count()
    };
    if chars > MAX_TEXT_PIN_CHARS || lines > MAX_TEXT_PIN_LINES {
        Some(format!(
            "文字过长（{chars} 字符、{lines} 行），文字贴图最多支持 {MAX_TEXT_PIN_CHARS} 个字符或 {MAX_TEXT_PIN_LINES} 行"
        ))
    } else {
        None
    }
}

pub(in crate::app) fn prepare_pin_input(
    input: PinPrepareInput,
    text_dpi: u32,
    cancel: &JobToken,
) -> Result<PreparedClipboardPin, String> {
    if cancel.is_cancelled() {
        return Err("读取已取消".to_owned());
    }
    match input {
        PinPrepareInput::Clipboard(ClipboardContent::Image(image)) => {
            let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
            let (image, png) = match image {
                ClipboardImageData::Png(bytes) => {
                    let image = decode_png_scaled(&bytes, 0).map_err(|error| error.to_string())?;
                    (image, Some(bytes))
                }
                ClipboardImageData::Dib(bytes) => {
                    let image = decode_dib(&bytes).map_err(|error| error.to_string())?;
                    match encode_png(&image) {
                        Ok(png) => match decode_png_scaled(&png, 0) {
                            Ok(canonical) => (canonical, Some(png)),
                            Err(error) => {
                                log::warn!(
                                    "could not canonicalize clipboard DIB for history: {error}"
                                );
                                (image, None)
                            }
                        },
                        Err(error) => {
                            log::warn!("could not encode clipboard DIB for history: {error}");
                            (image, None)
                        }
                    }
                }
            };
            if cancel.is_cancelled() {
                return Err("读取已取消".to_owned());
            }
            Ok(PreparedClipboardPin::Image { image, png })
        }
        PinPrepareInput::Clipboard(ClipboardContent::Text(text)) => {
            let rich = text
                .html
                .as_deref()
                .and_then(|html| RichTextDoc::from_html(html, &text.plain))
                .map(Arc::new);
            prepare_text_pin(text.plain, rich, text_dpi)
        }
        PinPrepareInput::History(CopyHistoryEntry::Image { png, .. }) => {
            let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
            let png = png.load()?;
            let image = decode_png_scaled(&png, 0).map_err(|error| error.to_string())?;
            if cancel.is_cancelled() {
                return Err("读取已取消".to_owned());
            }
            Ok(PreparedClipboardPin::Image { image, png: None })
        }
        PinPrepareInput::History(CopyHistoryEntry::Text { text, .. }) => {
            let payload = text.load()?;
            prepare_text_pin(
                payload.text.as_ref().clone(),
                payload.rich.clone(),
                text_dpi,
            )
        }
    }
}

pub(in crate::app) fn prepare_text_pin(
    text: String,
    rich: Option<Arc<RichTextDoc>>,
    text_dpi: u32,
) -> Result<PreparedClipboardPin, String> {
    if let Some(message) = text_pin_limit_error(&text) {
        return Err(message);
    }
    let image = match rich.as_deref() {
        Some(doc) => render_rich_text_pin(doc, text_dpi),
        None => render_text_pin(&text, text_dpi),
    }
    .map_err(|error| error.to_string())?;
    Ok(PreparedClipboardPin::Text { text, rich, image })
}

pub(in crate::app) fn pin_content_key(pin: &PinState) -> Option<HistoryKey> {
    if let Some(text) = pin.text.as_ref() {
        Some(HistoryKey::Text(text_fingerprint(text.as_str())))
    } else {
        pin.fingerprint.map(HistoryKey::Image)
    }
}

pub(in crate::app) fn pin_shadow_padding(dpi: u32) -> i32 {
    scale_dip(PIN_SHADOW_PADDING_DIP, dpi).max(2)
}

/// Computes displayed physical pixel dimensions for a pin at `zoom_percent`,
/// rejecting sizes above the safety limits before allocating bitmaps.
/// Maps a pin opacity percentage to the layered window's constant alpha.
pub(in crate::app) fn pin_constant_alpha(opacity_percent: i32) -> u8 {
    let percent = opacity_percent
        .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
        .max(0) as u32;
    ((percent * 255 + 50) / 100).min(255) as u8
}

/// Position of a pin after zooming so the image point under `cursor` stays
/// at the same screen coordinate (interaction spec 5). Pure math: no work-area
/// clamp, because the on-screen cursor already anchors the pin visibly.
pub(in crate::app) fn anchored_zoom_position(
    position: PointI,
    cursor: PointI,
    current_zoom: i32,
    zoom: i32,
) -> PointI {
    let rel_x = i64::from(cursor.x - position.x);
    let rel_y = i64::from(cursor.y - position.y);
    // Multiply before dividing: a precomputed integer ratio would truncate
    // zoom-out (e.g. 50/100 == 0) and drop the anchor.
    let current = i64::from(current_zoom.max(1));
    let x = i64::from(cursor.x) - rel_x * i64::from(zoom) / current;
    let y = i64::from(cursor.y) - rel_y * i64::from(zoom) / current;
    PointI::new(
        i32::try_from(x).unwrap_or(position.x),
        i32::try_from(y).unwrap_or(position.y),
    )
}

/// Applies a drag that happened while a zoom frame was rendering: the target
/// position is shifted by how far the pin moved since the request.
pub(in crate::app) fn pin_zoom_position_with_drift(
    target: PointI,
    base_position: PointI,
    current_position: PointI,
) -> PointI {
    PointI::new(
        target
            .x
            .saturating_add(current_position.x.saturating_sub(base_position.x)),
        target
            .y
            .saturating_add(current_position.y.saturating_sub(base_position.y)),
    )
}

/// One wheel notch changes a bounded pin value by `step`, never leaving the
/// `[min, max]` range (interaction spec 5).
pub(in crate::app) fn stepped_pin_value(
    current: i32,
    steps: i32,
    step: i32,
    min: i32,
    max: i32,
) -> i32 {
    current
        .saturating_add(steps.saturating_mul(step))
        .clamp(min, max)
}

pub(in crate::app) fn pin_display_dimensions(
    source: &Bitmap,
    zoom_percent: i32,
) -> Result<(u32, u32), String> {
    let zoom = i64::from(zoom_percent.clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX));
    // Shrunk pins keep a visible floor; at 100% the mapping stays 1:1.
    let floor = if zoom < 100 { 8 } else { 1 };
    let width = ((i64::from(source.width()) * zoom + 50) / 100).max(floor);
    let height = ((i64::from(source.height()) * zoom + 50) / 100).max(floor);
    if width > i64::from(PIN_MAX_DIMENSION)
        || height > i64::from(PIN_MAX_DIMENSION)
        || width.saturating_mul(height) > PIN_MAX_PIXEL_COUNT
    {
        return Err(format!("缩放后尺寸{width}×{height} 超过贴图上限"));
    }
    Ok((width as u32, height as u32))
}

/// Fits an edit canvas into the target monitor without upscaling. When a pin
/// source is larger than the display, only this edit canvas is downscaled; the
/// original pin remains untouched unless the user commits the edit.
pub(in crate::app) fn fit_pin_edit_dimensions(
    width: u32,
    height: u32,
    max_width: u32,
    max_height: u32,
) -> (u32, u32) {
    let max_width = max_width.max(1);
    let max_height = max_height.max(1);
    if width <= max_width && height <= max_height {
        return (width.max(1), height.max(1));
    }
    let scale = (f64::from(max_width) / f64::from(width.max(1)))
        .min(f64::from(max_height) / f64::from(height.max(1)));
    let target_width = ((f64::from(width.max(1)) * scale).round() as u32).clamp(1, max_width);
    let target_height = ((f64::from(height.max(1)) * scale).round() as u32).clamp(1, max_height);
    (target_width, target_height)
}

pub(in crate::app) fn pin_auto_fit_zoom(source: &Bitmap, work_area: RectI) -> i32 {
    let work_width = i64::from(work_area.width().max(1));
    let work_height = i64::from(work_area.height().max(1));
    let source_width = i64::from(source.width().max(1));
    let source_height = i64::from(source.height().max(1));
    if source_width <= work_width && source_height <= work_height {
        return PIN_DEFAULT_ZOOM;
    }
    let fit = ((work_width * 100) / source_width).min((work_height * 100) / source_height);
    fit.clamp(i64::from(PIN_ZOOM_MIN), i64::from(PIN_DEFAULT_ZOOM)) as i32
}

pub(in crate::app) fn pin_hotkey_action(
    phase: Phase,
    gesture_in_progress: bool,
) -> PinHotkeyAction {
    match phase {
        Phase::Idle => PinHotkeyAction::PinClipboard,
        Phase::Editing if !gesture_in_progress => PinHotkeyAction::PinCapture,
        Phase::Selecting if gesture_in_progress => PinHotkeyAction::PinLiveSelection,
        _ => PinHotkeyAction::Ignore,
    }
}

pub(in crate::app) fn pin_image_rect(pin: &PinState) -> RectI {
    RectI::from_xywh(
        pin.position.x,
        pin.position.y,
        i32::try_from(pin.display_size.width).unwrap_or(0),
        i32::try_from(pin.display_size.height).unwrap_or(0),
    )
}

pub(in crate::app) fn pin_resize_band(dpi: u32, rect: RectI) -> i32 {
    let preferred = scale_dip(6, dpi.max(96)).max(2);
    preferred
        .min((rect.width() / 3).max(1))
        .min((rect.height() / 3).max(1))
}

pub(in crate::app) fn hit_test_pin_resize(
    rect: RectI,
    point: PointI,
    band: i32,
) -> Option<SelectionHandle> {
    if band <= 0 || !rect.contains_point(point) {
        return None;
    }
    let left = point.x.saturating_sub(rect.left) < band;
    let right = rect.right.saturating_sub(point.x) <= band;
    let top = point.y.saturating_sub(rect.top) < band;
    let bottom = rect.bottom.saturating_sub(point.y) <= band;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(SelectionHandle::TopLeft),
        (_, true, true, _) => Some(SelectionHandle::TopRight),
        (true, _, _, true) => Some(SelectionHandle::BottomLeft),
        (_, true, _, true) => Some(SelectionHandle::BottomRight),
        (true, _, _, _) => Some(SelectionHandle::Left),
        (_, true, _, _) => Some(SelectionHandle::Right),
        (_, _, true, _) => Some(SelectionHandle::Top),
        (_, _, _, true) => Some(SelectionHandle::Bottom),
        _ => None,
    }
}

pub(in crate::app) fn pin_resize_anchor(rect: RectI, handle: SelectionHandle) -> PointI {
    let center_x = rect.left.saturating_add(rect.width() / 2);
    let center_y = rect.top.saturating_add(rect.height() / 2);
    match handle {
        SelectionHandle::TopLeft => PointI::new(rect.right, rect.bottom),
        SelectionHandle::TopRight => PointI::new(rect.left, rect.bottom),
        SelectionHandle::BottomRight => PointI::new(rect.left, rect.top),
        SelectionHandle::BottomLeft => PointI::new(rect.right, rect.top),
        SelectionHandle::Left => PointI::new(rect.right, center_y),
        SelectionHandle::Right => PointI::new(rect.left, center_y),
        SelectionHandle::Top => PointI::new(center_x, rect.bottom),
        SelectionHandle::Bottom => PointI::new(center_x, rect.top),
    }
}

pub(in crate::app) fn pin_resize_target_zoom(resize: PinResize, cursor: PointI) -> i32 {
    let rect = resize.start_rect;
    let width = f64::from(rect.width().max(1));
    let height = f64::from(rect.height().max(1));
    let horizontal = match resize.handle {
        SelectionHandle::TopLeft => f64::from(rect.right.saturating_sub(cursor.x)) / width,
        SelectionHandle::TopRight | SelectionHandle::BottomRight | SelectionHandle::Right => {
            f64::from(cursor.x.saturating_sub(rect.left)) / width
        }
        SelectionHandle::Top | SelectionHandle::Bottom => 1.0,
        SelectionHandle::BottomLeft | SelectionHandle::Left => {
            f64::from(rect.right.saturating_sub(cursor.x)) / width
        }
    };
    let vertical = match resize.handle {
        SelectionHandle::TopLeft | SelectionHandle::TopRight | SelectionHandle::Top => {
            f64::from(rect.bottom.saturating_sub(cursor.y)) / height
        }
        SelectionHandle::BottomRight | SelectionHandle::BottomLeft | SelectionHandle::Bottom => {
            f64::from(cursor.y.saturating_sub(rect.top)) / height
        }
        SelectionHandle::Left | SelectionHandle::Right => 1.0,
    };
    let corner = matches!(
        resize.handle,
        SelectionHandle::TopLeft
            | SelectionHandle::TopRight
            | SelectionHandle::BottomRight
            | SelectionHandle::BottomLeft
    );
    let ratio = if corner {
        if (horizontal - 1.0).abs() >= (vertical - 1.0).abs() {
            horizontal
        } else {
            vertical
        }
    } else if horizontal != 1.0 {
        horizontal
    } else {
        vertical
    };
    let ratio = ratio.clamp(0.01, 20.0);
    ((f64::from(resize.start_zoom) * ratio).round() as i32).clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX)
}

/// Renders the shadow-composited frame for a pin at its display size, avoiding
/// a full source clone when the display size already matches the source.
fn render_pin_frame_for_source(
    source: &Bitmap,
    width: u32,
    height: u32,
    padding: i32,
) -> Result<(Bitmap, i32), String> {
    if width == source.width() && height == source.height() {
        pin::render_pin_frame(source, padding).map_err(|error| error.to_string())
    } else {
        let scaled = scale_bitmap(source, width, height)
            .map_err(|error| format!("无法缩放贴图：{error}"))?;
        pin::render_pin_frame(&scaled, padding).map_err(|error| error.to_string())
    }
}

/// Rebuilds and presents the pin's current on-screen frame after a failed
/// layered update, keeping the visible window consistent with the committed
/// PinState without retaining a second full-frame copy for every pin.
fn rebuild_pin_surface_frame(pin: &mut PinState) -> Result<(), String> {
    let (frame, padding) = render_pin_frame_for_source(
        pin.source.as_ref(),
        pin.display_size.width,
        pin.display_size.height,
        pin.shadow_padding,
    )?;
    let frame_pos = PointI::new(
        pin.position.x.saturating_sub(padding),
        pin.position.y.saturating_sub(padding),
    );
    pin.surface
        .set_frame(&frame)
        .map_err(|error| error.to_string())?;
    pin.surface
        .present(
            pin.handle,
            frame_pos,
            pin_constant_alpha(pin.opacity_percent),
        )
        .map_err(|error| error.to_string())
}

pub(in crate::app) fn pin_frame_bounds(
    position: PointI,
    display_size: SizeU,
    padding: i32,
) -> RectI {
    let width = i32::try_from(display_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(display_size.height).unwrap_or(i32::MAX);
    RectI::from_xywh(
        position.x.saturating_sub(padding),
        position.y.saturating_sub(padding),
        width.saturating_add(padding.saturating_mul(2)),
        height.saturating_add(padding.saturating_mul(2)),
    )
}

pub(in crate::app) fn clamp_pin_position(
    position: PointI,
    display_size: SizeU,
    work_area: RectI,
) -> PointI {
    let width = i32::try_from(display_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(display_size.height).unwrap_or(i32::MAX);
    let max_x = work_area.right.saturating_sub(width).max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);
    PointI::new(
        position.x.clamp(work_area.left, max_x),
        position.y.clamp(work_area.top, max_y),
    )
}

pub(in crate::app) fn pin_monitor_at(
    point: PointI,
    monitors: &[MonitorInfo],
) -> Option<&MonitorInfo> {
    monitors
        .iter()
        .find(|monitor| {
            monitor.bounds.contains_point(point) || monitor.work_area.contains_point(point)
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
        .or_else(|| monitors.first())
}

pub(in crate::app) fn nearest_pin_work_area(
    position: PointI,
    display_size: SizeU,
    monitors: &[MonitorInfo],
) -> Option<RectI> {
    let width = i64::from(display_size.width);
    let height = i64::from(display_size.height);
    let left = i64::from(position.x);
    let top = i64::from(position.y);
    let right = left + width;
    let bottom = top + height;
    monitors
        .iter()
        .min_by_key(|monitor| {
            let work = monitor.work_area;
            let work_left = i64::from(work.left);
            let work_top = i64::from(work.top);
            let work_right = i64::from(work.right);
            let work_bottom = i64::from(work.bottom);
            let dx = if right <= work_left {
                work_left - right
            } else if left >= work_right {
                left - work_right
            } else {
                0
            };
            let dy = if bottom <= work_top {
                work_top - bottom
            } else if top >= work_bottom {
                top - work_bottom
            } else {
                0
            };
            dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
        })
        .map(|monitor| monitor.work_area)
}
