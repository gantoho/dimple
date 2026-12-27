//! Copy history slice: history store, overlay panel, previews, thumbnails and actions.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, mpsc};

use dimple_core::{Bitmap, PointI, RectI, RichTextDoc};
use dimple_render::{
    decode_dib, decode_png_scaled, encode_png, gaussian_blur_downsampled, render_rich_text_pin,
};
use dimple_win::app_ui::{
    CompactClipboardSurface, HISTORY_PREVIEW_ZOOM_STEP, HISTORY_THUMBNAIL_AREA_HEIGHT_DIP,
    HOME_RECENT_COUNT, HistoryAction, HistoryPanelRow, HistoryPanelSurface, HistoryPreviewContent,
    RecentCopyKind, RecentCopyView, clamp_history_preview_pan, clamp_history_preview_zoom,
    compact_clipboard_bounds_for, compact_clipboard_bounds_near, compact_clipboard_layout,
    history_edit_background, history_edit_layout, history_edit_text_color, history_panel_layout,
    history_preview_fit_rect, history_preview_viewport, history_scrollbar_geometry,
    render_compact_clipboard, render_history_panel,
};
use dimple_win::capture_gdi::capture_monitor;
use dimple_win::clipboard::{self, ClipboardContent, ClipboardImageData, PublishError};
use dimple_win::history_menu::HistoryMenuChoice;
use dimple_win::layered::update_layered_window;
use dimple_win::monitor::enumerate_monitors;
use dimple_win::os::{ComApartment, cursor_position, settle_desktop_composition};
use dimple_win::text_input;
use dimple_win::theme::Theme;
use dimple_win::window::{
    KeyModifiers, Window, WindowEvent, WindowEventKind, foreground_input_anchor,
    foreground_paste_target, send_paste_shortcut,
};
use dimple_win::window_elements::focused_input_anchor;

use crate::app::{
    App, Effect, MSG_CLIPBOARD_HISTORY_READY, MSG_HISTORY_ANCHOR_READY, MSG_HISTORY_BACKDROP_READY,
    MSG_HISTORY_COPY_READY, MSG_HISTORY_PREVIEW_READY, MSG_HISTORY_THUMBNAIL_READY, Phase,
    ScrollbarDrag, VK_C, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RETURN, VK_UP,
    scale_dip,
};
use crate::jobs;
use crate::jobs::JobHandle;

use super::pin::{PinPrepareInput, PinRequestSource};

const VK_0: u32 = 0x30;
const VK_F2: u32 = 0x71;
const VK_NUMPAD0: u32 = 0x60;
const VK_ADD: u32 = 0x6B;
const VK_SUBTRACT: u32 = 0x6D;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_MINUS: u32 = 0xBD;

pub(in crate::app) const HISTORY_OVERLAY_BLUR_SIGMA_DIP: f32 = 16.0;

pub(in crate::app) const HISTORY_OVERLAY_BLUR_MAX_DIMENSION: u32 = 512;

pub(in crate::app) const HISTORY_THUMBNAIL_MAX_DIMENSION: u32 = 1024;

/// Preview images decode at source resolution up to this side (ADR-0049).
pub(in crate::app) const HISTORY_PREVIEW_MAX_DECODE_DIMENSION: u32 = 4096;

/// Compressed copy/pin history budget (ADR-0031): newest entries win and old
/// ones are evicted, keeping idle retention bounded without decoded bitmaps.
pub(in crate::app) const COPY_HISTORY_MAX_ENTRIES: usize = 16;

pub(in crate::app) const COPY_HISTORY_MAX_BYTES: usize = 12 * 1024 * 1024;

/// Maximum characters rendered in the history panel's text preview.
pub(in crate::app) const HISTORY_PREVIEW_TEXT_MAX_CHARS: usize = 4000;

/// Maximum characters kept in one list-row summary before drawing.
pub(in crate::app) const HISTORY_ROW_SUMMARY_MAX_CHARS: usize = 120;

/// Content identity used by the copy history to deduplicate entries and skip
/// images that are currently pinned (ADR-0031).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct ImageFingerprint {
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) first: u64,
    pub(in crate::app) second: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) enum HistoryKey {
    Image(ImageFingerprint),
    Text(String),
}

/// One re-pinnable clipboard payload. Images stay PNG-compressed while idle;
/// they are decoded on a CPU worker only when re-pinned.
#[derive(Clone)]
pub(in crate::app) enum CopyHistoryEntry {
    Image {
        png: Arc<Vec<u8>>,
        fingerprint: ImageFingerprint,
    },
    Text {
        text: Arc<String>,
        /// Optional rich styling parsed from CF_HTML so previews, pins and
        /// clipboard round-trips keep syntax highlighting (ADR-0056).
        rich: Option<Arc<RichTextDoc>>,
    },
}

#[derive(Default)]
pub(in crate::app) struct CopyHistory {
    pub(in crate::app) entries: VecDeque<CopyHistoryEntry>,
    pub(in crate::app) bytes: usize,
}

pub(in crate::app) enum HistoryPreviewStatus {
    Loading,
    Ready(Bitmap),
    Failed,
}

/// Decoded image preview for the currently selected history entry. Dropped
/// whenever the panel hides or selection changes (ADR-0033).
pub(in crate::app) struct HistoryPreviewState {
    pub(in crate::app) key: HistoryKey,
    pub(in crate::app) status: HistoryPreviewStatus,
}

pub(in crate::app) struct PendingHistoryPreview {
    pub(in crate::app) receiver: Receiver<Result<Bitmap, String>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) key: HistoryKey,
}

pub(in crate::app) struct HistoryBackdrop {
    pub(in crate::app) bitmap: Bitmap,
    pub(in crate::app) bounds: RectI,
}

pub(in crate::app) struct PendingHistoryBackdrop {
    pub(in crate::app) receiver: Receiver<Result<HistoryBackdrop, String>>,
    pub(in crate::app) job: JobHandle,
}

/// In-flight UIA query used to locate the focused input field before opening
/// the compact clipboard (ADR-0061).
pub(in crate::app) struct PendingHistoryAnchor {
    pub(in crate::app) receiver: Receiver<Option<RectI>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) fallback: Option<RectI>,
}

/// Active native EDIT popup re-editing one text history entry.
pub(in crate::app) struct HistoryEditState {
    pub(in crate::app) key: HistoryKey,
    pub(in crate::app) input: text_input::TextInput,
}

pub(in crate::app) enum HistoryThumbnailStatus {
    Loading,
    Ready(Bitmap),
    Failed,
}

pub(in crate::app) struct HistoryThumbnailEntry {
    pub(in crate::app) key: ImageFingerprint,
    pub(in crate::app) status: HistoryThumbnailStatus,
}

pub(in crate::app) struct PendingHistoryThumbnail {
    pub(in crate::app) receiver: Receiver<Result<Bitmap, String>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) key: ImageFingerprint,
}

type ClipboardImageRecord = (Arc<Vec<u8>>, ImageFingerprint);

/// In-flight normalization of an externally copied clipboard image into the
/// PNG representation stored by copy history (ADR-0056).
pub(in crate::app) struct PendingClipboardImage {
    pub(in crate::app) receiver: Receiver<Result<ClipboardImageRecord, String>>,
    pub(in crate::app) job: JobHandle,
}

/// In-flight copy of one history image back to the clipboard (ADR-0049).
pub(in crate::app) struct PendingHistoryCopy {
    pub(in crate::app) receiver: Receiver<Result<Vec<u8>, String>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) key: HistoryKey,
    pub(in crate::app) sequence: u32,
    pub(in crate::app) png: Arc<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct HistoryPreviewDrag {
    pub(in crate::app) origin: PointI,
    pub(in crate::app) pan: PointI,
}

impl CopyHistoryEntry {
    pub(in crate::app) fn text(text: String, rich: Option<Arc<RichTextDoc>>) -> Self {
        Self::Text {
            text: Arc::new(text),
            rich,
        }
    }

    pub(in crate::app) fn key(&self) -> HistoryKey {
        match self {
            Self::Image { fingerprint, .. } => HistoryKey::Image(*fingerprint),
            Self::Text { text, .. } => HistoryKey::Text(text.as_ref().clone()),
        }
    }

    pub(in crate::app) fn matches_key(&self, key: &HistoryKey) -> bool {
        match (self, key) {
            (Self::Image { fingerprint, .. }, HistoryKey::Image(other)) => fingerprint == other,
            (Self::Text { text, .. }, HistoryKey::Text(other)) => text.as_str() == other,
            _ => false,
        }
    }

    pub(in crate::app) fn stored_bytes(&self) -> usize {
        match self {
            Self::Image { png, .. } => png.len(),
            Self::Text { text, rich } => {
                let rich_bytes = rich.as_ref().map_or(0, |doc| {
                    doc.html_fragment.as_ref().map_or(0, String::len)
                        + doc.spans.iter().map(|span| span.text.len()).sum::<usize>()
                });
                text.len().saturating_add(rich_bytes)
            }
        }
    }
}

impl CopyHistory {
    pub(in crate::app) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(in crate::app) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::app) fn get(&self, index: usize) -> Option<&CopyHistoryEntry> {
        self.entries.get(index)
    }

    pub(in crate::app) fn key_at(&self, index: usize) -> Option<HistoryKey> {
        self.entries.get(index).map(CopyHistoryEntry::key)
    }

    pub(in crate::app) fn index_of(&self, key: &HistoryKey) -> Option<usize> {
        self.entries.iter().position(|entry| entry.matches_key(key))
    }

    pub(in crate::app) fn remove(&mut self, index: usize) -> Option<CopyHistoryEntry> {
        let entry = self.entries.remove(index)?;
        self.bytes = self.bytes.saturating_sub(entry.stored_bytes());
        Some(entry)
    }

    /// Replaces the text entry at `index` in place while keeping the history
    /// byte budget. Returns false when the replacement would exceed the budget.
    pub(in crate::app) fn replace(&mut self, index: usize, entry: CopyHistoryEntry) -> bool {
        let Some(existing) = self.entries.get(index) else {
            return false;
        };
        let old_bytes = existing.stored_bytes();
        let new_bytes = entry.stored_bytes();
        if new_bytes == 0
            || self
                .bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes)
                > COPY_HISTORY_MAX_BYTES
        {
            return false;
        }
        self.bytes = self
            .bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        self.entries[index] = entry;
        true
    }

    pub(in crate::app) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    pub(in crate::app) fn record(&mut self, entry: CopyHistoryEntry) {
        let added = entry.stored_bytes();
        if added == 0 || added > COPY_HISTORY_MAX_BYTES {
            return;
        }
        let key = entry.key();
        if let Some(index) = self
            .entries
            .iter()
            .position(|existing| existing.matches_key(&key))
            && let Some(removed) = self.entries.remove(index)
        {
            self.bytes = self.bytes.saturating_sub(removed.stored_bytes());
        }
        self.bytes = self.bytes.saturating_add(added);
        self.entries.push_front(entry);
        while self.entries.len() > COPY_HISTORY_MAX_ENTRIES || self.bytes > COPY_HISTORY_MAX_BYTES {
            let Some(removed) = self.entries.pop_back() else {
                self.bytes = 0;
                break;
            };
            self.bytes = self.bytes.saturating_sub(removed.stored_bytes());
        }
    }

    pub(in crate::app) fn next_unpinned(
        &self,
        tried: &[HistoryKey],
        is_pinned: impl Fn(&CopyHistoryEntry) -> bool,
    ) -> Option<&CopyHistoryEntry> {
        self.entries
            .iter()
            .find(|entry| !tried.iter().any(|key| entry.matches_key(key)) && !is_pinned(entry))
    }

    pub(in crate::app) fn has_entry_other_than(&self, key: &HistoryKey) -> bool {
        self.entries.iter().any(|entry| !entry.matches_key(key))
    }
}

