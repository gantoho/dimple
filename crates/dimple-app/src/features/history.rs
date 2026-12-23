//! Copy history slice: history store, overlay panel, previews, thumbnails and actions.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, mpsc};

use dimple_core::{Bitmap, PointI, RectI};
use dimple_render::{decode_png_scaled, gaussian_blur_downsampled};
use dimple_win::app_ui::{
    HISTORY_THUMBNAIL_SLOT_DIP, HistoryAction, HistoryPanelRow, HistoryPanelSurface,
    HistoryPreviewContent, history_panel_layout, render_history_panel,
};
use dimple_win::capture_gdi::capture_monitor;
use dimple_win::layered::update_layered_window;
use dimple_win::monitor::enumerate_monitors;
use dimple_win::os::{ComApartment, settle_desktop_composition};
use dimple_win::window::{KeyModifiers, Window, WindowEvent, WindowEventKind};

use crate::app::{
    App, MSG_HISTORY_BACKDROP_READY, MSG_HISTORY_PREVIEW_READY, MSG_HISTORY_THUMBNAIL_READY, Phase,
    VK_DELETE, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP, scale_dip,
};
use crate::jobs;
use crate::jobs::JobHandle;

use super::pin::{PinPrepareInput, PinRequestSource};

pub(in crate::app) const HISTORY_OVERLAY_BLUR_SIGMA_DIP: f32 = 16.0;

pub(in crate::app) const HISTORY_OVERLAY_BLUR_MAX_DIMENSION: u32 = 512;

pub(in crate::app) const HISTORY_THUMBNAIL_MAX_DIMENSION: u32 = 512;

/// Compressed copy/pin history budget (ADR-0031): newest entries win and old
/// ones are evicted, keeping idle retention bounded without decoded bitmaps.
pub(in crate::app) const COPY_HISTORY_MAX_ENTRIES: usize = 16;

pub(in crate::app) const COPY_HISTORY_MAX_BYTES: usize = 12 * 1024 * 1024;

/// Maximum characters rendered in the history panel's text preview.
pub(in crate::app) const HISTORY_PREVIEW_TEXT_MAX_CHARS: usize = 4000;

/// Maximum characters kept in one list-row summary before drawing.
pub(in crate::app) const HISTORY_ROW_SUMMARY_MAX_CHARS: usize = 80;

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
    Text(Arc<String>),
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

impl CopyHistoryEntry {
    pub(in crate::app) fn key(&self) -> HistoryKey {
        match self {
            Self::Image { fingerprint, .. } => HistoryKey::Image(*fingerprint),
            Self::Text(text) => HistoryKey::Text(text.as_ref().clone()),
        }
    }

    pub(in crate::app) fn matches_key(&self, key: &HistoryKey) -> bool {
        match (self, key) {
            (Self::Image { fingerprint, .. }, HistoryKey::Image(other)) => fingerprint == other,
            (Self::Text(text), HistoryKey::Text(other)) => text.as_str() == other,
            _ => false,
        }
    }

