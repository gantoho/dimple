//! Copy history slice: history store, overlay panel, previews, thumbnails and actions.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use dimple_core::{Bitmap, PointI, RectI, RichTextDoc};
use dimple_render::{
    decode_dib, decode_png_scaled, encode_png, gaussian_blur_downsampled, render_rich_text_pin,
};
use dimple_win::app_ui::{
    CompactClipboardSurface, HISTORY_PREVIEW_ZOOM_STEP, HISTORY_THUMBNAIL_AREA_HEIGHT_DIP,
    HOME_RECENT_COUNT, HistoryAction, HistoryPanelRow, HistoryPanelSurface, HistoryPreviewContent,
    RecentCopyKind, RecentCopyView, clamp_history_preview_pan, clamp_history_preview_zoom,
    compact_clipboard_bounds_for, compact_clipboard_bounds_near, compact_clipboard_layout,
    history_edit_background, history_edit_layout, history_edit_scrollbar_thumb,
    history_edit_scrollbar_track, history_edit_text_color, history_panel_layout,
    history_preview_fit_rect, history_preview_viewport, history_scrollbar_geometry,
    history_search_input_rect, render_compact_clipboard, render_history_panel,
};
use dimple_win::capture_gdi::capture_monitor;
use dimple_win::clipboard::{self, ClipboardContent, ClipboardImageData, PublishError};
use dimple_win::history_menu::HistoryMenuChoice;
use dimple_win::layered::LayeredWindowSurface;
use dimple_win::monitor::{MonitorInfo, enumerate_monitors};
use dimple_win::os::{ComApartment, cursor_position, settle_desktop_composition};
use dimple_win::text_input;
use dimple_win::theme::Theme;
use dimple_win::window::{
    KeyModifiers, Window, WindowEvent, WindowEventKind, WindowHandle, foreground_input_anchor,
    foreground_paste_target, foreground_window_raw, send_paste_shortcut,
};
use dimple_win::window_elements::focused_input_anchor;

use crate::app::{
    App, Effect, MSG_CLIPBOARD_HISTORY_READY, MSG_HISTORY_ANCHOR_READY, MSG_HISTORY_BACKDROP_READY,
    MSG_HISTORY_COPY_READY, MSG_HISTORY_PREVIEW_READY, MSG_HISTORY_SAVE_READY,
    MSG_HISTORY_THUMBNAIL_READY, PendingSaveOwnership, Phase, SaveFailure, SaveResult,
    ScrollbarDrag, VK_C, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F, VK_HOME, VK_RETURN, VK_S,
    VK_UP, clear_pending_save_marker, discard_abandoned_save_result, io_error_summary,
    normalize_png_destination, save_png_bytes_to_temp_with_cancel, scale_dip,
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

/// Decoded thumbnails for the compact home-page recent rows stay small and
/// bounded independently of the history panel's larger row previews.
pub(in crate::app) const HOME_RECENT_THUMBNAIL_MAX_DIMENSION: u32 = 256;

/// Preview images decode at source resolution up to this side (ADR-0049).
pub(in crate::app) const HISTORY_PREVIEW_MAX_DECODE_DIMENSION: u32 = 4096;

/// Per-item persistence limits (ADR-0070). Larger entries may be used in the
/// current session as transient memory entries but are never written to disk.
pub(in crate::app) const HISTORY_SINGLE_IMAGE_MAX_BYTES: usize = 8 * 1024 * 1024;
pub(in crate::app) const HISTORY_SINGLE_TEXT_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Upper bound for pinned payload bytes, additionally clamped to the current
/// total history storage limit.
pub(in crate::app) const HISTORY_PINNED_MAX_BYTES: usize = 100 * 1024 * 1024;
/// Rough memory budget for transient, non-persisted payloads (ADR-0070).
pub(in crate::app) const HISTORY_TRANSIENT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Maximum characters rendered in the history panel's text preview.
pub(in crate::app) const HISTORY_PREVIEW_TEXT_MAX_CHARS: usize = 4000;

/// Maximum characters kept in one list-row summary before drawing.
pub(in crate::app) const HISTORY_ROW_SUMMARY_MAX_CHARS: usize = 120;

/// Content identity used by the copy history to deduplicate entries and skip
/// images that are currently pinned (ADR-0031).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::app) struct ImageFingerprint {
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) first: u64,
    pub(in crate::app) second: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::app) struct TextFingerprint {
    pub(in crate::app) bytes: u64,
    pub(in crate::app) first: u64,
    pub(in crate::app) second: u64,
}