/// Stable 128-bit content fingerprint over dimensions and BGRA bytes. It only
/// scopes copy-history deduplication and skipping; pin duplicate checks still
/// compare the full bitmap.
pub(in crate::app) fn bitmap_fingerprint(image: &Bitmap) -> ImageFingerprint {
    let mut first =
        0xcbf2_9ce4_8422_2325u64 ^ ((u64::from(image.width()) << 32) | u64::from(image.height()));
    let mut second = 0x8422_2325_cbf2_9ce4u64 ^ first.rotate_left(29);
    let data = image.data();
    let (chunks, remainder) = data.as_chunks::<8>();
    for chunk in chunks {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        let word = u64::from_le_bytes(bytes);
        first = (first ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        second =
            (second.rotate_left(13) ^ word.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_add(first);
    }
    let mut tail = 0u64;
    for (index, byte) in remainder.iter().enumerate() {
        tail |= u64::from(*byte) << (index * 8);
    }
    first = (first ^ tail).wrapping_mul(0x0000_0100_0000_01b3);
    second =
        (second.rotate_left(17) ^ tail.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_add(first);
    ImageFingerprint {
        width: image.width(),
        height: image.height(),
        first,
        second,
    }
}

/// Upscales the blurred backdrop once on the worker so every panel repaint can
/// sample it 1:1 instead of running bilinear interpolation per pixel (ADR-0057).
fn upscale_blurred_backdrop(source: &Bitmap, width: u32, height: u32) -> Result<Bitmap, String> {
    if source.is_empty() || width == 0 || height == 0 {
        return Err("背景快照尺寸无效".to_owned());
    }
    if source.width() == width && source.height() == height {
        return Ok(source.clone());
    }
    let source_width = source.width() as usize;
    let source_height = source.height() as usize;
    let pixels = source.data();
    let mut output = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let source_y = ((y as f32 + 0.5) * source_height as f32 / height as f32 - 0.5)
            .clamp(0.0, (source_height - 1) as f32);
        let y0 = source_y.floor() as usize;
        let y1 = (y0 + 1).min(source_height - 1);
        let wy = source_y - y0 as f32;
        for x in 0..width as usize {
            let source_x = ((x as f32 + 0.5) * source_width as f32 / width as f32 - 0.5)
                .clamp(0.0, (source_width - 1) as f32);
            let x0 = source_x.floor() as usize;
            let x1 = (x0 + 1).min(source_width - 1);
            let wx = source_x - x0 as f32;
            let top_left = (y0 * source_width + x0) * 4;
            let top_right = (y0 * source_width + x1) * 4;
            let bottom_left = (y1 * source_width + x0) * 4;
            let bottom_right = (y1 * source_width + x1) * 4;
            let out_index = (y * width as usize + x) * 4;
            for channel in 0..3 {
                let top = f32::from(pixels[top_left + channel]) * (1.0 - wx)
                    + f32::from(pixels[top_right + channel]) * wx;
                let bottom = f32::from(pixels[bottom_left + channel]) * (1.0 - wx)
                    + f32::from(pixels[bottom_right + channel]) * wx;
                output[out_index + channel] =
                    (top * (1.0 - wy) + bottom * wy).round().clamp(0.0, 255.0) as u8;
            }
            output[out_index + 3] = 255;
        }
    }
    Bitmap::from_bgra8(width, height, output).map_err(|_| "背景快照位图无效".to_owned())
}

impl App {
    /// Type-only summaries of the newest in-memory copy-history entries shown
    /// on the home page (ADR-0067). Text content is never copied into the
    /// view; only the character count and image dimensions are exposed.
    pub(in crate::app) fn home_recent_views(&self, limit: usize) -> Vec<RecentCopyView> {
        self.history
            .store
            .entries
            .iter()
            .take(limit.min(HOME_RECENT_COUNT))
            .map(|entry| match entry {
                CopyHistoryEntry::Image { fingerprint, .. } => RecentCopyView {
                    kind: RecentCopyKind::Image,
                    title: format!("图片 · {} × {}", fingerprint.width, fingerprint.height),
                },
                CopyHistoryEntry::Text { text, .. } => RecentCopyView {
                    kind: RecentCopyKind::Text,
                    title: format!("文字 · {} 字", text.chars().count()),
                },
            })
            .collect()
    }

    /// Opens the existing history panel with the clicked recent entry
    /// selected, so the pointer shortcut lands on the requested item even in
    /// the one-row compact clipboard panel.
    pub(in crate::app) fn open_history_entry(&mut self, index: usize) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        let Some(key) = self.history.store.key_at(index) else {
            return;
        };
        self.history.selected = Some(key);
        self.history.scroll = index;
        self.open_history_panel();
    }

    pub(in crate::app) fn open_history_panel(&mut self) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        let Some(handle) = self.history.handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        if !self.history.visible && self.history.pending_anchor.is_some() {
            return;
        }
        self.cancel_recording_if_active();
        let compact = self.context.config.clipboard_only_mode;
        self.history.compact = compact;
        if !self.history.visible {
            if compact {
                self.history.paste_target = foreground_paste_target();
                let win32_anchor = self.history.paste_target.and_then(foreground_input_anchor);
                let needs_uia = self.history.paste_target.is_some()
                    && win32_anchor.is_none_or(|anchor| !anchor.from_input);
                if needs_uia {
                    self.history.input_anchor = None;
                    self.start_history_anchor_query(win32_anchor.map(|anchor| anchor.rect));
                    return;
                }
                self.history.input_anchor = win32_anchor
                    .map(|anchor| anchor.rect)
                    .or_else(cursor_anchor);
            } else {
                self.history.paste_target = None;
                self.history.input_anchor = None;
            }
        }
        self.present_history_panel();
    }

    /// Shows the history panel using the already resolved compact anchor (or
    /// starts the full-screen backdrop preparation).
    fn present_history_panel(&mut self) {
        let Some(handle) = self.history.handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        let compact = self.history.compact;
        let bounds = self.history_bounds();
        if self.history.visible {
            self.history.backdrop_pressed = false;
            let _ = handle.move_to(bounds);
            if !self.history.compact {
                if self
                    .history
                    .backdrop
                    .as_ref()
                    .is_some_and(|backdrop| backdrop.bounds != bounds)
                {
                    self.history.backdrop = None;
                }
            } else {
                self.cancel_history_backdrop();
                self.cancel_history_preview();
            }
            let _ = handle.activate();
            let _ = handle.focus();
            self.invalidate_history_panel();
            return;
        }
        if compact {
            self.cancel_history_backdrop();
            if self.shell.main_visible {
                self.hide_main();
            }
            let _ = handle.move_to(bounds);
            self.history.hovered = None;
            self.history.pressed = None;
            self.history.backdrop_pressed = false;
            self.history.clear_confirm = false;
            self.history.close_after_copy = false;
            self.history.status.clear();
            self.show_history_panel_after_backdrop(bounds);
            return;
        }
        if self.history.pending_backdrop.is_some() {
            return;
        }
        if self.shell.main_visible {
            self.hide_main();
        }
        let _ = handle.move_to(bounds);
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.history.clear_confirm = false;
        self.history.close_after_copy = false;
        self.history.status.clear();
        self.start_history_backdrop(bounds);
    }

    fn start_history_anchor_query(&mut self, fallback: Option<RectI>) {
        let Some(target) = self.history.paste_target else {
            self.history.input_anchor = fallback.or_else(cursor_anchor);
            self.present_history_panel();
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            self.history.input_anchor = fallback.or_else(cursor_anchor);
            self.present_history_panel();
            return;
        };
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let raw = target.raw_handle();
        let job = match jobs::spawn_uia(move |token| {
            let result = if token.is_cancelled() {
                None
            } else {
                match focused_input_anchor(raw) {
                    Ok(anchor) => anchor,
                    Err(error) => {
                        log::warn!("focused input anchor query failed: {error}");
                        None
                    }
                }
            };
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_HISTORY_ANCHOR_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after focused input anchor query: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start history anchor worker: {error}");
                self.history.input_anchor = fallback.or_else(cursor_anchor);
                self.present_history_panel();
                return;
            }
        };
        self.history.pending_anchor = Some(PendingHistoryAnchor {
            receiver,
            job,
            fallback,
        });
    }

    pub(in crate::app) fn on_history_anchor_ready(&mut self) {
        let Some(pending) = self.history.pending_anchor.as_ref() else {
            return;
        };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        let pending = self
            .history
            .pending_anchor
            .take()
            .expect("pending anchor checked above");
        if self.exiting || self.phase != Phase::Idle {
            self.history.paste_target = None;
            self.history.input_anchor = None;
            return;
        }
        if self.history.visible {
            return;
        }
        self.history.input_anchor = result.or(pending.fallback).or_else(cursor_anchor);
        self.present_history_panel();
    }

    pub(in crate::app) fn cancel_history_anchor_query(&mut self) {
        if let Some(pending) = self.history.pending_anchor.take() {
            pending.job.cancel();
        }
    }

    pub(in crate::app) fn history_bounds(&self) -> RectI {
        if self.history.compact {
            let handle_dpi = self
                .history
                .handle
                .map(|handle| handle.dpi())
                .unwrap_or(96)
                .max(96);
            let anchor = self.history.input_anchor;
            let (work_area, dpi) = match enumerate_monitors() {
                Ok(monitors) => {
                    let chosen = anchor
                        .and_then(|anchor| {
                            let center = PointI::new(
                                anchor.left.saturating_add(anchor.width() / 2),
                                anchor.top.saturating_add(anchor.height() / 2),
                            );
                            monitors
                                .iter()
                                .find(|monitor| monitor.bounds.contains_point(center))
                                .or_else(|| {
                                    monitors
                                        .iter()
                                        .find(|monitor| monitor.bounds.intersect(&anchor).is_some())
                                })
                        })
                        .or_else(|| monitors.iter().find(|monitor| monitor.is_primary));
                    match chosen {
                        Some(monitor) => (monitor.work_area, monitor.dpi.max(96)),
                        None => (history_panel_bounds(), handle_dpi),
                    }
                }
                Err(_) => (history_panel_bounds(), handle_dpi),
            };
            return match anchor {
                Some(anchor) => {
                    compact_clipboard_bounds_near(work_area, dpi, self.history.store.len(), anchor)
                }
                None => compact_clipboard_bounds_for(work_area, dpi, self.history.store.len()),
            };
        }
        history_panel_bounds()
    }

    pub(in crate::app) fn start_history_backdrop(&mut self, bounds: RectI) {
        self.cancel_history_backdrop();
        let Some(main_handle) = self.shell.main_handle else {
            self.show_history_panel_after_backdrop(bounds);
            return;
        };
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<HistoryBackdrop, String> {
                // Let hidden Dimple windows leave the desktop before capturing.
                settle_desktop_composition();
                if cancel.is_cancelled() {
                    return Err("背景快照准备已取消".to_owned());
                }
                let monitors = enumerate_monitors().map_err(|error| error.to_string())?;
                let monitor = monitors
                    .into_iter()
                    .find(|monitor| monitor.is_primary)
                    .ok_or_else(|| "未找到主显示器".to_owned())?;
                if monitor.bounds != bounds {
                    return Err("主显示器范围已变化".to_owned());
                }
                let frame = capture_monitor(&monitor)
                    .map_err(|error| format!("{}: {error}", monitor.device_name))?;
                if cancel.is_cancelled() {
                    return Err("背景快照准备已取消".to_owned());
                }
                let sigma = HISTORY_OVERLAY_BLUR_SIGMA_DIP * monitor.dpi.max(96) as f32 / 96.0;
                let blurred =
                    gaussian_blur_downsampled(&frame, sigma, HISTORY_OVERLAY_BLUR_MAX_DIMENSION)
                        .map_err(|error| error.to_string())?;
                if cancel.is_cancelled() {
                    return Err("背景快照准备已取消".to_owned());
                }
                let width = u32::try_from(bounds.width().max(1))
                    .map_err(|_| "背景快照宽度无效".to_owned())?;
                let height = u32::try_from(bounds.height().max(1))
                    .map_err(|_| "背景快照高度无效".to_owned())?;
                let bitmap = upscale_blurred_backdrop(&blurred, width, height)?;
                Ok(HistoryBackdrop { bitmap, bounds })
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_HISTORY_BACKDROP_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after history backdrop capture: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start history backdrop worker: {error}");
                self.history.backdrop = None;
                self.show_history_panel_after_backdrop(bounds);
                return;
            }
        };
        self.history.pending_backdrop = Some(PendingHistoryBackdrop { receiver, job });
    }

    pub(in crate::app) fn on_history_backdrop_ready(&mut self) {
        let Some(pending) = self.history.pending_backdrop.as_ref() else {
            return;
        };
        let result = match pending.receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.history.pending_backdrop.take();
                Err("背景快照工作线程提前结束".to_owned())
            }
            Ok(result) => {
                self.history.pending_backdrop.take();
                result
            }
        };
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        let bounds = history_panel_bounds();
        self.history.backdrop = match result {
            Ok(backdrop) if backdrop.bounds == bounds => Some(backdrop),
            Ok(_) => {
                log::warn!("discarded history backdrop for stale monitor bounds");
                None
            }
            Err(error) => {
                log::warn!("failed to prepare history backdrop: {error}");
                None
            }
        };
        self.show_history_panel_after_backdrop(bounds);
    }

    pub(in crate::app) fn show_history_panel_after_backdrop(&mut self, bounds: RectI) {
        let Some(handle) = self.history.handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        let _ = handle.move_to(bounds);
        self.history.visible = true;
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.history.clear_confirm = false;
        self.history.close_after_copy = false;
        self.history.status.clear();
        self.reset_history_preview_view();
        self.reconcile_history_selection();
        self.clamp_history_scroll();
        self.start_history_preview();
        self.sync_history_thumbnails();
        handle.show_restored();
        if !handle.activate()
            && let Some(host) = self.shell.tray_menu_host.as_ref().map(Window::handle)
        {
            let _ = host.activate();
            let _ = handle.activate();
        }
        let _ = handle.focus();
        // Single scheduled paint per open instead of a direct render plus an
        // immediate invalidate (ADR-0057 performance).
        self.invalidate_history_panel();
        log::info!(
            "copy history panel opened ({})",
            if self.history.compact {
                "compact"
            } else {
                "overlay"
            }
        );
    }

    pub(in crate::app) fn cancel_history_backdrop(&mut self) {
        if let Some(pending) = self.history.pending_backdrop.take() {
            pending.job.cancel();
        }
        self.history.backdrop = None;
    }

    pub(in crate::app) fn drop_history_edit(&mut self) {
        if let Some(state) = self.history.edit.take()
            && let Err(error) = state.input.destroy()
        {
            log::warn!("failed to release history text editor: {error}");
        }
    }

    pub(in crate::app) fn restore_history_focus(&self) {
        if let Some(handle) = self.history.handle
            && self.history.visible
        {
            let _ = handle.activate();
            let _ = handle.focus();
        }
    }

    pub(in crate::app) fn cancel_history_edit(&mut self, restore_focus: bool) {
        self.drop_history_edit();
        if restore_focus {
            self.restore_history_focus();
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn start_history_edit(&mut self) {
        if self.exiting
            || !self.history.visible
            || self.history.edit.is_some()
            || self.history_choice_pending()
        {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(CopyHistoryEntry::Text { text, .. }) = self.history.store.get(index).cloned()
        else {
            return;
        };
        let Some(handle) = self.history.handle else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let Ok(size) = handle.client_size() else {
            return;
        };
        let dpi = handle.dpi().max(96);
        let bounds = self.history_bounds();
        let edit = history_edit_layout(size.width, size.height, dpi, self.history.compact);
        let input_bounds = RectI::new(
            bounds.left + edit.input.left,
            bounds.top + edit.input.top,
            bounds.left + edit.input.right,
            bounds.top + edit.input.bottom,
        );
        let theme = if self.history.compact {
            self.shell.theme
        } else {
            Theme::Dark
        };
        let font_px = scale_dip(15, dpi).max(10);
        let input = match text_input::TextInput::create_box(
            handle,
            input_bounds,
            font_px,
            history_edit_text_color(theme),
            history_edit_background(theme),
            main_handle,
            self.message_token,
        ) {
            Ok(input) => input,
            Err(error) => {
                log::warn!("failed to open history text editor: {error}");
                self.history.status = format!("无法打开文字编辑：{error}");
                self.invalidate_history_panel();
                return;
            }
        };
        if let Err(error) = input.set_text(&text) {
            log::warn!("failed to pre-fill history text editor: {error}");
            let _ = input.destroy();
            self.history.status = "无法载入待编辑文字。".to_owned();
            self.invalidate_history_panel();
            return;
        }
        self.history.edit = Some(HistoryEditState {
            key: HistoryKey::Text(text.as_ref().clone()),
            input,
        });
        if let Some(state) = self.history.edit.as_ref() {
            state.input.focus();
        }
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.clear_confirm = false;
        self.history.status.clear();
        self.invalidate_history_panel();
        log::info!("history text edit started");
    }

    pub(in crate::app) fn commit_history_edit(&mut self) {
        let Some(state) = self.history.edit.as_ref() else {
            return;
        };
        let new_text = state.input.text();
        if new_text.trim().is_empty() {
            self.drop_history_edit();
            self.history.status = "文字不能为空，已取消编辑。".to_owned();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        }
        let key = state.key.clone();
        let Some(index) = self.history.store.index_of(&key) else {
            self.drop_history_edit();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        };
        let Some(CopyHistoryEntry::Text { text, .. }) = self.history.store.get(index).cloned()
        else {
            self.drop_history_edit();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        };
        if new_text == text.as_str() {
            self.drop_history_edit();
            self.history.status = "文字未修改。".to_owned();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        }
        let new_key = HistoryKey::Text(new_text.clone());
        let new_entry = CopyHistoryEntry::Text {
            text: Arc::new(new_text),
            rich: None,
        };
        let old_bytes = self
            .history
            .store
            .get(index)
            .map_or(0, |entry| entry.stored_bytes());
        let new_bytes = new_entry.stored_bytes();
        let remaining = self.history.store.bytes.saturating_sub(old_bytes);
        if new_bytes == 0 || remaining.saturating_add(new_bytes) > COPY_HISTORY_MAX_BYTES {
            self.queue_alert(
                "Dimple 复制历史",
                "编辑后的文字过大，无法保存；请缩短内容后重试。",
            );
            return;
        }
        self.drop_history_edit();
        if let Some(other) = self.history.store.index_of(&new_key)
            && other != index
        {
            self.history.store.remove(index);
            let merged_index = if index < other { other - 1 } else { other };
            self.history.selected = Some(new_key);
            self.reset_history_preview_view();
            self.ensure_history_index_visible(merged_index);
            self.start_history_preview();
            self.history.status = "已合并相同文字记录。".to_owned();
        } else if self.history.store.replace(index, new_entry) {
            self.history.selected = Some(new_key);
            self.reset_history_preview_view();
            self.start_history_preview();
            self.ensure_history_index_visible(index);
            self.history.status = "已保存文字编辑。".to_owned();
        } else {
            self.history.status = "保存文字编辑失败。".to_owned();
        }
        self.restore_history_focus();
        self.invalidate_history_panel();
        self.invalidate_main();
        log::info!("history text edit committed");
    }

    pub(in crate::app) fn hide_history_panel(&mut self) {
        self.drop_history_edit();
        if let Some(handle) = self.history.handle {
            handle.hide();
        }
        self.cancel_history_anchor_query();
        self.history.visible = false;
        self.history.compact = false;
        self.history.close_after_copy = false;
        self.history.paste_target = None;
        self.history.input_anchor = None;
        self.history.scroll_drag = None;
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.history.clear_confirm = false;
        self.history.status.clear();
        self.reset_history_preview_view();
        self.cancel_history_copy();
        self.history.close_after_copy = false;
        self.cancel_history_preview();
        self.cancel_history_backdrop();
        self.cancel_history_thumbnails();
    }

    pub(in crate::app) fn reposition_history_panel(&mut self) {
        let bounds = self.history_bounds();
        if let Some(handle) = self.history.handle {
            let _ = handle.move_to(bounds);
            if let Some(state) = self.history.edit.as_ref()
                && let Ok(size) = handle.client_size()
            {
                let dpi = handle.dpi().max(96);
                let edit = history_edit_layout(size.width, size.height, dpi, self.history.compact);
                state.input.move_to(RectI::new(
                    bounds.left + edit.input.left,
                    bounds.top + edit.input.top,
                    bounds.left + edit.input.right,
                    bounds.top + edit.input.bottom,
                ));
            }
        }
        if !self.history.compact
            && self
                .history
                .backdrop
                .as_ref()
                .is_some_and(|backdrop| backdrop.bounds != bounds)
        {
            self.history.backdrop = None;
        }
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.history.preview_drag = None;
        self.history.scroll_drag = None;
        self.clamp_history_scroll();
        self.clamp_history_preview_view();
    }

    pub(in crate::app) fn invalidate_history_panel(&self) {
        if let Some(handle) = self.history.handle
            && let Err(error) = handle.invalidate()
        {
            log::warn!("failed to invalidate copy history panel: {error}");
        }
    }

    pub(in crate::app) fn history_layout(&self) -> Option<dimple_win::app_ui::HistoryPanelLayout> {
        let handle = self.history.handle?;
        let size = handle.client_size().ok()?;
        if self.history.compact {
            Some(compact_clipboard_layout(
                size.width,
                size.height,
                handle.dpi(),
                self.history.store.len(),
                self.history.scroll,
            ))
        } else {
            Some(history_panel_layout(
                size.width,
                size.height,
                handle.dpi(),
                self.history.store.len(),
                self.history.scroll,
            ))
        }
    }

    pub(in crate::app) fn history_hit_test(&self, x: i32, y: i32) -> Option<HistoryAction> {
        let layout = self.history_layout()?;
        match layout.hit_test(PointI::new(x, y))? {
            HistoryAction::Select(index) if index >= self.history.store.len() => None,
            action => Some(action),
        }
    }

    pub(in crate::app) fn history_is_backdrop_point(&self, x: i32, y: i32) -> bool {
        self.history_layout()
            .is_some_and(|layout| layout.is_backdrop_point(PointI::new(x, y)))
    }

    pub(in crate::app) fn history_selected_index(&self) -> Option<usize> {
        self.history
            .selected
            .as_ref()
            .and_then(|key| self.history.store.index_of(key))
    }

    pub(in crate::app) fn history_choice_pending(&self) -> bool {
        self.pin_ui
            .pending_request
            .as_ref()
            .is_some_and(|pending| pending.source == PinRequestSource::HistoryChoice)
    }

    pub(in crate::app) fn reconcile_history_selection(&mut self) {
        if self
            .history
            .selected
            .as_ref()
            .is_some_and(|key| self.history.store.index_of(key).is_some())
        {
            return;
        }
        self.history.selected = self.history.store.key_at(0);
    }

    pub(in crate::app) fn clamp_history_scroll(&mut self) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.history.store.len().saturating_sub(visible);
        if self.history.scroll > max_scroll {
            self.history.scroll = max_scroll;
        }
    }

    pub(in crate::app) fn ensure_history_index_visible(&mut self, index: usize) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        if index < self.history.scroll {
            self.history.scroll = index;
        } else if index >= self.history.scroll.saturating_add(visible) {
            self.history.scroll = index.saturating_add(1).saturating_sub(visible);
        }
        self.clamp_history_scroll();
    }

    pub(in crate::app) fn select_history_entry(&mut self, index: usize) {
        let Some(key) = self.history.store.key_at(index) else {
            return;
        };
        let changed = self.history.selected.as_ref() != Some(&key);
        self.history.clear_confirm = false;
        self.history.status.clear();
        if changed {
            self.history.selected = Some(key);
            self.reset_history_preview_view();
            self.start_history_preview();
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn history_scroll_by(&mut self, delta_rows: i32) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.history.store.len().saturating_sub(visible);
        let next = (self.history.scroll as i64 + i64::from(delta_rows)).clamp(0, max_scroll as i64)
            as usize;
        if next != self.history.scroll {
            self.history.scroll = next;
            self.history.hovered = None;
            self.history.pressed = None;
            self.history.backdrop_pressed = false;
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn invoke_history_action(&mut self, action: HistoryAction) {
        match action {
            HistoryAction::Close => self.hide_history_panel(),
            HistoryAction::Clear => self.on_history_clear_action(),
            HistoryAction::Select(index) => {
                if index < self.history.store.len() {
                    self.select_history_entry(index);
                    if self.history.compact {
                        self.begin_compact_history_copy();
                    }
                }
            }
            HistoryAction::Copy => self.copy_history_selected(),
            HistoryAction::Edit => self.start_history_edit(),
            HistoryAction::ZoomOut => self.zoom_history_preview_by(-1),
            HistoryAction::ZoomReset => self.reset_history_preview_zoom(),
            HistoryAction::ZoomIn => self.zoom_history_preview_by(1),
            HistoryAction::Delete => self.delete_history_selected(),
            HistoryAction::Pin => self.try_pin_history_selected(),
        }
    }

    /// Hides the compact panel and, when it was opened over another app,
    /// restores that window and injects Ctrl+V so the copied entry lands in
    /// the previously focused input (ADR-0058).
    fn finish_compact_history_paste(&mut self) {
        let target = self.history.paste_target.take();
        self.hide_history_panel();
        let Some(target) = target else {
            return;
        };
        if !target.is_valid() {
            return;
        }
        if !target.is_foreground() && !target.activate() {
            log::warn!("failed to reactivate paste target for compact clipboard");
            return;
        }
        match send_paste_shortcut() {
            Ok(()) => log::info!("compact clipboard entry pasted into previous window"),
            Err(error) => log::warn!("failed to send Ctrl+V after compact clipboard copy: {error}"),
        }
    }

    pub(in crate::app) fn begin_compact_history_copy(&mut self) {
        if self.history_choice_pending()
            || self.history.pending_copy.is_some()
            || self.history.store.is_empty()
        {
            return;
        }
        self.history.close_after_copy = true;
        self.copy_history_selected();
    }

    pub(in crate::app) fn on_history_clear_action(&mut self) {
        if self.history_choice_pending() || self.history.store.is_empty() {
            return;
        }
        if !self.history.clear_confirm {
            self.history.clear_confirm = true;
            self.invalidate_history_panel();
            return;
        }
        self.history.clear_confirm = false;
        self.history.store.clear();
        self.history.selected = None;
        self.history.close_after_copy = false;
        self.history.scroll_drag = None;
        self.history.scroll = 0;
        self.history.status.clear();
        self.reset_history_preview_view();
        self.cancel_history_copy();
        self.cancel_history_preview();
        self.cancel_history_thumbnails();
        if self.history.visible && self.history.compact {
            self.reposition_history_panel();
        }
        self.invalidate_history_panel();
        self.invalidate_main();
        log::info!("copy history cleared");
    }

    pub(in crate::app) fn delete_history_selected(&mut self) {
        if self.history_choice_pending() {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let selected_key = self.history.store.key_at(index);
        if self.history.store.remove(index).is_none() {
            return;
        }
        if self
            .history
            .pending_copy
            .as_ref()
            .is_some_and(|pending| Some(&pending.key) == selected_key.as_ref())
        {
            self.cancel_history_copy();
        }
        self.history.clear_confirm = false;
        self.history.status.clear();
        self.reset_history_preview_view();
        let remaining = self.history.store.len();
        match history_next_selection(index, remaining) {
            None => {
                self.history.selected = None;
                self.history.scroll = 0;
                self.cancel_history_preview();
            }
            Some(next_index) => {
                self.history.selected = self.history.store.key_at(next_index);
                self.ensure_history_index_visible(next_index);
                self.start_history_preview();
            }
        }
        self.sync_history_thumbnails();
        if self.history.visible && self.history.compact {
            self.reposition_history_panel();
        }
        self.invalidate_history_panel();
        self.invalidate_main();
        log::info!("copy history entry deleted; remaining {remaining}");
    }

    pub(in crate::app) fn cancel_history_preview(&mut self) {
        if let Some(pending) = self.history.pending_preview.take() {
            pending.job.cancel();
        }
        self.history.preview = None;
    }

    pub(in crate::app) fn start_history_preview(&mut self) {
        self.cancel_history_preview();
        if !self.history.visible || self.history.compact {
            return;
        }
        let Some(key) = self.history.selected.clone() else {
            return;
        };
        let Some(index) = self.history.store.index_of(&key) else {
            return;
        };
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let job = match entry {
            CopyHistoryEntry::Image { png, fingerprint } => {
                let max_dimension =
                    history_preview_decode_dimension(fingerprint.width, fingerprint.height);
                jobs::spawn_cpu(move |cancel| {
                    let result = (|| -> Result<Bitmap, String> {
                        let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("预览解码已取消".to_owned());
                        }
                        decode_png_scaled(&png, max_dimension).map_err(|error| error.to_string())
                    })();
                    if sender.send(result).is_ok()
                        && let Err(error) = main_handle.post_app_message(
                            MSG_HISTORY_PREVIEW_READY,
                            message_token,
                            0,
                        )
                    {
                        log::warn!("failed to wake UI after history preview decode: {error}");
                    }
                })
            }
            CopyHistoryEntry::Text {
                rich: Some(doc), ..
            } => {
                let dpi = self
                    .history
                    .handle
                    .map(|handle| handle.dpi())
                    .unwrap_or(96)
                    .max(96);
                jobs::spawn_cpu(move |cancel| {
                    let result = (|| -> Result<Bitmap, String> {
                        let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("预览渲染已取消".to_owned());
                        }
                        render_rich_text_pin(&doc, dpi).map_err(|error| error.to_string())
                    })();
                    if sender.send(result).is_ok()
                        && let Err(error) = main_handle.post_app_message(
                            MSG_HISTORY_PREVIEW_READY,
                            message_token,
                            0,
                        )
                    {
                        log::warn!("failed to wake UI after history text preview render: {error}");
                    }
                })
            }
            CopyHistoryEntry::Text { rich: None, .. } => return,
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start history preview worker: {error}");
                self.history.preview = Some(HistoryPreviewState {
                    key,
                    status: HistoryPreviewStatus::Failed,
                });
                return;
            }
        };
        self.history.preview = Some(HistoryPreviewState {
            key: key.clone(),
            status: HistoryPreviewStatus::Loading,
        });
        self.history.pending_preview = Some(PendingHistoryPreview { receiver, job, key });
    }

    pub(in crate::app) fn reset_history_preview_view(&mut self) {
        self.history.preview_zoom = 1.0;
        self.history.preview_pan = PointI::default();
        self.history.preview_drag = None;
    }

    pub(in crate::app) fn clamp_history_preview_view(&mut self) {
        let zoom = self.history.preview_zoom;
        let pan = self.clamp_selected_history_pan(self.history.preview_pan, zoom);
        if self.history.preview_pan != pan {
            self.history.preview_pan = pan;
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn history_selected_image_fingerprint(&self) -> Option<ImageFingerprint> {
        let index = self.history_selected_index()?;
        match self.history.store.get(index)? {
            CopyHistoryEntry::Image { fingerprint, .. } => Some(*fingerprint),
            CopyHistoryEntry::Text { .. } => None,
        }
    }

    pub(in crate::app) fn clamp_selected_history_pan(&self, pan: PointI, zoom: f32) -> PointI {
        let Some(fingerprint) = self.history_selected_image_fingerprint() else {
            return PointI::default();
        };
        let Some(layout) = self.history_layout() else {
            return PointI::default();
        };
        let dpi = self.history.handle.map(|handle| handle.dpi()).unwrap_or(96);
        let viewport = history_preview_viewport(&layout, dpi);
        let fit = history_preview_fit_rect(viewport, fingerprint.width, fingerprint.height);
        clamp_history_preview_pan(pan, viewport, fit, zoom)
    }

    pub(in crate::app) fn zoom_history_preview_by(&mut self, steps: i32) {
        if steps == 0 || !self.history_preview_zoom_enabled() {
            return;
        }
        let zoom = history_preview_zoom_after_steps(self.history.preview_zoom, steps);
        if (zoom - self.history.preview_zoom).abs() < f32::EPSILON {
            return;
        }
        self.history.preview_zoom = zoom;
        self.history.preview_pan = self.clamp_selected_history_pan(self.history.preview_pan, zoom);
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn reset_history_preview_zoom(&mut self) {
        if !self.history_preview_zoom_enabled() {
            return;
        }
        if self.history.preview_zoom == 1.0 && self.history.preview_pan == PointI::default() {
            return;
        }
        self.reset_history_preview_view();
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn history_preview_zoom_enabled(&self) -> bool {
        !self.history.compact && self.history_selected_image_fingerprint().is_some()
    }

    /// Client-space pointer position on the history panel, used to route wheel
    /// input between preview zoom and list scrolling.
    pub(in crate::app) fn history_pointer_position(&self) -> Option<PointI> {
        let cursor = cursor_position().ok()?;
        let bounds = self.history_bounds();
        Some(PointI::new(
            cursor.x.saturating_sub(bounds.left),
            cursor.y.saturating_sub(bounds.top),
        ))
    }

    pub(in crate::app) fn history_wheel_over_preview(&self) -> bool {
        if !self.history_preview_zoom_enabled() {
            return false;
        }
        let Some(pointer) = self.history_pointer_position() else {
            return false;
        };
        self.history_layout()
            .is_some_and(|layout| layout.preview_rect.contains_point(pointer))
    }

    pub(in crate::app) fn history_thumbnail_max_dimension(&self) -> u32 {
        let dpi = self
            .history
            .handle
            .map(|handle| handle.dpi())
            .unwrap_or(96)
            .max(96);
        let content_height = scale_dip(HISTORY_THUMBNAIL_AREA_HEIGHT_DIP, dpi).max(1);
        let content_width = self
            .history_layout()
            .map(|layout| layout.rows_rect.width())
            .unwrap_or(0);
        let area = content_width.max(content_height);
        let doubled = i64::from(area) * 2;
        u32::try_from(doubled)
            .unwrap_or(HISTORY_THUMBNAIL_MAX_DIMENSION)
            .clamp(1, HISTORY_THUMBNAIL_MAX_DIMENSION)
    }

    pub(in crate::app) fn cancel_history_thumbnails(&mut self) {
        for pending in self.history.pending_thumbnails.drain(..) {
            pending.job.cancel();
        }
        self.history.thumbnails.clear();
    }

    pub(in crate::app) fn sync_history_thumbnails(&mut self) {
        if !self.history.visible {
            self.cancel_history_thumbnails();
            return;
        }
        let current: Vec<(ImageFingerprint, Arc<Vec<u8>>)> = self
            .history
            .store
            .entries
            .iter()
            .filter_map(|entry| match entry {
                CopyHistoryEntry::Image { png, fingerprint } => Some((*fingerprint, png.clone())),
                CopyHistoryEntry::Text { .. } => None,
            })
            .collect();
        self.history
            .thumbnails
            .retain(|entry| current.iter().any(|(key, _)| *key == entry.key));
        let mut kept_pending = Vec::with_capacity(self.history.pending_thumbnails.len());
        for pending in self.history.pending_thumbnails.drain(..) {
            if current.iter().any(|(key, _)| *key == pending.key) {
                kept_pending.push(pending);
            } else {
                pending.job.cancel();
            }
        }
        self.history.pending_thumbnails = kept_pending;
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let visible_range = self.history_layout().map(|layout| {
            let start = layout.row_start();
            let end = start
                .saturating_add(layout.visible_rows())
                .min(self.history.store.len());
            start..end
        });
        let max_dimension = self.history_thumbnail_max_dimension();
        let message_token = self.message_token;
        for (index, (key, png)) in current.into_iter().enumerate() {
            if visible_range
                .as_ref()
                .is_some_and(|range| !range.contains(&index))
            {
                continue;
            }
            if self.history.thumbnails.iter().any(|entry| entry.key == key)
                || self
                    .history
                    .pending_thumbnails
                    .iter()
                    .any(|pending| pending.key == key)
            {
                continue;
            }
            let (sender, receiver) = mpsc::channel();
            let job = match jobs::spawn_cpu(move |cancel| {
                let result = (|| -> Result<Bitmap, String> {
                    let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                    if cancel.is_cancelled() {
                        return Err("缩略图解码已取消".to_owned());
                    }
                    decode_png_scaled(&png, max_dimension).map_err(|error| error.to_string())
                })();
                if sender.send(result).is_ok()
                    && let Err(error) =
                        main_handle.post_app_message(MSG_HISTORY_THUMBNAIL_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after history thumbnail decode: {error}");
                }
            }) {
                Ok(job) => job,
                Err(error) => {
                    log::warn!("failed to start history thumbnail worker: {error}");
                    self.history.thumbnails.push(HistoryThumbnailEntry {
                        key,
                        status: HistoryThumbnailStatus::Failed,
                    });
                    continue;
                }
            };
            self.history.thumbnails.push(HistoryThumbnailEntry {
                key,
                status: HistoryThumbnailStatus::Loading,
            });
            self.history
                .pending_thumbnails
                .push(PendingHistoryThumbnail { receiver, job, key });
        }
    }

    pub(in crate::app) fn refresh_history_thumbnails_for_geometry(&mut self) {
        self.cancel_history_thumbnails();
        if self.history.visible {
            self.sync_history_thumbnails();
        }
    }

    pub(in crate::app) fn on_history_thumbnail_ready(&mut self) {
        if !self.history.visible {
            return;
        }
        let mut completed: Vec<(ImageFingerprint, Result<Bitmap, String>)> = Vec::new();
        let mut still_pending = Vec::with_capacity(self.history.pending_thumbnails.len());
        for pending in self.history.pending_thumbnails.drain(..) {
            match pending.receiver.try_recv() {
                Err(TryRecvError::Empty) => still_pending.push(pending),
                Err(TryRecvError::Disconnected) => {
                    completed.push((pending.key, Err("缩略图解码工作线程提前结束".to_owned())));
                }
                Ok(result) => completed.push((pending.key, result)),
            }
        }
        self.history.pending_thumbnails = still_pending;
        if completed.is_empty() {
            return;
        }
        let mut changed = false;
        for (key, result) in completed {
            if !history_thumbnail_result_applies(self.history.visible, &self.history.store, &key) {
                continue;
            }
            let Some(entry) = self
                .history
                .thumbnails
                .iter_mut()
                .find(|entry| entry.key == key)
            else {
                continue;
            };
            match result {
                Ok(bitmap) => {
                    entry.status = HistoryThumbnailStatus::Ready(bitmap);
                    changed = true;
                }
                Err(error) => {
                    log::warn!("failed to decode copy history thumbnail: {error}");
                    entry.status = HistoryThumbnailStatus::Failed;
                    changed = true;
                }
            }
        }
        if changed {
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn history_thumbnail_ready(
        &self,
        key: &ImageFingerprint,
    ) -> Option<&Bitmap> {
        self.history.thumbnails.iter().find_map(|entry| {
            if entry.key != *key {
                return None;
            }
            match &entry.status {
                HistoryThumbnailStatus::Ready(bitmap) => Some(bitmap),
                HistoryThumbnailStatus::Loading | HistoryThumbnailStatus::Failed => None,
            }
        })
    }

    pub(in crate::app) fn on_history_preview_ready(&mut self) {
        let received = match self.history.pending_preview.as_ref() {
            Some(pending) => pending.receiver.try_recv(),
            None => return,
        };
        match received {
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                let Some(pending) = self.history.pending_preview.take() else {
                    return;
                };
                self.finish_history_preview(
                    pending.key,
                    Err("预览解码工作线程提前结束".to_owned()),
                );
            }
            Ok(result) => {
                let Some(pending) = self.history.pending_preview.take() else {
                    return;
                };
                self.finish_history_preview(pending.key, result);
            }
        }
    }

    pub(in crate::app) fn finish_history_preview(
        &mut self,
        key: HistoryKey,
        result: Result<Bitmap, String>,
    ) {
        let preview_key = self.history.preview.as_ref().map(|state| &state.key);
        if !history_preview_result_applies(
            self.history.visible,
            self.history.selected.as_ref(),
            preview_key,
            &key,
        ) {
            return;
        }
        match result {
            Ok(bitmap) => {
                if let Some(state) = self.history.preview.as_mut()
                    && state.key == key
                {
                    state.status = HistoryPreviewStatus::Ready(bitmap);
                }
            }
            Err(error) => {
                log::warn!("failed to decode copy history preview: {error}");
                if let Some(state) = self.history.preview.as_mut()
                    && state.key == key
                {
                    state.status = HistoryPreviewStatus::Failed;
                }
                let message = if matches!(key, HistoryKey::Image(_)) {
                    "无法解码预览图片。"
                } else {
                    "无法生成文字预览。"
                };
                self.history.status = message.to_owned();
            }
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn try_pin_history_selected(&mut self) {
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
        let Some(key) = self.history.selected.clone() else {
            return;
        };
        let Some(index) = self.history.store.index_of(&key) else {
            return;
        };
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        self.history.clear_confirm = false;
        self.history.status = "正在准备贴图…".to_owned();
        self.invalidate_history_panel();
        if !self.start_pin_preparation(
            PinPrepareInput::History(entry),
            PinRequestSource::HistoryChoice,
            vec![key],
        ) {
            self.report_history_choice_failure("无法开始准备贴图。");
        }
    }

    /// Availability of each context-menu item for the entry identified by
    /// `key`; `None` when the panel no longer shows that entry.
    pub(in crate::app) fn history_menu_state(
        &self,
        key: &HistoryKey,
    ) -> Option<(bool, bool, bool, bool, bool)> {
        if !self.history.visible {
            return None;
        }
        let index = self.history.store.index_of(key)?;
        let is_image = matches!(
            self.history.store.get(index),
            Some(CopyHistoryEntry::Image { .. })
        );
        let choice_pending = self.history_choice_pending();
        Some((
            is_image,
            !is_image && !choice_pending && self.history.edit.is_none(),
            self.history.pending_copy.is_none(),
            self.pin_ui.pending_request.is_none() && !choice_pending,
            !choice_pending,
        ))
    }

    pub(in crate::app) fn apply_history_menu_choice(
        &mut self,
        key: HistoryKey,
        choice: HistoryMenuChoice,
    ) {
        if self.exiting || !self.history.visible {
            return;
        }
        let Some(index) = self.history.store.index_of(&key) else {
            return;
        };
        if self.history.selected.as_ref() != Some(&key) {
            self.history.selected = Some(key);
            self.ensure_history_index_visible(index);
            self.reset_history_preview_view();
            self.start_history_preview();
        }
        match choice {
            HistoryMenuChoice::Edit => self.start_history_edit(),
            HistoryMenuChoice::Copy => self.copy_history_selected(),
            HistoryMenuChoice::Pin => self.try_pin_history_selected(),
            HistoryMenuChoice::Delete => self.delete_history_selected(),
        }
    }

    pub(in crate::app) fn copy_history_selected(&mut self) {
        if self.exiting || self.history.pending_copy.is_some() {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        self.history.clear_confirm = false;
        let Some(main_handle) = self.shell.main_handle else {
            self.history.close_after_copy = false;
            self.history.status = "主窗口不可用，无法复制历史内容。".to_owned();
            self.invalidate_history_panel();
            return;
        };
        let sequence = clipboard::sequence_number();
        match entry {
            CopyHistoryEntry::Text { text, rich } => {
                match clipboard::publish_text_with_html(
                    main_handle,
                    sequence,
                    &text,
                    rich.as_deref(),
                ) {
                    Ok(()) => {
                        self.mark_own_clipboard();
                        log::info!("history text copied to clipboard");
                        if self.history.close_after_copy {
                            self.history.close_after_copy = false;
                            self.finish_compact_history_paste();
                            return;
                        }
                        self.history.status = "已复制文字到剪贴板。".to_owned();
                    }
                    Err(PublishError::Changed) => {
                        self.history.close_after_copy = false;
                        self.history.status = "剪贴板已变化，未覆盖；请重试复制文字。".to_owned();
                    }
                    Err(PublishError::Platform(error)) => {
                        self.history.close_after_copy = false;
                        self.history.status = format!("写入剪贴板失败：{error}");
                    }
                }
                self.invalidate_history_panel();
            }
            CopyHistoryEntry::Image { png, fingerprint } => {
                self.history.status = "正在复制图片…".to_owned();
                self.invalidate_history_panel();
                let key = HistoryKey::Image(fingerprint);
                let max_dimension = fingerprint.width.max(fingerprint.height).max(1);
                let message_token = self.message_token;
                let (sender, receiver) = mpsc::channel();
                let job_png = png.clone();
                let job = match jobs::spawn_cpu(move |cancel| {
                    let result = (|| -> Result<Vec<u8>, String> {
                        let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("复制已取消".to_owned());
                        }
                        let bitmap = decode_png_scaled(&job_png, max_dimension)
                            .map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("复制已取消".to_owned());
                        }
                        clipboard::dibv5_bytes(&bitmap).map_err(|error| error.to_string())
                    })();
                    if sender.send(result).is_ok()
                        && let Err(error) =
                            main_handle.post_app_message(MSG_HISTORY_COPY_READY, message_token, 0)
                    {
                        log::warn!("failed to wake UI after history copy encoding: {error}");
                    }
                }) {
                    Ok(job) => job,
                    Err(error) => {
                        self.history.close_after_copy = false;
                        self.history.status = format!("无法开始复制图片：{error}");
                        self.invalidate_history_panel();
                        return;
                    }
                };
                self.history.pending_copy = Some(PendingHistoryCopy {
                    receiver,
                    job,
                    key,
                    sequence,
                    png,
                });
            }
        }
    }

    pub(in crate::app) fn cancel_history_copy(&mut self) {
        if let Some(pending) = self.history.pending_copy.take() {
            pending.job.cancel();
        }
        self.history.close_after_copy = false;
    }

    pub(in crate::app) fn on_history_copy_ready(&mut self) {
        let Some(pending) = self.history.pending_copy.as_ref() else {
            return;
        };
        let received = pending.receiver.try_recv();
        if matches!(received, Err(TryRecvError::Empty)) {
            return;
        }
        let pending = self
            .history
            .pending_copy
            .take()
            .expect("pending history copy checked above");
        if self.exiting {
            return;
        }
        let result = match received {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("复制图片工作线程提前结束，请重试。".to_owned()),
            Err(TryRecvError::Empty) => return,
        };
        let close_after_copy = self.history.close_after_copy;
        match result {
            Ok(dib) => {
                let Some(main_handle) = self.shell.main_handle else {
                    self.history.close_after_copy = false;
                    self.history.status = "主窗口不可用，无法复制历史内容。".to_owned();
                    self.invalidate_history_panel();
                    return;
                };
                match clipboard::publish_image(main_handle, pending.sequence, &dib, &pending.png) {
                    Ok(()) => {
                        self.mark_own_clipboard();
                        log::info!("history image copied to clipboard");
                        if close_after_copy {
                            self.history.close_after_copy = false;
                            self.finish_compact_history_paste();
                            return;
                        }
                        self.history.status = "已复制图片到剪贴板。".to_owned();
                    }
                    Err(PublishError::Changed) => {
                        self.history.close_after_copy = false;
                        self.history.status = "剪贴板已变化，未覆盖；请重试复制图片。".to_owned();
                    }
                    Err(PublishError::Platform(error)) => {
                        self.history.close_after_copy = false;
                        self.history.status = format!("写入剪贴板失败：{error}");
                    }
                }
            }
            Err(error) => {
                self.history.close_after_copy = false;
                log::warn!("failed to copy history image: {error}");
                self.history.status = format!("复制图片失败：{error}");
            }
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn report_history_choice_notice(&mut self, message: &str) {
        if self.history.visible {
            self.history.status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    pub(in crate::app) fn report_history_choice_failure(&mut self, message: &str) {
        log::warn!("{message}");
        if self.history.visible {
            self.history.status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    /// Remembers Dimple's own clipboard write so the clipboard listener does
    /// not re-record or reorder the entry it just published (ADR-0056).
    pub(in crate::app) fn mark_own_clipboard(&mut self) {
        self.history.own_clipboard_sequence = Some(clipboard::sequence_number());
    }

    pub(in crate::app) fn cancel_pending_clipboard_image(&mut self) {
        if let Some(pending) = self.history.pending_clipboard_image.take() {
            pending.job.cancel();
        }
    }

    /// Mirrors every external system clipboard change into copy history while
    /// the feature is enabled (ADR-0056).
    pub(in crate::app) fn on_clipboard_changed(&mut self) {
        if self.exiting || !self.context.config.record_copy_history {
            return;
        }
        if self.history.own_clipboard_sequence == Some(clipboard::sequence_number()) {
            return;
        }
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let content = match clipboard::read_content(main_handle) {
            Ok(Some(content)) => content,
            Ok(None) => return,
            Err(error) => {
                log::warn!("failed to read external clipboard change: {error}");
                return;
            }
        };
        match content {
            ClipboardContent::Text(text) => {
                if text.plain.is_empty() {
                    return;
                }
                let rich = text
                    .html
                    .as_deref()
                    .and_then(|html| RichTextDoc::from_html(html, &text.plain))
                    .map(Arc::new);
                self.record_copy_history(CopyHistoryEntry::text(text.plain, rich));
            }
            ClipboardContent::Image(image) => {
                self.start_clipboard_image_history(image);
            }
        }
    }

    pub(in crate::app) fn start_clipboard_image_history(&mut self, image: ClipboardImageData) {
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        self.cancel_pending_clipboard_image();
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<ClipboardImageRecord, String> {
                let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                if cancel.is_cancelled() {
                    return Err("剪贴板图片处理已取消".to_owned());
                }
                let decoded = match image {
                    ClipboardImageData::Png(bytes) => {
                        decode_png_scaled(&bytes, 0).map_err(|error| error.to_string())?
                    }
                    ClipboardImageData::Dib(bytes) => {
                        decode_dib(&bytes).map_err(|error| error.to_string())?
                    }
                };
                if cancel.is_cancelled() {
                    return Err("剪贴板图片处理已取消".to_owned());
                }
                let png = encode_png(&decoded).map_err(|error| error.to_string())?;
                let canonical = decode_png_scaled(&png, 0).map_err(|error| error.to_string())?;
                Ok((Arc::new(png), bitmap_fingerprint(&canonical)))
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_CLIPBOARD_HISTORY_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after clipboard image encoding: {error}");
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start clipboard history worker: {error}");
                return;
            }
        };
        self.history.pending_clipboard_image = Some(PendingClipboardImage { receiver, job });
    }

    pub(in crate::app) fn on_clipboard_history_ready(&mut self) {
        let Some(pending) = self.history.pending_clipboard_image.as_ref() else {
            return;
        };
        let received = pending.receiver.try_recv();
        if matches!(received, Err(TryRecvError::Empty)) {
            return;
        }
        let _pending = self
            .history
            .pending_clipboard_image
            .take()
            .expect("pending clipboard image checked above");
        if self.exiting {
            return;
        }
        match received {
            Ok(Ok((png, fingerprint))) => {
                self.record_copy_history(CopyHistoryEntry::Image { png, fingerprint });
                log::info!("external clipboard image recorded in copy history");
            }
            Ok(Err(error)) => {
                log::warn!("failed to record external clipboard image: {error}");
            }
            Err(TryRecvError::Disconnected) => {
                log::warn!("clipboard image worker ended before sending a result");
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    pub(in crate::app) fn record_copy_history(&mut self, entry: CopyHistoryEntry) {
        if !self.context.config.record_copy_history {
            return;
        }
        let recorded_key = entry.key();
        let selected_rich_refresh =
            self.history.visible && matches!(&entry, CopyHistoryEntry::Text { rich: Some(_), .. });
        self.history.store.record(entry);
        if self.history.visible {
            let previous = self.history.selected.clone();
            self.reconcile_history_selection();
            let selected_changed = self.history.selected != previous;
            let same_selected_rich =
                selected_rich_refresh && self.history.selected.as_ref() == Some(&recorded_key);
            if selected_changed || same_selected_rich {
                self.reset_history_preview_view();
                self.start_history_preview();
            }
            if self.history.compact {
                self.reposition_history_panel();
            }
            self.clamp_history_scroll();
            self.sync_history_thumbnails();
            self.invalidate_history_panel();
        }
        self.invalidate_main();
    }

    /// Starts dragging the history/compact scrollbar thumb or jumps to the
    /// clicked track position. Returns true when the pointer hit the bar.
    pub(in crate::app) fn start_history_scroll_drag(&mut self, x: i32, y: i32) -> bool {
        let Some(layout) = self.history_layout() else {
            return false;
        };
        let Some(handle) = self.history.handle else {
            return false;
        };
        let dpi = handle.dpi().max(96);
        let total = self.history.store.len();
        let visible = layout.visible_rows();
        if total <= visible || visible == 0 {
            return false;
        }
        let Some(geometry) =
            history_scrollbar_geometry(&layout, dpi, total, visible, self.history.scroll)
        else {
            return false;
        };
        let padding = scale_dip(6, dpi);
        let hit_rect = RectI::new(
            geometry.track.left - padding,
            geometry.track.top,
            geometry.track.right + padding,
            geometry.track.bottom,
        );
        let point = PointI::new(x, y);
        if !hit_rect.contains_point(point) {
            return false;
        }
        let grab_offset = if geometry.thumb.contains_point(point) {
            y.saturating_sub(geometry.thumb.top)
        } else {
            geometry.thumb.height() / 2
        };
        let drag = ScrollbarDrag {
            track: geometry.track,
            thumb_height: geometry.thumb.height(),
            grab_offset,
            max_scroll: total.saturating_sub(visible),
        };
        let next = drag.offset_for_pointer(y);
        self.history.scroll_drag = Some(drag);
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        if next != self.history.scroll {
            self.history.scroll = next;
            self.sync_history_thumbnails();
        }
        true
    }

    pub(in crate::app) fn start_history_pan_drag(&mut self, x: i32, y: i32) -> bool {
        if self.history.preview_zoom <= 1.0 || !self.history_preview_zoom_enabled() {
            return false;
        }
        let Some(layout) = self.history_layout() else {
            return false;
        };
        let dpi = self.history.handle.map(|handle| handle.dpi()).unwrap_or(96);
        let viewport = history_preview_viewport(&layout, dpi);
        if !viewport.contains_point(PointI::new(x, y)) {
            return false;
        }
        self.history.preview_drag = Some(HistoryPreviewDrag {
            origin: PointI::new(x, y),
            pan: self.history.preview_pan,
        });
        self.history.hovered = None;
        true
    }

    pub(in crate::app) fn on_history_right_click(&mut self, x: i32, y: i32) {
        if self.exiting || self.history.preview_drag.is_some() {
            return;
        }
        let Some(layout) = self.history_layout() else {
            return;
        };
        let point = PointI::new(x, y);
        match layout.hit_test(point) {
            Some(HistoryAction::Select(index)) => {
                if index >= self.history.store.len() {
                    return;
                }
                self.select_history_entry(index);
            }
            Some(_) => return,
            None => {
                if !layout.preview_rect.contains_point(point) {
                    return;
                }
            }
        }
        let Some(key) = self.history.selected.clone() else {
            return;
        };
        let Some(owner) = self.history.handle else {
            return;
        };
        self.effects.push(Effect::HistoryMenu { owner, key });
    }

    pub(in crate::app) fn on_history_event(&mut self, event: WindowEvent) {
        if self.exiting {
            return;
        }
        if self.history.edit.is_some() {
            match event.kind {
                WindowEventKind::Paint => self.paint_history_panel(),
                WindowEventKind::Close => {
                    self.cancel_history_edit(false);
                    self.hide_history_panel();
                }
                WindowEventKind::SettingChanged
                | WindowEventKind::DisplayChanged
                | WindowEventKind::DpiChanged { .. } => {
                    self.cancel_history_edit(true);
                    self.refresh_theme();
                    self.reposition_history_panel();
                    self.invalidate_history_panel();
                }
                _ => {}
            }
            return;
        }
        match event.kind {
            WindowEventKind::Close => self.hide_history_panel(),
            WindowEventKind::Paint => self.paint_history_panel(),
            WindowEventKind::Size { .. } => {
                self.history.scroll_drag = None;
                self.clamp_history_preview_view();
                self.invalidate_history_panel();
            }
            WindowEventKind::SettingChanged => {
                self.refresh_theme();
                self.reposition_history_panel();
                self.invalidate_history_panel();
            }
            WindowEventKind::DisplayChanged | WindowEventKind::DpiChanged { .. } => {
                self.history.scroll_drag = None;
                self.reposition_history_panel();
                self.refresh_history_thumbnails_for_geometry();
                self.invalidate_history_panel();
            }
            WindowEventKind::Activated { active: false } => {
                let mut changed = false;
                if self.history.hovered.take().is_some() {
                    changed = true;
                }
                if self.history.pressed.take().is_some() {
                    changed = true;
                }
                self.history.backdrop_pressed = false;
                self.history.preview_drag = None;
                self.history.scroll_drag = None;
                if self.history.clear_confirm {
                    self.history.clear_confirm = false;
                    changed = true;
                }
                if changed {
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseMove { x, y, .. } => {
                if let Some(drag) = self.history.scroll_drag {
                    let next = drag.offset_for_pointer(y);
                    if next != self.history.scroll {
                        self.history.scroll = next;
                        self.clamp_history_scroll();
                        self.sync_history_thumbnails();
                        self.invalidate_history_panel();
                    }
                    return;
                }
                if let Some(drag) = self.history.preview_drag {
                    let next = drag.pan.offset(
                        x.saturating_sub(drag.origin.x),
                        y.saturating_sub(drag.origin.y),
                    );
                    let clamped = self.clamp_selected_history_pan(next, self.history.preview_zoom);
                    if clamped != self.history.preview_pan {
                        self.history.preview_pan = clamped;
                        self.invalidate_history_panel();
                    }
                    return;
                }
                let next = self.history_hit_test(x, y);
                if self.history.hovered != next {
                    self.history.hovered = next;
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.history.hovered.take().is_some() {
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if self.start_history_scroll_drag(x, y) {
                    self.invalidate_history_panel();
                    return;
                }
                let hit = self.history_hit_test(x, y);
                self.history.pressed = None;
                self.history.backdrop_pressed = false;
                self.history.hovered = hit;
                if hit.is_none() {
                    if self.history.clear_confirm {
                        self.history.clear_confirm = false;
                    } else if self.start_history_pan_drag(x, y) {
                        self.invalidate_history_panel();
                        return;
                    } else if self.history_is_backdrop_point(x, y) {
                        self.history.backdrop_pressed = true;
                    }
                    self.invalidate_history_panel();
                    return;
                }
                if self.history.clear_confirm && hit != Some(HistoryAction::Clear) {
                    self.history.clear_confirm = false;
                }
                self.history.pressed = hit;
                self.invalidate_history_panel();
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                if self.history.scroll_drag.take().is_some() {
                    self.sync_history_thumbnails();
                    self.invalidate_history_panel();
                    return;
                }
                if self.history.preview_drag.take().is_some() {
                    self.invalidate_history_panel();
                    return;
                }
                if self.history.backdrop_pressed {
                    self.history.backdrop_pressed = false;
                    let hit = self.history_hit_test(x, y);
                    if hit.is_none()
                        && self.history_is_backdrop_point(x, y)
                        && !self.history.clear_confirm
                    {
                        self.hide_history_panel();
                    } else {
                        self.invalidate_history_panel();
                    }
                    return;
                }
                let pressed = self.history.pressed.take();
                if let Some(pressed) = pressed {
                    if self.history_hit_test(x, y) == Some(pressed) {
                        self.invoke_history_action(pressed);
                    } else {
                        self.invalidate_history_panel();
                    }
                }
            }
            WindowEventKind::MouseRightUp { x, y, .. } => self.on_history_right_click(x, y),
            WindowEventKind::MouseWheel { delta, .. } => {
                let steps = delta / 120;
                if steps != 0 {
                    if self.history_wheel_over_preview() {
                        self.zoom_history_preview_by(steps);
                    } else {
                        self.history_scroll_by(-steps);
                    }
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.on_history_key(virtual_key, modifiers),
            _ => {}
        }
    }

    pub(in crate::app) fn on_history_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        if self.history.edit.is_some() {
            return;
        }
        if modifiers.control && virtual_key == VK_C {
            self.history.close_after_copy = false;
            self.copy_history_selected();
            return;
        }
        match virtual_key {
            VK_ESCAPE => {
                if self.history.clear_confirm {
                    self.history.clear_confirm = false;
                    self.invalidate_history_panel();
                } else {
                    self.hide_history_panel();
                }
            }
            VK_RETURN => {
                if self.history.compact {
                    self.begin_compact_history_copy();
                } else {
                    self.try_pin_history_selected();
                }
            }
            VK_DELETE => self.delete_history_selected(),
            VK_F2 => self.start_history_edit(),
            VK_OEM_PLUS | VK_ADD => self.zoom_history_preview_by(1),
            VK_OEM_MINUS | VK_SUBTRACT => self.zoom_history_preview_by(-1),
            VK_0 | VK_NUMPAD0 => self.reset_history_preview_zoom(),
            VK_HOME => {
                let len = self.history.store.len();
                if len == 0 {
                    return;
                }
                self.select_history_entry(0);
                self.ensure_history_index_visible(0);
                self.invalidate_history_panel();
            }
            VK_END => {
                let len = self.history.store.len();
                if len == 0 {
                    return;
                }
                let index = len - 1;
                self.select_history_entry(index);
                self.ensure_history_index_visible(index);
                self.invalidate_history_panel();
            }
            VK_UP => {
                let len = self.history.store.len();
                if len == 0 {
                    return;
                }
                let index = self
                    .history_selected_index()
                    .map(|index| index.saturating_sub(1))
                    .unwrap_or(0);
                self.select_history_entry(index);
                self.ensure_history_index_visible(index);
                self.invalidate_history_panel();
            }
            VK_DOWN => {
                let len = self.history.store.len();
                if len == 0 {
                    return;
                }
                let index = match self.history_selected_index() {
                    Some(index) => (index + 1).min(len - 1),
                    None => 0,
                };
                self.select_history_entry(index);
                self.ensure_history_index_visible(index);
                self.invalidate_history_panel();
            }
            _ => {}
        }
    }

    pub(in crate::app) fn paint_history_panel(&self) {
        let Some(handle) = self.history.handle else {
            return;
        };
        let size = match handle.client_size() {
            Ok(size) => size,
            Err(error) => {
                log::warn!("failed to measure copy history panel client area: {error}");
                return;
            }
        };
        let dpi = handle.dpi();
        let bounds = self.history_bounds();
        let backdrop = if self.history.compact {
            None
        } else {
            self.history
                .backdrop
                .as_ref()
                .filter(|backdrop| backdrop.bounds == bounds)
                .map(|backdrop| &backdrop.bitmap)
        };
        let layout = if self.history.compact {
            compact_clipboard_layout(
                size.width,
                size.height,
                dpi,
                self.history.store.len(),
                self.history.scroll,
            )
        } else {
            history_panel_layout(
                size.width,
                size.height,
                dpi,
                self.history.store.len(),
                self.history.scroll,
            )
        };
        let visible_start = layout.row_start();
        let visible_end = visible_start
            .saturating_add(layout.visible_rows())
            .min(self.history.store.len());

        struct RowText<'a> {
            badge: &'static str,
            title: String,
            meta: String,
            preview_text: String,
            thumbnail: Option<&'a Bitmap>,
            is_image: bool,
        }
        let row_texts: Vec<RowText<'_>> = self
            .history
            .store
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if index < visible_start || index >= visible_end {
                    return RowText {
                        badge: "",
                        title: String::new(),
                        meta: String::new(),
                        preview_text: String::new(),
                        thumbnail: None,
                        is_image: false,
                    };
                }
                match entry {
                    CopyHistoryEntry::Image { png, fingerprint } => RowText {
                        badge: "图",
                        title: format!("图片 {} × {}", fingerprint.width, fingerprint.height),
                        meta: format!("PNG · {}", format_history_bytes(png.len())),
                        preview_text: String::new(),
                        thumbnail: self.history_thumbnail_ready(fingerprint),
                        is_image: true,
                    },
                    CopyHistoryEntry::Text { text, .. } => RowText {
                        badge: "文",
                        title: "文字".to_owned(),
                        meta: history_text_meta(text),
                        preview_text: history_text_summary(text, HISTORY_ROW_SUMMARY_MAX_CHARS),
                        thumbnail: None,
                        is_image: false,
                    },
                }
            })
            .collect();
        let rows: Vec<HistoryPanelRow<'_>> = row_texts
            .iter()
            .map(|row| HistoryPanelRow {
                badge: row.badge,
                title: &row.title,
                meta: &row.meta,
                preview_text: &row.preview_text,
                thumbnail: row.thumbnail,
                is_image: row.is_image,
            })
            .collect();

        let selected_index = self.history_selected_index();
        let choice_pending = self.history_choice_pending();
        if self.history.compact {
            let surface = CompactClipboardSurface {
                width: size.width,
                height: size.height,
                dpi,
                theme: self.shell.theme,
                rows: &rows,
                scroll: self.history.scroll,
                selected: selected_index,
                hovered: self.history.hovered,
                pressed: self.history.pressed,
                clear_confirm: self.history.clear_confirm,
                clear_enabled: !self.history.store.is_empty() && !choice_pending,
                editing: self.history.edit.is_some(),
                status: &self.history.status,
            };
            match render_compact_clipboard(&surface) {
                Ok(frame) => {
                    if let Err(error) = update_layered_window(
                        handle,
                        &frame,
                        PointI::new(bounds.left, bounds.top),
                        255,
                    ) {
                        log::warn!("failed to present compact clipboard frame: {error}");
                    }
                }
                Err(error) => log::warn!("failed to render compact clipboard frame: {error}"),
            }
            return;
        }
        let selected_entry = selected_index.and_then(|index| self.history.store.get(index));
        let mut preview_title = String::new();
        let mut preview_meta = String::new();
        let mut preview_text = String::new();
        let mut text_preview_rich = false;
        let mut text_preview_bitmap: Option<&Bitmap> = None;
        let mut text_preview_loading = false;
        let mut image_preview: Option<(bool, Option<&Bitmap>)> = None;
        let mut is_text_preview = false;
        if let Some(entry) = selected_entry {
            match entry {
                CopyHistoryEntry::Image { png, fingerprint } => {
                    preview_title = "图片".to_owned();
                    preview_meta = format!(
                        "{} × {} · {}",
                        fingerprint.width,
                        fingerprint.height,
                        format_history_bytes(png.len())
                    );
                    let key = HistoryKey::Image(*fingerprint);
                    let mut loading = true;
                    let mut bitmap = None;
                    if let Some(state) = self.history.preview.as_ref()
                        && state.key == key
                    {
                        match &state.status {
                            HistoryPreviewStatus::Loading => loading = true,
                            HistoryPreviewStatus::Ready(ready) => {
                                loading = false;
                                bitmap = Some(ready);
                            }
                            HistoryPreviewStatus::Failed => loading = false,
                        }
                    }
                    image_preview = Some((loading, bitmap));
                }
                CopyHistoryEntry::Text { text, rich } => {
                    is_text_preview = true;
                    preview_title = "文字".to_owned();
                    preview_meta = history_text_meta(text);
                    preview_text = history_preview_text(text);
                    if rich.is_some() {
                        text_preview_rich = true;
                        text_preview_loading = true;
                        let key = HistoryKey::Text(text.as_ref().clone());
                        if let Some(state) = self.history.preview.as_ref()
                            && state.key == key
                        {
                            match &state.status {
                                HistoryPreviewStatus::Loading => text_preview_loading = true,
                                HistoryPreviewStatus::Ready(ready) => {
                                    text_preview_loading = false;
                                    text_preview_bitmap = Some(ready);
                                }
                                HistoryPreviewStatus::Failed => text_preview_loading = false,
                            }
                        }
                    }
                }
            }
        }
        let preview = if is_text_preview {
            if text_preview_rich {
                Some(HistoryPreviewContent::RichText {
                    text: &preview_text,
                    bitmap: text_preview_bitmap,
                    loading: text_preview_loading,
                })
            } else {
                Some(HistoryPreviewContent::Text {
                    text: &preview_text,
                })
            }
        } else {
            image_preview.map(|(loading, bitmap)| HistoryPreviewContent::Image { bitmap, loading })
        };

        let surface = HistoryPanelSurface {
            width: size.width,
            height: size.height,
            dpi,
            theme: self.shell.theme,
            rows: &rows,
            scroll: self.history.scroll,
            selected: selected_index,
            hovered: self.history.hovered,
            pressed: self.history.pressed,
            clear_confirm: self.history.clear_confirm,
            clear_enabled: !self.history.store.is_empty() && !choice_pending,
            copy_enabled: selected_index.is_some() && self.history.pending_copy.is_none(),
            edit_enabled: selected_index
                .and_then(|index| self.history.store.get(index))
                .is_some_and(|entry| matches!(entry, CopyHistoryEntry::Text { .. }))
                && !choice_pending
                && self.history.edit.is_none(),
            editing: self.history.edit.is_some(),
            delete_enabled: selected_index.is_some() && !choice_pending,
            pin_enabled: selected_index.is_some() && self.pin_ui.pending_request.is_none(),
            zoom_enabled: self.history_preview_zoom_enabled(),
            preview_zoom: self.history.preview_zoom,
            preview_pan: self.history.preview_pan,
            status: &self.history.status,
            preview_title: &preview_title,
            preview_meta: &preview_meta,
            preview,
            backdrop,
        };
        match render_history_panel(&surface) {
            Ok(frame) => {
                if let Err(error) =
                    update_layered_window(handle, &frame, PointI::new(bounds.left, bounds.top), 255)
                {
                    log::warn!("failed to present copy history panel frame: {error}");
                }
            }
            Err(error) => log::warn!("failed to render copy history panel frame: {error}"),
        }
    }

    pub(in crate::app) fn release_history_panel(&mut self) {
        self.drop_history_edit();
        self.hide_history_panel();
        self.history.selected = None;
        self.history.scroll = 0;
        self.history.window = None;
        self.history.handle = None;
    }
}

fn cursor_anchor() -> Option<RectI> {
    cursor_position().ok().map(|point| {
        RectI::new(
            point.x,
            point.y,
            point.x.saturating_add(1),
            point.y.saturating_add(1),
        )
    })
}

pub(in crate::app) fn history_panel_bounds() -> RectI {
    if let Ok(monitors) = enumerate_monitors()
        && let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary)
    {
        return primary.bounds;
    }
    RectI::from_xywh(0, 0, scale_dip(1280, 96), scale_dip(720, 96))
}

pub(in crate::app) fn format_history_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < MIB {
        format!("{:.1} KB", value / KIB)
    } else {
        format!("{:.1} MB", value / MIB)
    }
}

pub(in crate::app) fn history_text_meta(text: &str) -> String {
    let chars = text.chars().count();
    let lines = if text.is_empty() {
        1
    } else {
        text.lines().count().max(1)
    };
    format!("{chars} 字 · {lines} 行")
}

pub(in crate::app) fn history_text_summary(text: &str, max_chars: usize) -> String {
    let mut summary = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut first_word = true;
    'words: for word in text.split_whitespace() {
        if !first_word {
            if count + 2 > max_chars {
                truncated = true;
                break;
            }
            summary.push(' ');
            count += 1;
        }
        first_word = false;
        for character in word.chars() {
            if count >= max_chars {
                truncated = true;
                break 'words;
            }
            summary.push(character);
            count += 1;
        }
    }
    if summary.is_empty() {
        return if truncated {
            "…".to_owned()
        } else {
            "（空白文字）".to_owned()
        };
    }
    if truncated {
        summary.push('…');
    }
    summary
}

pub(in crate::app) fn history_preview_text(text: &str) -> String {
    if text.chars().count() <= HISTORY_PREVIEW_TEXT_MAX_CHARS {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(HISTORY_PREVIEW_TEXT_MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

pub(in crate::app) fn history_next_selection(index: usize, remaining: usize) -> Option<usize> {
    if remaining == 0 {
        None
    } else {
        Some(index.min(remaining - 1))
    }
}

pub(in crate::app) fn history_preview_decode_dimension(width: u32, height: u32) -> u32 {
    width
        .max(height)
        .clamp(1, HISTORY_PREVIEW_MAX_DECODE_DIMENSION)
}

pub(in crate::app) fn history_preview_zoom_after_steps(current: f32, steps: i32) -> f32 {
    let current = clamp_history_preview_zoom(current);
    if steps == 0 {
        return current;
    }
    let steps = steps.clamp(-64, 64);
    let factor = HISTORY_PREVIEW_ZOOM_STEP.powi(steps);
    clamp_history_preview_zoom(current * factor)
}

pub(in crate::app) fn history_preview_result_applies(
    visible: bool,
    selected: Option<&HistoryKey>,
    preview_key: Option<&HistoryKey>,
    key: &HistoryKey,
) -> bool {
    visible && selected == Some(key) && preview_key == Some(key)
}

pub(in crate::app) fn history_thumbnail_result_applies(
    visible: bool,
    history: &CopyHistory,
    key: &ImageFingerprint,
) -> bool {
    visible
        && history.entries.iter().any(|entry| {
            matches!(
                entry,
                CopyHistoryEntry::Image { fingerprint, .. } if fingerprint == key
            )
        })
}