    pub(in crate::app) fn stored_bytes(&self) -> usize {
        match self {
            Self::Image { png, .. } => png.len(),
            Self::Text(text) => text.len(),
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
    for chunk in data.chunks_exact(8) {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        let word = u64::from_le_bytes(bytes);
        first = (first ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        second =
            (second.rotate_left(13) ^ word.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_add(first);
    }
    let mut tail = 0u64;
    for (index, byte) in data.chunks_exact(8).remainder().iter().enumerate() {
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

impl App {
    pub(in crate::app) fn open_history_panel(&mut self) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        let Some(handle) = self.history_handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
        let bounds = history_panel_bounds();
        if self.history_visible {
            self.history_backdrop_pressed = false;
            let _ = handle.move_to(bounds);
            if self
                .history_backdrop
                .as_ref()
                .is_some_and(|backdrop| backdrop.bounds != bounds)
            {
                self.history_backdrop = None;
            }
            let _ = handle.activate();
            let _ = handle.focus();
            self.invalidate_history_panel();
            return;
        }
        if self.pending_history_backdrop.is_some() {
            return;
        }
        if self.main_visible {
            self.hide_main();
        }
        let _ = handle.move_to(bounds);
        self.history_hovered = None;
        self.history_pressed = None;
        self.history_backdrop_pressed = false;
        self.history_clear_confirm = false;
        self.history_status.clear();
        self.start_history_backdrop(bounds);
    }

    pub(in crate::app) fn start_history_backdrop(&mut self, bounds: RectI) {
        self.cancel_history_backdrop();
        let Some(main_handle) = self.main_handle else {
            self.show_history_panel_after_backdrop(bounds);
            return;
        };
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let job = jobs::spawn_cpu(move |cancel| {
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
                let bitmap =
                    gaussian_blur_downsampled(&frame, sigma, HISTORY_OVERLAY_BLUR_MAX_DIMENSION)
                        .map_err(|error| error.to_string())?;
                Ok(HistoryBackdrop { bitmap, bounds })
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_HISTORY_BACKDROP_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after history backdrop capture: {error}");
            }
        });
        self.pending_history_backdrop = Some(PendingHistoryBackdrop { receiver, job });
    }

    pub(in crate::app) fn on_history_backdrop_ready(&mut self) {
        let Some(pending) = self.pending_history_backdrop.as_ref() else {
            return;
        };
        let result = match pending.receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.pending_history_backdrop.take();
                Err("背景快照工作线程提前结束".to_owned())
            }
            Ok(result) => {
                self.pending_history_backdrop.take();
                result
            }
        };
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        let bounds = history_panel_bounds();
        self.history_backdrop = match result {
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
        let Some(handle) = self.history_handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        let _ = handle.move_to(bounds);
        self.history_visible = true;
        self.history_hovered = None;
        self.history_pressed = None;
        self.history_backdrop_pressed = false;
        self.history_clear_confirm = false;
        self.history_status.clear();
        self.reconcile_history_selection();
        self.clamp_history_scroll();
        self.start_history_preview();
        self.sync_history_thumbnails();
        self.paint_history_panel();
        handle.show_restored();
        if !handle.activate() {
            if let Some(host) = self.tray_menu_host.as_ref().map(Window::handle) {
                let _ = host.activate();
                let _ = handle.activate();
            }
        }
        let _ = handle.focus();
        self.invalidate_history_panel();
        log::info!("copy history panel opened");
    }

    pub(in crate::app) fn cancel_history_backdrop(&mut self) {
        if let Some(pending) = self.pending_history_backdrop.take() {
            pending.job.cancel();
        }
        self.history_backdrop = None;
    }

    pub(in crate::app) fn hide_history_panel(&mut self) {
        if let Some(handle) = self.history_handle {
            handle.hide();
        }
        self.history_visible = false;
        self.history_hovered = None;
        self.history_pressed = None;
        self.history_backdrop_pressed = false;
        self.history_clear_confirm = false;
        self.history_status.clear();
        self.cancel_history_preview();
        self.cancel_history_backdrop();
        self.cancel_history_thumbnails();
    }

    pub(in crate::app) fn reposition_history_panel(&mut self) {
        let bounds = history_panel_bounds();
        if let Some(handle) = self.history_handle {
            let _ = handle.move_to(bounds);
        }
        if self
            .history_backdrop
            .as_ref()
            .is_some_and(|backdrop| backdrop.bounds != bounds)
        {
            self.history_backdrop = None;
        }
        self.history_pressed = None;
        self.history_backdrop_pressed = false;
        self.clamp_history_scroll();
    }

    pub(in crate::app) fn invalidate_history_panel(&self) {
        if let Some(handle) = self.history_handle {
            if let Err(error) = handle.invalidate() {
                log::warn!("failed to invalidate copy history panel: {error}");
            }
        }
    }

    pub(in crate::app) fn history_layout(&self) -> Option<dimple_win::app_ui::HistoryPanelLayout> {
        let handle = self.history_handle?;
        let size = handle.client_size().ok()?;
        Some(history_panel_layout(
            size.width,
            size.height,
            handle.dpi(),
            self.copy_history.len(),
            self.history_scroll,
        ))
    }

    pub(in crate::app) fn history_hit_test(&self, x: i32, y: i32) -> Option<HistoryAction> {
        let layout = self.history_layout()?;
        match layout.hit_test(PointI::new(x, y))? {
            HistoryAction::Select(index) if index >= self.copy_history.len() => None,
            action => Some(action),
        }
    }

    pub(in crate::app) fn history_is_backdrop_point(&self, x: i32, y: i32) -> bool {
        self.history_layout()
            .is_some_and(|layout| layout.is_backdrop_point(PointI::new(x, y)))
    }

    pub(in crate::app) fn history_selected_index(&self) -> Option<usize> {
        self.history_selected
            .as_ref()
            .and_then(|key| self.copy_history.index_of(key))
    }

    pub(in crate::app) fn history_choice_pending(&self) -> bool {
        self.pending_pin_clipboard
            .as_ref()
            .is_some_and(|pending| pending.source == PinRequestSource::HistoryChoice)
    }

    pub(in crate::app) fn reconcile_history_selection(&mut self) {
        if self
            .history_selected
            .as_ref()
            .is_some_and(|key| self.copy_history.index_of(key).is_some())
        {
            return;
        }
        self.history_selected = self.copy_history.key_at(0);
    }

    pub(in crate::app) fn clamp_history_scroll(&mut self) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.copy_history.len().saturating_sub(visible);
        if self.history_scroll > max_scroll {
            self.history_scroll = max_scroll;
        }
    }

    pub(in crate::app) fn ensure_history_index_visible(&mut self, index: usize) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        if index < self.history_scroll {
            self.history_scroll = index;
        } else if index >= self.history_scroll.saturating_add(visible) {
            self.history_scroll = index.saturating_add(1).saturating_sub(visible);
        }
        self.clamp_history_scroll();
    }

    pub(in crate::app) fn select_history_entry(&mut self, index: usize) {
        let Some(key) = self.copy_history.key_at(index) else {
            return;
        };
        let changed = self.history_selected.as_ref() != Some(&key);
        self.history_clear_confirm = false;
        self.history_status.clear();
        if changed {
            self.history_selected = Some(key);
            self.start_history_preview();
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn history_scroll_by(&mut self, delta_rows: i32) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.copy_history.len().saturating_sub(visible);
        let next = (self.history_scroll as i64 + i64::from(delta_rows)).clamp(0, max_scroll as i64)
            as usize;
        if next != self.history_scroll {
            self.history_scroll = next;
            self.history_hovered = None;
            self.history_pressed = None;
            self.history_backdrop_pressed = false;
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn invoke_history_action(&mut self, action: HistoryAction) {
        match action {
            HistoryAction::Close => self.hide_history_panel(),
            HistoryAction::Clear => self.on_history_clear_action(),
            HistoryAction::Select(index) => {
                if index < self.copy_history.len() {
                    self.select_history_entry(index);
                }
            }
            HistoryAction::Delete => self.delete_history_selected(),
            HistoryAction::Pin => self.try_pin_history_selected(),
        }
    }

    pub(in crate::app) fn on_history_clear_action(&mut self) {
        if self.history_choice_pending() || self.copy_history.is_empty() {
            return;
        }
        if !self.history_clear_confirm {
            self.history_clear_confirm = true;
            self.invalidate_history_panel();
            return;
        }
        self.history_clear_confirm = false;
        self.copy_history.clear();
        self.history_selected = None;
        self.history_scroll = 0;
        self.history_status.clear();
        self.cancel_history_preview();
        self.cancel_history_thumbnails();
        self.invalidate_history_panel();
        log::info!("copy history cleared");
    }

    pub(in crate::app) fn delete_history_selected(&mut self) {
        if self.history_choice_pending() {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        if self.copy_history.remove(index).is_none() {
            return;
        }
        self.history_clear_confirm = false;
        self.history_status.clear();
        let remaining = self.copy_history.len();
        match history_next_selection(index, remaining) {
            None => {
                self.history_selected = None;
                self.history_scroll = 0;
                self.cancel_history_preview();
            }
            Some(next_index) => {
                self.history_selected = self.copy_history.key_at(next_index);
                self.ensure_history_index_visible(next_index);
                self.start_history_preview();
            }
        }
        self.sync_history_thumbnails();
        self.invalidate_history_panel();
        log::info!("copy history entry deleted; remaining {remaining}");
    }

    pub(in crate::app) fn history_preview_max_dimension(&self) -> u32 {
        let Some(layout) = self.history_layout() else {
            return 0;
        };
        let rect = layout.preview_image_rect;
        let side = rect.width().max(rect.height()).clamp(1, 8192);
        u32::try_from(side).unwrap_or(4096)
    }

    pub(in crate::app) fn cancel_history_preview(&mut self) {
        if let Some(pending) = self.pending_history_preview.take() {
            pending.job.cancel();
        }
        self.history_preview = None;
    }

    pub(in crate::app) fn start_history_preview(&mut self) {
        self.cancel_history_preview();
        if !self.history_visible {
            return;
        }
        let Some(key) = self.history_selected.clone() else {
            return;
        };
        let Some(index) = self.copy_history.index_of(&key) else {
            return;
        };
        let Some(CopyHistoryEntry::Image { png, .. }) = self.copy_history.get(index).cloned()
        else {
            return;
        };
        let Some(main_handle) = self.main_handle else {
            return;
        };
        let max_dimension = self.history_preview_max_dimension();
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let job = jobs::spawn_cpu(move |cancel| {
            let result = (|| -> Result<Bitmap, String> {
                let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                if cancel.is_cancelled() {
                    return Err("预览解码已取消".to_owned());
                }
                decode_png_scaled(&png, max_dimension).map_err(|error| error.to_string())
            })();
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_HISTORY_PREVIEW_READY, message_token, 0)
            {
                log::warn!("failed to wake UI after history preview decode: {error}");
            }
        });
        self.history_preview = Some(HistoryPreviewState {
            key: key.clone(),
            status: HistoryPreviewStatus::Loading,
        });
        self.pending_history_preview = Some(PendingHistoryPreview { receiver, job, key });
    }

    pub(in crate::app) fn refresh_history_preview_for_geometry(&mut self) {
        if self.history_visible && self.history_selected_index().is_some() {
            self.start_history_preview();
        }
    }

    pub(in crate::app) fn history_thumbnail_max_dimension(&self) -> u32 {
        let dpi = self
            .history_handle
            .map(|handle| handle.dpi())
            .unwrap_or(96)
            .max(96);
        let slot = scale_dip(HISTORY_THUMBNAIL_SLOT_DIP, dpi).max(1);
        let doubled = i64::from(slot) * 2;
        u32::try_from(doubled)
            .unwrap_or(HISTORY_THUMBNAIL_MAX_DIMENSION)
            .clamp(1, HISTORY_THUMBNAIL_MAX_DIMENSION)
    }

    pub(in crate::app) fn cancel_history_thumbnails(&mut self) {
        for pending in self.pending_history_thumbnails.drain(..) {
            pending.job.cancel();
        }
        self.history_thumbnails.clear();
    }

    pub(in crate::app) fn sync_history_thumbnails(&mut self) {
        if !self.history_visible {
            self.cancel_history_thumbnails();
            return;
        }
        let current: Vec<(ImageFingerprint, Arc<Vec<u8>>)> = self
            .copy_history
            .entries
            .iter()
            .filter_map(|entry| match entry {
                CopyHistoryEntry::Image { png, fingerprint } => Some((*fingerprint, png.clone())),
                CopyHistoryEntry::Text(_) => None,
            })
            .collect();
        self.history_thumbnails
            .retain(|entry| current.iter().any(|(key, _)| *key == entry.key));
        let mut kept_pending = Vec::with_capacity(self.pending_history_thumbnails.len());
        for pending in self.pending_history_thumbnails.drain(..) {
            if current.iter().any(|(key, _)| *key == pending.key) {
                kept_pending.push(pending);
            } else {
                pending.job.cancel();
            }
        }
        self.pending_history_thumbnails = kept_pending;
        let Some(main_handle) = self.main_handle else {
            return;
        };
        let max_dimension = self.history_thumbnail_max_dimension();
        let message_token = self.message_token;
        for (key, png) in current {
            if self.history_thumbnails.iter().any(|entry| entry.key == key)
                || self
                    .pending_history_thumbnails
                    .iter()
                    .any(|pending| pending.key == key)
            {
                continue;
            }
            let (sender, receiver) = mpsc::channel();
            let job = jobs::spawn_cpu(move |cancel| {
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
            });
            self.history_thumbnails.push(HistoryThumbnailEntry {
                key,
                status: HistoryThumbnailStatus::Loading,
            });
            self.pending_history_thumbnails
                .push(PendingHistoryThumbnail { receiver, job, key });
        }
    }

    pub(in crate::app) fn refresh_history_thumbnails_for_geometry(&mut self) {
        self.cancel_history_thumbnails();
        if self.history_visible {
            self.sync_history_thumbnails();
        }
    }

    pub(in crate::app) fn on_history_thumbnail_ready(&mut self) {
        if !self.history_visible {
            return;
        }
        let mut completed: Vec<(ImageFingerprint, Result<Bitmap, String>)> = Vec::new();
        let mut still_pending = Vec::with_capacity(self.pending_history_thumbnails.len());
        for pending in self.pending_history_thumbnails.drain(..) {
            match pending.receiver.try_recv() {
                Err(TryRecvError::Empty) => still_pending.push(pending),
                Err(TryRecvError::Disconnected) => {
                    completed.push((pending.key, Err("缩略图解码工作线程提前结束".to_owned())));
                }
                Ok(result) => completed.push((pending.key, result)),
            }
        }
        self.pending_history_thumbnails = still_pending;
        if completed.is_empty() {
            return;
        }
        let mut changed = false;
        for (key, result) in completed {
            if !history_thumbnail_result_applies(self.history_visible, &self.copy_history, &key) {
                continue;
            }
            let Some(entry) = self
                .history_thumbnails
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
        self.history_thumbnails.iter().find_map(|entry| {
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
        let received = match self.pending_history_preview.as_ref() {
            Some(pending) => pending.receiver.try_recv(),
            None => return,
        };
        match received {
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                let Some(pending) = self.pending_history_preview.take() else {
                    return;
                };
                self.finish_history_preview(
                    pending.key,
                    Err("预览解码工作线程提前结束".to_owned()),
                );
            }
            Ok(result) => {
                let Some(pending) = self.pending_history_preview.take() else {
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
        let preview_key = self.history_preview.as_ref().map(|state| &state.key);
        if !history_preview_result_applies(
            self.history_visible,
            self.history_selected.as_ref(),
            preview_key,
            &key,
        ) {
            return;
        }
        match result {
            Ok(bitmap) => {
                if let Some(state) = self.history_preview.as_mut()
                    && state.key == key
                {
                    state.status = HistoryPreviewStatus::Ready(bitmap);
                }
            }
            Err(error) => {
                log::warn!("failed to decode copy history preview: {error}");
                if let Some(state) = self.history_preview.as_mut()
                    && state.key == key
                {
                    state.status = HistoryPreviewStatus::Failed;
                }
                self.history_status = "无法解码预览图片。".to_owned();
            }
        }
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn try_pin_history_selected(&mut self) {
        if self.exiting
            || self.phase != Phase::Idle
            || self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
            || self.pending_pin_clipboard.is_some()
        {
            return;
        }
        let Some(key) = self.history_selected.clone() else {
            return;
        };
        let Some(index) = self.copy_history.index_of(&key) else {
            return;
        };
        let Some(entry) = self.copy_history.get(index).cloned() else {
            return;
        };
        self.history_clear_confirm = false;
        self.history_status = "正在准备贴图…".to_owned();
        self.invalidate_history_panel();
        if !self.start_pin_preparation(
            PinPrepareInput::History(entry),
            PinRequestSource::HistoryChoice,
            vec![key],
        ) {
            self.report_history_choice_failure("无法开始准备贴图。");
        }
    }

    pub(in crate::app) fn report_history_choice_notice(&mut self, message: &str) {
        if self.history_visible {
            self.history_status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    pub(in crate::app) fn report_history_choice_failure(&mut self, message: &str) {
        log::warn!("{message}");
        if self.history_visible {
            self.history_status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    pub(in crate::app) fn record_copy_history(&mut self, entry: CopyHistoryEntry) {
        self.copy_history.record(entry);
        if self.history_visible {
            let previous = self.history_selected.clone();
            self.reconcile_history_selection();
            if self.history_selected != previous {
                self.start_history_preview();
            }
            self.clamp_history_scroll();
            self.sync_history_thumbnails();
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn on_history_event(&mut self, event: WindowEvent) {
        if self.exiting {
            return;
        }
        match event.kind {
            WindowEventKind::Close => self.hide_history_panel(),
            WindowEventKind::Paint => self.paint_history_panel(),
            WindowEventKind::Size { .. } => self.invalidate_history_panel(),
            WindowEventKind::SettingChanged => {
                self.refresh_theme();
                self.reposition_history_panel();
                self.invalidate_history_panel();
            }
            WindowEventKind::DisplayChanged | WindowEventKind::DpiChanged { .. } => {
                self.reposition_history_panel();
                self.refresh_history_preview_for_geometry();
                self.refresh_history_thumbnails_for_geometry();
                self.invalidate_history_panel();
            }
            WindowEventKind::Activated { active: false } => {
                let mut changed = false;
                if self.history_hovered.take().is_some() {
                    changed = true;
                }
                if self.history_pressed.take().is_some() {
                    changed = true;
                }
                self.history_backdrop_pressed = false;
                if self.history_clear_confirm {
                    self.history_clear_confirm = false;
                    changed = true;
                }
                if changed {
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseMove { x, y, .. } => {
                let next = self.history_hit_test(x, y);
                if self.history_hovered != next {
                    self.history_hovered = next;
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.history_hovered.take().is_some() {
                    self.invalidate_history_panel();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                let hit = self.history_hit_test(x, y);
                self.history_pressed = None;
                self.history_backdrop_pressed = false;
                self.history_hovered = hit;
                if hit.is_none() {
                    if self.history_clear_confirm {
                        self.history_clear_confirm = false;
                    } else if self.history_is_backdrop_point(x, y) {
                        self.history_backdrop_pressed = true;
                    }
                    self.invalidate_history_panel();
                    return;
                }
                if self.history_clear_confirm && hit != Some(HistoryAction::Clear) {
                    self.history_clear_confirm = false;
                }
                self.history_pressed = hit;
                self.invalidate_history_panel();
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                if self.history_backdrop_pressed {
                    self.history_backdrop_pressed = false;
                    let hit = self.history_hit_test(x, y);
                    if hit.is_none()
                        && self.history_is_backdrop_point(x, y)
                        && !self.history_clear_confirm
                    {
                        self.hide_history_panel();
                    } else {
                        self.invalidate_history_panel();
                    }
                    return;
                }
                let pressed = self.history_pressed.take();
                if let Some(pressed) = pressed {
                    if self.history_hit_test(x, y) == Some(pressed) {
                        self.invoke_history_action(pressed);
                    } else {
                        self.invalidate_history_panel();
                    }
                }
            }
            WindowEventKind::MouseWheel { delta, .. } => {
                let steps = delta / 120;
                if steps != 0 {
                    self.history_scroll_by(-steps);
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.on_history_key(virtual_key, modifiers),
            _ => {}
        }
    }

    pub(in crate::app) fn on_history_key(&mut self, virtual_key: u32, _modifiers: KeyModifiers) {
        match virtual_key {
            VK_ESCAPE => {
                if self.history_clear_confirm {
                    self.history_clear_confirm = false;
                    self.invalidate_history_panel();
                } else {
                    self.hide_history_panel();
                }
            }
            VK_RETURN => self.try_pin_history_selected(),
            VK_DELETE => self.delete_history_selected(),
            VK_UP => {
                let len = self.copy_history.len();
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
                let len = self.copy_history.len();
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
        let Some(handle) = self.history_handle else {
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
        let bounds = history_panel_bounds();
        let backdrop = self
            .history_backdrop
            .as_ref()
            .filter(|backdrop| backdrop.bounds == bounds)
            .map(|backdrop| &backdrop.bitmap);

        struct RowText<'a> {
            badge: &'static str,
            title: String,
            meta: String,
            thumbnail: Option<&'a Bitmap>,
        }
        let row_texts: Vec<RowText<'_>> = self
            .copy_history
            .entries
            .iter()
            .map(|entry| match entry {
                CopyHistoryEntry::Image { png, fingerprint } => RowText {
                    badge: "图",
                    title: format!("图片 {} × {}", fingerprint.width, fingerprint.height),
                    meta: format!("PNG · {}", format_history_bytes(png.len())),
                    thumbnail: self.history_thumbnail_ready(fingerprint),
                },
                CopyHistoryEntry::Text(text) => RowText {
                    badge: "文",
                    title: history_text_summary(text, HISTORY_ROW_SUMMARY_MAX_CHARS),
                    meta: history_text_meta(text),
                    thumbnail: None,
                },
            })
            .collect();
        let rows: Vec<HistoryPanelRow<'_>> = row_texts
            .iter()
            .map(|row| HistoryPanelRow {
                badge: row.badge,
                title: &row.title,
                meta: &row.meta,
                thumbnail: row.thumbnail,
            })
            .collect();

        let selected_index = self.history_selected_index();
        let selected_entry = selected_index.and_then(|index| self.copy_history.get(index));
        let mut preview_title = String::new();
        let mut preview_meta = String::new();
        let mut preview_text = String::new();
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
                    if let Some(state) = self.history_preview.as_ref()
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
                CopyHistoryEntry::Text(text) => {
                    is_text_preview = true;
                    preview_title = "文字".to_owned();
                    preview_meta = history_text_meta(text);
                    preview_text = history_preview_text(text);
                }
            }
        }
        let preview = if is_text_preview {
            Some(HistoryPreviewContent::Text {
                text: &preview_text,
            })
        } else {
            image_preview.map(|(loading, bitmap)| HistoryPreviewContent::Image { bitmap, loading })
        };

        let choice_pending = self.history_choice_pending();
        let surface = HistoryPanelSurface {
            width: size.width,
            height: size.height,
            dpi,
            theme: self.theme,
            rows: &rows,
            scroll: self.history_scroll,
            selected: selected_index,
            hovered: self.history_hovered,
            pressed: self.history_pressed,
            clear_confirm: self.history_clear_confirm,
            clear_enabled: !self.copy_history.is_empty() && !choice_pending,
            delete_enabled: selected_index.is_some() && !choice_pending,
            pin_enabled: selected_index.is_some() && self.pending_pin_clipboard.is_none(),
            status: &self.history_status,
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
        self.hide_history_panel();
        self.history_selected = None;
        self.history_scroll = 0;
        self._history_window = None;
        self.history_handle = None;
    }
}

pub(in crate::app) fn history_panel_bounds() -> RectI {
    if let Ok(monitors) = enumerate_monitors() {
        if let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary) {
            return primary.bounds;
        }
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