pub(in crate::app) fn text_fingerprint(text: &str) -> TextFingerprint {
    let mut first = 0xcbf2_9ce4_8422_2325u64 ^ text.len() as u64;
    let mut second = 0x8422_2325_cbf2_9ce4u64 ^ first.rotate_left(29);
    let bytes = text.as_bytes();
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        let word = u64::from_le_bytes(word);
        first = (first ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        second =
            (second.rotate_left(13) ^ word.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_add(first);
    }
    let mut tail = 0u64;
    for (index, byte) in remainder.iter().enumerate() {
        tail |= u64::from(*byte) << (index * 8);
    }
    if !remainder.is_empty() {
        first = (first ^ tail).wrapping_mul(0x0000_0100_0000_01b3);
        second =
            (second.rotate_left(13) ^ tail.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_add(first);
    }
    TextFingerprint {
        bytes: text.len() as u64,
        first,
        second,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::app) enum HistoryKey {
    Image(ImageFingerprint),
    Text(TextFingerprint),
}

/// Per-entry retention metadata (ADR-0070). `captured_at` is Unix seconds;
/// pinned entries ignore age-based retention but still count toward the
/// shared storage and pinned budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct HistoryMeta {
    pub(in crate::app) captured_at: u64,
    pub(in crate::app) pinned: bool,
}

pub(in crate::app) fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Full text payload. Kept in memory for a freshly recorded/edited entry and
/// loaded on demand from its per-entry file after persistence.
#[derive(Clone)]
pub(in crate::app) struct TextPayload {
    pub(in crate::app) text: Arc<String>,
    /// Optional rich styling parsed from CF_HTML so previews, pins and
    /// clipboard round-trips keep syntax highlighting (ADR-0056).
    pub(in crate::app) rich: Option<Arc<RichTextDoc>>,
}

impl TextPayload {
    pub(in crate::app) fn stored_bytes(&self) -> usize {
        let rich_bytes = self.rich.as_ref().map_or(0, |doc| {
            doc.html_fragment.as_ref().map_or(0, String::len)
                + doc.spans.iter().map(|span| span.text.len()).sum::<usize>()
        });
        self.text.len().saturating_add(rich_bytes)
    }
}

#[derive(Clone)]
enum TextSource {
    Memory(Arc<TextPayload>),
    File {
        path: Arc<PathBuf>,
        cache: Arc<Mutex<Option<Arc<TextPayload>>>>,
    },
}

/// Text history entry with index-friendly metadata that can be read without
/// loading the full payload (ADR-0070).
#[derive(Clone)]
pub(in crate::app) struct HistoryText {
    summary: Arc<str>,
    chars: usize,
    lines: usize,
    stored_bytes: usize,
    rich: bool,
    fingerprint: TextFingerprint,
    source: TextSource,
}

impl HistoryText {
    pub(in crate::app) fn from_payload(payload: TextPayload) -> Self {
        let chars = payload.text.chars().count();
        let lines = if payload.text.is_empty() {
            1
        } else {
            payload.text.lines().count().max(1)
        };
        let summary = history_text_summary(payload.text.as_str(), HISTORY_ROW_SUMMARY_MAX_CHARS);
        let stored_bytes = payload.stored_bytes();
        let rich = payload.rich.is_some();
        let fingerprint = text_fingerprint(payload.text.as_str());
        Self {
            summary: Arc::from(summary),
            chars,
            lines,
            stored_bytes,
            rich,
            fingerprint,
            source: TextSource::Memory(Arc::new(payload)),
        }
    }

    pub(in crate::app) fn from_file(
        path: PathBuf,
        summary: String,
        chars: usize,
        lines: usize,
        stored_bytes: usize,
        rich: bool,
        fingerprint: TextFingerprint,
    ) -> Self {
        Self {
            summary: Arc::from(summary),
            chars,
            lines,
            stored_bytes,
            rich,
            fingerprint,
            source: TextSource::File {
                path: Arc::new(path),
                cache: Arc::new(Mutex::new(None)),
            },
        }
    }

    pub(in crate::app) fn load(&self) -> Result<Arc<TextPayload>, String> {
        match &self.source {
            TextSource::Memory(payload) => Ok(payload.clone()),
            TextSource::File { path, cache } => {
                if let Ok(guard) = cache.lock()
                    && let Some(payload) = guard.as_ref()
                {
                    return Ok(payload.clone());
                }
                let payload = super::history_persistence::load_text_payload(path)?;
                if let Ok(mut guard) = cache.lock() {
                    *guard = Some(payload.clone());
                }
                Ok(payload)
            }
        }
    }

    pub(in crate::app) fn clear_cache(&self) {
        if let TextSource::File { cache, .. } = &self.source
            && let Ok(mut guard) = cache.lock()
        {
            *guard = None;
        }
    }

    pub(in crate::app) fn set_file_source(&mut self, path: PathBuf) {
        self.source = TextSource::File {
            path: Arc::new(path),
            cache: Arc::new(Mutex::new(None)),
        };
    }

    pub(in crate::app) fn is_file(&self) -> bool {
        matches!(self.source, TextSource::File { .. })
    }

    pub(in crate::app) fn summary(&self) -> &str {
        &self.summary
    }

    pub(in crate::app) fn chars(&self) -> usize {
        self.chars
    }

    pub(in crate::app) fn lines(&self) -> usize {
        self.lines
    }

    pub(in crate::app) fn meta(&self) -> String {
        format!("{} 字 · {} 行", self.chars, self.lines)
    }

    pub(in crate::app) fn stored_bytes(&self) -> usize {
        self.stored_bytes
    }

    pub(in crate::app) fn has_rich(&self) -> bool {
        self.rich
    }

    pub(in crate::app) fn fingerprint(&self) -> TextFingerprint {
        self.fingerprint
    }
}

#[derive(Clone)]
enum PngSource {
    Memory(Arc<Vec<u8>>),
    File(Arc<PathBuf>),
}

/// PNG-compressed history image that can be either in memory or lazily read
/// from its content-addressed file (ADR-0070).
#[derive(Clone)]
pub(in crate::app) struct HistoryPng {
    len: usize,
    source: PngSource,
}

impl HistoryPng {
    pub(in crate::app) fn from_bytes(png: Arc<Vec<u8>>) -> Self {
        Self {
            len: png.len(),
            source: PngSource::Memory(png),
        }
    }

    pub(in crate::app) fn from_file(path: PathBuf, len: usize) -> Self {
        Self {
            len,
            source: PngSource::File(Arc::new(path)),
        }
    }

    pub(in crate::app) fn len(&self) -> usize {
        self.len
    }

    pub(in crate::app) fn load(&self) -> Result<Arc<Vec<u8>>, String> {
        match &self.source {
            PngSource::Memory(png) => Ok(png.clone()),
            PngSource::File(path) => {
                let png = std::fs::read(path.as_path())
                    .map_err(|error| format!("无法读取历史图片：{error}"))?;
                if png.len() != self.len {
                    return Err("历史图片文件大小与索引不一致".to_owned());
                }
                Ok(Arc::new(png))
            }
        }
    }

    pub(in crate::app) fn set_file_source(&mut self, path: PathBuf) {
        self.source = PngSource::File(Arc::new(path));
    }

    pub(in crate::app) fn is_file(&self) -> bool {
        matches!(self.source, PngSource::File(_))
    }
}

/// One re-pinnable clipboard payload. Images stay PNG-compressed while idle;
/// they are decoded on a CPU worker only when re-pinned.
#[derive(Clone)]
pub(in crate::app) enum CopyHistoryEntry {
    Image {
        png: HistoryPng,
        fingerprint: ImageFingerprint,
        meta: HistoryMeta,
    },
    Text {
        text: HistoryText,
        meta: HistoryMeta,
    },
}

#[derive(Clone, Default)]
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
    /// Loaded text payload for the selected text entry (ADR-0070). Images use
    /// only the decoded bitmap in `status`.
    pub(in crate::app) text: Option<Arc<TextPayload>>,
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

/// An in-progress image re-edit session entered from a history image entry.
/// The image editor reuses the capture/annotation overlay; this identifies the
/// history key and remembers the compact-panel paste target across hiding the
/// panel while the edit canvas is active.
#[derive(Clone)]
pub(in crate::app) struct HistoryImageEditState {
    pub(in crate::app) key: HistoryKey,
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

/// Small decoded previews for the home page's three recent-copy rows. Kept
/// separate from the history panel cache so closing the panel does not discard
/// the home previews, and bounded by `HOME_RECENT_COUNT` keys.
pub(in crate::app) enum HomeRecentThumbnailStatus {
    Loading,
    Ready(Arc<Bitmap>),
    Failed,
}

pub(in crate::app) struct HomeRecentThumbnailEntry {
    pub(in crate::app) key: ImageFingerprint,
    pub(in crate::app) status: HomeRecentThumbnailStatus,
}

type ClipboardImageRecord = (Arc<Vec<u8>>, ImageFingerprint);
type PreparedHistoryCopy = (Vec<u8>, Arc<Vec<u8>>);

/// In-flight normalization of an externally copied clipboard image into the
/// PNG representation stored by copy history (ADR-0056).
pub(in crate::app) struct PendingClipboardImage {
    pub(in crate::app) receiver: Receiver<Result<ClipboardImageRecord, String>>,
    pub(in crate::app) job: JobHandle,
}

/// In-flight copy of one history image back to the clipboard (ADR-0049).
pub(in crate::app) struct PendingHistoryCopy {
    pub(in crate::app) receiver: Receiver<Result<PreparedHistoryCopy, String>>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) key: HistoryKey,
    pub(in crate::app) sequence: u32,
}

/// One in-flight save of a history image's original PNG bytes. The byte
/// snapshot lives in the worker, so hiding the panel or removing the history
/// entry cannot invalidate a save that already started.
pub(in crate::app) struct PendingHistorySave {
    pub(in crate::app) receiver: Receiver<SaveResult>,
    pub(in crate::app) job: JobHandle,
    pub(in crate::app) ownership: PendingSaveOwnership,
    pub(in crate::app) destination: PathBuf,
}

/// Available native context-menu actions for one history row. Named fields
/// keep the growing menu state explicit; menu ordering lives in dimple-win.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct HistoryMenuAvailability {
    pub(in crate::app) is_image: bool,
    pub(in crate::app) allow_edit: bool,
    pub(in crate::app) allow_copy: bool,
    pub(in crate::app) allow_save_as: bool,
    pub(in crate::app) allow_pin: bool,
    pub(in crate::app) allow_delete: bool,
    pub(in crate::app) pinned: bool,
    pub(in crate::app) allow_toggle_pin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct HistoryPreviewDrag {
    pub(in crate::app) origin: PointI,
    pub(in crate::app) pan: PointI,
}

impl CopyHistoryEntry {
    pub(in crate::app) fn text(text: String, rich: Option<Arc<RichTextDoc>>) -> Self {
        Self::text_at(text, rich, now_unix_seconds())
    }

    pub(in crate::app) fn text_at(
        text: String,
        rich: Option<Arc<RichTextDoc>>,
        captured_at: u64,
    ) -> Self {
        Self::Text {
            text: HistoryText::from_payload(TextPayload {
                text: Arc::new(text),
                rich,
            }),
            meta: HistoryMeta {
                captured_at,
                pinned: false,
            },
        }
    }

    pub(in crate::app) fn from_text_payload(payload: TextPayload) -> Self {
        Self::Text {
            text: HistoryText::from_payload(payload),
            meta: HistoryMeta {
                captured_at: now_unix_seconds(),
                pinned: false,
            },
        }
    }

    pub(in crate::app) fn image(png: Arc<Vec<u8>>, fingerprint: ImageFingerprint) -> Self {
        Self::image_at(png, fingerprint, now_unix_seconds())
    }

    pub(in crate::app) fn image_at(
        png: Arc<Vec<u8>>,
        fingerprint: ImageFingerprint,
        captured_at: u64,
    ) -> Self {
        Self::Image {
            png: HistoryPng::from_bytes(png),
            fingerprint,
            meta: HistoryMeta {
                captured_at,
                pinned: false,
            },
        }
    }

    pub(in crate::app) fn key(&self) -> HistoryKey {
        match self {
            Self::Image { fingerprint, .. } => HistoryKey::Image(*fingerprint),
            Self::Text { text, .. } => HistoryKey::Text(text.fingerprint()),
        }
    }

    pub(in crate::app) fn matches_key(&self, key: &HistoryKey) -> bool {
        match (self, key) {
            (Self::Image { fingerprint, .. }, HistoryKey::Image(other)) => fingerprint == other,
            (Self::Text { text, .. }, HistoryKey::Text(other)) => text.fingerprint() == *other,
            _ => false,
        }
    }

    pub(in crate::app) fn stored_bytes(&self) -> usize {
        match self {
            Self::Image { png, .. } => png.len(),
            Self::Text { text, .. } => text.stored_bytes(),
        }
    }

    /// Per-item on-disk limit. Oversized entries may remain as transient
    /// in-memory entries for the current session (ADR-0070).
    pub(in crate::app) fn is_persistable(&self) -> bool {
        let bytes = self.stored_bytes();
        bytes > 0
            && bytes
                <= match self {
                    Self::Image { .. } => HISTORY_SINGLE_IMAGE_MAX_BYTES,
                    Self::Text { .. } => HISTORY_SINGLE_TEXT_MAX_BYTES,
                }
    }

    pub(in crate::app) fn captured_at(&self) -> u64 {
        self.meta().captured_at
    }

    pub(in crate::app) fn is_pinned(&self) -> bool {
        self.meta().pinned
    }

    pub(in crate::app) fn set_pinned(&mut self, pinned: bool) {
        match self {
            Self::Image { meta, .. } | Self::Text { meta, .. } => meta.pinned = pinned,
        }
    }

    #[cfg(test)]
    pub(in crate::app) fn set_captured_at(&mut self, captured_at: u64) {
        match self {
            Self::Image { meta, .. } | Self::Text { meta, .. } => meta.captured_at = captured_at,
        }
    }

    fn meta(&self) -> &HistoryMeta {
        match self {
            Self::Image { meta, .. } | Self::Text { meta, .. } => meta,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct HistoryRetention {
    pub(in crate::app) storage_bytes: usize,
    pub(in crate::app) pinned_bytes: usize,
    pub(in crate::app) retention_secs: u64,
    pub(in crate::app) transient_bytes: usize,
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

    pub(in crate::app) fn get_mut(&mut self, index: usize) -> Option<&mut CopyHistoryEntry> {
        self.entries.get_mut(index)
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

    /// Replaces the text entry at `index` in place. Budget/age eviction is
    /// applied separately by `apply_retention` (ADR-0070).
    pub(in crate::app) fn replace(&mut self, index: usize, entry: CopyHistoryEntry) -> bool {
        let Some(existing) = self.entries.get(index) else {
            return false;
        };
        let old_bytes = existing.stored_bytes();
        let new_bytes = entry.stored_bytes();
        if new_bytes == 0 {
            return false;
        }
        let pinned = existing.is_pinned();
        let mut entry = entry;
        if pinned && entry.is_persistable() {
            entry.set_pinned(true);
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
        if added == 0 {
            return;
        }
        let key = entry.key();
        let mut entry = entry;
        if let Some(index) = self
            .entries
            .iter()
            .position(|existing| existing.matches_key(&key))
            && let Some(removed) = self.entries.remove(index)
        {
            self.bytes = self.bytes.saturating_sub(removed.stored_bytes());
            if removed.is_pinned() {
                entry.set_pinned(true);
            }
        }
        self.bytes = self.bytes.saturating_add(added);
        self.entries.push_front(entry);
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

    pub(in crate::app) fn persisted_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.is_persistable())
            .map(CopyHistoryEntry::stored_bytes)
            .sum()
    }

    pub(in crate::app) fn pinned_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.is_pinned())
            .map(CopyHistoryEntry::stored_bytes)
            .sum()
    }

    /// Applies age, total-cap, pinned-cap and transient-memory policy. Returns
    /// true when at least one entry was removed.
    pub(in crate::app) fn apply_retention(&mut self, policy: &HistoryRetention, now: u64) -> bool {
        let before_len = self.entries.len();
        let cutoff = now.saturating_sub(policy.retention_secs);
        let mut drop = HashSet::new();
        for entry in &self.entries {
            if !entry.is_pinned() && entry.captured_at() < cutoff {
                drop.insert(entry.key());
            }
        }

        let pinned_cap = policy.pinned_bytes.min(policy.storage_bytes);
        let mut pinned_used = 0usize;
        for entry in &self.entries {
            if !entry.is_pinned() || drop.contains(&entry.key()) {
                continue;
            }
            let bytes = entry.stored_bytes();
            if !entry.is_persistable()
                || pinned_used.saturating_add(bytes) > pinned_cap
                || pinned_used.saturating_add(bytes) > policy.storage_bytes
            {
                drop.insert(entry.key());
            } else {
                pinned_used = pinned_used.saturating_add(bytes);
            }
        }

        let auto_cap = policy.storage_bytes.saturating_sub(pinned_used);
        let mut auto_used = 0usize;
        for entry in &self.entries {
            if entry.is_pinned() || drop.contains(&entry.key()) || !entry.is_persistable() {
                continue;
            }
            let bytes = entry.stored_bytes();
            if auto_used.saturating_add(bytes) <= auto_cap {
                auto_used = auto_used.saturating_add(bytes);
            } else {
                drop.insert(entry.key());
            }
        }
        if !drop.is_empty() {
            self.entries.retain(|entry| !drop.contains(&entry.key()));
        }

        let mut transient_used: usize = self
            .entries
            .iter()
            .filter(|entry| !entry.is_persistable())
            .map(CopyHistoryEntry::stored_bytes)
            .sum();
        if transient_used > policy.transient_bytes {
            let mut index = self.entries.len();
            while index > 0 && transient_used > policy.transient_bytes {
                index -= 1;
                if !self.entries[index].is_persistable() {
                    transient_used =
                        transient_used.saturating_sub(self.entries[index].stored_bytes());
                    self.entries.remove(index);
                }
            }
        }
        self.bytes = self
            .entries
            .iter()
            .map(CopyHistoryEntry::stored_bytes)
            .sum();
        self.entries.len() != before_len
    }

    pub(in crate::app) fn clear_text_caches_except(&self, keep: Option<&HistoryKey>) {
        for entry in &self.entries {
            if let CopyHistoryEntry::Text { text, .. } = entry
                && keep.is_none_or(|key| !entry.matches_key(key))
            {
                text.clear_cache();
            }
        }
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
    pub(in crate::app) fn history_retention_policy(&self) -> HistoryRetention {
        let storage_mb =
            crate::config::normalize_history_storage_mb(self.context.config.history_storage_mb);
        let retention_days = crate::config::normalize_history_retention_days(
            self.context.config.history_retention_days,
        );
        let storage_bytes = usize::from(storage_mb).saturating_mul(1024 * 1024);
        HistoryRetention {
            storage_bytes,
            pinned_bytes: HISTORY_PINNED_MAX_BYTES.min(storage_bytes),
            retention_secs: u64::from(retention_days).saturating_mul(24 * 60 * 60),
            transient_bytes: HISTORY_TRANSIENT_MAX_BYTES,
        }
    }

    pub(in crate::app) fn history_usage_text(&self) -> String {
        let policy = self.history_retention_policy();
        format!(
            "已用 {} / {} · 固定 {}",
            format_history_bytes(self.history.store.persisted_bytes()),
            format_history_bytes(policy.storage_bytes),
            format_history_bytes(self.history.store.pinned_bytes())
        )
    }

    /// Applies the configured age/capacity/pinned/transient policy and keeps
    /// selection, preview and scroll state consistent with removals.
    pub(in crate::app) fn apply_copy_history_retention(&mut self, now: u64) -> bool {
        let policy = self.history_retention_policy();
        let removed = self.history.store.apply_retention(&policy, now);
        if removed {
            if self
                .history
                .pending_copy
                .as_ref()
                .is_some_and(|pending| self.history.store.index_of(&pending.key).is_none())
            {
                self.cancel_history_copy();
            }
            let pending_edit_removed = self
                .history
                .pending_image_edit
                .as_ref()
                .is_some_and(|key| self.history.store.index_of(key).is_none());
            if pending_edit_removed {
                self.cancel_pending_history_image_edit();
            }
            let edit_removed = self
                .history
                .edit
                .as_ref()
                .is_some_and(|state| self.history.store.index_of(&state.key).is_none());
            if edit_removed {
                self.drop_history_edit();
            }
            if self.history.visible {
                self.refresh_history_matches();
                let previous = self.history.selected.clone();
                self.reconcile_history_selection();
                if self
                    .history
                    .pending_image_edit
                    .as_ref()
                    .is_some_and(|key| self.history.selected.as_ref() != Some(key))
                {
                    self.cancel_pending_history_image_edit();
                }
                if self.history.selected != previous || self.history_selected_index().is_none() {
                    self.reset_history_preview_view();
                    self.start_history_preview();
                }
                if let Some(visible) = self.history_selected_visible_index() {
                    self.ensure_history_index_visible(visible);
                }
                self.clamp_history_scroll();
                self.sync_history_thumbnails();
                self.invalidate_history_panel();
            }
            self.invalidate_main();
        }
        removed
    }

    /// Persists the current bounded history when recording is enabled, or
    /// removes any persisted copy when recording is disabled (ADR-0069).
    pub(in crate::app) fn persist_copy_history(&mut self) {
        let data_dir = self.context.paths.data_dir.clone();
        let result = if self.context.config.record_copy_history {
            super::history_persistence::save_history(&data_dir, &mut self.history.store)
        } else {
            super::history_persistence::clear_history(&data_dir)
        };
        if let Err(error) = result {
            log::warn!("failed to persist copy history: {error}");
        }
    }

    /// Removes the on-disk history copy while leaving the current in-memory
    /// entries usable for the rest of this session.
    pub(in crate::app) fn clear_persisted_copy_history(&self) {
        if let Err(error) = super::history_persistence::clear_history(&self.context.paths.data_dir)
        {
            log::warn!("failed to clear persisted copy history: {error}");
        }
    }

    /// Content-bearing views of the newest in-memory copy-history entries for
    /// the home page (ADR-0067, ADR-0077): text entries show their stored
    /// one-line summary; image entries carry a lazily decoded thumbnail when
    /// ready and remain metadata-only while it loads or fails.
    pub(in crate::app) fn home_recent_views(&self, limit: usize) -> Vec<RecentCopyView> {
        self.history
            .store
            .entries
            .iter()
            .take(limit.min(HOME_RECENT_COUNT))
            .map(|entry| match entry {
                CopyHistoryEntry::Image {
                    png,
                    fingerprint,
                    meta,
                } => {
                    let thumbnail = self.history.home_thumbnails.iter().find_map(|entry| {
                        if entry.key != *fingerprint {
                            return None;
                        }
                        match &entry.status {
                            HomeRecentThumbnailStatus::Ready(bitmap) => Some(Arc::clone(bitmap)),
                            HomeRecentThumbnailStatus::Loading
                            | HomeRecentThumbnailStatus::Failed => None,
                        }
                    });
                    RecentCopyView {
                        kind: RecentCopyKind::Image,
                        title: format!("图片 · {} × {}", fingerprint.width, fingerprint.height),
                        subtitle: format!(
                            "{}PNG · {}",
                            if meta.pinned { "已固定 · " } else { "" },
                            format_history_bytes(png.len())
                        ),
                        thumbnail,
                    }
                }
                CopyHistoryEntry::Text { text, meta } => {
                    let summary = text.summary();
                    RecentCopyView {
                        kind: RecentCopyKind::Text,
                        title: if summary.is_empty() {
                            "（空白文字）".to_owned()
                        } else {
                            summary.to_owned()
                        },
                        subtitle: format!(
                            "{}文字 · {}",
                            if meta.pinned { "已固定 · " } else { "" },
                            text.meta()
                        ),
                        thumbnail: None,
                    }
                }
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
        self.history.select_latest_on_open = false;
        self.history.selected = Some(key);
        self.history.scroll = index;
        self.open_history_panel();
    }

    /// Called after the capture overlay that edited a history image returns
    /// to idle. Reopens the panel with the edited (or original) entry selected.
    pub(in crate::app) fn reopen_history_after_image_edit(&mut self) {
        let Some(state) = self.reopen_history_after_edit.take() else {
            return;
        };
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        self.history.pending_image_edit = None;
        self.history.select_latest_on_open = false;
        if self.history.store.index_of(&state.key).is_some() {
            self.history.selected = Some(state.key);
        }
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
        if self.apply_copy_history_retention(now_unix_seconds()) {
            self.persist_copy_history();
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
            self.set_history_clear_confirm(false);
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
        self.set_history_clear_confirm(false);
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
                        .or_else(|| preferred_history_monitor(&monitors, cursor_position().ok()));
                    match chosen {
                        Some(monitor) => (monitor.work_area, monitor.dpi.max(96)),
                        None => (history_panel_bounds(), handle_dpi),
                    }
                }
                Err(_) => (history_panel_bounds(), handle_dpi),
            };
            let visible = self.history_visible_len();
            return match anchor {
                Some(anchor) => compact_clipboard_bounds_near(work_area, dpi, visible, anchor),
                None => compact_clipboard_bounds_for(work_area, dpi, visible),
            };
        }
        if self.history.visible
            && let Some(bounds) = self.history.bounds
        {
            return bounds;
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
                    .find(|monitor| monitor.bounds == bounds)
                    .ok_or_else(|| "目标显示器范围已变化".to_owned())?;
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
        let fallback_bounds = history_panel_bounds();
        let (bounds, backdrop) = match result {
            Ok(backdrop)
                if enumerate_monitors().is_ok_and(|monitors| {
                    monitors
                        .iter()
                        .any(|monitor| monitor.bounds == backdrop.bounds)
                }) =>
            {
                (backdrop.bounds, Some(backdrop))
            }
            Ok(backdrop) => {
                log::warn!(
                    "discarded history backdrop for stale monitor bounds: {:?}",
                    backdrop.bounds
                );
                (fallback_bounds, None)
            }
            Err(error) => {
                log::warn!("failed to prepare history backdrop: {error}");
                (fallback_bounds, None)
            }
        };
        self.history.backdrop = backdrop;
        self.show_history_panel_after_backdrop(bounds);
    }

    pub(in crate::app) fn show_history_panel_after_backdrop(&mut self, bounds: RectI) {
        let Some(handle) = self.history.handle else {
            return;
        };
        if !handle.is_valid() {
            return;
        }
        self.drop_history_search();
        let _ = handle.move_to(bounds);
        self.history.visible = true;
        self.history.bounds = (!self.history.compact).then_some(bounds);
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.set_history_clear_confirm(false);
        self.history.close_after_copy = false;
        self.history.status.clear();
        if !self.history.compact {
            self.history.status = self.history_usage_text();
        }
        self.reset_history_preview_view();
        self.prepare_history_selection_for_open();
        self.clamp_history_scroll();
        self.start_history_preview();
        self.sync_history_thumbnails();
        self.history.activated = false;
        handle.show_restored();
        if !handle.activate()
            && let Some(host) = self.shell.tray_menu_host.as_ref().map(Window::handle)
        {
            let _ = host.activate();
            let _ = handle.activate();
        }
        let _ = handle.focus();
        self.ensure_history_search_input();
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

    fn drop_history_search_input(&mut self) {
        if let Some(input) = self.history.search_input.take()
            && let Err(error) = input.destroy()
        {
            log::warn!("failed to release history search input: {error}");
        }
    }

    pub(in crate::app) fn drop_history_search(&mut self) {
        self.drop_history_search_input();
        self.history.search_query.clear();
        self.history.search_matches = None;
    }

    fn history_search_screen_rect(&self) -> Option<RectI> {
        let layout = self.history_layout()?;
        let handle = self.history.handle?;
        let dpi = handle.dpi().max(96);
        let input = history_search_input_rect(&layout, dpi);
        let bounds = self.history_bounds();
        Some(RectI::new(
            bounds.left.saturating_add(input.left),
            bounds.top.saturating_add(input.top),
            bounds.left.saturating_add(input.right),
            bounds.top.saturating_add(input.bottom),
        ))
    }

    /// Creates or repositions the native single-line search EDIT over the
    /// rendered header field. Native IME composition is owned by this popup so
    /// the self-drawn history window itself can keep suppressing IME.
    pub(in crate::app) fn ensure_history_search_input(&mut self) {
        if !self.history.visible || self.history.edit.is_some() {
            return;
        }
        let Some(handle) = self.history.handle else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        if let Some(input) = self.history.search_input.as_ref() {
            if let Some(rect) = self.history_search_screen_rect() {
                input.move_to(rect);
            }
            return;
        }
        let Some(rect) = self.history_search_screen_rect() else {
            return;
        };
        let dpi = handle.dpi().max(96);
        let theme = if self.history.compact {
            self.shell.theme
        } else {
            Theme::Dark
        };
        let colors = text_input::BoxedInputColors {
            text_argb: history_edit_text_color(theme),
            background_argb: history_edit_background(theme),
            scrollbar_track_argb: history_edit_scrollbar_track(theme),
            scrollbar_thumb_argb: history_edit_scrollbar_thumb(theme),
        };
        let font_px = scale_dip(13, dpi).max(10);
        match text_input::TextInput::create_search(
            handle,
            rect,
            font_px,
            colors,
            main_handle,
            self.message_token,
        ) {
            Ok(input) => {
                if !self.history.search_query.is_empty()
                    && let Err(error) = input.set_text(&self.history.search_query)
                {
                    log::warn!("failed to restore history search text: {error}");
                }
                self.history.search_input = Some(input);
            }
            Err(error) => {
                log::warn!("failed to open history search input: {error}");
                self.history.status = format!("无法打开搜索框：{error}");
            }
        }
    }

    pub(in crate::app) fn restore_history_focus(&mut self) {
        if let Some(handle) = self.history.handle
            && self.history.visible
        {
            let _ = handle.activate();
            let _ = handle.focus();
            self.ensure_history_search_input();
            let _ = handle.focus();
        }
    }

    pub(in crate::app) fn on_history_search_changed(&mut self) {
        let Some(input) = self.history.search_input.as_ref() else {
            return;
        };
        let query = input.text();
        self.apply_history_search_query(query);
    }

    pub(in crate::app) fn on_history_search_commit(&mut self) {
        if self.history.compact {
            self.begin_compact_history_copy();
        } else {
            self.try_pin_history_selected();
        }
    }

    pub(in crate::app) fn on_history_search_cancel(&mut self) {
        if self.history.search_query.trim().is_empty() {
            self.hide_history_panel();
            return;
        }
        if let Some(input) = self.history.search_input.as_ref()
            && let Err(error) = input.set_text("")
        {
            log::warn!("failed to clear history search input: {error}");
        }
        self.apply_history_search_query(String::new());
        self.restore_history_focus();
    }

    pub(in crate::app) fn on_history_search_blur(&mut self) {
        if !self.history.visible || !self.history.compact || !self.history.activated {
            return;
        }
        let Some(handle) = self.history.handle else {
            return;
        };
        let foreground = foreground_window_raw();
        let owned_foreground = foreground == handle.raw_handle()
            || self
                .history
                .search_input
                .as_ref()
                .is_some_and(|input| foreground == input.raw_hwnd());
        if !owned_foreground {
            self.hide_history_panel();
        }
    }

    pub(in crate::app) fn cancel_history_edit(&mut self, restore_focus: bool) {
        self.drop_history_edit();
        if restore_focus {
            self.restore_history_focus();
        }
        self.invalidate_history_panel();
    }

    fn cancel_pending_history_image_edit(&mut self) {
        if self.history.pending_image_edit.take().is_some()
            && self.history.status == "正在准备图片编辑…"
        {
            self.history.status.clear();
        }
    }

    fn request_history_image_edit(&mut self, key: HistoryKey) {
        if self.exiting
            || !self.history.visible
            || self.history.edit.is_some()
            || self.history_choice_pending()
            || self.history.pending_image_edit.is_some()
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
        if let Some(state) = self.history.preview.as_ref()
            && state.key == key
            && let HistoryPreviewStatus::Ready(bitmap) = &state.status
        {
            let bitmap = bitmap.clone();
            self.begin_history_image_edit(key, bitmap);
            return;
        }
        self.history.pending_image_edit = Some(key);
        self.history.status = "正在准备图片编辑…".to_owned();
        self.start_history_preview();
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn start_history_edit(&mut self) {
        if self.exiting
            || !self.history.visible
            || self.history.edit.is_some()
            || self.history_choice_pending()
            || self.history.pending_image_edit.is_some()
        {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        let text = match entry {
            CopyHistoryEntry::Text { text, .. } => text,
            CopyHistoryEntry::Image { fingerprint, .. } => {
                let key = HistoryKey::Image(fingerprint);
                self.set_history_clear_confirm(false);
                self.history.status.clear();
                self.request_history_image_edit(key);
                return;
            }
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
        let colors = text_input::BoxedInputColors {
            text_argb: history_edit_text_color(theme),
            background_argb: history_edit_background(theme),
            scrollbar_track_argb: history_edit_scrollbar_track(theme),
            scrollbar_thumb_argb: history_edit_scrollbar_thumb(theme),
        };
        let input = match text_input::TextInput::create_box(
            handle,
            input_bounds,
            font_px,
            colors,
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
        let Ok(payload) = text.load() else {
            log::warn!("failed to load history text for editing");
            let _ = input.destroy();
            self.history.status = "无法载入待编辑文字。".to_owned();
            self.invalidate_history_panel();
            return;
        };
        if let Err(error) = input.set_text(payload.text.as_str()) {
            log::warn!("failed to pre-fill history text editor: {error}");
            let _ = input.destroy();
            self.history.status = "无法载入待编辑文字。".to_owned();
            self.invalidate_history_panel();
            return;
        }
        self.drop_history_search_input();
        self.history.edit = Some(HistoryEditState {
            key: HistoryKey::Text(text.fingerprint()),
            input,
        });
        if let Some(state) = self.history.edit.as_ref() {
            state.input.focus();
        }
        self.history.hovered = None;
        self.history.pressed = None;
        self.set_history_clear_confirm(false);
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
        let Ok(payload) = text.load() else {
            self.drop_history_edit();
            self.history.status = "无法载入待编辑文字。".to_owned();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        };
        if new_text == payload.text.as_str() {
            self.drop_history_edit();
            self.history.status = "文字未修改。".to_owned();
            self.restore_history_focus();
            self.invalidate_history_panel();
            return;
        }
        let new_key = HistoryKey::Text(text_fingerprint(&new_text));
        let new_rich = payload
            .rich
            .as_deref()
            .and_then(|doc| doc.with_edited_text(payload.text.as_str(), &new_text))
            .map(Arc::new);
        let new_entry = CopyHistoryEntry::text(new_text, new_rich);
        let new_bytes = new_entry.stored_bytes();
        if new_bytes == 0 || new_bytes > HISTORY_TRANSIENT_MAX_BYTES {
            self.queue_alert(
                "Dimple 复制历史",
                "编辑后的文字过大，无法保存；请缩短内容后重试。",
            );
            return;
        }
        self.drop_history_edit();
        let mut saved_summary;
        if let Some(other) = self.history.store.index_of(&new_key)
            && other != index
        {
            self.history.store.remove(index);
            self.refresh_history_matches();
            self.history.selected = Some(new_key.clone());
            self.reconcile_history_selection();
            self.reset_history_preview_view();
            if let Some(visible) = self.history_selected_visible_index() {
                self.ensure_history_index_visible(visible);
            }
            self.start_history_preview();
            saved_summary = Some("已合并相同文字记录");
        } else if self.history.store.replace(index, new_entry) {
            self.refresh_history_matches();
            self.history.selected = Some(new_key.clone());
            self.reconcile_history_selection();
            self.reset_history_preview_view();
            if let Some(visible) = self.history_selected_visible_index() {
                self.ensure_history_index_visible(visible);
            }
            self.start_history_preview();
            saved_summary = Some("已保存文字编辑");
        } else {
            saved_summary = None;
            self.history.status = "保存文字编辑失败。".to_owned();
        }
        if saved_summary.is_some() {
            self.apply_copy_history_retention(now_unix_seconds());
            if self.history.store.index_of(&new_key).is_none() {
                saved_summary = None;
                self.history.status = "编辑后的文字超出当前临时历史预算，未保留。".to_owned();
            }
        }
        let mut edited_text_copied = false;
        if let Some(summary) = saved_summary {
            match self.publish_edited_history_text(&new_key) {
                Ok(()) => {
                    self.history.status = format!("{summary}并复制到剪贴板。");
                    edited_text_copied = true;
                }
                Err(error) => {
                    self.history.status = format!("{summary}；{error}。");
                }
            }
        }
        self.restore_history_focus();
        self.invalidate_history_panel();
        self.invalidate_main();
        self.persist_copy_history();
        if edited_text_copied && self.history.compact && self.history.paste_target.is_some() {
            self.finish_compact_history_paste();
        }
        log::info!("history text edit committed");
    }

    fn publish_edited_history_text(&mut self, key: &HistoryKey) -> Result<(), String> {
        if self.exiting {
            return Err("应用正在退出，未写入剪贴板".to_owned());
        }
        let Some(index) = self.history.store.index_of(key) else {
            return Err("找不到已编辑的条目".to_owned());
        };
        let Some(CopyHistoryEntry::Text { text, .. }) = self.history.store.get(index).cloned()
        else {
            return Err("已编辑的条目不是文字".to_owned());
        };
        let payload = text.load()?;
        let Some(main_handle) = self.shell.main_handle else {
            return Err("主窗口不可用，未写入剪贴板".to_owned());
        };
        let sequence = clipboard::sequence_number();
        match clipboard::publish_text_with_html(
            main_handle,
            sequence,
            payload.text.as_str(),
            payload.rich.as_deref(),
        ) {
            Ok(()) => {
                self.mark_own_clipboard();
                Ok(())
            }
            Err(PublishError::Changed) => Err("剪贴板已变化，未覆盖".to_owned()),
            Err(PublishError::Platform(error)) => Err(format!("写入剪贴板失败：{error}")),
        }
    }

    pub(in crate::app) fn hide_history_panel(&mut self) {
        self.drop_history_edit();
        self.drop_history_search();
        if let Some(handle) = self.history.handle {
            handle.hide();
        }
        self.cancel_history_anchor_query();
        self.history.visible = false;
        self.history.activated = false;
        self.history.bounds = None;
        self.history.compact = false;
        self.history.close_after_copy = false;
        self.history.paste_target = None;
        self.history.input_anchor = None;
        self.history.scroll_drag = None;
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.set_history_clear_confirm(false);
        self.history.status.clear();
        self.history.pending_image_edit = None;
        self.reset_history_preview_view();
        self.cancel_history_copy();
        self.history.close_after_copy = false;
        self.cancel_history_preview();
        self.cancel_history_backdrop();
        self.cancel_history_thumbnails();
        self.history.surface = None;
        self.history.store.clear_text_caches_except(None);
    }

    pub(in crate::app) fn reposition_history_panel(&mut self) {
        let bounds = self.history_bounds();
        if self.history.visible && !self.history.compact {
            self.history.bounds = Some(bounds);
        }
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
        if self.history.edit.is_none()
            && let Some(input) = self.history.search_input.as_ref()
            && let Some(rect) = self.history_search_screen_rect()
        {
            input.move_to(rect);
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

    /// Number of rows currently exposed to layout, keyboard and actions:
    /// the filtered match count while searching, otherwise the full store.
    pub(in crate::app) fn history_visible_len(&self) -> usize {
        self.history
            .search_matches
            .as_ref()
            .map_or(self.history.store.len(), Vec::len)
    }

    pub(in crate::app) fn history_searching(&self) -> bool {
        self.history.search_matches.is_some()
    }

    fn history_raw_index(&self, visible_index: usize) -> Option<usize> {
        match self.history.search_matches.as_ref() {
            Some(matches) => matches.get(visible_index).copied(),
            None => (visible_index < self.history.store.len()).then_some(visible_index),
        }
    }

    fn history_visible_index_of_raw(&self, raw_index: usize) -> Option<usize> {
        match self.history.search_matches.as_ref() {
            Some(matches) => matches.iter().position(|index| *index == raw_index),
            None => (raw_index < self.history.store.len()).then_some(raw_index),
        }
    }

    pub(in crate::app) fn history_visible_index_of_key(&self, key: &HistoryKey) -> Option<usize> {
        let raw = self.history.store.index_of(key)?;
        self.history_visible_index_of_raw(raw)
    }

    fn history_visible_raw_indices(&self, start: usize, count: usize) -> Vec<usize> {
        let end = start.saturating_add(count).min(self.history_visible_len());
        (start.min(end)..end)
            .filter_map(|index| self.history_raw_index(index))
            .collect()
    }

    fn history_entry_matches_query(entry: &CopyHistoryEntry, query_lower: &str) -> bool {
        match entry {
            CopyHistoryEntry::Image {
                png,
                fingerprint,
                meta,
            } => {
                let pinned = if meta.pinned { "已固定 " } else { "" };
                let haystack = format!(
                    "{pinned}图片 {} × {} PNG {}",
                    fingerprint.width,
                    fingerprint.height,
                    format_history_bytes(png.len())
                );
                haystack.to_lowercase().contains(query_lower)
            }
            CopyHistoryEntry::Text { text, meta } => {
                let pinned = if meta.pinned { "已固定 " } else { "" };
                let haystack = format!("{pinned}文字 {} {}", text.summary(), text.meta());
                if haystack.to_lowercase().contains(query_lower) {
                    return true;
                }
                // Search the complete copied text, not only the 120-character
                // row summary. Persisted payloads populate the existing lazy
                // text cache for the duration of this panel session.
                text.load()
                    .is_ok_and(|payload| payload.text.to_lowercase().contains(query_lower))
            }
        }
    }

    /// Rebuilds the visible raw-index map from `search_query`. An empty or
    /// whitespace-only query clears the filter and exposes the full store.
    pub(in crate::app) fn refresh_history_matches(&mut self) {
        let query = self.history.search_query.trim().to_lowercase();
        if query.is_empty() {
            self.history.search_matches = None;
            return;
        }
        let matches = self
            .history
            .store
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                Self::history_entry_matches_query(entry, &query).then_some(index)
            })
            .collect();
        self.history.search_matches = Some(matches);
    }

    /// Applies a new live query, resets scroll/hover, re-selects the first
    /// visible match when needed and keeps preview/thumbnail work in sync.
    pub(in crate::app) fn apply_history_search_query(&mut self, query: String) {
        self.history.search_query = query;
        self.refresh_history_matches();
        self.history.scroll = 0;
        self.history.scroll_drag = None;
        self.history.hovered = None;
        self.history.pressed = None;
        self.history.backdrop_pressed = false;
        self.set_history_clear_confirm(false);
        let previous = self.history.selected.clone();
        self.reconcile_history_selection();
        if self.history.selected != previous {
            self.cancel_pending_history_image_edit();
            self.reset_history_preview_view();
        }
        if self.history_selected_index().is_some() {
            let preview_matches_selection = self
                .history
                .preview
                .as_ref()
                .is_some_and(|preview| self.history.selected.as_ref() == Some(&preview.key));
            if self.history.selected != previous || !preview_matches_selection {
                self.start_history_preview();
            }
        } else {
            self.cancel_history_preview();
        }
        if self.history.visible && self.history.compact {
            self.reposition_history_panel();
        } else {
            self.clamp_history_scroll();
        }
        self.sync_history_thumbnails();
        self.invalidate_history_panel();
    }

    /// Applies the remembered-selection rule at panel open: a record added
    /// while hidden selects the newest entry; otherwise the previous key stays
    /// selected if it still exists, falling back to the newest entry.
    pub(in crate::app) fn prepare_history_selection_for_open(&mut self) {
        if self.history.select_latest_on_open {
            self.history.select_latest_on_open = false;
            self.history.selected = self.history.store.key_at(0);
            self.history.scroll = 0;
            return;
        }
        self.reconcile_history_selection();
    }

    pub(in crate::app) fn history_layout(&self) -> Option<dimple_win::app_ui::HistoryPanelLayout> {
        let handle = self.history.handle?;
        let size = handle.client_size().ok()?;
        let count = self.history_visible_len();
        if self.history.compact {
            Some(compact_clipboard_layout(
                size.width,
                size.height,
                handle.dpi(),
                count,
                self.history.scroll,
                self.history.clear_confirm,
            ))
        } else {
            Some(history_panel_layout(
                size.width,
                size.height,
                handle.dpi(),
                count,
                self.history.scroll,
                self.history.clear_confirm,
                self.history.preview_zoom,
            ))
        }
    }

    pub(in crate::app) fn history_hit_test(&self, x: i32, y: i32) -> Option<HistoryAction> {
        let layout = self.history_layout()?;
        match layout.hit_test(PointI::new(x, y))? {
            HistoryAction::Select(index) if index >= self.history_visible_len() => None,
            action => Some(action),
        }
    }

    pub(in crate::app) fn history_is_backdrop_point(&self, x: i32, y: i32) -> bool {
        self.history_layout()
            .is_some_and(|layout| layout.is_backdrop_point(PointI::new(x, y)))
    }

    pub(in crate::app) fn history_selected_index(&self) -> Option<usize> {
        let key = self.history.selected.as_ref()?;
        let raw = self.history.store.index_of(key)?;
        self.history_visible_index_of_raw(raw)?;
        Some(raw)
    }

    pub(in crate::app) fn history_selected_visible_index(&self) -> Option<usize> {
        let key = self.history.selected.as_ref()?;
        self.history_visible_index_of_key(key)
    }

    pub(in crate::app) fn history_choice_pending(&self) -> bool {
        self.pin_ui
            .pending_request
            .as_ref()
            .is_some_and(|pending| pending.source == PinRequestSource::HistoryChoice)
    }

    pub(in crate::app) fn reconcile_history_selection(&mut self) {
        if self.history_selected_index().is_some() {
            return;
        }
        if let Some(first_raw) = self.history_raw_index(0) {
            self.history.selected = self.history.store.key_at(first_raw);
            return;
        }
        if self.history.search_matches.is_none() {
            self.history.selected = self.history.store.key_at(0);
        }
        // While filtering with zero matches, keep a still-existing previous
        // key hidden so clearing the query can restore it.
    }

    pub(in crate::app) fn clamp_history_scroll(&mut self) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.history_visible_len().saturating_sub(visible);
        if self.history.scroll > max_scroll {
            self.history.scroll = max_scroll;
        }
    }

    pub(in crate::app) fn ensure_history_index_visible(&mut self, index: usize) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let previous_scroll = self.history.scroll;
        let visible = layout.visible_rows().max(1);
        if index < self.history.scroll {
            self.history.scroll = index;
        } else if index >= self.history.scroll.saturating_add(visible) {
            self.history.scroll = index.saturating_add(1).saturating_sub(visible);
        }
        self.clamp_history_scroll();
        if self.history.scroll != previous_scroll && self.history.visible {
            self.sync_history_thumbnails();
        }
    }

    pub(in crate::app) fn select_history_entry(&mut self, index: usize) {
        let Some(raw_index) = self.history_raw_index(index) else {
            return;
        };
        let Some(key) = self.history.store.key_at(raw_index) else {
            return;
        };
        let changed = self.history.selected.as_ref() != Some(&key);
        self.set_history_clear_confirm(false);
        self.history.status.clear();
        if changed {
            self.history.pending_image_edit = None;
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
        let max_scroll = self.history_visible_len().saturating_sub(visible);
        let next = (self.history.scroll as i64 + i64::from(delta_rows)).clamp(0, max_scroll as i64)
            as usize;
        if next != self.history.scroll {
            self.history.scroll = next;
            self.history.hovered = None;
            self.history.pressed = None;
            self.history.backdrop_pressed = false;
            self.sync_history_thumbnails();
            self.invalidate_history_panel();
        }
    }

    pub(in crate::app) fn invoke_history_action(&mut self, action: HistoryAction) {
        match action {
            HistoryAction::Close => self.hide_history_panel(),
            HistoryAction::Clear => self.on_history_clear_action(),
            HistoryAction::Select(index) => {
                if index < self.history_visible_len() {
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

    fn set_history_clear_confirm(&mut self, confirm: bool) {
        if self.history.clear_confirm == confirm {
            return;
        }
        self.history.clear_confirm = confirm;
        self.sync_history_search_input_bounds();
    }

    /// The confirm label widens the clear button and shrinks the header search
    /// field. Keep the native search EDIT aligned with the new field bounds so
    /// it cannot cover the left edge of the confirmation button.
    fn sync_history_search_input_bounds(&mut self) {
        if self.history.edit.is_some() {
            return;
        }
        let Some(input) = self.history.search_input.as_ref() else {
            return;
        };
        let Some(rect) = self.history_search_screen_rect() else {
            return;
        };
        if input.bounds().ok() != Some(rect) {
            input.move_to(rect);
        }
    }

    pub(in crate::app) fn on_history_clear_action(&mut self) {
        if self.history_choice_pending() || self.history.store.is_empty() {
            return;
        }
        if !self.history.clear_confirm {
            self.set_history_clear_confirm(true);
            self.invalidate_history_panel();
            return;
        }
        self.set_history_clear_confirm(false);
        self.history.store.clear();
        self.refresh_history_matches();
        self.cancel_pending_history_image_edit();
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
        self.persist_copy_history();
        log::info!("copy history cleared");
    }

    pub(in crate::app) fn delete_history_selected(&mut self) {
        if self.history_choice_pending() {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(selected_visible) = self.history_selected_visible_index() else {
            return;
        };
        let selected_key = self.history.store.key_at(index);
        if self.history.store.remove(index).is_none() {
            return;
        }
        self.refresh_history_matches();
        if self
            .history
            .pending_copy
            .as_ref()
            .is_some_and(|pending| Some(&pending.key) == selected_key.as_ref())
        {
            self.cancel_history_copy();
        }
        self.cancel_pending_history_image_edit();
        self.set_history_clear_confirm(false);
        self.history.status.clear();
        self.reset_history_preview_view();
        let remaining = self.history_visible_len();
        match history_next_selection(selected_visible, remaining) {
            None => {
                self.history.selected = None;
                self.history.scroll = 0;
                self.cancel_history_preview();
            }
            Some(next_visible) => {
                self.history.selected = self
                    .history_raw_index(next_visible)
                    .and_then(|raw| self.history.store.key_at(raw));
                self.ensure_history_index_visible(next_visible);
                self.start_history_preview();
            }
        }
        self.sync_history_thumbnails();
        if self.history.visible && self.history.compact {
            self.reposition_history_panel();
        }
        self.invalidate_history_panel();
        self.invalidate_main();
        self.persist_copy_history();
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
        if !self.history.visible
            || (self.history.compact && self.history.pending_image_edit.is_none())
        {
            return;
        }
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(key) = self.history.store.key_at(index) else {
            return;
        };
        self.history.store.clear_text_caches_except(Some(&key));
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let message_token = self.message_token;
        let (sender, receiver) = mpsc::channel();
        let job = match entry {
            CopyHistoryEntry::Image {
                png, fingerprint, ..
            } => {
                let max_dimension =
                    history_preview_decode_dimension(fingerprint.width, fingerprint.height);
                jobs::spawn_cpu(move |cancel| {
                    let result = (|| -> Result<Bitmap, String> {
                        let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("预览解码已取消".to_owned());
                        }
                        let png = png.load()?;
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
            CopyHistoryEntry::Text { text, .. } => {
                let payload = match text.load() {
                    Ok(payload) => payload,
                    Err(error) => {
                        log::warn!("failed to load history text preview: {error}");
                        self.history.preview = Some(HistoryPreviewState {
                            key,
                            status: HistoryPreviewStatus::Failed,
                            text: None,
                        });
                        return;
                    }
                };
                self.history.preview = Some(HistoryPreviewState {
                    key: key.clone(),
                    status: HistoryPreviewStatus::Loading,
                    text: Some(payload.clone()),
                });
                let Some(doc) = payload.rich.clone() else {
                    return;
                };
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
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                log::warn!("failed to start history preview worker: {error}");
                self.history.preview = Some(HistoryPreviewState {
                    key,
                    status: HistoryPreviewStatus::Failed,
                    text: None,
                });
                return;
            }
        };
        if self
            .history
            .preview
            .as_ref()
            .is_none_or(|state| state.key != key)
        {
            self.history.preview = Some(HistoryPreviewState {
                key: key.clone(),
                status: HistoryPreviewStatus::Loading,
                text: None,
            });
        }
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

    /// Keeps the small thumbnail cache aligned with the newest three history
    /// entries shown on the home page. Called from main-window paint so it also
    /// covers restored history, tab switches and records while the panel was
    /// hidden; each new image decodes once on the CPU worker pool.
    pub(in crate::app) fn sync_home_recent_thumbnails(&mut self) {
        let targets: Vec<(ImageFingerprint, HistoryPng)> = self
            .history
            .store
            .entries
            .iter()
            .take(HOME_RECENT_COUNT)
            .filter_map(|entry| match entry {
                CopyHistoryEntry::Image {
                    png, fingerprint, ..
                } => Some((*fingerprint, png.clone())),
                CopyHistoryEntry::Text { .. } => None,
            })
            .collect();
        self.history
            .home_thumbnails
            .retain(|entry| targets.iter().any(|(key, _)| *key == entry.key));
        let mut kept_pending = Vec::with_capacity(self.history.pending_home_thumbnails.len());
        for pending in self.history.pending_home_thumbnails.drain(..) {
            if targets.iter().any(|(key, _)| *key == pending.key) {
                kept_pending.push(pending);
            } else {
                pending.job.cancel();
            }
        }
        self.history.pending_home_thumbnails = kept_pending;
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let message_token = self.message_token;
        for (key, png) in targets {
            if self
                .history
                .home_thumbnails
                .iter()
                .any(|entry| entry.key == key)
                || self
                    .history
                    .pending_home_thumbnails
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
                    let png = png.load()?;
                    decode_png_scaled(&png, HOME_RECENT_THUMBNAIL_MAX_DIMENSION)
                        .map_err(|error| error.to_string())
                })();
                if sender.send(result).is_ok()
                    && let Err(error) =
                        main_handle.post_app_message(MSG_HISTORY_THUMBNAIL_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after decoding home recent thumbnail: {error}");
                }
            }) {
                Ok(job) => job,
                Err(error) => {
                    log::warn!("failed to start home recent history thumbnail worker: {error}");
                    self.history.home_thumbnails.push(HomeRecentThumbnailEntry {
                        key,
                        status: HomeRecentThumbnailStatus::Failed,
                    });
                    continue;
                }
            };
            self.history.home_thumbnails.push(HomeRecentThumbnailEntry {
                key,
                status: HomeRecentThumbnailStatus::Loading,
            });
            self.history
                .pending_home_thumbnails
                .push(PendingHistoryThumbnail { receiver, job, key });
        }
    }

    pub(in crate::app) fn cancel_home_recent_thumbnails(&mut self) {
        for pending in self.history.pending_home_thumbnails.drain(..) {
            pending.job.cancel();
        }
        self.history.home_thumbnails.clear();
    }

    /// Returns actual history-entry indices of image rows intersecting the
    /// visible range. Thumbnail filtering must use entry order, not the
    /// compacted image-only vector order, or mixed text/image lists request
    /// the wrong rows after scrolling.
    pub(in crate::app) fn visible_history_thumbnail_indices(
        entries: &VecDeque<CopyHistoryEntry>,
        row_start: usize,
        visible_rows: usize,
    ) -> Vec<usize> {
        let start = row_start.min(entries.len());
        let end = start.saturating_add(visible_rows).min(entries.len());
        (start..end)
            .filter(|index| matches!(entries[*index], CopyHistoryEntry::Image { .. }))
            .collect()
    }

    pub(in crate::app) fn sync_history_thumbnails(&mut self) {
        if !self.history.visible {
            self.cancel_history_thumbnails();
            return;
        }
        let current: Vec<(usize, ImageFingerprint, HistoryPng)> = self
            .history
            .store
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                CopyHistoryEntry::Image {
                    png, fingerprint, ..
                } => Some((index, *fingerprint, png.clone())),
                CopyHistoryEntry::Text { .. } => None,
            })
            .collect();
        self.history
            .thumbnails
            .retain(|entry| current.iter().any(|(_, key, _)| *key == entry.key));
        let mut kept_pending = Vec::with_capacity(self.history.pending_thumbnails.len());
        for pending in self.history.pending_thumbnails.drain(..) {
            if current.iter().any(|(_, key, _)| *key == pending.key) {
                kept_pending.push(pending);
            } else {
                pending.job.cancel();
            }
        }
        self.history.pending_thumbnails = kept_pending;
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let visible_indices = self.history_layout().map(|layout| {
            if self.history.search_matches.is_none() {
                Self::visible_history_thumbnail_indices(
                    &self.history.store.entries,
                    layout.row_start(),
                    layout.visible_rows(),
                )
            } else {
                self.history_visible_raw_indices(layout.row_start(), layout.visible_rows())
            }
        });
        let max_dimension = self.history_thumbnail_max_dimension();
        let message_token = self.message_token;
        for (history_index, key, png) in current {
            if visible_indices
                .as_ref()
                .is_some_and(|indices| !indices.contains(&history_index))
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
                    let png = png.load()?;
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
        if !completed.is_empty() {
            let mut changed = false;
            for (key, result) in completed {
                if !history_thumbnail_result_applies(
                    self.history.visible,
                    &self.history.store,
                    &key,
                ) {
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

        // Home thumbnails use the same wake message but an independent cache,
        // so they must still complete while the history panel is hidden.
        let mut home_completed: Vec<(ImageFingerprint, Result<Bitmap, String>)> = Vec::new();
        let mut still_home_pending = Vec::with_capacity(self.history.pending_home_thumbnails.len());
        for pending in self.history.pending_home_thumbnails.drain(..) {
            match pending.receiver.try_recv() {
                Err(TryRecvError::Empty) => still_home_pending.push(pending),
                Err(TryRecvError::Disconnected) => {
                    home_completed
                        .push((pending.key, Err("缩略图解码工作线程提前结束".to_owned())));
                }
                Ok(result) => home_completed.push((pending.key, result)),
            }
        }
        self.history.pending_home_thumbnails = still_home_pending;
        let mut home_changed = false;
        for (key, result) in home_completed {
            let still_recent = self
                .history
                .store
                .entries
                .iter()
                .take(HOME_RECENT_COUNT)
                .any(|entry| {
                    matches!(
                        entry,
                        CopyHistoryEntry::Image { fingerprint, .. } if *fingerprint == key
                    )
                });
            if !still_recent {
                continue;
            }
            let Some(entry) = self
                .history
                .home_thumbnails
                .iter_mut()
                .find(|entry| entry.key == key)
            else {
                continue;
            };
            match result {
                Ok(bitmap) => {
                    entry.status = HomeRecentThumbnailStatus::Ready(Arc::new(bitmap));
                    home_changed = true;
                }
                Err(error) => {
                    log::warn!("failed to decode home recent history thumbnail: {error}");
                    entry.status = HomeRecentThumbnailStatus::Failed;
                    home_changed = true;
                }
            }
        }
        if home_changed {
            self.invalidate_main();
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
        let pending_image_edit = self.history.pending_image_edit.as_ref() == Some(&key);
        match result {
            Ok(bitmap) => {
                if pending_image_edit {
                    self.history.pending_image_edit = None;
                    self.begin_history_image_edit(key, bitmap);
                    return;
                }
                if let Some(state) = self.history.preview.as_mut()
                    && state.key == key
                {
                    state.status = HistoryPreviewStatus::Ready(bitmap);
                }
            }
            Err(error) => {
                log::warn!("failed to decode copy history preview: {error}");
                if pending_image_edit {
                    self.history.pending_image_edit = None;
                    self.history.status = format!("无法准备图片编辑：{error}");
                    self.invalidate_history_panel();
                    return;
                }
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
        let Some(index) = self.history_selected_index() else {
            return;
        };
        let Some(key) = self.history.store.key_at(index) else {
            return;
        };
        let Some(entry) = self.history.store.get(index).cloned() else {
            return;
        };
        self.set_history_clear_confirm(false);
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
    ) -> Option<HistoryMenuAvailability> {
        if !self.history.visible {
            return None;
        }
        let index = self.history.store.index_of(key)?;
        let entry = self.history.store.get(index)?;
        let is_image = matches!(entry, CopyHistoryEntry::Image { .. });
        let pinned = entry.is_pinned();
        let choice_pending = self.history_choice_pending();
        let pinned_budget = self.history_retention_policy().pinned_bytes;
        let allow_edit = !choice_pending
            && self.history.edit.is_none()
            && self.history.pending_image_edit.is_none();
        let allow_toggle_pin = self.history.edit.is_none()
            && !choice_pending
            && (pinned
                || (entry.is_persistable()
                    && self
                        .history
                        .store
                        .pinned_bytes()
                        .saturating_add(entry.stored_bytes())
                        <= pinned_budget));
        Some(HistoryMenuAvailability {
            is_image,
            allow_edit,
            allow_copy: self.history.pending_copy.is_none(),
            allow_save_as: is_image && allow_edit && self.history.pending_save.is_none(),
            allow_pin: self.pin_ui.pending_request.is_none() && !choice_pending,
            allow_delete: !choice_pending,
            pinned,
            allow_toggle_pin,
        })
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
            self.cancel_pending_history_image_edit();
            self.history.selected = Some(key.clone());
            if let Some(visible) = self.history_visible_index_of_raw(index) {
                self.ensure_history_index_visible(visible);
            }
            self.reset_history_preview_view();
            self.start_history_preview();
        }
        match choice {
            HistoryMenuChoice::Edit => self.start_history_edit(),
            HistoryMenuChoice::Copy => self.copy_history_selected(),
            HistoryMenuChoice::SaveAs => self.queue_history_save_dialog(key),
            HistoryMenuChoice::Pin => self.try_pin_history_selected(),
            HistoryMenuChoice::TogglePin => self.toggle_history_pinned(),
            HistoryMenuChoice::Delete => self.delete_history_selected(),
        }
    }

    pub(in crate::app) fn queue_history_save_dialog(&mut self, key: HistoryKey) {
        if self.exiting
            || !self.history.visible
            || self.history.pending_save.is_some()
            || self.history.edit.is_some()
            || self.history.pending_image_edit.is_some()
            || self.history_choice_pending()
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
        self.effects.push(Effect::HistorySaveDialog { key });
    }

    pub(in crate::app) fn start_history_save(&mut self, key: HistoryKey, path: PathBuf) {
        if self.exiting || self.history.pending_save.is_some() {
            return;
        }
        let destination = match normalize_png_destination(path) {
            Ok(destination) => destination,
            Err(summary) => {
                self.report_history_save_result(format!("保存图片失败：{summary}"), false);
                return;
            }
        };
        let Some(index) = self.history.store.index_of(&key) else {
            return;
        };
        let Some(CopyHistoryEntry::Image { png, .. }) = self.history.store.get(index).cloned()
        else {
            return;
        };
        let png = match png.load() {
            Ok(png) => png,
            Err(error) => {
                self.report_history_save_result(format!("保存图片失败：{error}"), false);
                return;
            }
        };
        let Some(main_handle) = self.shell.main_handle else {
            self.report_history_save_result("保存图片失败：主窗口不可用。".to_owned(), false);
            return;
        };
        let pending_root = self.context.paths.data_dir.clone();
        let worker_destination = destination.clone();
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let ownership = PendingSaveOwnership::new();
        let worker_ownership = ownership.clone();
        let job = match jobs::spawn_cpu(move |cancel| {
            let result = save_png_bytes_to_temp_with_cancel(
                png.as_slice(),
                &worker_destination,
                Some(&cancel),
                Some(&pending_root),
            );
            let temporary = result.as_ref().ok().cloned();
            if sender.send(result).is_ok() && worker_ownership.worker_accepted() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_HISTORY_SAVE_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after saving history image: {error}");
                }
            } else if let Some(temporary) = temporary {
                let _ = fs::remove_file(&temporary);
                clear_pending_save_marker(&pending_root, &temporary);
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.report_history_save_result(
                    format!("保存图片失败：无法启动保存工作线程：{error}"),
                    false,
                );
                return;
            }
        };
        self.history.pending_save = Some(PendingHistorySave {
            receiver,
            job,
            ownership,
            destination,
        });
        self.history.status = "正在保存图片…".to_owned();
        self.invalidate_history_panel();
    }

    pub(in crate::app) fn on_history_save_ready(&mut self) {
        let received = match self.history.pending_save.as_ref() {
            None => return,
            Some(saving) => match saving.receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(SaveFailure::new(
                    "保存任务提前终止",
                    "history save worker disconnected before sending a result",
                )),
            },
        };
        let saving = self
            .history
            .pending_save
            .take()
            .expect("pending history save checked above");
        if self.exiting {
            if let Ok(temporary) = received {
                let _ = fs::remove_file(&temporary);
                clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
            }
            return;
        }
        match received {
            Ok(temporary) => {
                if let Err(error) = fs::rename(&temporary, &saving.destination) {
                    let _ = fs::remove_file(&temporary);
                    clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                    let summary = io_error_summary(&error);
                    self.report_history_save_result(format!("保存图片失败：{summary}"), false);
                    return;
                }
                clear_pending_save_marker(&self.context.paths.data_dir, &temporary);
                self.last_save_dir = saving.destination.parent().map(PathBuf::from);
                let file_name = saving
                    .destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| saving.destination.display().to_string());
                self.report_history_save_result(format!("已保存图片{file_name}。"), true);
            }
            Err(failure) => {
                log::warn!("failed to save history image: {}", failure.detail);
                self.report_history_save_result(
                    format!("保存图片失败：{}", failure.summary),
                    false,
                );
            }
        }
    }

    fn report_history_save_result(&mut self, message: String, success: bool) {
        if success {
            log::info!("{message}");
        } else {
            log::warn!("{message}");
        }
        if self.history.visible {
            self.history.status = message;
            self.invalidate_history_panel();
        } else {
            if !success {
                self.notify_tray("Dimple 保存图片", &message);
            }
            self.set_status(&message);
        }
    }

    pub(in crate::app) fn discard_pending_history_save(&mut self) {
        if let Some(saving) = self.history.pending_save.take() {
            saving.job.cancel();
            if saving.ownership.abandon() {
                discard_abandoned_save_result(
                    &saving.receiver,
                    &self.context.paths.data_dir,
                    "history save",
                );
            }
        }
    }

    /// Toggles the selected entry's fixed-history flag. Pinning requires the
    /// entry to be persistable and to fit in the pinned budget (ADR-0070).
    pub(in crate::app) fn toggle_history_pinned(&mut self) {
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
        let Some(entry) = self.history.store.get(index) else {
            return;
        };
        let key = entry.key();
        let was_pinned = entry.is_pinned();
        let bytes = entry.stored_bytes();
        if !was_pinned {
            if !entry.is_persistable() {
                self.history.status = "该条目超过单条保存上限，无法固定到历史。".to_owned();
                self.invalidate_history_panel();
                return;
            }
            let policy = self.history_retention_policy();
            if self.history.store.pinned_bytes().saturating_add(bytes) > policy.pinned_bytes {
                self.history.status = format!(
                    "固定条目已达上限（{} / {}），请先取消固定或删除旧固定条目。",
                    format_history_bytes(self.history.store.pinned_bytes()),
                    format_history_bytes(policy.pinned_bytes)
                );
                self.invalidate_history_panel();
                return;
            }
        }
        let Some(entry) = self.history.store.get_mut(index) else {
            return;
        };
        entry.set_pinned(!was_pinned);
        self.apply_copy_history_retention(now_unix_seconds());
        self.persist_copy_history();
        self.history.status = if self.history.store.index_of(&key).is_none() {
            "已取消固定；该条目已超出保留期限并被移除。".to_owned()
        } else if was_pinned {
            "已取消固定。".to_owned()
        } else {
            "已固定到复制历史。".to_owned()
        };
        self.invalidate_history_panel();
        self.invalidate_main();
        log::info!("history entry pinned state changed: pinned={}", !was_pinned);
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
        self.set_history_clear_confirm(false);
        let Some(main_handle) = self.shell.main_handle else {
            self.history.close_after_copy = false;
            self.history.status = "主窗口不可用，无法复制历史内容。".to_owned();
            self.invalidate_history_panel();
            return;
        };
        let sequence = clipboard::sequence_number();
        match entry {
            CopyHistoryEntry::Text { text, .. } => {
                let payload = match text.load() {
                    Ok(payload) => payload,
                    Err(error) => {
                        self.history.close_after_copy = false;
                        self.history.status = format!("无法读取复制历史文字：{error}");
                        self.invalidate_history_panel();
                        return;
                    }
                };
                match clipboard::publish_text_with_html(
                    main_handle,
                    sequence,
                    payload.text.as_str(),
                    payload.rich.as_deref(),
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
            CopyHistoryEntry::Image {
                png, fingerprint, ..
            } => {
                self.history.status = "正在复制图片…".to_owned();
                self.invalidate_history_panel();
                let key = HistoryKey::Image(fingerprint);
                let max_dimension = fingerprint.width.max(fingerprint.height).max(1);
                let message_token = self.message_token;
                let (sender, receiver) = mpsc::channel();
                let job_png = png.clone();
                let job = match jobs::spawn_cpu(move |cancel| {
                    let result = (|| -> Result<(Vec<u8>, Arc<Vec<u8>>), String> {
                        let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("复制已取消".to_owned());
                        }
                        let png = job_png.load()?;
                        let bitmap = decode_png_scaled(&png, max_dimension)
                            .map_err(|error| error.to_string())?;
                        if cancel.is_cancelled() {
                            return Err("复制已取消".to_owned());
                        }
                        let dib =
                            clipboard::dibv5_bytes(&bitmap).map_err(|error| error.to_string())?;
                        Ok((dib, png))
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
        if self.history.store.index_of(&pending.key).is_none() {
            self.history.close_after_copy = false;
            self.history.status = "该历史内容已移除，未复制。".to_owned();
            self.invalidate_history_panel();
            return;
        }
        let result = match received {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("复制图片工作线程提前结束，请重试。".to_owned()),
            Err(TryRecvError::Empty) => return,
        };
        let close_after_copy = self.history.close_after_copy;
        match result {
            Ok((dib, png)) => {
                let Some(main_handle) = self.shell.main_handle else {
                    self.history.close_after_copy = false;
                    self.history.status = "主窗口不可用，无法复制历史内容。".to_owned();
                    self.invalidate_history_panel();
                    return;
                };
                match clipboard::publish_image(main_handle, pending.sequence, &dib, &png) {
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
                self.record_copy_history(CopyHistoryEntry::image(png, fingerprint));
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
        let has_content = entry.stored_bytes() > 0;
        let selected_rich_refresh = self.history.visible
            && matches!(&entry, CopyHistoryEntry::Text { text, .. } if text.has_rich());
        self.history.store.record(entry);
        if has_content && !self.history.visible {
            self.history.select_latest_on_open = true;
        }
        self.apply_copy_history_retention(now_unix_seconds());
        if self.history.visible {
            self.refresh_history_matches();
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
        self.persist_copy_history();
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
        let total = self.history_visible_len();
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
                if index >= self.history_visible_len() {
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
                    if !self.history.compact {
                        self.history.bounds = None;
                    }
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
                self.drop_history_search_input();
                self.reposition_history_panel();
                self.ensure_history_search_input();
                self.invalidate_history_panel();
            }
            WindowEventKind::DisplayChanged | WindowEventKind::DpiChanged { .. } => {
                self.history.scroll_drag = None;
                if !self.history.compact {
                    self.history.bounds = None;
                }
                let had_search = self.history.search_input.is_some();
                if had_search {
                    self.drop_history_search_input();
                }
                self.reposition_history_panel();
                if had_search {
                    self.ensure_history_search_input();
                }
                self.refresh_history_thumbnails_for_geometry();
                self.invalidate_history_panel();
            }
            WindowEventKind::Activated { active: true } => {
                self.history.activated = true;
            }
            WindowEventKind::Activated { active: false } => self.on_history_deactivated(),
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
                        self.set_history_clear_confirm(false);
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
                    self.set_history_clear_confirm(false);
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

    pub(in crate::app) fn on_history_deactivated(&mut self) {
        // A compact clipboard is a transient popup: clicking blank space (or
        // switching to another window) deactivates it and dismisses it without
        // pasting. Native menus/save dialogs run inside ModalScope and their
        // activation events are filtered, so they do not trip this path; the
        // true -> false edge also ignores the initial inactive WM_ACTIVATE
        // sent while a freshly shown window is being handed foreground.
        if self
            .history
            .search_input
            .as_ref()
            .is_some_and(|input| input.has_focus())
        {
            // The native search EDIT is an owned popup; focusing it
            // deactivates the layered panel without dismissing it.
            return;
        }
        let foreground = foreground_window_raw();
        let owned_foreground = self
            .history
            .handle
            .is_some_and(|handle| foreground == handle.raw_handle())
            || self
                .history
                .search_input
                .as_ref()
                .is_some_and(|input| foreground == input.raw_hwnd());
        if self.history.compact && self.history.activated {
            // Creating the owned search popup can deliver a transient
            // WM_ACTIVATE(WA_INACTIVE) while our panel is still foreground;
            // only an external foreground owner dismisses the compact panel.
            if owned_foreground {
                return;
            }
            self.hide_history_panel();
            return;
        }
        self.history.activated = false;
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
            self.set_history_clear_confirm(false);
            changed = true;
        }
        if changed {
            self.invalidate_history_panel();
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
        if modifiers.control && virtual_key == VK_F {
            if let Some(input) = self.history.search_input.as_ref() {
                input.focus();
            }
            return;
        }
        if modifiers.control && virtual_key == VK_S {
            if let Some(index) = self.history_selected_index()
                && let Some(key) = self.history.store.key_at(index)
            {
                self.queue_history_save_dialog(key);
            }
            return;
        }
        match virtual_key {
            VK_ESCAPE => {
                if self.history.clear_confirm {
                    self.set_history_clear_confirm(false);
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
                let len = self.history_visible_len();
                if len == 0 {
                    return;
                }
                self.select_history_entry(0);
                self.ensure_history_index_visible(0);
                self.invalidate_history_panel();
            }
            VK_END => {
                let len = self.history_visible_len();
                if len == 0 {
                    return;
                }
                let index = len - 1;
                self.select_history_entry(index);
                self.ensure_history_index_visible(index);
                self.invalidate_history_panel();
            }
            VK_UP => {
                let len = self.history_visible_len();
                if len == 0 {
                    return;
                }
                let index = self
                    .history_selected_visible_index()
                    .map(|index| index.saturating_sub(1))
                    .unwrap_or(0);
                self.select_history_entry(index);
                self.ensure_history_index_visible(index);
                self.invalidate_history_panel();
            }
            VK_DOWN => {
                let len = self.history_visible_len();
                if len == 0 {
                    return;
                }
                let index = match self.history_selected_visible_index() {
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

    pub(in crate::app) fn paint_history_panel(&mut self) {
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
        let visible_count = self.history_visible_len();
        let layout = if self.history.compact {
            compact_clipboard_layout(
                size.width,
                size.height,
                dpi,
                visible_count,
                self.history.scroll,
                self.history.clear_confirm,
            )
        } else {
            history_panel_layout(
                size.width,
                size.height,
                dpi,
                visible_count,
                self.history.scroll,
                self.history.clear_confirm,
                self.history.preview_zoom,
            )
        };
        let visible_start = layout.row_start();
        let visible_end = visible_start
            .saturating_add(layout.visible_rows())
            .min(visible_count);

        struct RowText<'a> {
            badge: &'static str,
            title: String,
            meta: String,
            preview_text: String,
            thumbnail: Option<&'a Bitmap>,
            is_image: bool,
        }
        // Only visible rows are materialized; the renderer receives the total
        // count plus row_start so an open-ended history does not allocate a
        // row value per entry on every paint (ADR-0070).
        let row_texts: Vec<RowText<'_>> = (visible_start..visible_end)
            .filter_map(|visible_index| {
                let index = self.history_raw_index(visible_index)?;
                let entry = self.history.store.get(index)?;
                Some(match entry {
                    CopyHistoryEntry::Image {
                        png,
                        fingerprint,
                        meta,
                    } => RowText {
                        badge: "图",
                        title: format!("图片 {} × {}", fingerprint.width, fingerprint.height),
                        meta: format!(
                            "{}PNG · {}",
                            if meta.pinned { "已固定 · " } else { "" },
                            format_history_bytes(png.len())
                        ),
                        preview_text: String::new(),
                        thumbnail: self.history_thumbnail_ready(fingerprint),
                        is_image: true,
                    },
                    CopyHistoryEntry::Text { text, meta } => RowText {
                        badge: "文",
                        title: "文字".to_owned(),
                        meta: format!(
                            "{}{}",
                            if meta.pinned { "已固定 · " } else { "" },
                            text.meta()
                        ),
                        preview_text: text.summary().to_owned(),
                        thumbnail: None,
                        is_image: false,
                    },
                })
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
        let selected_visible = self.history_selected_visible_index();
        let choice_pending = self.history_choice_pending();
        let searching = self.history_searching();
        if self.history.compact {
            let surface = CompactClipboardSurface {
                width: size.width,
                height: size.height,
                dpi,
                theme: self.shell.theme,
                rows: &rows,
                row_count: visible_count,
                row_start: visible_start,
                scroll: self.history.scroll,
                selected: selected_visible,
                hovered: self.history.hovered,
                pressed: self.history.pressed,
                clear_confirm: self.history.clear_confirm,
                clear_enabled: !self.history.store.is_empty() && !choice_pending,
                editing: self.history.edit.is_some(),
                searching,
                status: &self.history.status,
            };
            match render_compact_clipboard(&surface) {
                Ok(frame) => {
                    present_history_frame(
                        &mut self.history.surface,
                        handle,
                        &frame,
                        PointI::new(bounds.left, bounds.top),
                        "compact clipboard",
                    );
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
                CopyHistoryEntry::Image {
                    png,
                    fingerprint,
                    meta,
                } => {
                    preview_title = "图片".to_owned();
                    preview_meta = format!(
                        "{}{} × {} · {}",
                        if meta.pinned { "已固定 · " } else { "" },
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
                CopyHistoryEntry::Text { text, meta } => {
                    is_text_preview = true;
                    preview_title = "文字".to_owned();
                    preview_meta = format!(
                        "{}{}",
                        if meta.pinned { "已固定 · " } else { "" },
                        text.meta()
                    );
                    let key = HistoryKey::Text(text.fingerprint());
                    let payload = self
                        .history
                        .preview
                        .as_ref()
                        .filter(|state| state.key == key)
                        .and_then(|state| state.text.clone())
                        .or_else(|| text.load().ok());
                    preview_text = payload.as_ref().map_or_else(
                        || "无法读取文字预览。".to_owned(),
                        |payload| history_preview_text(payload.text.as_str()),
                    );
                    if text.has_rich() {
                        text_preview_rich = true;
                        text_preview_loading = true;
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
            row_count: visible_count,
            row_start: visible_start,
            scroll: self.history.scroll,
            selected: selected_visible,
            hovered: self.history.hovered,
            pressed: self.history.pressed,
            clear_confirm: self.history.clear_confirm,
            clear_enabled: !self.history.store.is_empty() && !choice_pending,
            copy_enabled: selected_index.is_some() && self.history.pending_copy.is_none(),
            edit_enabled: selected_index.is_some()
                && !choice_pending
                && self.history.edit.is_none()
                && self.history.pending_image_edit.is_none(),
            editing: self.history.edit.is_some(),
            delete_enabled: selected_index.is_some() && !choice_pending,
            pin_enabled: selected_index.is_some() && self.pin_ui.pending_request.is_none(),
            zoom_enabled: self.history_preview_zoom_enabled(),
            preview_zoom: self.history.preview_zoom,
            preview_pan: self.history.preview_pan,
            searching,
            status: &self.history.status,
            preview_title: &preview_title,
            preview_meta: &preview_meta,
            preview,
            backdrop,
        };
        match render_history_panel(&surface) {
            Ok(frame) => {
                present_history_frame(
                    &mut self.history.surface,
                    handle,
                    &frame,
                    PointI::new(bounds.left, bounds.top),
                    "copy history panel",
                );
            }
            Err(error) => log::warn!("failed to render copy history panel frame: {error}"),
        }
    }

    pub(in crate::app) fn release_history_panel(&mut self) {
        self.drop_history_edit();
        self.hide_history_panel();
        self.history.selected = None;
        self.history.scroll = 0;
        self.history.surface = None;
        self.history.window = None;
        self.history.handle = None;
    }
}

fn present_history_frame(
    slot: &mut Option<LayeredWindowSurface>,
    handle: WindowHandle,
    frame: &Bitmap,
    position: PointI,
    label: &str,
) {
    if slot.is_none() {
        match LayeredWindowSurface::from_frame(frame) {
            Ok(surface) => *slot = Some(surface),
            Err(error) => {
                log::warn!("failed to allocate {label} layered surface: {error}");
                return;
            }
        }
    } else if let Some(surface) = slot.as_mut()
        && let Err(error) = surface.set_frame(frame)
    {
        log::warn!("failed to update {label} layered surface: {error}");
        *slot = None;
        return;
    }
    if let Some(surface) = slot.as_ref()
        && let Err(error) = surface.present(handle, position, 255)
    {
        log::warn!("failed to present {label} frame: {error}");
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
        && let Some(monitor) = preferred_history_monitor(&monitors, cursor_position().ok())
    {
        return monitor.bounds;
    }
    RectI::from_xywh(0, 0, scale_dip(1280, 96), scale_dip(720, 96))
}

/// Picks the monitor under the pointer, falling back to the primary display
/// when the pointer is unavailable or outside every active monitor. History
/// panels cover one monitor at a time (ADR-0069).
pub(in crate::app) fn preferred_history_monitor(
    monitors: &[MonitorInfo],
    cursor: Option<PointI>,
) -> Option<&MonitorInfo> {
    cursor
        .and_then(|point| {
            monitors
                .iter()
                .find(|monitor| monitor.bounds.contains_point(point))
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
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
