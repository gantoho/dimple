//! Interactive M1/M2 shell: media window, tray, hotkey, capture and copy.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use dimple_core::{
    Annotation, AnnotationShape, AnnotationStyle, Bitmap, PointI, RectI, SizeU, TextExtent,
    document::Document, sample_mosaic_blocks,
};
use dimple_render::{
    GpuContext, LoupeColorFormat, MAX_TEXT_PIN_CHARS, MAX_TEXT_PIN_LINES, OverlayRenderer,
    OverlayScene, PointerAssist, RenderError, clear_text_raster_cache, decode_dib,
    decode_png_scaled, encode_png, gaussian_blur_downsampled, measure_text,
    overlay::{clamp_loupe_offset, normalize_loupe_zoom, stepped_loupe_offset, stepped_loupe_zoom},
    rasterize_annotations, render_text_pin, scale_bitmap,
};
use dimple_win::app_ui::{
    HISTORY_THUMBNAIL_SLOT_DIP, HeaderSurface, HistoryAction, HistoryPanelRow, HistoryPanelSurface,
    HistoryPreviewContent, HotkeyControl, HotkeyWindowSurface, MAIN_CLIENT_HEIGHT_DIP,
    MAIN_CLIENT_WIDTH_DIP, MainAction, MainControl, MainTab, MainWindowSurface, SettingsControl,
    SettingsStatusTone, SettingsWindowSurface, WindowAction, header_actions_layout,
    history_panel_layout, hotkey_layout, main_layout, render_history_panel, render_hotkey_window,
    render_main_window, render_settings_window, settings_layout, status_tone_for_text,
    tab_bar_layout,
};
use dimple_win::autostart;
use dimple_win::capture_gdi::capture_monitor;
use dimple_win::client::present_window_frame;
use dimple_win::clipboard::{self, ClipboardContent, ClipboardImageData, PublishError};
use dimple_win::filedialog;
use dimple_win::hotkey::{self, HotkeyBinding};
use dimple_win::ime::{self, ImeState};
use dimple_win::layered::update_layered_window;
use dimple_win::monitor::{MonitorInfo, enumerate_monitors};
use dimple_win::os::{
    ComApartment, cursor_position, local_file_timestamp, mouse_drag_threshold, random_u64,
    set_cursor_position, settle_desktop_composition,
};
use dimple_win::paths::pictures_dir;
use dimple_win::pin;
use dimple_win::single_instance::{self, SingleInstance};
use dimple_win::text_input;
use dimple_win::theme::{self, Theme};
use dimple_win::toolbar::{
    ToolbarColorPicker, ToolbarIcon, ToolbarItem, ToolbarPanel, ToolbarPanelEntry,
    ToolbarPanelItem, ToolbarSlider, ToolbarSurface, hsv_to_argb, render_toolbar,
};
use dimple_win::tray::{self, TrayEvent, TrayIcon, TrayMenuChoice};
use dimple_win::update::{self, ReleaseInfo};
use dimple_win::window::{
    CursorShape, KeyModifiers, ModalScope, Window, WindowConfig, WindowEvent, WindowEventKind,
    WindowHandle, WindowKind, foreground_window_raw, offscreen_helper_bounds,
    outer_size_for_client, request_quit, run_message_loop, set_cursor_shape, window_owner_raw,
};
use dimple_win::window_elements::window_subregions;
use dimple_win::window_regions::{WindowRegion, WindowRegionKind, top_level_window_regions};

use crate::cli::StartupCommand;
use crate::jobs::{self, JobHandle, JobToken};
use crate::{AppContext, StartupError, initialize};

const WINDOW_TITLE: &str = "Dimple";

const HOTKEY_CAPTURE: i32 = 1;
const HOTKEY_CAPTURE_ALT: i32 = 3;
const HOTKEY_PIN: i32 = 2;
const HOTKEY_PIN_ALT: i32 = 4;
const HOTKEY_HISTORY: i32 = 5;
const HOTKEY_HISTORY_ALT: i32 = 6;
const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_SHIFT: u32 = 0x10;
const VK_ESCAPE: u32 = 0x1B;
const VK_RETURN: u32 = 0x0D;
const VK_SPACE: u32 = 0x20;
const VK_DELETE: u32 = 0x2E;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_A: u32 = 0x41;
const VK_C: u32 = 0x43;
const VK_D: u32 = 0x44;
const VK_S: u32 = 0x53;
const VK_T: u32 = 0x54;
const VK_W: u32 = 0x57;
const VK_Z: u32 = 0x5A;
const VK_Y: u32 = 0x59;

/// Application-defined messages used to wake the UI thread. `WM_APP` is
/// 0x8000; the tray callback occupies the first slot through the platform.
const APP_MESSAGE_BASE: u32 = 0x8000;
const MSG_CAPTURE_READY: u32 = APP_MESSAGE_BASE + 10;
const MSG_COPY_READY: u32 = APP_MESSAGE_BASE + 11;
const MSG_UPDATE_READY: u32 = APP_MESSAGE_BASE + 16;
const MSG_SAVE_READY: u32 = APP_MESSAGE_BASE + 12;
const MSG_PIN_CLIPBOARD_READY: u32 = APP_MESSAGE_BASE + 13;
const MSG_PIN_COPY_READY: u32 = APP_MESSAGE_BASE + 14;
const MSG_PIN_SAVE_READY: u32 = APP_MESSAGE_BASE + 15;
const MSG_WINDOW_REFINED: u32 = APP_MESSAGE_BASE + 17;
const MSG_HISTORY_PREVIEW_READY: u32 = APP_MESSAGE_BASE + 18;
const MSG_HISTORY_THUMBNAIL_READY: u32 = APP_MESSAGE_BASE + 30;
const MSG_HISTORY_BACKDROP_READY: u32 = APP_MESSAGE_BASE + 31;
const HISTORY_OVERLAY_BLUR_SIGMA_DIP: f32 = 16.0;
const HISTORY_OVERLAY_BLUR_MAX_DIMENSION: u32 = 512;
const HISTORY_THUMBNAIL_MAX_DIMENSION: u32 = 512;

const DEFAULT_OVERLAY_HINT: &str = "拖动框选 · 移动鼠标识别窗口与面板，点击选中 · Esc 取消";
const TOOLBAR_TITLE: &str = "Dimple 工具栏";
const TOOLBAR_HEIGHT_DIP: i32 = 44;
const TEXT_FONT_SIZE_DIP: i32 = 18;
const TOOLBAR_PADDING_DIP: i32 = 6;
const TOOLBAR_GAP_DIP: i32 = 2;
const TOOLBAR_GROUP_GAP_DIP: i32 = 10;
const TOOLBAR_BUTTON_SIZE_DIP: i32 = 32;
const TOOLBAR_COLOR_WIDTH_DIP: i32 = 34;
const TOOLBAR_STROKE_WIDTH_DIP: i32 = 38;
const TOOLBAR_COPY_WIDTH_DIP: i32 = 72;
const TOOLBAR_PIN_WIDTH_DIP: i32 = 72;
const TOOLBAR_PANEL_GAP_DIP: i32 = 6;
const TOOLBAR_PANEL_PADDING_DIP: i32 = 10;
const TOOLBAR_PANEL_TOP_PADDING_DIP: i32 = 8;
const TOOLBAR_PANEL_TITLE_HEIGHT_DIP: i32 = 16;
const TOOLBAR_PANEL_TITLE_GAP_DIP: i32 = 4;
const TOOLBAR_PANEL_ITEM_HEIGHT_DIP: i32 = 28;
const TOOLBAR_PANEL_BOTTOM_PADDING_DIP: i32 = 8;
const TOOLBAR_SWATCH_CELL_DIP: i32 = 26;
const TOOLBAR_SWATCH_GAP_DIP: i32 = 6;
const TOOLBAR_STYLE_PANEL_WIDTH_DIP: i32 = 300;
const TOOLBAR_STROKE_CELL_DIP: i32 = 64;
const TOOLBAR_STROKE_GAP_DIP: i32 = 8;
const TOOLBAR_STROKE_SLIDER_GAP_DIP: i32 = 12;
const TOOLBAR_COLOR_PICKER_GAP_DIP: i32 = 10;
const TOOLBAR_COLOR_AREA_HEIGHT_DIP: i32 = 120;
const TOOLBAR_COLOR_HUE_GAP_DIP: i32 = 8;
const TOOLBAR_COLOR_HUE_HEIGHT_DIP: i32 = 14;
const TOOLBAR_COLOR_HUE_HIT_PADDING_DIP: i32 = 7;
const TOOLBAR_SLIDER_TRACK_INSET_DIP: i32 = 9;
const TOOLBAR_SLIDER_HIT_PADDING_DIP: i32 = 7;
const TOOLBAR_GAP_FROM_SELECTION_DIP: i32 = 8;
const SELECTION_HANDLE_SIZE_DIP: i32 = 8;
const SELECTION_HANDLE_MIN_HIT: i32 = 6;
const ANNOTATION_PRESET_COLORS: [u32; 5] =
    [0xFFFF3B30, 0xFFFFCC00, 0xFF34C759, 0xFF0A84FF, 0xFF111111];
const ANNOTATION_STROKE_WIDTH_PRESETS_DIP: [i32; 4] = [2, 3, 5, 8];
const DEFAULT_ANNOTATION_COLOR: u32 = 0xFFFF3B30;
const ANNOTATION_STROKE_WIDTH_MIN_DIP: i32 = 1;
const ANNOTATION_STROKE_WIDTH_MAX_DIP: i32 = 24;
const DEFAULT_ANNOTATION_WIDTH_DIP: i32 = 3;
const HIGHLIGHTER_ALPHA: u32 = 0x66;
const MOSAIC_BLOCK_DIP: i32 = 12;
const PIN_SHADOW_PADDING_DIP: i32 = 12;
const PIN_PLACEMENT_OFFSET_DIP: i32 = 12;
const PIN_ZOOM_MIN: i32 = 25;
const PIN_ZOOM_MAX: i32 = 800;
const PIN_ZOOM_STEP: i32 = 10;
const PIN_DEFAULT_ZOOM: i32 = 100;
/// Pin opacity bounds (interaction spec 5): the floor keeps a pin visible.
const PIN_OPACITY_DEFAULT: i32 = 100;
const PIN_OPACITY_MIN: i32 = 20;
const PIN_OPACITY_MAX: i32 = 100;
const PIN_OPACITY_STEP: i32 = 10;
const PIN_MAX_DIMENSION: u32 = 16_384;
const PIN_MAX_PIXEL_COUNT: i64 = 40_000_000;
const PIN_MAX_COUNT: usize = 64;
const PIN_MAX_TOTAL_SOURCE_BYTES: usize = 256 * 1024 * 1024;
/// Compressed copy/pin history budget (ADR-0031): newest entries win and old
/// ones are evicted, keeping idle retention bounded without decoded bitmaps.
const COPY_HISTORY_MAX_ENTRIES: usize = 16;
const COPY_HISTORY_MAX_BYTES: usize = 12 * 1024 * 1024;
/// Maximum characters rendered in the history panel's text preview.
const HISTORY_PREVIEW_TEXT_MAX_CHARS: usize = 4000;
/// Maximum characters kept in one list-row summary before drawing.
const HISTORY_ROW_SUMMARY_MAX_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Capturing,
    Selecting,
    Editing,
    Copying,
    Saving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinHotkeyAction {
    Ignore,
    PinCapture,
    PinLiveSelection,
    PinClipboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnotationTool {
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Pen,
    Text,
    Highlighter,
    Mosaic,
}

/// A resize handle on the committed selection (corners and edge midpoints).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdjustKind {
    Move,
    Resize(SelectionHandle),
}

/// A move/resize gesture on the committed selection. Annotation lists and
/// command history are snapshotted as vector geometry only (never bitmaps);
/// each pointer move recomputes the result from the snapshot so the gesture
/// cannot drift, and `Esc` restores the exact pre-gesture state.
struct AdjustGesture {
    kind: AdjustKind,
    anchor: PointI,
    start_rect: RectI,
    start_document: Document,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnotationHandle {
    Box(SelectionHandle),
    LineStart,
    LineEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnotationAdjustKind {
    Move,
    Resize(AnnotationHandle),
}

struct AnnotationAdjustGesture {
    index: usize,
    kind: AnnotationAdjustKind,
    anchor: PointI,
    canvas: RectI,
    start_annotation: Annotation,
    started: bool,
    mosaic_source: Option<Bitmap>,
}

struct StyleEditOrigin {
    index: usize,
    before: Annotation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StylePanelKind {
    Color,
    StrokeWidth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolbarCommand {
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
enum ToolbarHit {
    Main(usize),
    Panel(usize),
    Slider,
    ColorArea,
    HueBar,
}

impl ToolbarHit {
    fn is_drag_control(self) -> bool {
        matches!(
            self,
            ToolbarHit::Slider | ToolbarHit::ColorArea | ToolbarHit::HueBar
        )
    }
}

#[derive(Clone, Debug)]
struct ToolbarButton {
    command: ToolbarCommand,
    icon: ToolbarIcon,
    label: &'static str,
    bounds: RectI,
    enabled: bool,
    starts_group: bool,
    primary: bool,
    show_label: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ToolbarPanelEntryLayout {
    Swatch(u32),
    Stroke(i32),
}

#[derive(Clone, Debug)]
struct ToolbarSliderLayout {
    track: RectI,
    hit_bounds: RectI,
    min_dip: i32,
    max_dip: i32,
}

#[derive(Clone, Debug)]
struct ToolbarColorPickerLayout {
    area: RectI,
    hue: RectI,
    hue_hit: RectI,
}

#[derive(Clone, Debug)]
struct ToolbarPanelItemLayout {
    command: ToolbarCommand,
    bounds: RectI,
    entry: ToolbarPanelEntryLayout,
}

#[derive(Clone, Debug)]
struct ToolbarPanelLayout {
    kind: StylePanelKind,
    title: &'static str,
    bounds: RectI,
    items: Vec<ToolbarPanelItemLayout>,
    slider: Option<ToolbarSliderLayout>,
    color_picker: Option<ToolbarColorPickerLayout>,
}

struct BuiltPanelLayout {
    title: &'static str,
    items: Vec<ToolbarPanelItemLayout>,
    slider: Option<ToolbarSliderLayout>,
    color_picker: Option<ToolbarColorPickerLayout>,
    width: i32,
    height: i32,
}

struct ToolbarUi {
    _window: Window,
    handle: WindowHandle,
    buttons: Vec<ToolbarButton>,
    panel: Option<ToolbarPanelLayout>,
    pressed: Option<ToolbarHit>,
    hovered: Option<ToolbarHit>,
    width: u32,
    height: u32,
}

impl ToolbarUi {
    fn hit_test(&self, point: PointI) -> Option<ToolbarHit> {
        hit_test_toolbar_controls(&self.buttons, self.panel.as_ref(), point)
    }

    fn command_at(&self, hit: ToolbarHit) -> Option<ToolbarCommand> {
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

struct ToolbarLayout {
    buttons: Vec<ToolbarButton>,
    panel: Option<ToolbarPanelLayout>,
    row_bounds: RectI,
    width: u32,
    height: u32,
    dpi: u32,
    bounds: RectI,
}

#[derive(Debug)]
struct SaveFailure {
    summary: String,
    detail: String,
}

impl SaveFailure {
    fn new(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            detail: detail.into(),
        }
    }
}

type SaveResult = Result<PathBuf, SaveFailure>;

struct SavingState {
    receiver: Receiver<SaveResult>,
    job: JobHandle,
    destination: PathBuf,
    cancel_requested: bool,
    close_after_save: bool,
}

enum Effect {
    SaveDialog {
        owner: WindowHandle,
    },
    PinMenu {
        pin_id: u64,
        owner: WindowHandle,
        allow_reset: bool,
        allow_edit: bool,
    },
    PinSaveDialog {
        pin_id: u64,
        owner: WindowHandle,
    },
    TrayMenu {
        anchor: Option<(i32, i32)>,
    },
}

struct CapturedMonitor {
    info: MonitorInfo,
    frame: Bitmap,
}

struct CapturePayload {
    monitors: Vec<CapturedMonitor>,
    windows: Vec<WindowRegion>,
}

type CaptureResult = Result<CapturePayload, String>;

struct CopyPayload {
    dib: Vec<u8>,
    png: Vec<u8>,
    fingerprint: ImageFingerprint,
}

type CopyResult = Result<CopyPayload, String>;

/// Content identity used by the copy history to deduplicate entries and skip
/// images that are currently pinned (ADR-0031).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImageFingerprint {
    width: u32,
    height: u32,
    first: u64,
    second: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HistoryKey {
    Image(ImageFingerprint),
    Text(String),
}

/// One re-pinnable clipboard payload. Images stay PNG-compressed while idle;
/// they are decoded on a CPU worker only when re-pinned.
#[derive(Clone)]
enum CopyHistoryEntry {
    Image {
        png: Arc<Vec<u8>>,
        fingerprint: ImageFingerprint,
    },
    Text(Arc<String>),
}

impl CopyHistoryEntry {
    fn key(&self) -> HistoryKey {
        match self {
            Self::Image { fingerprint, .. } => HistoryKey::Image(*fingerprint),
            Self::Text(text) => HistoryKey::Text(text.as_ref().clone()),
        }
    }

    fn matches_key(&self, key: &HistoryKey) -> bool {
        match (self, key) {
            (Self::Image { fingerprint, .. }, HistoryKey::Image(other)) => fingerprint == other,
            (Self::Text(text), HistoryKey::Text(other)) => text.as_str() == other,
            _ => false,
        }
    }

    fn stored_bytes(&self) -> usize {
        match self {
            Self::Image { png, .. } => png.len(),
            Self::Text(text) => text.len(),
        }
    }
}

#[derive(Default)]
struct CopyHistory {
    entries: VecDeque<CopyHistoryEntry>,
    bytes: usize,
}

impl CopyHistory {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn get(&self, index: usize) -> Option<&CopyHistoryEntry> {
        self.entries.get(index)
    }

    fn key_at(&self, index: usize) -> Option<HistoryKey> {
        self.entries.get(index).map(CopyHistoryEntry::key)
    }

    fn index_of(&self, key: &HistoryKey) -> Option<usize> {
        self.entries.iter().position(|entry| entry.matches_key(key))
    }

    fn remove(&mut self, index: usize) -> Option<CopyHistoryEntry> {
        let entry = self.entries.remove(index)?;
        self.bytes = self.bytes.saturating_sub(entry.stored_bytes());
        Some(entry)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn record(&mut self, entry: CopyHistoryEntry) {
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

    fn next_unpinned(
        &self,
        tried: &[HistoryKey],
        is_pinned: impl Fn(&CopyHistoryEntry) -> bool,
    ) -> Option<&CopyHistoryEntry> {
        self.entries
            .iter()
            .find(|entry| !tried.iter().any(|key| entry.matches_key(key)) && !is_pinned(entry))
    }

    fn has_entry_other_than(&self, key: &HistoryKey) -> bool {
        self.entries.iter().any(|entry| !entry.matches_key(key))
    }
}

/// Result of one background update task (ADR-0024).
enum UpdateOutcome {
    Check(Result<Option<ReleaseInfo>, String>),
    Download(Result<(std::path::PathBuf, std::path::PathBuf), String>),
}

/// A verified download waiting for the UI to become idle before handing the
/// replacement to the detached updater.
struct PreparedUpdate {
    version: String,
    zip: std::path::PathBuf,
    sha256_file: std::path::PathBuf,
}

/// Failure while building a frame. Render errors stay typed so the caller can
/// distinguish a lost graphics device from an ordinary composition error.
enum GraphicsFailure {
    Render(RenderError),
    Message(String),
}

impl std::fmt::Display for GraphicsFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Render(error) => error.fmt(formatter),
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PinDrag {
    cursor_origin: PointI,
    position_origin: PointI,
}

#[derive(Clone, Copy, Debug)]
struct PinResize {
    handle: SelectionHandle,
    anchor: PointI,
    start_zoom: i32,
    start_rect: RectI,
}

struct PinState {
    id: u64,
    _window: Window,
    handle: WindowHandle,
    source: Arc<Bitmap>,
    /// Original Unicode text for a text/code pin. Image pins leave this `None`.
    text: Option<Arc<String>>,
    /// Pixel identity for image pins; used to skip already-pinned history items.
    fingerprint: Option<ImageFingerprint>,
    /// Last shadow-composited frame submitted to the layered window. Kept so
    /// opacity changes only update the window's constant alpha.
    frame: Bitmap,
    zoom_percent: i32,
    opacity_percent: i32,
    display_size: SizeU,
    /// Image top-left in screen physical pixels; the shadow frame extends
    /// `shadow_padding` pixels around it.
    position: PointI,
    dpi: u32,
    shadow_padding: i32,
    drag: Option<PinDrag>,
    resize: Option<PinResize>,
}

struct PinCopyState {
    pin_id: u64,
    receiver: Receiver<CopyResult>,
    sequence: u32,
    pending_clipboard_pin: bool,
}

/// Result of reading/decoding one clipboard pin request on a worker.
enum PreparedClipboardPin {
    Image { image: Bitmap, png: Option<Vec<u8>> },
    Text { text: String, image: Bitmap },
}

enum PinPrepareInput {
    Clipboard(ClipboardContent),
    History(CopyHistoryEntry),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinRequestSource {
    Clipboard,
    History,
    HistoryChoice,
}

struct PendingPinRequest {
    receiver: Receiver<Result<PreparedClipboardPin, String>>,
    source: PinRequestSource,
    tried: Vec<HistoryKey>,
}

enum HistoryPreviewStatus {
    Loading,
    Ready(Bitmap),
    Failed,
}

/// Decoded image preview for the currently selected history entry. Dropped
/// whenever the panel hides or selection changes (ADR-0033).
struct HistoryPreviewState {
    key: HistoryKey,
    status: HistoryPreviewStatus,
}

struct PendingHistoryPreview {
    receiver: Receiver<Result<Bitmap, String>>,
    job: JobHandle,
    key: HistoryKey,
}

struct HistoryBackdrop {
    bitmap: Bitmap,
    bounds: RectI,
}

struct PendingHistoryBackdrop {
    receiver: Receiver<Result<HistoryBackdrop, String>>,
    job: JobHandle,
}

enum HistoryThumbnailStatus {
    Loading,
    Ready(Bitmap),
    Failed,
}

struct HistoryThumbnailEntry {
    key: ImageFingerprint,
    status: HistoryThumbnailStatus,
}

struct PendingHistoryThumbnail {
    receiver: Receiver<Result<Bitmap, String>>,
    job: JobHandle,
    key: ImageFingerprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinCreateOutcome {
    Created(u64),
    AlreadyExists(u64),
}

impl PinCreateOutcome {
    fn pin_id(self) -> u64 {
        match self {
            Self::Created(id) | Self::AlreadyExists(id) => id,
        }
    }
}

struct PendingPinSave {
    receiver: Receiver<SaveResult>,
    job: JobHandle,
    destination: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeyField {
    Capture,
    Pin,
    History,
}

struct OverlaySlot {
    // Kept solely to own the native window until the capture session ends.
    _window: Window,
    handle: WindowHandle,
    bounds: RectI,
    work_area: RectI,
    dpi: u32,
    frame: Bitmap,
    renderer: Option<OverlayRenderer>,
}

/// Cached UI Automation subregions for one top-level window (ADR-0030).
enum WindowRefinement {
    Pending,
    Ready(Vec<RectI>),
    Unavailable,
}

struct PendingRefinement {
    capture_id: u64,
    window: isize,
    receiver: Receiver<Result<Vec<RectI>, String>>,
    job: JobHandle,
}

struct CaptureState {
    // Drop the toolbar before its owner overlay so its handler is unregistered
    // and the window is destroyed explicitly rather than by the owner.
    toolbar: Option<ToolbarUi>,
    capture_id: u64,
    slots: Vec<OverlaySlot>,
    selection: Option<RectI>,
    anchor: Option<PointI>,
    active_monitor: Option<usize>,
    windows: Vec<WindowRegion>,
    refinements: HashMap<isize, WindowRefinement>,
    preview: Option<RectI>,
    preview_monitor: Option<usize>,
    press_region: Option<RectI>,
    drag_started: bool,
    selection_gesture_cancelled: bool,
    drag_threshold: PointI,
    /// Last overlay-local cursor position and its monitor, for the pointer
    /// assist (crosshair + magnifier, ADR-0020).
    cursor: Option<PointI>,
    cursor_monitor: Option<usize>,
    /// Color value format and Shift debounce for the magnifier info bar.
    loupe_color_format: LoupeColorFormat,
    loupe_shift_down: bool,
    loupe_shift_used: bool,
    /// Session-only magnifier content zoom and pan offset (ADR-0032).
    loupe_zoom: i32,
    loupe_offset: PointI,
    hint: String,
    document: Document,
    mosaics_revision: u64,
    selected_annotation: Option<usize>,
    annotation_adjust: Option<AnnotationAdjustGesture>,
    style_edit_origin: Option<StyleEditOrigin>,
    draft: Option<Annotation>,
    shape_anchor: Option<PointI>,
    line_angle_lock: Option<(f32, f32)>,
    mosaic_source: Option<Bitmap>,
    adjust: Option<AdjustGesture>,
    style_panel: Option<StylePanelKind>,
}

struct SettingsUi {
    autostart: bool,
    hide_ui: bool,
    disable_notifications: bool,
    loupe_zoom: i32,
    auto_update: bool,
    update_title: String,
    update_label: String,
    status: String,
    status_tone: SettingsStatusTone,
    recording: bool,
    recording_target: Option<HotkeyField>,
    pending_capture: HotkeyBinding,
    pending_pin: Option<HotkeyBinding>,
    pending_history: Option<HotkeyBinding>,
    recording_restore_capture: bool,
    recording_restore_pin: bool,
    recording_restore_history: bool,
}

struct App {
    context: AppContext,
    this: Weak<RefCell<App>>,
    _instance: Option<SingleInstance>,
    command_message: u32,
    message_token: usize,
    _main_window: Option<Window>,
    tray_menu_host: Option<Window>,
    main_handle: Option<WindowHandle>,
    main_visible: bool,
    active_tab: MainTab,
    main_hovered: Option<MainControl>,
    main_pressed: Option<MainControl>,
    main_focused: Option<MainControl>,
    main_status: String,
    theme: Theme,
    settings: Option<SettingsUi>,
    tray: Option<TrayIcon>,
    taskbar_created_message: u32,
    capture_hotkey: HotkeyBinding,
    /// Registration id currently bound to `capture_hotkey`, or `None` while
    /// unregistered (recording or startup failure). Two ids per action allow
    /// a candidate to be registered before the old binding is released.
    capture_hotkey_id: Option<i32>,
    pin_hotkey: Option<HotkeyBinding>,
    pin_hotkey_id: Option<i32>,
    history_hotkey: Option<HotkeyBinding>,
    history_hotkey_id: Option<i32>,
    phase: Phase,
    /// Pin being edited by the current capture-style editor session. The pin
    /// window stays hidden until this session commits or is cancelled.
    editing_pin_id: Option<u64>,
    restore_main: bool,
    pending_capture: Option<Receiver<CaptureResult>>,
    pending_capture_job: Option<JobHandle>,
    pending_refinement: Option<PendingRefinement>,
    next_capture_id: u64,
    pending_copy: Option<Receiver<CopyResult>>,
    pending_copy_job: Option<JobHandle>,
    pending_update: Option<Receiver<UpdateOutcome>>,
    pending_update_job: Option<JobHandle>,
    /// A newer published release found by the update check (ADR-0024).
    update_available: Option<ReleaseInfo>,
    update_busy: bool,
    prepared_update: Option<PreparedUpdate>,
    pending_save: Option<SavingState>,
    pending_pin_clipboard: Option<PendingPinRequest>,
    pending_pin_clipboard_job: Option<JobHandle>,
    pending_pin_copy: Option<PinCopyState>,
    pending_pin_copy_job: Option<JobHandle>,
    pending_pin_save: Option<PendingPinSave>,
    copy_history: CopyHistory,
    _history_window: Option<Window>,
    history_handle: Option<WindowHandle>,
    history_visible: bool,
    history_selected: Option<HistoryKey>,
    history_scroll: usize,
    history_hovered: Option<HistoryAction>,
    history_pressed: Option<HistoryAction>,
    history_backdrop_pressed: bool,
    history_clear_confirm: bool,
    history_status: String,
    history_preview: Option<HistoryPreviewState>,
    pending_history_preview: Option<PendingHistoryPreview>,
    history_backdrop: Option<HistoryBackdrop>,
    pending_history_backdrop: Option<PendingHistoryBackdrop>,
    history_thumbnails: Vec<HistoryThumbnailEntry>,
    pending_history_thumbnails: Vec<PendingHistoryThumbnail>,
    pins: Vec<PinState>,
    next_pin_id: u64,
    copy_sequence: u32,
    last_save_dir: Option<PathBuf>,
    effects: Vec<Effect>,
    capture: Option<CaptureState>,
    annotation_tool: Option<AnnotationTool>,
    /// Input-method state saved when the session closes the IME keyboard
    /// (ADR-0021); restored when the session ends.
    ime_modes: Option<ImeState>,
    /// In-place text editing state (interaction spec 3.5).
    text_edit: Option<TextEditInfo>,
    annotation_color: u32,
    annotation_width_dip: i32,
    annotation_hue: f32,
    annotation_saturation: f32,
    annotation_value: f32,
    last_tray_activate: Option<Instant>,
    gpu: Option<GpuContext>,
    exiting: bool,
}

/// State for the native text input (interaction spec 3.5): a color-keyed
/// EDIT popup carries the typing — including the input method's own
/// composition preview and candidate panel — while the text primitive being
/// re-edited stays hidden until the edit is done.
struct TextEditInfo {
    input: text_input::TextInput,
    /// Selection-local anchor of the text.
    anchor: PointI,
    size: i32,
    style: AnnotationStyle,
    /// Index of the text primitive being re-edited (hidden while editing).
    edit_index: Option<usize>,
    /// Current screen rectangle of the native input window.
    screen: RectI,
}

impl App {
    fn new(context: AppContext) -> Result<Self, StartupError> {
        let (annotation_hue, annotation_saturation, annotation_value) =
            argb_to_hsv(DEFAULT_ANNOTATION_COLOR);
        Ok(Self {
            context,
            this: Weak::new(),
            _instance: None,
            command_message: 0,
            message_token: 0,
            _main_window: None,
            tray_menu_host: None,
            main_handle: None,
            main_visible: false,
            active_tab: MainTab::Home,
            main_hovered: None,
            main_pressed: None,
            main_focused: None,
            main_status: String::new(),
            theme: theme::system_theme(),
            settings: None,
            tray: None,
            taskbar_created_message: 0,
            capture_hotkey: HotkeyBinding::default(),
            capture_hotkey_id: None,
            pin_hotkey: None,
            pin_hotkey_id: None,
            history_hotkey: None,
            history_hotkey_id: None,
            phase: Phase::Idle,
            editing_pin_id: None,
            restore_main: false,
            pending_capture: None,
            pending_capture_job: None,
            pending_refinement: None,
            next_capture_id: 1,
            pending_copy: None,
            pending_copy_job: None,
            pending_update: None,
            pending_update_job: None,
            update_available: None,
            update_busy: false,
            prepared_update: None,
            pending_save: None,
            pending_pin_clipboard: None,
            pending_pin_clipboard_job: None,
            pending_pin_copy: None,
            pending_pin_copy_job: None,
            pending_pin_save: None,
            copy_history: CopyHistory::default(),
            _history_window: None,
            history_handle: None,
            history_visible: false,
            history_selected: None,
            history_scroll: 0,
            history_hovered: None,
            history_pressed: None,
            history_backdrop_pressed: false,
            history_clear_confirm: false,
            history_status: String::new(),
            history_preview: None,
            pending_history_preview: None,
            history_backdrop: None,
            pending_history_backdrop: None,
            history_thumbnails: Vec::new(),
            pending_history_thumbnails: Vec::new(),
            pins: Vec::new(),
            next_pin_id: 1,
            copy_sequence: 0,
            last_save_dir: None,
            effects: Vec::new(),
            capture: None,
            annotation_tool: None,
            ime_modes: None,
            text_edit: None,
            annotation_color: DEFAULT_ANNOTATION_COLOR,
            annotation_width_dip: DEFAULT_ANNOTATION_WIDTH_DIP,
            annotation_hue,
            annotation_saturation,
            annotation_value,
            last_tray_activate: None,
            gpu: None,
            exiting: false,
        })
    }

    fn create_ui(&mut self, show_main: bool) -> Result<(), StartupError> {
        // Every worker wake-up carries this unguessable token. Without it a
        // same-user process could post an app-defined message id and make the
        // UI poll the wrong pending task or commit/cancel unrelated state.
        self.message_token = random_u64()? as usize;
        let configured_hotkey = self.context.config.hotkeys.capture.clone();
        let default_hotkey = HotkeyBinding::default();
        let (capture_hotkey, hotkey_config_error) = match HotkeyBinding::parse(&configured_hotkey) {
            Ok(binding) => (binding, None),
            Err(error) => {
                log::warn!(
                    "invalid configured capture hotkey; falling back to {default_hotkey}: {error}"
                );
                (default_hotkey, Some(error))
            }
        };
        self.capture_hotkey = capture_hotkey;
        let hotkey_text = capture_hotkey.to_string();
        if hotkey_config_error.is_some() {
            self.context.config.hotkeys.capture = hotkey_text.clone();
        }
        let configured_pin = self.context.config.hotkeys.pin_clipboard.clone();
        let default_pin = HotkeyBinding::parse(hotkey::DEFAULT_PIN_HOTKEY).ok();
        let (pin_hotkey, pin_config_error) = match configured_pin.as_deref().map(str::trim) {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured pin hotkey; falling back to {default_pin:?}: {error}"
                    );
                    (default_pin, Some(error))
                }
            },
        };
        self.pin_hotkey = pin_hotkey;
        let pin_text = pin_hotkey.map(|binding| binding.to_string());
        if pin_config_error.is_some() {
            self.context.config.hotkeys.pin_clipboard = pin_text.clone();
        }
        let configured_history = self.context.config.hotkeys.history.clone();
        let default_history = HotkeyBinding::parse(hotkey::DEFAULT_HISTORY_HOTKEY).ok();
        let (history_hotkey, history_config_error) = match configured_history
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured history hotkey; falling back to {default_history:?}: {error}"
                    );
                    (default_history, Some(error))
                }
            },
        };
        self.history_hotkey = history_hotkey;
        let history_text = history_hotkey.map(|binding| binding.to_string());
        if history_config_error.is_some() {
            self.context.config.hotkeys.history = history_text.clone();
        }

        let bounds = main_window_bounds();
        let weak = self.this.clone();
        let window = Window::create(
            &WindowConfig {
                title: WINDOW_TITLE,
                bounds,
                kind: WindowKind::Canvas,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_main_event(event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        )?;
        let handle = window.handle();

        self._main_window = Some(window);
        self.main_handle = Some(handle);
        theme::apply_title_bar_theme(handle, self.theme);

        if show_main {
            handle.show();
            handle.activate();
            let _ = handle.focus();
            self.main_visible = true;
        }

        let mut setup_errors = Vec::new();
        if let Some(error) = hotkey_config_error {
            setup_errors.push(format!(
                "配置中的截图热键无效，已回退到{hotkey_text}：{error}"
            ));
        }
        if let Some(error) = pin_config_error {
            let fallback = pin_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的贴图热键无效，已回退到{fallback}：{error}"));
        }
        if let Some(error) = history_config_error {
            let fallback = history_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的历史热键无效，已回退到{fallback}：{error}"));
        }
        match capture_hotkey.register(handle, HOTKEY_CAPTURE) {
            Ok(()) => {
                self.capture_hotkey_id = Some(HOTKEY_CAPTURE);
                log::info!("registered capture hotkey {hotkey_text}");
            }
            Err(error) => {
                log::warn!("failed to register capture hotkey {hotkey_text}: {error}");
                setup_errors.push(format!("截图热键 {hotkey_text} 注册失败：{error}"));
            }
        }
        if let Some(binding) = pin_hotkey {
            match binding.register(handle, HOTKEY_PIN) {
                Ok(()) => {
                    self.pin_hotkey_id = Some(HOTKEY_PIN);
                    log::info!("registered pin hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register pin hotkey {binding}: {error}");
                    setup_errors.push(format!("贴图热键 {binding} 注册失败：{error}"));
                }
            }
        }
        if let Some(binding) = history_hotkey {
            match binding.register(handle, HOTKEY_HISTORY) {
                Ok(()) => {
                    self.history_hotkey_id = Some(HOTKEY_HISTORY);
                    log::info!("registered history hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register history hotkey {binding}: {error}");
                    setup_errors.push(format!("历史热键 {binding} 注册失败：{error}"));
                }
            }
        }

        if self.context.config.autostart {
            match std::env::current_exe() {
                Ok(exe) => {
                    if let Err(error) = autostart::set_enabled(true, &exe) {
                        setup_errors.push(format!("刷新开机自启失败：{error}"));
                    }
                }
                Err(error) => {
                    setup_errors.push(format!("无法读取程序路径以刷新开机自启：{error}"));
                }
            }
        }

        let weak = self.this.clone();
        match Window::create(
            &WindowConfig {
                title: "Dimple 复制历史",
                bounds: history_panel_bounds(),
                kind: WindowKind::HistoryPanel,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_history_event(event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        ) {
            Ok(window) => {
                self.history_handle = Some(window.handle());
                self._history_window = Some(window);
            }
            Err(error) => {
                log::warn!("failed to create copy history panel window: {error}");
            }
        }

        match TrayIcon::install(handle, &tray_tooltip(&hotkey_text, pin_text.as_deref())) {
            Ok(tray) => {
                self.taskbar_created_message = tray::taskbar_created_message().unwrap_or(0);
                self.tray = Some(tray);
                match Window::create(
                    &WindowConfig {
                        title: "Dimple 托盘菜单宿主",
                        bounds: offscreen_helper_bounds(),
                        kind: WindowKind::TrayMenuHost,
                        visible: false,
                    },
                    |_| {},
                ) {
                    Ok(host) => {
                        host.handle().show_inactive();
                        self.tray_menu_host = Some(host);
                    }
                    Err(error) => {
                        log::warn!("failed to create tray menu host window: {error}");
                    }
                }
                log::info!("tray icon installed");
            }
            Err(error) => {
                log::warn!("failed to install tray icon: {error}");
                setup_errors.push(format!("托盘不可用：{error}"));
            }
        }

        if let Some(error) = &self.context.logging_error {
            setup_errors.push(format!("文件日志不可用：{error}"));
        }

        if !show_main && self.tray.is_none() {
            handle.show();
            handle.activate();
            let _ = handle.focus();
            self.main_visible = true;
        }

        if !setup_errors.is_empty() && self.tray.is_some() {
            self.notify_tray("Dimple 启动", &setup_errors.join("；"));
        }

        if !setup_errors.is_empty() {
            self.set_status(&setup_errors.join("；"));
        }
        log::info!(
            "Dimple {} interactive shell ready",
            env!("CARGO_PKG_VERSION")
        );
        // Optional silent update check (ADR-0024): only records the result for
        // the settings page; never downloads or prompts.
        if self.context.config.check_updates_on_start {
            self.check_update_now(true);
        }
        Ok(())
    }

    /// Re-docks the non-draggable main window to the bottom-right corner of
    /// the primary work area (ADR-0026).
    fn reposition_main_bottom_right(&mut self) {
        if let Some(handle) = self.main_handle {
            let _ = handle.move_to(main_window_bounds());
        }
    }

    fn on_main_event(&mut self, event: WindowEvent) {
        if self.exiting {
            return;
        }
        match event.kind {
            WindowEventKind::HotKey { id } => {
                if Some(id) == self.capture_hotkey_id {
                    self.start_capture();
                } else if Some(id) == self.pin_hotkey_id {
                    self.on_pin_hotkey();
                } else if Some(id) == self.history_hotkey_id {
                    self.open_history_panel();
                }
                return;
            }
            WindowEventKind::SettingChanged => {
                self.refresh_theme();
                self.reposition_main_bottom_right();
                return;
            }
            // The non-draggable main window re-docks to the bottom-right
            // corner when the work area or resolution changes (ADR-0026).
            WindowEventKind::DisplayChanged => {
                self.reposition_main_bottom_right();
                return;
            }
            WindowEventKind::DpiChanged { .. } => {
                self.reposition_main_bottom_right();
                self.invalidate_main();
                return;
            }
            WindowEventKind::AppMessage {
                message,
                wparam,
                lparam,
            } => {
                self.on_app_message(message, wparam, lparam);
                return;
            }
            WindowEventKind::Close => {
                self.close_main_window();
                return;
            }
            WindowEventKind::Minimize => {
                self.minimize_main_window();
                return;
            }
            WindowEventKind::Activated { active: false } => {
                self.on_main_deactivated();
                return;
            }
            _ => {}
        }
        self.on_main_view_event(event);
    }

    fn on_main_view_event(&mut self, event: WindowEvent) {
        match event.kind {
            WindowEventKind::Paint => self.paint_main_window(),
            WindowEventKind::Size { .. } => self.invalidate_main(),
            WindowEventKind::MouseMove { x, y, .. } => {
                let next = self.ui_hit_test(x, y);
                if self.main_hovered != next {
                    self.main_hovered = next;
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.main_hovered.take().is_some() {
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if let Some(control) = self.ui_hit_test(x, y) {
                    self.main_pressed = Some(control);
                    self.main_focused = Some(control);
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                let pressed = self.main_pressed.take();
                if pressed.is_some() {
                    self.invalidate_main();
                }
                if let Some(pressed) = pressed {
                    if self.ui_hit_test(x, y) == Some(pressed) {
                        self.invoke_control(pressed);
                    }
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.on_main_key(virtual_key, modifiers),
            _ => {}
        }
    }

    fn on_main_deactivated(&mut self) {
        let mut changed = false;
        if self.main_hovered.take().is_some() {
            changed = true;
        }
        if self.main_pressed.take().is_some() {
            changed = true;
        }
        if changed {
            self.invalidate_main();
        }
        self.cancel_recording_if_active("窗口失去激活，已取消录制。");
    }

    fn cancel_recording_if_active(&mut self, message: &str) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording(message);
        }
    }

    fn close_main_window(&mut self) {
        self.cancel_recording_if_active("窗口关闭到托盘，已取消录制。");
        if self.tray.is_some() {
            self.hide_main();
        } else {
            self.request_exit();
        }
    }

    fn minimize_main_window(&mut self) {
        self.cancel_recording_if_active("窗口已最小化，已取消录制。");
        // Minimize hides to the tray like closing does, so the window can
        // always be brought back from the tray icon. Without a tray there is
        // nowhere to hide, so it falls back to a real taskbar minimize.
        if self.tray.is_some() {
            self.hide_main();
            let hotkey = self.capture_hotkey.to_string();
            self.set_status(&format!(
                "已收进托盘；按{hotkey} 截图，左键单击托盘图标重新显示窗口，右键打开菜单。"
            ));
        } else if let Some(handle) = self.main_handle {
            handle.minimize();
        }
    }

    fn on_main_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        let recording = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording);
        if recording {
            self.on_recording_key(virtual_key, modifiers);
            return;
        }
        match virtual_key {
            VK_TAB => self.cycle_focus(modifiers.shift),
            VK_RETURN | VK_SPACE => {
                if let Some(control) = self.main_focused {
                    self.invoke_control(control);
                }
            }
            VK_ESCAPE if self.active_tab != MainTab::Home => self.cancel_settings(),
            _ => {}
        }
    }

    fn refresh_theme(&mut self) {
        let next = theme::system_theme();
        if next == self.theme {
            return;
        }
        self.theme = next;
        if let Some(handle) = self.main_handle {
            theme::apply_title_bar_theme(handle, next);
        }
        self.invalidate_main();
        self.invalidate_history_panel();
        log::info!("system theme changed to {:?}", next);
    }

    fn on_recording_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        if virtual_key == VK_ESCAPE {
            self.cancel_recording("已取消录制，仍使用当前生效的热键。");
            return;
        }
        if hotkey::is_modifier_key(virtual_key) {
            return;
        }
        let Some(target) = self
            .settings
            .as_ref()
            .and_then(|settings| settings.recording_target)
        else {
            return;
        };
        if matches!(target, HotkeyField::Pin | HotkeyField::History)
            && matches!(virtual_key, VK_BACK | VK_DELETE)
        {
            let restore = {
                let Some(settings) = self.settings.as_mut() else {
                    return;
                };
                settings.recording = false;
                settings.recording_target = None;
                let label = match target {
                    HotkeyField::History => {
                        settings.pending_history = None;
                        "历史热键"
                    }
                    _ => {
                        settings.pending_pin = None;
                        "贴图热键"
                    }
                };
                settings.status = format!("{label}已清空；点击“保存”后生效。");
                settings.status_tone = SettingsStatusTone::Info;
                (
                    settings.recording_restore_capture,
                    settings.recording_restore_pin,
                    settings.recording_restore_history,
                )
            };
            self.invalidate_main();
            if let Err(error) = self.restore_active_hotkeys(restore.0, restore.1, restore.2) {
                let label = match target {
                    HotkeyField::History => "历史热键",
                    _ => "贴图热键",
                };
                self.set_settings_status(&format!("{label}已清空，但恢复原热键失败：{error}"));
            }
            log::info!("recorded empty {target:?} hotkey candidate");
            return;
        }
        let candidate = match HotkeyBinding::from_pressed(virtual_key, modifiers) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.set_settings_status(&format!(
                    "该组合不可用：{error}。请重新输入，或按 Esc 取消。"
                ));
                if let Some(handle) = self.main_handle {
                    let _ = handle.focus();
                }
                return;
            }
        };
        let duplicate = self.settings.as_ref().is_some_and(|settings| {
            pending_hotkey_conflict(
                target,
                candidate,
                settings.pending_capture,
                settings.pending_pin,
                settings.pending_history,
            )
        });
        let (restore_capture, restore_pin, restore_history) = {
            let Some(settings) = self.settings.as_mut() else {
                return;
            };
            settings.recording = false;
            settings.recording_target = None;
            match target {
                HotkeyField::Capture => {
                    settings.pending_capture = candidate;
                }
                HotkeyField::Pin => {
                    settings.pending_pin = Some(candidate);
                }
                HotkeyField::History => {
                    settings.pending_history = Some(candidate);
                }
            }
            let recorded = match target {
                HotkeyField::Capture => "新组合已记录",
                HotkeyField::Pin => "新贴图热键已记录",
                HotkeyField::History => "新历史热键已记录",
            };
            if duplicate {
                settings.status = format!("{recorded}；与其他待保存热键相同，请修改后再保存。");
                settings.status_tone = SettingsStatusTone::Warning;
            } else {
                settings.status = format!("{recorded}；点击“保存”后生效。");
                settings.status_tone = SettingsStatusTone::Info;
            }
            (
                settings.recording_restore_capture,
                settings.recording_restore_pin,
                settings.recording_restore_history,
            )
        };
        self.invalidate_main();
        if let Err(error) =
            self.restore_active_hotkeys(restore_capture, restore_pin, restore_history)
        {
            self.set_settings_status(&format!("新组合已记录，但恢复原热键失败：{error}"));
        }
        log::info!("recorded {target:?} hotkey candidate {candidate}");
    }

    fn cycle_focus(&mut self, backwards: bool) {
        let next = match self.main_focused {
            Some(control) => control.next_in_tab(self.active_tab, backwards),
            None if backwards => MainControl::last_for_tab(self.active_tab),
            None => MainControl::first_for_tab(self.active_tab),
        };
        self.main_focused = Some(next);
        self.invalidate_main();
    }

    fn invoke_control(&mut self, control: MainControl) {
        match control {
            MainControl::Tab(tab) => self.activate_tab(tab),
            MainControl::Window(action) => self.invoke_window_action(action),
            MainControl::Home(action) => self.invoke_main_action(action),
            MainControl::Hotkey(control) => self.invoke_hotkey_control(control),
            MainControl::Setting(control) => self.invoke_settings_control(control),
        }
    }

    fn activate_tab(&mut self, tab: MainTab) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        if self.active_tab == tab {
            return;
        }
        match tab {
            MainTab::Home => {
                self.cancel_recording_if_active("已取消录制。");
                let dirty = self.settings_dirty();
                self.close_settings_view();
                self.main_focused = Some(MainControl::Tab(MainTab::Home));
                if dirty {
                    self.set_status("未保存的设置更改已取消。");
                }
                log::info!("main tab switched to home");
            }
            MainTab::Hotkey | MainTab::Settings => {
                if self.settings.is_none() {
                    self.settings = Some(self.build_settings_ui());
                } else {
                    self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
                }
                self.active_tab = tab;
                self.main_hovered = None;
                self.main_pressed = None;
                self.invalidate_main();
                log::info!("main tab switched to {}", tab.label());
            }
        }
    }

    fn settings_dirty(&self) -> bool {
        let Some(settings) = self.settings.as_ref() else {
            return false;
        };
        settings.recording
            || settings.pending_capture != self.capture_hotkey
            || settings.pending_pin != self.pin_hotkey
            || settings.pending_history != self.history_hotkey
            || settings.autostart != self.context.config.autostart
            || settings.hide_ui != self.context.config.hide_ui_on_capture
            || settings.disable_notifications != self.context.config.disable_notifications
            || normalize_loupe_zoom(settings.loupe_zoom)
                != normalize_loupe_zoom(self.context.config.loupe_zoom)
            || settings.auto_update != self.context.config.check_updates_on_start
    }

    fn header_surface(&self) -> HeaderSurface {
        HeaderSurface {
            active_tab: self.active_tab,
            hovered_tab: tab_of(self.main_hovered),
            pressed_tab: tab_of(self.main_pressed),
            focused_tab: tab_of(self.main_focused),
            hovered_action: window_action_of(self.main_hovered),
            pressed_action: window_action_of(self.main_pressed),
            focused_action: window_action_of(self.main_focused),
        }
    }

    fn invoke_window_action(&mut self, action: WindowAction) {
        match action {
            WindowAction::HideToTray => {
                self.cancel_recording_if_active("已隐藏到托盘，已取消录制。");
                if self.tray.is_some() {
                    self.hide_main();
                    let hotkey = self.capture_hotkey.to_string();
                    self.set_status(&format!(
                        "已隐藏到托盘；按 {hotkey} 截图，左键单击托盘图标重新显示窗口，右键打开菜单。"
                    ));
                } else if self.active_tab == MainTab::Home {
                    self.set_status("托盘不可用，无法隐藏窗口。");
                } else {
                    self.set_settings_status("托盘不可用，无法隐藏窗口。");
                }
            }
            WindowAction::Exit => self.request_exit(),
        }
    }

    fn invoke_main_action(&mut self, action: MainAction) {
        match action {
            MainAction::StartCapture => self.start_capture(),
        }
    }

    fn ui_hit_test(&self, x: i32, y: i32) -> Option<MainControl> {
        let handle = self.main_handle?;
        let size = handle.client_size().ok()?;
        let dpi = handle.dpi();
        let point = PointI::new(x, y);
        if let Some(tab) = tab_bar_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Tab(tab));
        }
        if let Some(action) = header_actions_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Window(action));
        }
        match self.active_tab {
            MainTab::Home => main_layout(size.width, size.height, dpi)
                .hit_test(point)
                .map(MainControl::Home),
            MainTab::Hotkey => {
                self.settings.as_ref()?;
                hotkey_layout(size.width, size.height, dpi)
                    .hit_test(point)
                    .map(MainControl::Hotkey)
            }
            MainTab::Settings => {
                self.settings.as_ref()?;
                settings_layout(size.width, size.height, dpi)
                    .hit_test(point)
                    .map(MainControl::Setting)
            }
        }
    }

    fn invalidate_main(&self) {
        if let Some(handle) = self.main_handle {
            if let Err(error) = handle.invalidate() {
                log::warn!("failed to invalidate main window: {error}");
            }
        }
    }

    fn paint_main_window(&self) {
        let Some(handle) = self.main_handle else {
            return;
        };
        let size = match handle.client_size() {
            Ok(size) => size,
            Err(error) => {
                log::warn!("failed to measure main window client area: {error}");
                return;
            }
        };
        let dpi = handle.dpi();
        let header = self.header_surface();
        let frame = match self.active_tab {
            MainTab::Home => {
                let surface = MainWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    status: &self.main_status,
                    hovered: home_action_of(self.main_hovered),
                    pressed: home_action_of(self.main_pressed),
                    focused: home_action_of(self.main_focused),
                };
                render_main_window(&surface)
            }
            MainTab::Hotkey => {
                let Some(settings) = self.settings.as_ref() else {
                    return;
                };
                let capture_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::Capture);
                let capture_modified =
                    !capture_recording && settings.pending_capture != self.capture_hotkey;
                let (capture_caption, capture_value) = if capture_recording {
                    ("正在录制".to_owned(), "请按下快捷键。".to_owned())
                } else if capture_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings.pending_capture.to_string(),
                    )
                } else {
                    ("当前热键".to_owned(), self.capture_hotkey.to_string())
                };
                let pin_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::Pin);
                let pin_modified = !pin_recording && settings.pending_pin != self.pin_hotkey;
                let (pin_caption, pin_value) = if pin_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if pin_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_pin
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.pin_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let history_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::History);
                let history_modified =
                    !history_recording && settings.pending_history != self.history_hotkey;
                let (history_caption, history_value) = if history_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if history_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_history
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.history_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let surface = HotkeyWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    hotkey_caption: &capture_caption,
                    hotkey_value: &capture_value,
                    hotkey_recording: capture_recording,
                    hotkey_modified: capture_modified,
                    pin_caption: &pin_caption,
                    pin_value: &pin_value,
                    pin_recording,
                    pin_modified,
                    history_caption: &history_caption,
                    history_value: &history_value,
                    history_recording,
                    history_modified,
                    status: &settings.status,
                    status_tone: settings.status_tone,
                    hovered: hotkey_control_of(self.main_hovered),
                    pressed: hotkey_control_of(self.main_pressed),
                    focused: hotkey_control_of(self.main_focused),
                };
                render_hotkey_window(&surface)
            }
            MainTab::Settings => {
                let Some(settings) = self.settings.as_ref() else {
                    return;
                };
                let loupe_zoom_label = format!("{}×", settings.loupe_zoom);
                let surface = SettingsWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    autostart: settings.autostart,
                    hide_ui: settings.hide_ui,
                    disable_notifications: settings.disable_notifications,
                    loupe_zoom_label: &loupe_zoom_label,
                    loupe_zoom_decrease_enabled: stepped_loupe_zoom(settings.loupe_zoom, -1)
                        != settings.loupe_zoom,
                    loupe_zoom_increase_enabled: stepped_loupe_zoom(settings.loupe_zoom, 1)
                        != settings.loupe_zoom,
                    auto_update: settings.auto_update,
                    update_title: &settings.update_title,
                    update_label: &settings.update_label,
                    status: &settings.status,
                    status_tone: settings.status_tone,
                    hovered: setting_control_of(self.main_hovered),
                    pressed: setting_control_of(self.main_pressed),
                    focused: setting_control_of(self.main_focused),
                };
                render_settings_window(&surface)
            }
        };
        match frame {
            Ok(frame) => {
                if let Err(error) = present_window_frame(handle, &frame) {
                    log::warn!("failed to present main window frame: {error}");
                }
            }
            Err(error) => log::warn!("failed to render main window frame: {error}"),
        }
    }

    fn on_app_message(&mut self, message: u32, wparam: usize, lparam: isize) {
        if self.command_message != 0 && message == self.command_message {
            self.on_forwarded_command(wparam as u32);
            return;
        }
        if message == MSG_CAPTURE_READY {
            if wparam != self.message_token {
                log::warn!("ignored capture wake with an invalid token");
                return;
            }
            self.on_capture_ready();
            return;
        }
        if message == MSG_COPY_READY {
            if wparam != self.message_token {
                log::warn!("ignored copy wake with an invalid token");
                return;
            }
            self.on_copy_ready();
            return;
        }
        if message == MSG_UPDATE_READY {
            if wparam != self.message_token {
                log::warn!("ignored update wake with an invalid token");
                return;
            }
            self.on_update_ready();
            return;
        }
        if message == MSG_SAVE_READY {
            if wparam != self.message_token {
                log::warn!("ignored save wake with an invalid token");
                return;
            }
            self.on_save_ready();
            return;
        }
        if message == MSG_WINDOW_REFINED {
            if wparam != self.message_token {
                log::warn!("ignored window refinement wake with an invalid token");
                return;
            }
            self.on_window_refined();
            return;
        }
        if message == MSG_HISTORY_PREVIEW_READY {
            if wparam != self.message_token {
                log::warn!("ignored history preview wake with an invalid token");
                return;
            }
            self.on_history_preview_ready();
            return;
        }
        if message == MSG_HISTORY_THUMBNAIL_READY {
            if wparam != self.message_token {
                log::warn!("ignored history thumbnail wake with an invalid token");
                return;
            }
            self.on_history_thumbnail_ready();
            return;
        }
        if message == MSG_HISTORY_BACKDROP_READY {
            if wparam != self.message_token {
                log::warn!("ignored history backdrop wake with an invalid token");
                return;
            }
            self.on_history_backdrop_ready();
            return;
        }
        if message == text_input::MSG_TEXT_COMMIT {
            if lparam as usize != self.message_token {
                log::warn!("ignored text commit with an invalid token");
                return;
            }
            self.commit_text_edit();
            return;
        }
        if message == text_input::MSG_TEXT_CANCEL {
            if lparam as usize != self.message_token {
                log::warn!("ignored text cancel with an invalid token");
                return;
            }
            self.cancel_text_edit();
            return;
        }
        if message == text_input::MSG_TEXT_MOVED {
            if (wparam >> 32) as u32 != self.message_token as u32 {
                log::warn!("ignored text move with an invalid token");
                return;
            }
            self.on_text_input_moved(wparam as u32 as i32, lparam as i32);
            return;
        }
        if message == MSG_PIN_CLIPBOARD_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-clipboard wake with an invalid token");
                return;
            }
            self.on_pin_clipboard_ready();
            return;
        }
        if message == MSG_PIN_COPY_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-copy wake with an invalid token");
                return;
            }
            self.on_pin_copy_ready();
            return;
        }
        if message == MSG_PIN_SAVE_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-save wake with an invalid token");
                return;
            }
            self.on_pin_save_ready();
            return;
        }
        if message == tray::CALLBACK_MESSAGE {
            if self.phase != Phase::Idle || self.exiting {
                return;
            }
            match tray::classify_notification(lparam) {
                // A single left click re-shows the control window; capture
                // stays on the hotkey and the tray menu (interaction spec 6).
                // One physical click can deliver several left-button flavors,
                // so activations within a short window are collapsed.
                Some(TrayEvent::Activate) => {
                    let now = Instant::now();
                    let debounced = self
                        .last_tray_activate
                        .is_some_and(|last| now.duration_since(last) < Duration::from_millis(400));
                    if debounced {
                        return;
                    }
                    self.last_tray_activate = Some(now);
                    log::info!("tray icon activated");
                    self.show_primary_window();
                }
                Some(TrayEvent::ContextMenu) => {
                    log::info!("tray context menu requested");
                    self.effects.push(Effect::TrayMenu {
                        anchor: tray::notification_anchor(wparam),
                    });
                }
                None => {
                    // Routine shell noise (raw button messages, hover popups,
                    // balloon lifecycle) is expected with version 4 callbacks;
                    // anything else should stay visible for diagnosis.
                    if !tray::is_routine_notification(lparam) {
                        log::info!("unhandled tray notification lparam={lparam:#x}");
                    }
                }
            }
            return;
        }
        if self.taskbar_created_message != 0 && message == self.taskbar_created_message {
            if let Some(tray) = self.tray.as_mut() {
                if let Err(error) = tray.reinstall() {
                    log::warn!("failed to restore tray icon after Explorer restart: {error}");
                }
            }
        }
    }

    fn on_forwarded_command(&mut self, command: u32) {
        if self.exiting {
            return;
        }
        // The installer and uninstaller must be able to stop a background
        // instance even while the settings page is recording a hotkey. Unlike
        // closing the main window, this ends the whole process cleanly.
        if command == single_instance::COMMAND_SHUTDOWN {
            self.request_exit();
            return;
        }
        let recording = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording);
        if recording && command != single_instance::COMMAND_SETTINGS {
            return;
        }
        match command {
            single_instance::COMMAND_SHOW => {
                if self.phase == Phase::Idle {
                    self.show_primary_window();
                }
            }
            single_instance::COMMAND_CAPTURE => self.start_capture(),
            single_instance::COMMAND_SETTINGS => self.open_settings(),
            single_instance::COMMAND_PIN_CLIPBOARD => self.try_pin_from_clipboard(),
            _ => log::warn!("unknown forwarded command {command}"),
        }
    }

    fn apply_tray_menu_choice(&mut self, choice: TrayMenuChoice) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        match choice {
            TrayMenuChoice::ShowWindow => self.show_primary_window(),
            TrayMenuChoice::Capture => self.start_capture(),
            TrayMenuChoice::PinClipboard => self.try_pin_from_clipboard(),
            TrayMenuChoice::History => self.open_history_panel(),
            TrayMenuChoice::Settings => self.open_settings(),
            TrayMenuChoice::Exit => self.request_exit(),
        }
    }

    fn start_capture(&mut self) {
        if self.phase != Phase::Idle
            || self.exiting
            || self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(main_handle) = self.main_handle else {
            return;
        };
        if !main_handle.is_valid() {
            return;
        }
        let history_was_visible = self.history_visible || self.pending_history_backdrop.is_some();
        self.hide_history_panel();

        let hide_ui = self.context.config.hide_ui_on_capture;
        let restore_main = self.main_visible && hide_ui;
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
        let job = jobs::spawn_capture(move || {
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
            if sender.send(result).is_ok() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_CAPTURE_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after capture: {error}");
                }
            }
        });
        self.pending_capture_job = Some(job);
    }

    fn on_capture_ready(&mut self) {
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

    fn start_overlay_session(&mut self, payload: CapturePayload) -> Result<(), String> {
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
            loupe_shift_down: false,
            loupe_shift_used: false,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom),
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

    fn render_overlay(&mut self, index: usize) -> Result<(), GraphicsFailure> {
        self.sync_mosaics()?;
        let toolbar_screen = self.toolbar_layout().map(|layout| layout.bounds);
        let editing = self.phase == Phase::Editing;
        let phase = self.phase;
        let text_editing = self.text_edit.is_some();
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
        let hint = if self.editing_pin_id.is_some() {
            "贴图编辑 · 选择工具继续标注 · Enter/Ctrl+C 更新并复制 · Ctrl+S 保存 · Esc 取消"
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
                        } else if self.editing_pin_id.is_some() {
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
    fn paint_overlay_with_recovery(&mut self, index: usize) {
        for attempt in 0..2 {
            match self.render_overlay(index) {
                Ok(()) => return,
                Err(GraphicsFailure::Render(error)) if error.is_device_lost() && attempt == 0 => {
                    log::warn!("overlay graphics device lost; rebuilding: {error}");
                    if let Err(recovery_error) = self.rebuild_gpu_after_loss() {
                        self.fail_capture_for_graphics_loss(&recovery_error);
                        return;
                    }
                }
                Err(error) => {
                    let lost = matches!(
                        &error,
                        GraphicsFailure::Render(render_error) if render_error.is_device_lost()
                    );
                    log::warn!("overlay render failed: {error}");
                    if lost {
                        self.fail_capture_for_graphics_loss(&error.to_string());
                    } else {
                        self.show_capture_hint("遮罩绘制失败，请重试或按 Esc 取消。".to_owned());
                    }
                    return;
                }
            }
        }
    }

    /// Replaces the UI-thread device and drops every renderer tied to the old
    /// device. Each renderer lazily recreates its swap chain from the retained
    /// CPU frame on the next paint.
    fn rebuild_gpu_after_loss(&mut self) -> Result<(), String> {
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

    fn fail_capture_for_graphics_loss(&mut self, error: &str) {
        let message = format!("图形设备丢失且无法恢复，已结束本次截图：{error}");
        self.report_failure(message.clone());
        self.notify_tray("Dimple 截图", &message);
    }

    fn on_overlay_event(&mut self, event: WindowEvent) {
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
                    self.on_shift_key_up();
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

    fn on_pointer_down(&mut self, index: usize, point: PointI) {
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

    fn on_pointer_move(&mut self, index: usize, current: PointI, constrain: bool) {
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
                if constrain {
                    capture.loupe_shift_used = true;
                }
                if capture.drag_started {
                    let Some(canvas) = overlay_canvas(capture, index) else {
                        return;
                    };
                    let endpoint = selection_endpoint(anchor, current, canvas, constrain);
                    capture.selection = RectI::from_inclusive_points(anchor, endpoint, canvas);
                    repaint = true;
                } else if drag_threshold_crossed(anchor, current, capture.drag_threshold) {
                    let Some(canvas) = overlay_canvas(capture, index) else {
                        return;
                    };
                    capture.drag_started = true;
                    old_preview_monitor = capture.preview_monitor.take();
                    capture.preview = None;
                    capture.press_region = None;
                    let endpoint = selection_endpoint(anchor, current, canvas, constrain);
                    capture.selection = RectI::from_inclusive_points(anchor, endpoint, canvas);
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
    fn maybe_request_refinement(&mut self, window: &WindowRegion) {
        if self.phase != Phase::Selecting || self.pending_refinement.is_some() {
            return;
        }
        let Some(main_handle) = self.main_handle else {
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
        let job = jobs::spawn_uia(move |token| {
            let result = window_subregions(hwnd, bounds, || token.is_cancelled())
                .map_err(|error| error.to_string());
            if sender.send(result).is_ok()
                && let Err(error) =
                    main_handle.post_app_message(MSG_WINDOW_REFINED, message_token, 0)
            {
                log::warn!("failed to wake UI after window refinement: {error}");
            }
        });
        self.pending_refinement = Some(PendingRefinement {
            capture_id,
            window: hwnd,
            receiver,
            job,
        });
    }

    fn on_window_refined(&mut self) {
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

    fn refresh_preview_after_refinement(&mut self) {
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

    fn on_pointer_up(&mut self, index: usize, point: PointI, constrain: bool) {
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
            if constrain && capture.drag_started {
                capture.loupe_shift_used = true;
            }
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

    fn handle_session_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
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
        if virtual_key != VK_SHIFT {
            if let Some(capture) = self.capture.as_mut() {
                if capture.loupe_shift_down {
                    capture.loupe_shift_used = true;
                }
            }
        }
        match virtual_key {
            VK_ESCAPE => self.on_escape(),
            VK_RETURN if self.phase == Phase::Editing && !self.editing_gesture_in_progress() => {
                self.begin_copy();
            }
            VK_C if modifiers.control
                && self.phase == Phase::Editing
                && !self.editing_gesture_in_progress() =>
            {
                self.begin_copy();
            }
            VK_C if !modifiers.control && !modifiers.alt && self.loupe_visible() => {
                self.copy_loupe_color();
            }
            VK_SHIFT => self.on_shift_key_down(),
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

    fn loupe_visible(&self) -> bool {
        let Some(capture) = self.capture.as_ref() else {
            return false;
        };
        let Some(index) = capture.cursor_monitor else {
            return false;
        };
        pointer_assist_target(self.phase, capture, index).is_some()
    }

    fn handle_session_wheel(&mut self, delta: i32, modifiers: KeyModifiers) {
        if self.exiting || self.text_edit.is_some() || delta == 0 {
            return;
        }
        if modifiers.alt || modifiers.win {
            return;
        }
        let steps = delta / 120;
        if steps == 0 || !self.loupe_visible() {
            return;
        }
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        if modifiers.shift {
            capture.loupe_shift_used = true;
        }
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
        } else if modifiers.shift {
            // Shift + wheel pans horizontally (standard horizontal scroll).
            let next = stepped_loupe_offset(capture.loupe_offset, -steps, 0, capture.loupe_zoom);
            if next != capture.loupe_offset {
                capture.loupe_offset = next;
                true
            } else {
                false
            }
        } else {
            let next = stepped_loupe_zoom(capture.loupe_zoom, steps);
            if next != capture.loupe_zoom {
                capture.loupe_zoom = next;
                capture.loupe_offset = clamp_loupe_offset(capture.loupe_offset, next);
                true
            } else {
                false
            }
        };
        if changed {
            if let Some(index) = capture.cursor_monitor {
                self.invalidate_capture_monitor(index);
            }
        }
    }

    fn toggle_loupe_color_format(&mut self) {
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

    fn on_shift_key_down(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            if !capture.loupe_shift_down {
                capture.loupe_shift_down = true;
                capture.loupe_shift_used = false;
            }
            if capture.drag_started && capture.anchor.is_some() {
                capture.loupe_shift_used = true;
            }
        }
        self.refresh_selection_constraint(true);
    }

    fn on_shift_key_up(&mut self) {
        let clean_tap = match self.capture.as_mut() {
            Some(capture) => {
                let clean = capture.loupe_shift_down && !capture.loupe_shift_used;
                capture.loupe_shift_down = false;
                capture.loupe_shift_used = false;
                clean
            }
            None => false,
        };
        self.refresh_selection_constraint(false);
        // A bare Shift tap toggles the color readout (Snipaste-style); Shift
        // used as a modifier (e.g. Shift+WASD) must not toggle it.
        if clean_tap && self.loupe_visible() {
            self.toggle_loupe_color_format();
        }
    }

    /// Re-shapes an active selection drag when Shift is pressed or released
    /// without waiting for the next mouse move.
    fn refresh_selection_constraint(&mut self, constrain: bool) {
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
                Some(index)
            }
        };
        if let Some(index) = changed_monitor {
            self.invalidate_capture_monitor(index);
        }
    }

    fn copy_loupe_color(&mut self) {
        let Some(main_handle) = self.main_handle else {
            return;
        };
        let Some(capture) = self.capture.as_ref() else {
            return;
        };
        let Some(index) = capture.cursor_monitor else {
            return;
        };
        let Some(position) = pointer_assist_target(self.phase, capture, index) else {
            return;
        };
        let Some(rgb) = capture
            .slots
            .get(index)
            .and_then(|slot| slot.frame.rgb(position.x, position.y))
        else {
            return;
        };
        let text = capture.loupe_color_format.format(rgb);
        let sequence = clipboard::sequence_number();
        match clipboard::publish_text(main_handle, sequence, &text) {
            Ok(()) => log::info!("loupe color copied to clipboard: {text}"),
            Err(PublishError::Changed) => {
                log::warn!("clipboard changed while copying loupe color; not overwritten");
            }
            Err(PublishError::Platform(error)) => {
                log::warn!("failed to copy loupe color to clipboard: {error}");
            }
        }
    }

    /// Pixel-precision cursor movement with WASD/arrows ("moving the mouse"
    /// during the capture session). While dragging it moves the drag endpoint
    /// (the free framing corner, the active resize handle); the input system
    /// synthesizes the mouse move so every gesture follows naturally.
    fn nudge_cursor(&mut self, key: u32, large_step: bool) {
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

    fn on_escape(&mut self) {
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

    fn editing_gesture_in_progress(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.shape_anchor.is_some()
                || capture.adjust.is_some()
                || capture.annotation_adjust.is_some()
        })
    }

    fn clear_style_panel(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            capture.style_panel = None;
        }
    }

    /// Closes an open style panel; returns whether a panel was open.
    fn close_style_panel(&mut self) -> bool {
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

    /// Right-click cancels any in-progress gesture and nothing else: no
    /// menus, and no effect when idle (interaction spec 3.6). Text input has
    /// its own right-button semantics (move / abandon) on its control.
    fn on_right_click(&mut self) {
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
    fn on_session_deactivated(&mut self) {
        if !matches!(self.phase, Phase::Selecting | Phase::Editing) {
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
    fn on_session_display_changed(&mut self) {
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
    fn session_window_focused(&self) -> bool {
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

    fn cancel_selection_gesture(&mut self) {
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

    fn cancel_shape_gesture(&mut self) {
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
    fn cancel_selection_adjust(&mut self) {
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

    fn cancel_annotation_adjust(&mut self) {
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

    fn active_monitor_index(&self) -> Option<usize> {
        self.capture
            .as_ref()
            .and_then(|capture| capture.active_monitor)
    }

    fn active_dpi(&self) -> u32 {
        self.capture
            .as_ref()
            .and_then(|capture| {
                capture
                    .active_monitor
                    .and_then(|index| capture.slots.get(index).map(|slot| slot.dpi))
            })
            .unwrap_or(96)
    }

    fn finish_style_edit(&mut self) -> bool {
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

    fn write_annotation_color(&mut self, color: u32) {
        let (hue, saturation, value) = argb_to_hsv(color);
        if saturation > 0.0001 {
            self.annotation_hue = hue;
        }
        self.annotation_saturation = saturation;
        self.annotation_value = value;
        self.annotation_color = color;
    }

    fn sync_style_from_annotation(&mut self, tool: AnnotationTool, style: AnnotationStyle) {
        if tool == AnnotationTool::Mosaic {
            return;
        }
        self.write_annotation_color(opaque_annotation_color(style.color));
        self.annotation_width_dip =
            style_width_dip_from_stroke(tool, style.effective_stroke_width(), self.active_dpi());
    }

    fn update_selected_annotation_style(&mut self) -> bool {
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
        if changed {
            if let Some(active) = self.active_monitor_index() {
                self.invalidate_capture_monitor(active);
            }
        }
        changed
    }

    fn set_selected_annotation(&mut self, index: Option<usize>) {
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
        if let Some((tool, style)) = style_info {
            if tool != AnnotationTool::Mosaic {
                self.sync_style_from_annotation(tool, style);
            }
        }
        if let Some(active) = self.active_monitor_index() {
            self.invalidate_capture_monitor(active);
        }
    }

    fn deselect_annotation(&mut self) {
        self.set_selected_annotation(None);
        self.show_toolbar();
    }

    fn delete_selected_annotation(&mut self) {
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

    fn request_copy_cancel(&mut self) {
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

    fn current_editing_hint(&self) -> String {
        self.capture
            .as_ref()
            .map(|capture| editing_hint(capture.selection, capture.selected_annotation.is_some()))
            .unwrap_or_else(|| DEFAULT_OVERLAY_HINT.to_owned())
    }

    /// Shows the matching cursor while adjusting the selection: directional
    /// resize cursors on the handles, a move cursor inside the selection
    /// (interaction spec 3.3).
    fn update_selection_cursor(&mut self, point: PointI) {
        let shape = match self.capture.as_ref() {
            Some(capture) => {
                if let Some(adjust) = capture.adjust.as_ref() {
                    match adjust.kind {
                        AdjustKind::Move => CursorShape::Move,
                        AdjustKind::Resize(handle) => selection_cursor_shape(handle),
                    }
                } else if self.annotation_tool.is_none()
                    && self.text_edit.is_none()
                    && self.editing_pin_id.is_none()
                {
                    match capture.selection {
                        Some(selection) => {
                            let handle_size = capture
                                .active_monitor
                                .and_then(|index| capture.slots.get(index))
                                .map(|slot| selection_handle_size(slot.dpi))
                                .unwrap_or_else(|| selection_handle_size(96));
                            if let Some(handle) =
                                hit_test_selection_handle(selection, point, handle_size)
                            {
                                selection_cursor_shape(handle)
                            } else if selection.contains_point(point) {
                                CursorShape::Move
                            } else {
                                CursorShape::Default
                            }
                        }
                        None => CursorShape::Default,
                    }
                } else {
                    CursorShape::Default
                }
            }
            None => CursorShape::Default,
        };
        set_cursor_shape(shape);
    }

    fn on_editing_pointer_down(&mut self, index: usize, point: PointI) {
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
            if let Some(screen_point) = screen_point {
                if info.screen.contains_point(screen_point) {
                    info.input.focus_at_screen(screen_point);
                    return;
                }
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
        if selected.is_none() && self.editing_pin_id.is_none() {
            if let Some(handle) =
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
        }

        let local_bounds = RectI::new(0, 0, selection.width(), selection.height());
        let local = point.offset(-selection.left, -selection.top);
        if !local_bounds.contains_point(local) {
            return;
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
            if self.editing_pin_id.is_some() {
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
    fn on_editing_double_click(&mut self, index: usize, point: PointI) {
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

    fn begin_annotation_adjust(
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

    fn on_editing_pointer_move(&mut self, index: usize, point: PointI, constrain: bool) {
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
                if let Some(annotation) = document.items.get_mut(adjust.index) {
                    if *annotation != updated {
                        *annotation = updated;
                    }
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

    fn on_editing_pointer_up(&mut self, index: usize, point: PointI, constrain: bool) {
        if self.text_edit.is_some() {
            return;
        }
        let mut committed = false;
        let mut adjusted = false;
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
                        capture.document.commit(draft);
                        committed = true;
                    }
                } else {
                    capture.draft = None;
                }
            }
        }
        self.invalidate_capture_monitor(index);
        if adjusted || committed {
            self.show_toolbar();
        }
    }

    fn undo_annotation(&mut self) {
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

    fn redo_annotation(&mut self) {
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

    fn on_toolbar_event(&mut self, event: WindowEvent) {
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
                    self.on_shift_key_up();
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

    fn update_toolbar_hover(&mut self, point: PointI) {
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

    fn execute_toolbar_command(&mut self, command: ToolbarCommand) {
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

    fn current_annotation_color(&self) -> u32 {
        self.annotation_color
    }

    fn current_annotation_width_dip(&self) -> i32 {
        self.annotation_width_dip.clamp(
            ANNOTATION_STROKE_WIDTH_MIN_DIP,
            ANNOTATION_STROKE_WIDTH_MAX_DIP,
        )
    }

    fn apply_toolbar_control(&mut self, control: ToolbarHit, point: PointI) -> bool {
        match control {
            ToolbarHit::Slider => self.apply_stroke_slider(point),
            ToolbarHit::ColorArea => self.apply_color_area(point),
            ToolbarHit::HueBar => self.apply_hue_bar(point),
            ToolbarHit::Main(_) | ToolbarHit::Panel(_) => false,
        }
    }

    fn set_annotation_color(&mut self, color: u32) {
        self.write_annotation_color(color);
        self.update_selected_annotation_style();
    }

    fn apply_stroke_slider(&mut self, point: PointI) -> bool {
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

    fn apply_color_area(&mut self, point: PointI) -> bool {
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

    fn apply_hue_bar(&mut self, point: PointI) -> bool {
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

    fn active_overlay_handle(&self) -> Option<WindowHandle> {
        let capture = self.capture.as_ref()?;
        let active = capture.active_monitor?;
        capture.slots.get(active).map(|slot| slot.handle)
    }

    fn hide_toolbar(&mut self) {
        if let Some(handle) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .map(|toolbar| toolbar.handle)
        {
            handle.hide();
        }
    }

    fn focus_active_overlay(&self) {
        if let Some(handle) = self.active_overlay_handle() {
            let _ = handle.activate();
            let _ = handle.focus();
        }
    }

    fn final_image(&mut self) -> Result<Bitmap, String> {
        self.selection_image(None)
    }

    fn mosaic_source_image(&mut self, mosaic_index: usize) -> Result<Bitmap, String> {
        self.selection_image(Some(mosaic_index))
    }

    fn selection_image(&mut self, mosaic_index: Option<usize>) -> Result<Bitmap, String> {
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
                    self.notify_tray("Dimple 截图", &message);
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
    fn sync_mosaics(&mut self) -> Result<(), GraphicsFailure> {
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
            if let Some(capture) = self.capture.as_mut() {
                if let Some(annotation) = capture.document.items.get_mut(index) {
                    if let AnnotationShape::Mosaic {
                        blocks: existing, ..
                    } = &mut annotation.shape
                    {
                        *existing = blocks;
                    }
                }
            }
        }
        if let Some(capture) = self.capture.as_mut() {
            capture.mosaics_revision = revision;
        }
        Ok(())
    }

    fn selection_image_once(&self, mosaic_index: Option<usize>) -> Result<Bitmap, GraphicsFailure> {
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

    fn toolbar_layout(&self) -> Option<ToolbarLayout> {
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
            selection_screen,
            slot.work_area,
            slot.dpi,
        ))
    }

    fn show_toolbar(&mut self) {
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

    fn show_toolbar_layout(&mut self, layout: ToolbarLayout) -> Result<(), String> {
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
            row: layout.row_bounds,
            items: &items,
            panel: panel_surface,
        })
        .map_err(|error| format!("无法渲染工具栏：{error}"))?;
        let (handle, new_window) = if let Some(handle) = existing_handle {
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
            (handle, Some(window))
        };
        update_layered_window(
            handle,
            &bitmap,
            PointI::new(layout.bounds.left, layout.bounds.top),
            255,
        )
        .map_err(|error| format!("更新工具栏窗口失败：{error}"))?;
        handle.show_inactive();

        let Some(capture) = self.capture.as_mut() else {
            return Err("截图会话不可用".to_owned());
        };
        if let Some(window) = new_window {
            capture.toolbar = Some(ToolbarUi {
                _window: window,
                handle,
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
    fn reposition_toolbar(&self) {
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

    fn invalidate_preview_change(&self, old_preview_monitor: Option<usize>, current: usize) {
        if let Some(old) = old_preview_monitor {
            if old != current {
                self.invalidate_capture_monitor(old);
            }
        }
        self.invalidate_capture_monitor(current);
    }

    fn invalidate_capture_monitor(&self, index: usize) {
        if let Some(slot) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.slots.get(index))
        {
            let _ = slot.handle.invalidate();
        }
    }

    fn begin_copy(&mut self) {
        if self.phase != Phase::Editing {
            return;
        }
        self.clear_style_panel();
        let Some(main_handle) = self.main_handle else {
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
        let job = jobs::spawn_cpu(move |cancel| {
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
            if sender.send(result).is_ok() {
                if let Err(error) = main_handle.post_app_message(MSG_COPY_READY, message_token, 0) {
                    log::warn!("failed to wake UI after clipboard encoding: {error}");
                }
            }
        });
        self.pending_copy_job = Some(job);
    }

    fn on_copy_ready(&mut self) {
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

        let Some(main_handle) = self.main_handle else {
            self.copy_failed("主窗口不可用", "复制失败，按 Enter 重试，Esc 取消。");
            return;
        };
        match clipboard::publish_image(main_handle, self.copy_sequence, &payload.dib, &payload.png)
        {
            Ok(()) => {
                self.record_copy_history(CopyHistoryEntry::Image {
                    png: Arc::new(payload.png),
                    fingerprint: payload.fingerprint,
                });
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
        let hotkey = self.capture_hotkey.to_string();
        let status = match dimensions {
            Some((width, height)) => {
                format!("已复制{width}×{height} 到剪贴板。按 {hotkey} 可再次截图。")
            }
            None => "已复制到剪贴板。".to_owned(),
        };
        self.finish_capture_success(&status);
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn queue_save_dialog(&mut self) {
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

    fn start_save(&mut self, path: PathBuf) {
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
        let Some(main_handle) = self.main_handle else {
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
        let job = jobs::spawn_cpu(move |cancel| {
            let result =
                save_image_to_temp_with_cancel(&cropped, &worker_destination, Some(&cancel));
            let temporary = result.as_ref().ok().cloned();
            if sender.send(result).is_ok() {
                if let Err(error) = main_handle.post_app_message(MSG_SAVE_READY, message_token, 0) {
                    log::warn!("failed to wake UI after saving: {error}");
                }
            } else if let Some(temporary) = temporary {
                // The UI abandoned this save before receiving the result.
                let _ = fs::remove_file(temporary);
            }
        });
        self.pending_save = Some(SavingState {
            receiver,
            job,
            destination,
            cancel_requested: false,
            close_after_save: false,
        });
    }

    fn on_save_ready(&mut self) {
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
            destination,
            cancel_requested,
            close_after_save,
        } = saving;

        if cancel_requested {
            match result {
                Ok(temporary) => {
                    let _ = fs::remove_file(&temporary);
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
                    let summary = io_error_summary(&error).to_owned();
                    let detail = format!(
                        "failed to commit save {} -> {}: {error}",
                        path_label(&temporary),
                        path_label(&destination)
                    );
                    self.save_failed(SaveFailure::new(summary, detail));
                    return;
                }
                self.last_save_dir = destination.parent().map(Path::to_path_buf);
                let file_name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                let hotkey = self.capture_hotkey.to_string();
                let status = format!("已保存{file_name}。按 {hotkey} 可再次截图。");
                self.finish_capture_success(&status);
            }
            Err(failure) => self.save_failed(failure),
        }
    }

    fn request_save_cancel(&mut self) {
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

    fn return_to_editing(&mut self) {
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

    fn refresh_selection_hint(&mut self) {
        if !matches!(self.phase, Phase::Selecting | Phase::Editing) {
            return;
        }
        let hint = self.current_editing_hint();
        self.show_capture_hint(hint);
    }

    fn show_capture_hint(&mut self, hint: String) {
        if let Some(capture) = self.capture.as_mut() {
            capture.hint = hint;
        }
        self.invalidate_overlays();
    }

    fn save_failed(&mut self, failure: SaveFailure) {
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

    fn cancel_capture(&mut self) {
        if self.phase == Phase::Idle {
            return;
        }
        self.finish_capture("已取消截图。");
    }

    /// Keeps the capture session alive when clipboard publication fails, so the
    /// selected region is not discarded and the user can retry with Enter.
    fn copy_failed(&mut self, log_message: &str, hint: &str) {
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

    fn invalidate_overlays(&self) {
        if let Some(capture) = self.capture.as_ref() {
            for slot in &capture.slots {
                let _ = slot.handle.invalidate();
            }
        }
    }

    /// Closes the IME keyboard for the capture session so letter keys reach
    /// the application instead of pinyin composition (ADR-0021).
    fn force_session_ime(&mut self) {
        if self.ime_modes.is_some() {
            return;
        }
        if let Some(handle) = self.main_handle {
            self.ime_modes = ime::force_english(handle);
        }
    }

    /// Restores the input-method state saved when the session started.
    fn restore_session_ime(&mut self) {
        if let (Some(state), Some(handle)) = (self.ime_modes.take(), self.main_handle) {
            ime::restore(handle, state);
        }
    }

    /// Re-closes the IME keyboard after every key event so a mid-session
    /// input-method toggle (for example a bare Shift tap on Microsoft Pinyin)
    /// cannot start eating letter keys again (ADR-0021). In-place text
    /// editing keeps the IME open on purpose.
    fn reassert_session_ime(&self) {
        if self.text_edit.is_some() {
            return;
        }
        if let Some(state) = self.ime_modes.as_ref() {
            ime::close_keyboard(state);
        }
    }

    fn discard_pending_save(&mut self) {
        if let Some(saving) = self.pending_save.take() {
            saving.job.cancel();
            if let Ok(Ok(temporary)) = saving.receiver.try_recv() {
                let _ = fs::remove_file(temporary);
            }
        }
    }

    fn discard_pending_pin_save(&mut self) {
        if let Some(saving) = self.pending_pin_save.take() {
            saving.job.cancel();
            if let Ok(Ok(temporary)) = saving.receiver.try_recv() {
                let _ = fs::remove_file(temporary);
            }
        }
    }

    /// Gives an in-flight save a short bounded window to publish its temporary
    /// path so this thread can remove it before process teardown. A queued task
    /// is cancelled and returns immediately through a disconnected channel.
    fn drain_pending_saves_for_exit(&mut self) {
        const EXIT_SAVE_GRACE: Duration = Duration::from_secs(2);
        if let Some(saving) = self.pending_save.take() {
            saving.job.cancel();
            match saving.receiver.recv_timeout(EXIT_SAVE_GRACE) {
                Ok(Ok(temporary)) => {
                    let _ = fs::remove_file(temporary);
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!("save worker did not finish cleanup within the exit grace period");
                }
            }
        }
        if let Some(saving) = self.pending_pin_save.take() {
            saving.job.cancel();
            match saving.receiver.recv_timeout(EXIT_SAVE_GRACE) {
                Ok(Ok(temporary)) => {
                    let _ = fs::remove_file(temporary);
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!(
                        "pin save worker did not finish cleanup within the exit grace period"
                    );
                }
            }
        }
    }

    fn cancel_capture_jobs(&mut self) {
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

    fn cancel_all_background_jobs(&mut self) {
        self.cancel_capture_jobs();
        if let Some(job) = self.pending_update_job.take() {
            job.cancel();
        }
        self.pending_update = None;
        if let Some(job) = self.pending_pin_clipboard_job.take() {
            job.cancel();
        }
        self.pending_pin_clipboard = None;
        if let Some(job) = self.pending_pin_copy_job.take() {
            job.cancel();
        }
        self.pending_pin_copy = None;
        self.discard_pending_pin_save();
        self.cancel_history_preview();
        self.cancel_history_backdrop();
        self.cancel_history_thumbnails();
    }

    /// Opens the native text input at `local` (selection-local anchor).
    fn open_text_input(&mut self, local: PointI, dpi: u32) {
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
    fn open_text_editor(&mut self, annotation_index: usize, click_local: Option<PointI>) {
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

    fn begin_text_edit(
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
        let Some(main) = self.main_handle else {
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
        if !text.is_empty() {
            if let Err(error) = input.set_text(&text) {
                log::warn!("failed to pre-fill text input: {error}");
            }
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
    fn commit_text_edit(&mut self) {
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
                    }
                }
                None => {
                    capture.document.commit(after);
                }
            }
        }
        self.invalidate_overlays();
        self.show_toolbar();
    }

    /// Removes a text primitive, recorded as one reversible delete.
    fn remove_text_annotation(&mut self, index: usize) {
        if let Some(capture) = self.capture.as_mut() {
            capture.document.remove(index);
        }
        self.invalidate_overlays();
        self.show_toolbar();
    }

    /// Abandons the text input without producing a primitive.
    fn cancel_text_edit(&mut self) {
        self.drop_text_edit();
        self.annotation_tool = None;
        self.force_session_ime();
        self.invalidate_overlays();
    }

    /// Recomputes the text anchor after the input was right-dragged, so the
    /// committed primitive lands exactly where the input now sits.
    fn on_text_input_moved(&mut self, screen_x: i32, screen_y: i32) {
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
    fn drop_text_edit(&mut self) {
        if let Some(info) = self.text_edit.take() {
            if let Err(error) = info.input.destroy() {
                log::warn!("failed to destroy text input: {error}");
            }
        }
    }

    fn restore_hidden_edit_pin(&mut self) {
        if let Some(pin_id) = self.editing_pin_id.take() {
            if let Some(pin) = self.pins.iter().find(|pin| pin.id == pin_id) {
                pin.handle.show_inactive();
                log::info!("pin edit cancelled; restored pin {pin_id}");
            }
        }
    }

    /// Replaces a pin's source with the edited canvas at the edit canvas origin
    /// and 100% zoom. The visibility/opacity of the pin is preserved.
    fn commit_pin_edit_image(&mut self, pin_id: u64, image: Bitmap) -> Result<(), String> {
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("原贴图已不存在".to_owned());
        };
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
        let handle = self.pins[index].handle;
        let opacity = self.pins[index].opacity_percent;
        update_layered_window(handle, &frame, frame_pos, pin_constant_alpha(opacity))
            .map_err(|error| error.to_string())?;
        let pin = &mut self.pins[index];
        pin.source = source;
        pin.text = None;
        pin.fingerprint = Some(bitmap_fingerprint(&pin.source));
        pin.frame = frame;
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

    /// Called only for successful Copy/Save completion paths. On a pin-edit
    /// session, rasterize the edited document once more and write it back to
    /// the original pin before releasing the overlay.
    fn finish_capture_success(&mut self, status: &str) {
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

    fn finish_capture(&mut self, status: &str) {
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
    }

    fn report_failure(&mut self, message: String) {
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
        if restore_main || self.active_tab == MainTab::Home {
            self.show_main();
        }
        self.set_status(&message);
    }

    fn open_history_panel(&mut self) {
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

    fn start_history_backdrop(&mut self, bounds: RectI) {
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

    fn on_history_backdrop_ready(&mut self) {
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

    fn show_history_panel_after_backdrop(&mut self, bounds: RectI) {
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

    fn cancel_history_backdrop(&mut self) {
        if let Some(pending) = self.pending_history_backdrop.take() {
            pending.job.cancel();
        }
        self.history_backdrop = None;
    }

    fn hide_history_panel(&mut self) {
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

    fn reposition_history_panel(&mut self) {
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

    fn invalidate_history_panel(&self) {
        if let Some(handle) = self.history_handle {
            if let Err(error) = handle.invalidate() {
                log::warn!("failed to invalidate copy history panel: {error}");
            }
        }
    }

    fn history_layout(&self) -> Option<dimple_win::app_ui::HistoryPanelLayout> {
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

    fn history_hit_test(&self, x: i32, y: i32) -> Option<HistoryAction> {
        let layout = self.history_layout()?;
        match layout.hit_test(PointI::new(x, y))? {
            HistoryAction::Select(index) if index >= self.copy_history.len() => None,
            action => Some(action),
        }
    }

    fn history_is_backdrop_point(&self, x: i32, y: i32) -> bool {
        self.history_layout()
            .is_some_and(|layout| layout.is_backdrop_point(PointI::new(x, y)))
    }

    fn history_selected_index(&self) -> Option<usize> {
        self.history_selected
            .as_ref()
            .and_then(|key| self.copy_history.index_of(key))
    }

    fn history_choice_pending(&self) -> bool {
        self.pending_pin_clipboard
            .as_ref()
            .is_some_and(|pending| pending.source == PinRequestSource::HistoryChoice)
    }

    fn reconcile_history_selection(&mut self) {
        if self
            .history_selected
            .as_ref()
            .is_some_and(|key| self.copy_history.index_of(key).is_some())
        {
            return;
        }
        self.history_selected = self.copy_history.key_at(0);
    }

    fn clamp_history_scroll(&mut self) {
        let Some(layout) = self.history_layout() else {
            return;
        };
        let visible = layout.visible_rows().max(1);
        let max_scroll = self.copy_history.len().saturating_sub(visible);
        if self.history_scroll > max_scroll {
            self.history_scroll = max_scroll;
        }
    }

    fn ensure_history_index_visible(&mut self, index: usize) {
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

    fn select_history_entry(&mut self, index: usize) {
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

    fn history_scroll_by(&mut self, delta_rows: i32) {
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

    fn invoke_history_action(&mut self, action: HistoryAction) {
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

    fn on_history_clear_action(&mut self) {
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

    fn delete_history_selected(&mut self) {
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

    fn history_preview_max_dimension(&self) -> u32 {
        let Some(layout) = self.history_layout() else {
            return 0;
        };
        let rect = layout.preview_image_rect;
        let side = rect.width().max(rect.height()).clamp(1, 8192);
        u32::try_from(side).unwrap_or(4096)
    }

    fn cancel_history_preview(&mut self) {
        if let Some(pending) = self.pending_history_preview.take() {
            pending.job.cancel();
        }
        self.history_preview = None;
    }

    fn start_history_preview(&mut self) {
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

    fn refresh_history_preview_for_geometry(&mut self) {
        if self.history_visible && self.history_selected_index().is_some() {
            self.start_history_preview();
        }
    }

    fn history_thumbnail_max_dimension(&self) -> u32 {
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

    fn cancel_history_thumbnails(&mut self) {
        for pending in self.pending_history_thumbnails.drain(..) {
            pending.job.cancel();
        }
        self.history_thumbnails.clear();
    }

    fn sync_history_thumbnails(&mut self) {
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

    fn refresh_history_thumbnails_for_geometry(&mut self) {
        self.cancel_history_thumbnails();
        if self.history_visible {
            self.sync_history_thumbnails();
        }
    }

    fn on_history_thumbnail_ready(&mut self) {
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

    fn history_thumbnail_ready(&self, key: &ImageFingerprint) -> Option<&Bitmap> {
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

    fn on_history_preview_ready(&mut self) {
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

    fn finish_history_preview(&mut self, key: HistoryKey, result: Result<Bitmap, String>) {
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

    fn try_pin_history_selected(&mut self) {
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

    fn report_history_choice_notice(&mut self, message: &str) {
        if self.history_visible {
            self.history_status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    fn report_history_choice_failure(&mut self, message: &str) {
        log::warn!("{message}");
        if self.history_visible {
            self.history_status = message.to_owned();
            self.invalidate_history_panel();
        } else {
            self.notify_tray("Dimple 贴图", message);
            self.set_status(message);
        }
    }

    fn record_copy_history(&mut self, entry: CopyHistoryEntry) {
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

    fn on_history_event(&mut self, event: WindowEvent) {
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

    fn on_history_key(&mut self, virtual_key: u32, _modifiers: KeyModifiers) {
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

    fn paint_history_panel(&self) {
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

    fn show_main(&mut self) {
        if self.phase != Phase::Idle || self.exiting {
            return;
        }
        self.hide_history_panel();
        if let Some(handle) = self.main_handle {
            // show_restored: SW_SHOW alone cannot bring back a minimized
            // window, which made the window appear unrecoverable from the tray.
            handle.show_restored();
            if !handle.activate() {
                // The visible tray-menu helper can take foreground even while
                // the hidden control window cannot; once this thread owns the
                // foreground, handing it to the main window succeeds.
                if let Some(host) = self.tray_menu_host.as_ref().map(Window::handle) {
                    let _ = host.activate();
                    let _ = handle.activate();
                }
            }
            let _ = handle.focus();
            self.main_visible = true;
            self.main_hovered = None;
            self.main_pressed = None;
            self.invalidate_main();
        }
    }

    fn hide_main(&mut self) {
        if let Some(handle) = self.main_handle {
            handle.hide();
            self.main_visible = false;
            self.main_hovered = None;
            self.main_pressed = None;
        }
    }

    fn set_status(&mut self, text: &str) {
        self.main_status = text.to_owned();
        self.invalidate_main();
    }

    fn request_exit(&mut self) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        self.drop_text_edit();
        self.restore_session_ime();
        self.drain_pending_saves_for_exit();
        self.cancel_all_background_jobs();
        self.prepared_update = None;
        self.copy_history.clear();
        self.pins.clear();
        self.editing_pin_id = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        clear_text_raster_cache();
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.phase = Phase::Idle;
        self.restore_main = false;
        self.unregister_hotkeys(true);
        self.tray = None;
        self.tray_menu_host = None;
        self.release_history_panel();
        log::info!("Dimple exit requested");
        request_quit();
    }

    fn shutdown(&mut self) {
        self.drop_text_edit();
        self.restore_session_ime();
        self.drain_pending_saves_for_exit();
        self.cancel_all_background_jobs();
        self.prepared_update = None;
        self.copy_history.clear();
        self.pins.clear();
        self.editing_pin_id = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.restore_main = false;
        self.unregister_hotkeys(false);
        self.tray = None;
        self.tray_menu_host = None;
        self.release_history_panel();
    }

    fn release_history_panel(&mut self) {
        self.hide_history_panel();
        self.history_selected = None;
        self.history_scroll = 0;
        self._history_window = None;
        self.history_handle = None;
    }

    fn unregister_hotkeys(&mut self, log_errors: bool) {
        let Some(handle) = self.main_handle else {
            self.capture_hotkey_id = None;
            self.pin_hotkey_id = None;
            self.history_hotkey_id = None;
            return;
        };
        if let Some(id) = self.capture_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister capture hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.pin_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister pin hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.history_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister history hotkey: {error}");
                }
            }
        }
    }
}

/// Starts the interactive application and blocks until it exits.
impl App {
    fn open_settings(&mut self) {
        if self.exiting || self.phase != Phase::Idle || self.main_handle.is_none() {
            return;
        }
        if self.active_tab == MainTab::Settings && self.settings.is_some() {
            self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
            self.show_main();
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
        if self.settings.is_none() {
            self.settings = Some(self.build_settings_ui());
        }
        self.active_tab = MainTab::Settings;
        self.main_hovered = None;
        self.main_pressed = None;
        self.main_focused = Some(MainControl::Tab(MainTab::Settings));
        self.show_main();
        if let Some(handle) = self.main_handle {
            let _ = handle.focus();
        }
        self.invalidate_main();
        log::info!("settings tab opened");
    }

    fn build_settings_ui(&self) -> SettingsUi {
        SettingsUi {
            autostart: self.context.config.autostart,
            hide_ui: self.context.config.hide_ui_on_capture,
            disable_notifications: self.context.config.disable_notifications,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom),
            auto_update: self.context.config.check_updates_on_start,
            update_title: format!("当前版本 {}", update::current_version()),
            update_label: self.update_action_label(),
            status: String::new(),
            status_tone: SettingsStatusTone::Info,
            recording: false,
            pending_capture: self.capture_hotkey,
            recording_target: None,
            pending_pin: self.pin_hotkey,
            pending_history: self.history_hotkey,
            recording_restore_capture: false,
            recording_restore_pin: false,
            recording_restore_history: false,
        }
    }

    /// Label of the update action row: busy state, the download action for a
    /// discovered release, or the plain check action (interaction spec 3.8).
    fn update_action_label(&self) -> String {
        if let Some(prepared) = self.prepared_update.as_ref() {
            return format!("重启并安装 v{}", prepared.version);
        }
        if self.update_busy {
            return "检查中…".to_owned();
        }
        match self.update_available.as_ref() {
            Some(release) => format!("下载并更新 v{}", release.version),
            None => "检查更新".to_owned(),
        }
    }

    /// Update action row: check for updates, or download and install the
    /// release already found (ADR-0024).
    fn on_update_action(&mut self) {
        if self.update_busy {
            return;
        }
        if self.prepared_update.is_some() {
            if self.phase != Phase::Idle {
                self.set_settings_status("请先结束当前截图，再安装已下载的更新。");
                return;
            }
            if let Some(prepared) = self.prepared_update.take() {
                self.install_prepared_update(prepared);
            }
            return;
        }
        if self.update_available.is_some() {
            self.download_update();
        } else {
            self.check_update_now(false);
        }
    }

    /// Runs the release check on a worker thread so the UI never blocks on
    /// the network. `quiet` only records the result for the settings page.
    fn check_update_now(&mut self, quiet: bool) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        let (sender, receiver) = mpsc::channel();
        self.pending_update = Some(receiver);
        let current = update::current_version().to_owned();
        let main_handle = self.main_handle;
        let message_token = self.message_token;
        let job = jobs::spawn_network(move || {
            let outcome = UpdateOutcome::Check(
                update::check_for_update(&current).map_err(|error| error.to_string()),
            );
            let _ = sender.send(outcome);
            if let Some(handle) = main_handle {
                let _ = handle.post_app_message(MSG_UPDATE_READY, message_token, 0);
            }
        });
        self.pending_update_job = Some(job);
        if !quiet {
            if let Some(settings) = self.settings.as_mut() {
                settings.update_label = "检查中…".to_owned();
            }
            self.invalidate_main();
        }
    }

    /// Downloads the release assets on a worker thread (ADR-0024).
    fn download_update(&mut self) {
        let Some(release) = self.update_available.clone() else {
            return;
        };
        self.update_busy = true;
        if let Some(settings) = self.settings.as_mut() {
            settings.update_label = "下载中…".to_owned();
            settings.status = "正在下载新版本…".to_owned();
            settings.status_tone = SettingsStatusTone::Info;
        }
        self.invalidate_main();
        let (sender, receiver) = mpsc::channel();
        self.pending_update = Some(receiver);
        let main_handle = self.main_handle;
        let message_token = self.message_token;
        let job = jobs::spawn_network(move || {
            let outcome = UpdateOutcome::Download((|| {
                let dir = crate::paths::update_cache_dir().map_err(|error| error.to_string())?;
                std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
                let zip = dir.join(format!("dimple-{}-windows-x64.zip", release.version));
                let sha = dir.join(format!("dimple-{}-windows-x64.zip.sha256", release.version));
                update::download(&release.zip_url, &zip).map_err(|error| error.to_string())?;
                update::download(&release.sha256_url, &sha).map_err(|error| error.to_string())?;
                Ok((zip, sha))
            })());
            let _ = sender.send(outcome);
            if let Some(handle) = main_handle {
                let _ = handle.post_app_message(MSG_UPDATE_READY, message_token, 0);
            }
        });
        self.pending_update_job = Some(job);
    }

    /// Consumes the finished update task and advances the flow (ADR-0024).
    fn on_update_ready(&mut self) {
        let Some(receiver) = self.pending_update.take() else {
            return;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                self.pending_update = Some(receiver);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.update_busy = false;
                self.pending_update = None;
                self.pending_update_job = None;
                if self.settings.is_some() {
                    self.set_settings_status("更新任务提前终止，请重试。");
                }
                self.invalidate_main();
                return;
            }
        };
        self.pending_update_job = None;
        self.update_busy = false;
        match outcome {
            UpdateOutcome::Check(result) => match result {
                Ok(Some(release))
                    if self
                        .context
                        .config
                        .updated_to
                        .as_deref()
                        .is_some_and(|tag| tag.trim_start_matches('v') == release.version) =>
                {
                    // Already installed through self-update; never offer the
                    // same tag again even if embedded versions lag behind.
                    self.update_available = None;
                    if self.settings.is_some() {
                        self.set_settings_status("已是最新版本。");
                    }
                }
                Ok(Some(release)) => {
                    let message =
                        format!("发现新版本 v{}；点击“下载并更新”升级。", release.version);
                    self.update_available = Some(release);
                    if self.settings.is_some() {
                        self.set_settings_status(&message);
                    }
                }
                Ok(None) => {
                    self.update_available = None;
                    if self.settings.is_some() {
                        self.set_settings_status("已是最新版本。");
                    }
                }
                Err(error) => {
                    log::warn!("update check failed: {error}");
                    if self.settings.is_some() {
                        self.set_settings_status(&format!("检查更新失败：{error}。"));
                    }
                }
            },
            UpdateOutcome::Download(result) => match result {
                Ok((zip, sha)) => {
                    let Some(release) = self.update_available.as_ref() else {
                        log::warn!("update download completed without release metadata");
                        return;
                    };
                    let prepared = PreparedUpdate {
                        version: release.version.clone(),
                        zip,
                        sha256_file: sha,
                    };
                    if self.phase == Phase::Idle {
                        self.install_prepared_update(prepared);
                    } else {
                        let version = prepared.version.clone();
                        self.prepared_update = Some(prepared);
                        if self.settings.is_some() {
                            self.set_settings_status(&format!(
                                "新版本 v{version} 已下载；结束当前截图后点击“重启并安装”完成更新。"
                            ));
                        }
                    }
                }
                Err(error) => {
                    log::warn!("update download failed: {error}");
                    if self.settings.is_some() {
                        self.set_settings_status(&format!("下载更新失败：{error}。"));
                    }
                }
            },
        }
        let label = self.update_action_label();
        if let Some(settings) = self.settings.as_mut() {
            settings.update_label = label;
        }
        self.invalidate_main();
    }

    /// Hands a downloaded release to the detached updater. The pending tag is
    /// persisted instead of `updated_to`; only the restarted binary confirms it
    /// at startup, so any failure keeps the release offerable.
    fn install_prepared_update(&mut self, prepared: PreparedUpdate) {
        if self.phase != Phase::Idle {
            self.prepared_update = Some(prepared);
            self.set_settings_status("请先结束当前截图，再安装已下载的更新。");
            return;
        }
        let exe = match update::current_exe_path() {
            Ok(exe) => exe,
            Err(error) => {
                self.prepared_update = Some(prepared);
                self.set_settings_status(&format!("更新失败：{error}。"));
                return;
            }
        };
        let previous_pending = self.context.config.pending_update.clone();
        let mut with_pending = self.context.config.clone();
        with_pending.pending_update = Some(prepared.version.clone());
        if let Err(error) = with_pending.save(&self.context.paths.settings_file) {
            self.prepared_update = Some(prepared);
            self.set_settings_status(&format!("更新失败：无法保存更新状态：{error}。"));
            return;
        }
        self.context.config = with_pending;
        if let Err(error) = update::spawn_updater(
            std::process::id(),
            &prepared.zip,
            &prepared.sha256_file,
            &exe,
        ) {
            log::warn!("update install failed: {error}");
            let mut rollback = self.context.config.clone();
            rollback.pending_update = previous_pending;
            if let Err(save_error) = rollback.save(&self.context.paths.settings_file) {
                log::warn!("failed to roll back pending update state: {save_error}");
            }
            self.context.config = rollback;
            self.prepared_update = Some(prepared);
            self.set_settings_status(&format!("更新失败：{error}。"));
            return;
        }
        if self.settings.is_some() {
            self.set_settings_status("更新已就绪，正在重启…");
        }
        self.invalidate_main();
        self.request_exit();
    }

    fn invoke_hotkey_control(&mut self, control: HotkeyControl) {
        match control {
            HotkeyControl::Hotkey => self.begin_hotkey_recording(HotkeyField::Capture),
            HotkeyControl::PinHotkey => self.begin_hotkey_recording(HotkeyField::Pin),
            HotkeyControl::HistoryHotkey => self.begin_hotkey_recording(HotkeyField::History),
            HotkeyControl::Cancel => self.cancel_settings(),
            HotkeyControl::Save => self.save_settings(),
        }
    }

    fn invoke_settings_control(&mut self, control: SettingsControl) {
        match control {
            SettingsControl::Autostart => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.autostart = !settings.autostart;
                }
                self.invalidate_main();
            }
            SettingsControl::HideUi => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.hide_ui = !settings.hide_ui;
                }
                self.invalidate_main();
            }
            SettingsControl::DisableNotifications => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.disable_notifications = !settings.disable_notifications;
                }
                self.invalidate_main();
            }
            SettingsControl::LoupeZoomDecrease | SettingsControl::LoupeZoomIncrease => {
                let steps = if matches!(control, SettingsControl::LoupeZoomDecrease) {
                    -1
                } else {
                    1
                };
                if let Some(settings) = self.settings.as_mut() {
                    settings.loupe_zoom = stepped_loupe_zoom(settings.loupe_zoom, steps);
                }
                self.invalidate_main();
            }
            SettingsControl::Update => self.on_update_action(),
            SettingsControl::AutoUpdate => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.auto_update = !settings.auto_update;
                }
                self.invalidate_main();
            }
            SettingsControl::Cancel => self.cancel_settings(),
            SettingsControl::Save => self.save_settings(),
        }
    }

    fn begin_hotkey_recording(&mut self, target: HotkeyField) {
        if self.phase != Phase::Idle
            || self.active_tab != MainTab::Hotkey
            || self.settings.is_none()
        {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        let Some(main_handle) = self.main_handle else {
            return;
        };
        let was_ids = self.hotkey_ids();
        let bindings = self.hotkey_bindings();
        let mut paused = [false; 3];
        for index in 0..3 {
            let Some(id) = was_ids[index] else {
                continue;
            };
            if let Err(error) = hotkey::unregister(main_handle, id) {
                let mut restore_error = None;
                for restore_index in 0..index {
                    if !paused[restore_index] {
                        continue;
                    }
                    let (Some(binding), Some(old_id)) =
                        (bindings[restore_index], was_ids[restore_index])
                    else {
                        continue;
                    };
                    match binding.register(main_handle, old_id) {
                        Ok(()) => self.set_hotkey_id(restore_index, Some(old_id)),
                        Err(error) => {
                            log::warn!(
                                "failed to restore {} after recording pause failed: {error}",
                                hotkey_action_label(restore_index)
                            );
                            if restore_error.is_none() {
                                restore_error = Some(error.to_string());
                            }
                        }
                    }
                }
                let mut message = format!("无法暂停当前{}：{error}", hotkey_action_label(index));
                if let Some(restore_error) = restore_error {
                    message = format!("{message}；恢复原热键失败：{restore_error}");
                }
                self.set_settings_status(&message);
                return;
            }
            self.set_hotkey_id(index, None);
            paused[index] = true;
        }
        if let Some(settings) = self.settings.as_mut() {
            settings.recording = true;
            settings.recording_target = Some(target);
            settings.recording_restore_capture = was_ids[0].is_some();
            settings.recording_restore_pin = was_ids[1].is_some();
            settings.recording_restore_history = was_ids[2].is_some();
            settings.status = match target {
                HotkeyField::Capture => "请按下新的快捷键；按 Esc 取消录制。".to_owned(),
                HotkeyField::Pin => {
                    "请按下新的贴图快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。".to_owned()
                }
                HotkeyField::History => {
                    "请按下新的历史快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。".to_owned()
                }
            };
            settings.status_tone = SettingsStatusTone::Info;
        }
        self.invalidate_main();
        if let Err(error) = main_handle.focus() {
            log::warn!("failed to focus main window during recording: {error}");
        }
        log::info!("hotkey recording started for {target:?}");
    }

    fn cancel_recording(&mut self, message: &str) {
        let restore = {
            let Some(settings) = self.settings.as_mut() else {
                return;
            };
            if !settings.recording {
                return;
            }
            settings.recording = false;
            settings.recording_target = None;
            settings.status = message.to_owned();
            settings.status_tone = status_tone_for_text(message);
            (
                settings.recording_restore_capture,
                settings.recording_restore_pin,
                settings.recording_restore_history,
            )
        };
        self.invalidate_main();
        if let Err(error) = self.restore_active_hotkeys(restore.0, restore.1, restore.2) {
            self.set_settings_status(&format!("{message} 但恢复原热键失败：{error}"));
        }
    }

    fn hotkey_ids(&self) -> [Option<i32>; 3] {
        [
            self.capture_hotkey_id,
            self.pin_hotkey_id,
            self.history_hotkey_id,
        ]
    }

    fn hotkey_bindings(&self) -> [Option<HotkeyBinding>; 3] {
        [
            Some(self.capture_hotkey),
            self.pin_hotkey,
            self.history_hotkey,
        ]
    }

    fn set_hotkey_id(&mut self, index: usize, id: Option<i32>) {
        match index {
            0 => self.capture_hotkey_id = id,
            1 => self.pin_hotkey_id = id,
            _ => self.history_hotkey_id = id,
        }
    }

    fn restore_active_hotkeys(
        &mut self,
        restore_capture: bool,
        restore_pin: bool,
        restore_history: bool,
    ) -> Result<(), String> {
        let restore = [restore_capture, restore_pin, restore_history];
        let bindings = self.hotkey_bindings();
        let ids = self.hotkey_ids();
        let Some(handle) = self.main_handle else {
            for index in 0..3 {
                if restore[index] && bindings[index].is_some() && ids[index].is_none() {
                    return Err("主窗口不可用".to_owned());
                }
            }
            return Ok(());
        };
        let slots = [
            (HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT),
            (HOTKEY_PIN, HOTKEY_PIN_ALT),
            (HOTKEY_HISTORY, HOTKEY_HISTORY_ALT),
        ];
        for index in 0..3 {
            if !restore[index] || ids[index].is_some() {
                continue;
            }
            let Some(binding) = bindings[index] else {
                continue;
            };
            let id = free_hotkey_id(slots[index].0, slots[index].1, ids[index]);
            binding
                .register(handle, id)
                .map_err(|error| error.to_string())?;
            self.set_hotkey_id(index, Some(id));
        }
        Ok(())
    }

    fn save_settings(&mut self) {
        if self.phase != Phase::Idle {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.set_settings_status("请先完成录制，或按 Esc 取消录制。");
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        let Some((
            candidate,
            candidate_pin,
            candidate_history,
            autostart_target,
            hide_ui_target,
            disable_notifications_target,
            loupe_zoom_target,
        )) = self.settings.as_ref().map(|settings| {
            (
                settings.pending_capture,
                settings.pending_pin,
                settings.pending_history,
                settings.autostart,
                settings.hide_ui,
                settings.disable_notifications,
                normalize_loupe_zoom(settings.loupe_zoom),
            )
        })
        else {
            return;
        };
        if candidate_pin == Some(candidate)
            || candidate_history == Some(candidate)
            || (candidate_pin.is_some() && candidate_pin == candidate_history)
        {
            self.set_settings_status("截图、贴图和历史热键不能相同，请修改后再保存。");
            return;
        }

        let old_hotkey = self.capture_hotkey;
        let old_pin = self.pin_hotkey;
        let old_history = self.history_hotkey;
        let old_bindings = [Some(old_hotkey), old_pin, old_history];
        let old_ids = self.hotkey_ids();
        let candidates = [Some(candidate), candidate_pin, candidate_history];
        let old_autostart = self.context.config.autostart;
        let Some(main_handle) = self.main_handle else {
            self.set_settings_status("主窗口不可用，无法保存设置。");
            return;
        };

        let needs_registration = [
            old_ids[0].is_none() || candidates[0] != old_bindings[0],
            candidates[1]
                .is_some_and(|binding| old_ids[1].is_none() || old_bindings[1] != Some(binding)),
            candidates[2]
                .is_some_and(|binding| old_ids[2].is_none() || old_bindings[2] != Some(binding)),
        ];
        let needs_unregister = [
            old_ids[0].is_some() && candidates[0] != old_bindings[0],
            old_ids[1].is_some() && candidates[1] != old_bindings[1],
            old_ids[2].is_some() && candidates[2] != old_bindings[2],
        ];
        let slots = [
            free_hotkey_id(HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT, old_ids[0]),
            free_hotkey_id(HOTKEY_PIN, HOTKEY_PIN_ALT, old_ids[1]),
            free_hotkey_id(HOTKEY_HISTORY, HOTKEY_HISTORY_ALT, old_ids[2]),
        ];

        // Registering a candidate chord while the old chord stays active needs
        // a free slot id. A direct swap also reuses a chord owned by another
        // action, so release that own registration first and restore it on
        // failure.
        let mut released: Vec<(usize, HotkeyBinding, i32)> = Vec::new();
        for index in 0..3 {
            if !needs_registration[index] {
                continue;
            }
            let Some(candidate_binding) = candidates[index] else {
                continue;
            };
            for other in 0..3 {
                if other == index {
                    continue;
                }
                let (Some(id), Some(old_binding)) = (old_ids[other], old_bindings[other]) else {
                    continue;
                };
                if old_binding != candidate_binding
                    || released.iter().any(|(slot, _, _)| *slot == other)
                {
                    continue;
                }
                match hotkey::unregister(main_handle, id) {
                    Ok(()) => released.push((other, old_binding, id)),
                    Err(error) => {
                        let rollback_error =
                            self.rollback_hotkey_changes(main_handle, &[None; 3], &released);
                        let message = rollback_message(
                            format!("无法更新{}：{error}", hotkey_action_label(index)),
                            rollback_error,
                        );
                        self.set_settings_status(&message);
                        return;
                    }
                }
            }
        }

        let mut candidate_ids = [None; 3];
        for index in 0..3 {
            if !needs_registration[index] {
                continue;
            }
            let Some(binding) = candidates[index] else {
                continue;
            };
            match binding.register(main_handle, slots[index]) {
                Ok(()) => candidate_ids[index] = Some(slots[index]),
                Err(error) => {
                    let rollback_error =
                        self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                    let mut message =
                        format!("无法注册{} {binding}：{error}", hotkey_action_label(index));
                    if old_ids[index].is_some() {
                        message.push_str("；原热键保持不变");
                    } else {
                        message.push_str("；新热键未启用");
                    }
                    let message = rollback_message(message, rollback_error);
                    self.set_settings_status(&message);
                    self.notify_tray("Dimple 热键", &message);
                    return;
                }
            }
        }

        // Only touch the Run key when enabling autostart or when the state
        // actually changes. This keeps a restricted registry from blocking a
        // hotkey-only save.
        let apply_autostart = autostart_target || autostart_target != old_autostart;
        let exe = if apply_autostart {
            match std::env::current_exe() {
                Ok(exe) => Some(exe),
                Err(error) => {
                    let rollback_error =
                        self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                    let message = rollback_message(
                        format!("无法读取程序路径：{error}；已回滚热键更改"),
                        rollback_error,
                    );
                    self.set_settings_status(&message);
                    return;
                }
            }
        } else {
            None
        };
        if let Some(exe) = exe.as_ref() {
            if let Err(error) = autostart::set_enabled(autostart_target, exe) {
                let rollback_error =
                    self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                let message = rollback_message(
                    format!("应用开机自启失败：{error}；已回滚热键更改"),
                    rollback_error,
                );
                self.set_settings_status(&message);
                self.notify_tray("Dimple 设置", &message);
                return;
            }
        }

        let mut new_config = self.context.config.clone();
        new_config.hotkeys.capture = candidate.to_string();
        new_config.hotkeys.pin_clipboard = candidate_pin.map(|binding| binding.to_string());
        new_config.hotkeys.history = candidate_history.map(|binding| binding.to_string());
        new_config.autostart = autostart_target;
        new_config.hide_ui_on_capture = hide_ui_target;
        new_config.disable_notifications = disable_notifications_target;
        new_config.loupe_zoom = loupe_zoom_target;
        if let Some(settings) = self.settings.as_ref() {
            new_config.check_updates_on_start = settings.auto_update;
        }
        if let Err(error) = new_config.save(&self.context.paths.settings_file) {
            let autostart_rollback = exe
                .as_ref()
                .and_then(|exe| autostart::set_enabled(old_autostart, exe).err());
            let rollback_error =
                self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
            let mut message = match (&exe, autostart_rollback) {
                (_, Some(rollback_error)) => format!(
                    "保存设置失败：{error}；已回滚热键，但开机自启回滚失败：{rollback_error}"
                ),
                (Some(_), None) => {
                    format!("保存设置失败：{error}；已回滚热键和开机自启")
                }
                (None, None) => format!("保存设置失败：{error}；已回滚热键更改"),
            };
            message = rollback_message(message, rollback_error);
            self.set_settings_status(&message);
            self.notify_tray("Dimple 设置", &message);
            return;
        }

        for index in 0..3 {
            if !needs_unregister[index] || released.iter().any(|(slot, _, _)| *slot == index) {
                continue;
            }
            if let Some(id) = old_ids[index] {
                if let Err(error) = hotkey::unregister(main_handle, id) {
                    log::warn!(
                        "failed to unregister old {} hotkey after save: {error}",
                        hotkey_action_label(index)
                    );
                }
            }
        }
        for index in 0..3 {
            let new_id = if needs_registration[index] {
                candidate_ids[index]
            } else if needs_unregister[index] {
                None
            } else {
                old_ids[index]
            };
            self.set_hotkey_id(index, new_id);
        }
        self.context.config = new_config;
        self.capture_hotkey = candidate;
        self.pin_hotkey = candidate_pin;
        self.history_hotkey = candidate_history;
        self.refresh_hotkey_ui();
        self.close_settings_view();
        let autostart_text = if autostart_target {
            "已开启"
        } else {
            "已关闭"
        };
        let hide_ui_text = if hide_ui_target {
            "已开启"
        } else {
            "已关闭"
        };
        let disable_notifications_text = if disable_notifications_target {
            "已开启"
        } else {
            "已关闭"
        };
        let pin_text = candidate_pin
            .map(|binding| binding.to_string())
            .unwrap_or_else(|| "未设置".to_owned());
        let history_text = candidate_history
            .map(|binding| binding.to_string())
            .unwrap_or_else(|| "未设置".to_owned());
        self.set_status(&format!(
            "设置已保存：截图热键 {candidate}，贴图热键{pin_text}，历史热键{history_text}，开机自启{autostart_text}，截图前自动隐藏窗口{hide_ui_text}，禁止通知{disable_notifications_text}，放大镜倍数{loupe_zoom_target}×。"
        ));
        log::info!("settings saved");
    }

    fn rollback_hotkey_changes(
        &mut self,
        handle: WindowHandle,
        candidate_ids: &[Option<i32>; 3],
        released: &[(usize, HotkeyBinding, i32)],
    ) -> Option<String> {
        for id in candidate_ids.iter().flatten() {
            if let Err(error) = hotkey::unregister(handle, *id) {
                log::warn!("failed to unregister candidate hotkey during rollback: {error}");
            }
        }
        let mut failure = None;
        for &(slot, binding, id) in released {
            if let Err(error) = binding.register(handle, id) {
                self.set_hotkey_id(slot, None);
                log::warn!(
                    "failed to restore old {} hotkey: {error}",
                    hotkey_action_label(slot)
                );
                if failure.is_none() {
                    failure = Some(error.to_string());
                }
            }
        }
        failure
    }

    fn cancel_settings(&mut self) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording("已取消录制。");
        }
        self.close_settings_view();
        self.set_status("设置已取消。");
        log::info!("settings canceled");
    }

    fn close_settings_view(&mut self) {
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.main_hovered = None;
        self.main_pressed = None;
        self.main_focused = None;
        self.invalidate_main();
    }

    fn set_settings_status(&mut self, message: &str) {
        log::warn!("settings: {message}");
        let changed = if let Some(settings) = self.settings.as_mut() {
            settings.status = message.to_owned();
            settings.status_tone = status_tone_for_text(message);
            true
        } else {
            false
        };
        if changed {
            self.invalidate_main();
        }
    }

    fn notify_tray(&self, title: &str, message: &str) {
        if self.context.config.disable_notifications {
            // Interaction spec 6: the switch only suppresses the popup; every
            // failure is already logged and shown in a status line.
            log::info!("tray notification suppressed ({title}): {message}");
            return;
        }
        if let Some(tray) = self.tray.as_ref() {
            if let Err(error) = tray.notify(title, message) {
                log::warn!("failed to show tray notification: {error}");
            }
        }
    }

    fn refresh_hotkey_ui(&mut self) {
        let capture = self.capture_hotkey.to_string();
        let pin = self.pin_hotkey.map(|binding| binding.to_string());
        self.invalidate_main();
        if let Some(tray) = self.tray.as_mut() {
            if let Err(error) = tray.set_tooltip(&tray_tooltip(&capture, pin.as_deref())) {
                log::warn!("failed to update tray tooltip: {error}");
            }
        }
    }

    fn on_pin_hotkey(&mut self) {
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

    fn selection_drag_in_progress(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.anchor.is_some() && capture.drag_started && capture.selection.is_some()
        })
    }

    /// The global pin hotkey during an active selection drag commits the
    /// current mouse rectangle immediately, creates the pin, copies that final
    /// image to the clipboard as in editing mode, and ends the capture session
    /// without waiting for the physical mouse-up.
    fn pin_live_selection(&mut self) {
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
        if let Ok(cursor) = cursor_position() {
            if let Some(capture) = self.capture.as_ref() {
                if let Some(slot) = capture.slots.get(index) {
                    current = PointI::new(
                        cursor.x.saturating_sub(slot.bounds.left),
                        cursor.y.saturating_sub(slot.bounds.top),
                    );
                }
            }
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

    fn try_pin_from_clipboard(&mut self) {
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
        let Some(main_handle) = self.main_handle else {
            return;
        };
        if let Some(copy) = self.pending_pin_copy.as_mut() {
            if clipboard::sequence_number() == copy.sequence {
                copy.pending_clipboard_pin = true;
                self.set_status("正在准备剪贴板内容。");
                return;
            }
        }
        let content = match clipboard::read_content(main_handle) {
            Ok(Some(content)) => content,
            Ok(None) => {
                log::info!("pin clipboard requested but clipboard has no image or text");
                if self.copy_history.is_empty() {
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
        self.start_pin_preparation(
            PinPrepareInput::Clipboard(content),
            PinRequestSource::Clipboard,
            Vec::new(),
        );
    }

    fn pin_text_dpi(&self) -> u32 {
        cursor_position()
            .ok()
            .and_then(|point| {
                let monitors = enumerate_monitors().ok()?;
                pin_monitor_at(point, &monitors).map(|monitor| monitor.dpi.max(96))
            })
            .unwrap_or(96)
    }

    fn start_pin_preparation(
        &mut self,
        input: PinPrepareInput,
        source: PinRequestSource,
        tried: Vec<HistoryKey>,
    ) -> bool {
        let Some(main_handle) = self.main_handle else {
            return false;
        };
        let text_dpi = self.pin_text_dpi();
        let (sender, receiver) = mpsc::channel();
        self.pending_pin_clipboard = Some(PendingPinRequest {
            receiver,
            source,
            tried,
        });
        let message_token = self.message_token;
        let job = jobs::spawn_cpu(move |cancel| {
            let result = prepare_pin_input(input, text_dpi, &cancel);
            if sender.send(result).is_ok() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_PIN_CLIPBOARD_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after clipboard preparation: {error}");
                }
            }
        });
        self.pending_pin_clipboard_job = Some(job);
        true
    }

    fn try_pin_next_history(&mut self, tried: Vec<HistoryKey>) -> bool {
        let Some(entry) = self
            .copy_history
            .next_unpinned(&tried, |entry| self.copy_history_entry_pinned(entry))
            .cloned()
        else {
            return false;
        };
        let mut next_tried = tried;
        next_tried.push(entry.key());
        log::info!("pin clipboard falling back to copy history");
        self.set_status("正在读取复制历史内容。");
        self.start_pin_preparation(
            PinPrepareInput::History(entry),
            PinRequestSource::History,
            next_tried,
        )
    }

    fn copy_history_entry_pinned(&self, entry: &CopyHistoryEntry) -> bool {
        match entry {
            CopyHistoryEntry::Image { fingerprint, .. } => self
                .pins
                .iter()
                .any(|pin| pin.text.is_none() && pin.fingerprint == Some(*fingerprint)),
            CopyHistoryEntry::Text(text) => self
                .pins
                .iter()
                .any(|pin| pin.text.as_deref().map(String::as_str) == Some(text.as_str())),
        }
    }

    fn pin_content_key(&self, pin_id: u64) -> Option<HistoryKey> {
        self.pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .and_then(pin_content_key)
    }

    fn report_pin_exhausted(
        &mut self,
        source: PinRequestSource,
        is_text: bool,
        current_key: Option<&HistoryKey>,
    ) {
        let history_exhausted = match source {
            PinRequestSource::History => true,
            PinRequestSource::HistoryChoice => false,
            PinRequestSource::Clipboard => {
                current_key.is_some_and(|key| self.copy_history.has_entry_other_than(key))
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

    fn on_pin_clipboard_ready(&mut self) {
        let Some(state) = self.pending_pin_clipboard.take() else {
            return;
        };
        let prepared = match state.receiver.try_recv() {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(error)) => {
                self.pending_pin_clipboard_job = None;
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
                self.pending_pin_clipboard = Some(state);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_pin_clipboard_job = None;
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
        self.pending_pin_clipboard_job = None;
        let source = state.source;

        match prepared {
            PreparedClipboardPin::Image { image, png } => {
                let outcome = match self.create_pin_from_clipboard(image, None) {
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
                    self.record_copy_history(CopyHistoryEntry::Image {
                        png: Arc::new(png),
                        fingerprint: *fingerprint,
                    });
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
            PreparedClipboardPin::Text { text, image } => {
                let text = Arc::new(text);
                let outcome = match self.create_pin_from_clipboard(image, Some(Arc::clone(&text))) {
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
                    self.record_copy_history(CopyHistoryEntry::Text(text));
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

    fn create_pin_from_clipboard(
        &mut self,
        source: Bitmap,
        text: Option<Arc<String>>,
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
        let outcome = self.create_pin(source, zoom, position, text)?;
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

    fn create_pin(
        &mut self,
        source: Arc<Bitmap>,
        zoom_percent: i32,
        position: PointI,
        text: Option<Arc<String>>,
    ) -> Result<PinCreateOutcome, String> {
        if self.exiting {
            return Err("程序正在退出".to_owned());
        }
        let duplicate = if let Some(text) = text.as_deref() {
            self.pins
                .iter()
                .find(|pin| pin.text.as_deref() == Some(text))
                .map(|pin| pin.id)
        } else {
            find_pin_with_source(
                self.pins
                    .iter()
                    .filter(|pin| pin.text.is_none())
                    .map(|pin| (pin.id, &pin.source)),
                &source,
            )
        };
        if let Some(id) = duplicate {
            return Ok(PinCreateOutcome::AlreadyExists(id));
        }
        if self.pins.len() >= PIN_MAX_COUNT {
            return Err(format!(
                "贴图数量已达上限（{PIN_MAX_COUNT} 张），请关闭部分贴图后重试"
            ));
        }
        let used_source_bytes: usize = self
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
        let scaled = if width == source.width() && height == source.height() {
            source.as_ref().clone()
        } else {
            scale_bitmap(source.as_ref(), width, height)
                .map_err(|error| format!("无法缩放贴图：{error}"))?
        };
        let (frame, padding) =
            pin::render_pin_frame(&scaled, padding).map_err(|error| error.to_string())?;
        let display_size = SizeU::new(width, height);
        let frame_pos = PointI::new(
            position.x.saturating_sub(padding),
            position.y.saturating_sub(padding),
        );
        let fingerprint = text.is_none().then(|| bitmap_fingerprint(&source));
        let id = self.next_pin_id;
        self.next_pin_id = self.next_pin_id.wrapping_add(1).max(1);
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
        update_layered_window(
            handle,
            &frame,
            frame_pos,
            pin_constant_alpha(PIN_OPACITY_DEFAULT),
        )
        .map_err(|error| error.to_string())?;
        handle.show_inactive();
        self.pins.push(PinState {
            id,
            _window: window,
            handle,
            source,
            text,
            fingerprint,
            frame,
            zoom_percent: zoom,
            opacity_percent: PIN_OPACITY_DEFAULT,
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

    fn close_pin(&mut self, pin_id: u64) {
        let before = self.pins.len();
        self.pins.retain(|pin| pin.id != pin_id);
        if self.pins.len() != before {
            if self
                .pending_pin_copy
                .as_ref()
                .is_some_and(|copy| copy.pin_id == pin_id)
            {
                if let Some(job) = self.pending_pin_copy_job.take() {
                    job.cancel();
                }
                self.pending_pin_copy = None;
                log::info!("canceled pending pin copy for closed pin (id {pin_id})");
            }
            set_cursor_shape(CursorShape::Default);
            log::info!("pin closed (id {pin_id})");
        }
    }

    fn on_pin_event(&mut self, pin_id: u64, event: WindowEvent) {
        if self.exiting {
            return;
        }
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        match event.kind {
            WindowEventKind::MouseDown { .. } => {
                let cursor = cursor_position().ok();
                let pin = &mut self.pins[index];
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
                if let Some(resize) = self.pins[index].resize {
                    let zoom = pin_resize_target_zoom(resize, cursor);
                    if zoom != self.pins[index].zoom_percent {
                        let _ = self.set_pin_zoom(pin_id, zoom, Some(resize.anchor));
                    }
                    set_cursor_shape(selection_cursor_shape(resize.handle));
                    return;
                }
                let pin = &mut self.pins[index];
                if let Some(drag) = pin.drag {
                    let new_position = PointI::new(
                        drag.position_origin
                            .x
                            .saturating_add(cursor.x.saturating_sub(drag.cursor_origin.x)),
                        drag.position_origin
                            .y
                            .saturating_add(cursor.y.saturating_sub(drag.cursor_origin.y)),
                    );
                    pin.position = new_position;
                    let bounds =
                        pin_frame_bounds(new_position, pin.display_size, pin.shadow_padding);
                    let _ = pin.handle.move_to(bounds);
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
                self.pins[index].drag = None;
                self.pins[index].resize = None;
                if let Ok(cursor) = cursor_position() {
                    let pin = &self.pins[index];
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
                let pin = &self.pins[index];
                if pin.drag.is_none() && pin.resize.is_none() {
                    set_cursor_shape(CursorShape::Default);
                }
            }
            WindowEventKind::MouseDoubleClick { .. } => self.close_pin(pin_id),
            WindowEventKind::MouseRightUp { .. } => {
                let pin = &self.pins[index];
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
                let pin = &self.pins[index];
                if !pin.handle.is_foreground() {
                    return;
                }
                // Only while the pointer actually covers the pin image, not
                // just its shadow frame (interaction spec 5).
                let image_rect = RectI::from_xywh(
                    pin.position.x,
                    pin.position.y,
                    i32::try_from(pin.display_size.width).unwrap_or(0),
                    i32::try_from(pin.display_size.height).unwrap_or(0),
                );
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
                        pin.opacity_percent,
                        steps,
                        PIN_OPACITY_STEP,
                        PIN_OPACITY_MIN,
                        PIN_OPACITY_MAX,
                    );
                    if opacity != pin.opacity_percent {
                        if let Err(error) = self.set_pin_opacity(pin_id, opacity) {
                            self.pin_operation_failed(&format!("无法调整贴图透明度：{error}"));
                        }
                    }
                } else {
                    // Wheel: zoom anchored at the cursor, bounded so the pin
                    // never shrinks to invisibility.
                    let zoom = stepped_pin_value(
                        pin.zoom_percent,
                        steps,
                        PIN_ZOOM_STEP,
                        PIN_ZOOM_MIN,
                        PIN_ZOOM_MAX,
                    );
                    if zoom != pin.zoom_percent {
                        if let Err(error) = self.set_pin_zoom(pin_id, zoom, Some(cursor)) {
                            self.pin_operation_failed(&format!("无法缩放贴图：{error}"));
                        }
                    }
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

    /// Zooms a pin, keeping the image point under `anchor` fixed on screen
    /// (interaction spec 5); `anchor` of `None` keeps the top-left position.
    fn set_pin_zoom(
        &mut self,
        pin_id: u64,
        zoom_percent: i32,
        anchor: Option<PointI>,
    ) -> Result<(), String> {
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("贴图已不存在".to_owned());
        };
        let zoom = zoom_percent.clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX);
        let (source, current_zoom, position, padding, opacity) = {
            let pin = &self.pins[index];
            (
                Arc::clone(&pin.source),
                pin.zoom_percent,
                pin.position,
                pin.shadow_padding,
                pin.opacity_percent,
            )
        };
        if zoom == current_zoom {
            return Ok(());
        }
        let (width, height) = pin_display_dimensions(&source, zoom)?;
        let display_size = SizeU::new(width, height);
        let scaled = if width == source.width() && height == source.height() {
            source.as_ref().clone()
        } else {
            scale_bitmap(source.as_ref(), width, height)
                .map_err(|error| format!("无法缩放贴图：{error}"))?
        };
        let (frame, padding) =
            pin::render_pin_frame(&scaled, padding).map_err(|error| error.to_string())?;
        // A cursor-anchored zoom must not be clamped back into the work area:
        // the cursor is always on-screen, so the anchored image point stays
        // visible, while pulling the pin in would fight the user's intent when
        // part of it was deliberately moved off-screen. Unanchored changes
        // (menu reset) still clamp so the pin cannot get lost.
        let new_position = match anchor {
            Some(cursor) => anchored_zoom_position(position, cursor, current_zoom, zoom),
            None => {
                let monitors = enumerate_monitors().unwrap_or_default();
                nearest_pin_work_area(position, display_size, &monitors)
                    .map(|work_area| clamp_pin_position(position, display_size, work_area))
                    .unwrap_or(position)
            }
        };
        let frame_pos = PointI::new(
            new_position.x.saturating_sub(padding),
            new_position.y.saturating_sub(padding),
        );
        let handle = self.pins[index].handle;
        update_layered_window(handle, &frame, frame_pos, pin_constant_alpha(opacity))
            .map_err(|error| error.to_string())?;
        let pin = &mut self.pins[index];
        pin.zoom_percent = zoom;
        pin.display_size = display_size;
        pin.shadow_padding = padding;
        pin.position = new_position;
        pin.frame = frame;
        Ok(())
    }

    /// Adjusts pin opacity (interaction spec 5); the presentation multiplies
    /// a constant alpha so no pixel data is re-rasterized by the change.
    fn set_pin_opacity(&mut self, pin_id: u64, opacity_percent: i32) -> Result<(), String> {
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return Err("贴图已不存在".to_owned());
        };
        let opacity = opacity_percent.clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        if opacity == self.pins[index].opacity_percent {
            return Ok(());
        }
        let (position, padding) = {
            let pin = &self.pins[index];
            (pin.position, pin.shadow_padding)
        };
        let frame_pos = PointI::new(
            position.x.saturating_sub(padding),
            position.y.saturating_sub(padding),
        );
        let handle = self.pins[index].handle;
        update_layered_window(
            handle,
            &self.pins[index].frame,
            frame_pos,
            pin_constant_alpha(opacity),
        )
        .map_err(|error| error.to_string())?;
        let pin = &mut self.pins[index];
        pin.opacity_percent = opacity;
        Ok(())
    }

    fn refresh_pins_after_display_change(&mut self) {
        let ids: Vec<u64> = self.pins.iter().map(|pin| pin.id).collect();
        for id in ids {
            self.refresh_pin_geometry(id, None);
        }
    }

    fn refresh_pin_geometry(&mut self, pin_id: u64, dpi_override: Option<u32>) {
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        let monitors = enumerate_monitors().unwrap_or_default();
        let dpi = dpi_override
            .map(|dpi| dpi.max(96))
            .unwrap_or_else(|| self.pins[index].handle.dpi().max(96));
        let current_padding = self.pins[index].shadow_padding;
        let new_padding = pin_shadow_padding(dpi);
        let position = self.pins[index].position;
        let display_size = self.pins[index].display_size;
        let new_position = nearest_pin_work_area(position, display_size, &monitors)
            .map(|work_area| clamp_pin_position(position, display_size, work_area))
            .unwrap_or(position);
        if new_padding == current_padding {
            let pin = &mut self.pins[index];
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
        let source = Arc::clone(&self.pins[index].source);
        let zoom = self.pins[index].zoom_percent;
        let (width, height) = match pin_display_dimensions(&source, zoom) {
            Ok(dimensions) => dimensions,
            Err(error) => {
                log::warn!("pin geometry refresh failed: {error}");
                return;
            }
        };
        let scaled = if width == source.width() && height == source.height() {
            source.as_ref().clone()
        } else {
            match scale_bitmap(source.as_ref(), width, height) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    log::warn!("pin geometry refresh failed to scale: {error}");
                    return;
                }
            }
        };
        let (frame, padding) = match pin::render_pin_frame(&scaled, new_padding) {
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
        let handle = self.pins[index].handle;
        if let Err(error) = update_layered_window(
            handle,
            &frame,
            frame_pos,
            pin_constant_alpha(self.pins[index].opacity_percent),
        ) {
            log::warn!("pin geometry refresh failed to update layered window: {error}");
            let _ = handle.move_to(pin_frame_bounds(
                new_position,
                display_size,
                current_padding,
            ));
            return;
        }
        let pin = &mut self.pins[index];
        pin.dpi = dpi;
        pin.position = new_position;
        pin.display_size = SizeU::new(width, height);
        pin.shadow_padding = padding;
        pin.drag = None;
        pin.resize = None;
        pin.frame = frame;
    }

    /// Opens an image pin in the existing single-session annotation editor.
    /// The persisted source bitmap is the base layer (previous annotations are
    /// already baked into it); new annotations use a fresh Document.
    fn begin_pin_edit(&mut self, pin_id: u64) {
        if self.exiting
            || self.phase != Phase::Idle
            || self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(index) = self.pins.iter().position(|pin| pin.id == pin_id) else {
            return;
        };
        if self.pins[index].text.is_some() {
            return;
        }
        self.hide_history_panel();
        let source = Arc::clone(&self.pins[index].source);
        let pin_position = self.pins[index].position;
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
        let restore_main = self.main_visible;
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
            loupe_shift_down: false,
            loupe_shift_used: false,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom),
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
        self.pins[index].handle.hide();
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

    fn pin_capture(&mut self, copy_to_clipboard: bool) {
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
                    let hotkey = self.capture_hotkey.to_string();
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
        match self.create_pin(Arc::new(image), PIN_DEFAULT_ZOOM, position, None) {
            Ok(outcome) => {
                let hotkey = self.capture_hotkey.to_string();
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

    fn begin_pin_copy(&mut self, pin_id: u64) {
        if self.exiting {
            return;
        }
        if let Some(pending) = self.pending_pin_copy.as_ref() {
            if pending.pin_id == pin_id {
                return;
            }
            // The user asked to copy a different pin; abandon the stale encode
            // so it cannot publish or keep blocking this request.
            if let Some(job) = self.pending_pin_copy_job.take() {
                job.cancel();
            }
            self.pending_pin_copy = None;
        }
        let Some((source, text)) = self
            .pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .map(|pin| (Arc::clone(&pin.source), pin.text.clone()))
        else {
            return;
        };
        let Some(main_handle) = self.main_handle else {
            self.pin_operation_failed("主窗口不可用，无法复制贴图。");
            return;
        };
        let sequence = clipboard::sequence_number();
        if let Some(text) = text {
            match clipboard::publish_text(main_handle, sequence, &text) {
                Ok(()) => {
                    self.record_copy_history(CopyHistoryEntry::Text(Arc::clone(&text)));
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
        self.pending_pin_copy = Some(PinCopyState {
            pin_id,
            receiver,
            sequence,
            pending_clipboard_pin: false,
        });
        let message_token = self.message_token;
        let job = jobs::spawn_cpu(move |cancel| {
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
            if sender.send(result).is_ok() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_PIN_COPY_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after pin copy encoding: {error}");
                }
            }
        });
        self.pending_pin_copy_job = Some(job);
    }

    fn on_pin_copy_ready(&mut self) {
        let Some(state) = self.pending_pin_copy.take() else {
            return;
        };
        let pending_clipboard_pin = state.pending_clipboard_pin;
        let payload = match state.receiver.try_recv() {
            Ok(Ok(payload)) => {
                self.pending_pin_copy_job = None;
                payload
            }
            Ok(Err(error)) => {
                self.pending_pin_copy_job = None;
                self.pin_operation_failed(&format!("复制贴图失败：{error}"));
                return;
            }
            Err(TryRecvError::Empty) => {
                self.pending_pin_copy = Some(state);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_pin_copy_job = None;
                self.pin_operation_failed("复制贴图失败：工作线程提前结束，请重试。");
                return;
            }
        };
        let Some(main_handle) = self.main_handle else {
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
        self.record_copy_history(CopyHistoryEntry::Image {
            png: Arc::new(payload.png),
            fingerprint: payload.fingerprint,
        });
        if let Some(pin) = self.pins.iter_mut().find(|pin| pin.id == state.pin_id) {
            pin.fingerprint = Some(payload.fingerprint);
        }
        self.set_status("已复制贴图到剪贴板。");
        log::info!("pin image copied to clipboard");
        if pending_clipboard_pin {
            self.try_pin_from_clipboard();
        }
    }

    fn queue_pin_save_dialog(&mut self, pin_id: u64, owner: WindowHandle) {
        if self.exiting || !self.pins.iter().any(|pin| pin.id == pin_id) {
            return;
        }
        self.effects.push(Effect::PinSaveDialog { pin_id, owner });
    }

    fn start_pin_save(&mut self, pin_id: u64, path: PathBuf) {
        if self.exiting || self.pending_pin_save.is_some() {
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
            .pins
            .iter()
            .find(|pin| pin.id == pin_id)
            .map(|pin| Arc::clone(&pin.source))
        else {
            return;
        };
        let Some(main_handle) = self.main_handle else {
            self.pin_operation_failed("保存贴图失败：主窗口不可用。");
            return;
        };
        let worker_destination = destination.clone();
        let (sender, receiver) = mpsc::channel();
        let message_token = self.message_token;
        let job = jobs::spawn_cpu(move |cancel| {
            let result =
                save_image_to_temp_with_cancel(source.as_ref(), &worker_destination, Some(&cancel));
            let temporary = result.as_ref().ok().cloned();
            if sender.send(result).is_ok() {
                if let Err(error) =
                    main_handle.post_app_message(MSG_PIN_SAVE_READY, message_token, 0)
                {
                    log::warn!("failed to wake UI after saving pin image: {error}");
                }
            } else if let Some(temporary) = temporary {
                let _ = fs::remove_file(temporary);
            }
        });
        self.pending_pin_save = Some(PendingPinSave {
            receiver,
            job,
            destination,
        });
    }

    fn on_pin_save_ready(&mut self) {
        let Some(saving) = self.pending_pin_save.take() else {
            return;
        };
        let result = match saving.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.pending_pin_save = Some(saving);
                return;
            }
            Err(TryRecvError::Disconnected) => Err(SaveFailure::new(
                "保存任务提前终止",
                "pin save worker disconnected before sending a result",
            )),
        };
        self.pending_pin_save = None;
        let PendingPinSave {
            receiver: _,
            job: _,
            destination,
        } = saving;
        match result {
            Ok(temporary) => {
                if let Err(error) = fs::rename(&temporary, &destination) {
                    let _ = fs::remove_file(&temporary);
                    let summary = io_error_summary(&error);
                    self.pin_operation_failed(&format!("保存贴图失败：{summary}"));
                    return;
                }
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

    fn pin_operation_failed(&mut self, message: &str) {
        log::warn!("{message}");
        self.notify_tray("Dimple 贴图", message);
        self.set_status(message);
    }

    fn show_primary_window(&mut self) {
        self.show_main();
    }
}

fn tab_of(control: Option<MainControl>) -> Option<MainTab> {
    match control {
        Some(MainControl::Tab(tab)) => Some(tab),
        _ => None,
    }
}

fn home_action_of(control: Option<MainControl>) -> Option<MainAction> {
    match control {
        Some(MainControl::Home(action)) => Some(action),
        _ => None,
    }
}

fn window_action_of(control: Option<MainControl>) -> Option<WindowAction> {
    match control {
        Some(MainControl::Window(action)) => Some(action),
        _ => None,
    }
}

fn hotkey_control_of(control: Option<MainControl>) -> Option<HotkeyControl> {
    match control {
        Some(MainControl::Hotkey(control)) => Some(control),
        _ => None,
    }
}

fn setting_control_of(control: Option<MainControl>) -> Option<SettingsControl> {
    match control {
        Some(MainControl::Setting(control)) => Some(control),
        _ => None,
    }
}

fn run_effect(app: &Rc<RefCell<App>>, effect: Effect) {
    match effect {
        Effect::TrayMenu { anchor } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting || state.phase != Phase::Idle {
                    None
                } else {
                    state
                        .tray_menu_host
                        .as_ref()
                        .map(Window::handle)
                        .or(state.main_handle)
                        .map(|owner| {
                            (
                                owner,
                                state.capture_hotkey.to_string(),
                                state.pin_hotkey.map(|binding| binding.to_string()),
                                state.history_hotkey.map(|binding| binding.to_string()),
                            )
                        })
                }
            };
            let Some((owner, hotkey, pin_hotkey, history_hotkey)) = prepared else {
                return;
            };
            let menu_result = {
                let _modal = ModalScope::enter();
                tray::show_menu(
                    owner,
                    anchor,
                    &hotkey,
                    pin_hotkey.as_deref(),
                    history_hotkey.as_deref(),
                )
            };
            match menu_result {
                Ok(Some(choice)) => {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.apply_tray_menu_choice(choice);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(app, effect);
                    }
                }
                Ok(None) => {}
                Err(error) => log::warn!("tray menu failed: {error}"),
            }
        }
        Effect::SaveDialog { owner } => {
            let (initial_directory, initial_file_name) = {
                let mut state = app.borrow_mut();
                state.hide_toolbar();
                let directory = state
                    .last_save_dir
                    .clone()
                    .filter(|path| path.is_dir())
                    .or_else(|| pictures_dir().ok());
                (directory, format!("Dimple_{}.png", local_file_timestamp()))
            };

            if owner.is_valid() {
                let _ = owner.activate();
                let _ = owner.focus();
            }
            let result = {
                let _modal = ModalScope::enter();
                filedialog::save_png_dialog(owner, initial_directory.as_deref(), &initial_file_name)
            };
            if owner.is_valid() {
                let _ = owner.focus();
            }

            let mut state = app.borrow_mut();
            match result {
                Ok(Some(path)) => state.start_save(path),
                Ok(None) => {
                    state.refresh_selection_hint();
                    state.show_toolbar();
                }
                Err(error) => {
                    log::warn!("save dialog failed: {error}");
                    state.show_capture_hint("无法打开保存对话框；请 Ctrl+S 重试。".to_owned());
                    state.show_toolbar();
                }
            }
        }
        Effect::PinMenu {
            pin_id,
            owner,
            allow_reset,
            allow_edit,
        } => {
            let exists = {
                let state = app.borrow();
                !state.exiting && state.pins.iter().any(|pin| pin.id == pin_id)
            };
            if !exists {
                return;
            }
            let menu_result = {
                let _modal = ModalScope::enter();
                pin::show_pin_menu(owner, allow_reset, allow_edit)
            };
            match menu_result {
                Ok(Some(choice)) => {
                    let effects = {
                        let mut state = app.borrow_mut();
                        if state.exiting {
                            Vec::new()
                        } else {
                            match choice {
                                pin::PinMenuChoice::Edit => {
                                    state.begin_pin_edit(pin_id);
                                    Vec::new()
                                }
                                pin::PinMenuChoice::Copy => {
                                    state.begin_pin_copy(pin_id);
                                    Vec::new()
                                }
                                pin::PinMenuChoice::SaveAs => {
                                    state.queue_pin_save_dialog(pin_id, owner);
                                    state.take_effects()
                                }
                                pin::PinMenuChoice::ResetZoom => {
                                    if let Err(error) =
                                        state.set_pin_zoom(pin_id, PIN_DEFAULT_ZOOM, None)
                                    {
                                        state.pin_operation_failed(&format!(
                                            "无法重置贴图缩放：{error}"
                                        ));
                                    }
                                    Vec::new()
                                }
                                pin::PinMenuChoice::Close => {
                                    state.close_pin(pin_id);
                                    Vec::new()
                                }
                            }
                        }
                    };
                    for effect in effects {
                        run_effect(app, effect);
                    }
                }
                Ok(None) => {}
                Err(error) => log::warn!("pin menu failed: {error}"),
            }
        }
        Effect::PinSaveDialog { pin_id, owner } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting {
                    None
                } else {
                    state.pins.iter().find(|pin| pin.id == pin_id).map(|_| {
                        let directory = state
                            .last_save_dir
                            .clone()
                            .filter(|path| path.is_dir())
                            .or_else(|| pictures_dir().ok());
                        (directory, format!("Dimple_{}.png", local_file_timestamp()))
                    })
                }
            };
            let Some((initial_directory, initial_file_name)) = prepared else {
                return;
            };
            if owner.is_valid() {
                let _ = owner.activate();
                let _ = owner.focus();
            }
            let result = {
                let _modal = ModalScope::enter();
                filedialog::save_png_dialog(owner, initial_directory.as_deref(), &initial_file_name)
            };
            if owner.is_valid() {
                let _ = owner.focus();
            }
            let mut state = app.borrow_mut();
            match result {
                Ok(Some(path)) => state.start_pin_save(pin_id, path),
                Ok(None) => {}
                Err(error) => {
                    log::warn!("pin save dialog failed: {error}");
                    state.pin_operation_failed("无法打开保存对话框；请重试。");
                }
            }
        }
    }
}

#[cfg(test)]
fn save_image_to_temp(image: &Bitmap, destination: &Path) -> SaveResult {
    save_image_to_temp_with_cancel(image, destination, None)
}

fn save_image_to_temp_with_cancel(
    image: &Bitmap,
    destination: &Path,
    cancel: Option<&JobToken>,
) -> SaveResult {
    if cancel.is_some_and(JobToken::is_cancelled) {
        return Err(SaveFailure::new(
            "保存已取消",
            "save canceled before PNG encoding",
        ));
    }
    let _com = ComApartment::initialize().map_err(|error| {
        SaveFailure::new(
            "PNG 编码不可用",
            format!("save worker COM initialization failed: {error}"),
        )
    })?;
    let png = encode_png(image)
        .map_err(|error| SaveFailure::new("PNG 编码失败", format!("PNG encode failed: {error}")))?;
    if cancel.is_some_and(JobToken::is_cancelled) {
        return Err(SaveFailure::new(
            "保存已取消",
            "save canceled before file write",
        ));
    }
    let temporary = temp_save_path(destination);
    if let Err(error) = fs::write(&temporary, &png) {
        let _ = fs::remove_file(&temporary);
        return Err(SaveFailure::new(
            io_error_summary(&error),
            format!("failed to write {}: {error}", path_label(&temporary)),
        ));
    }
    Ok(temporary)
}

fn temp_save_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    PathBuf::from(name)
}

fn io_error_summary(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => "没有写入权限",
        std::io::ErrorKind::NotFound => "目标文件夹不存在",
        std::io::ErrorKind::AlreadyExists => "目标文件已存在",
        std::io::ErrorKind::InvalidInput => "保存路径无效",
        _ => "无法写入文件",
    }
}

/// User paths may contain the account name or private folder names. Diagnostic
/// logs keep only the final component; the UI's operation-specific error stays
/// in the dialog/status without writing the full path to disk.
fn path_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<file>".to_owned())
}

fn normalize_png_destination(path: PathBuf) -> Result<PathBuf, &'static str> {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if extension.eq_ignore_ascii_case("png") => return Ok(path),
        Some(_) => return Err("仅支持保存为 .png 文件"),
        None => {}
    }

    let Some(file_name) = path.file_name() else {
        return Err("保存路径无效");
    };
    let mut name = file_name.to_os_string();
    name.push(".png");
    let mut path = path;
    path.set_file_name(name);
    Ok(path)
}

fn annotation_style(tool: AnnotationTool, color: u32, width_dip: i32, dpi: u32) -> AnnotationStyle {
    let base_width = scale_dip(width_dip.max(1), dpi).max(1);
    match tool {
        AnnotationTool::Highlighter => AnnotationStyle::new(
            (color & 0x00FF_FFFF) | (HIGHLIGHTER_ALPHA << 24),
            scale_dip(width_dip.max(1).saturating_mul(4), dpi).max(1),
        ),
        _ => AnnotationStyle::new(color, base_width),
    }
}

fn opaque_annotation_color(color: u32) -> u32 {
    (color & 0x00FF_FFFF) | 0xFF00_0000
}

fn style_width_dip_from_stroke(tool: AnnotationTool, stroke_width: i32, dpi: u32) -> i32 {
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

fn mosaic_block_size(dpi: u32) -> i32 {
    scale_dip(MOSAIC_BLOCK_DIP, dpi).max(2)
}

fn free_hotkey_id(primary: i32, alternate: i32, active: Option<i32>) -> i32 {
    if active == Some(primary) {
        alternate
    } else {
        primary
    }
}

fn pending_hotkey_conflict(
    target: HotkeyField,
    candidate: HotkeyBinding,
    pending_capture: HotkeyBinding,
    pending_pin: Option<HotkeyBinding>,
    pending_history: Option<HotkeyBinding>,
) -> bool {
    match target {
        HotkeyField::Capture => {
            pending_pin == Some(candidate) || pending_history == Some(candidate)
        }
        HotkeyField::Pin => pending_capture == candidate || pending_history == Some(candidate),
        HotkeyField::History => pending_capture == candidate || pending_pin == Some(candidate),
    }
}

fn hotkey_action_label(index: usize) -> &'static str {
    match index {
        0 => "截图热键",
        1 => "贴图热键",
        _ => "历史热键",
    }
}

fn rollback_message(prefix: String, rollback_error: Option<String>) -> String {
    match rollback_error {
        Some(error) => format!("{prefix}；恢复原热键失败：{error}。"),
        None => format!("{prefix}。"),
    }
}

fn scale_dip(value: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value) * i64::from(dpi.max(96)) + 48;
    i32::try_from(scaled / 96).unwrap_or(i32::MAX)
}

fn clamp_point(point: PointI, bounds: RectI) -> PointI {
    let max_x = (bounds.right.saturating_sub(1)).max(bounds.left);
    let max_y = (bounds.bottom.saturating_sub(1)).max(bounds.top);
    PointI::new(
        point.x.clamp(bounds.left, max_x),
        point.y.clamp(bounds.top, max_y),
    )
}

fn update_draft_shape(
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

fn selection_endpoint(anchor: PointI, point: PointI, canvas: RectI, constrain: bool) -> PointI {
    if constrain {
        square_endpoint(anchor, point, canvas)
    } else {
        point
    }
}

fn square_endpoint(anchor: PointI, point: PointI, bounds: RectI) -> PointI {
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

fn locked_line_endpoint(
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
fn next_annotation_tool(
    current: Option<AnnotationTool>,
    clicked: AnnotationTool,
) -> Option<AnnotationTool> {
    if current == Some(clicked) {
        None
    } else {
        Some(clicked)
    }
}

/// Side length of a selection resize handle and its hit radius, in physical
/// pixels scaled from DIP with a small-screen floor.
fn selection_handle_size(dpi: u32) -> i32 {
    scale_dip(SELECTION_HANDLE_SIZE_DIP, dpi).max(SELECTION_HANDLE_MIN_HIT)
}

/// Cursor shape matching a selection resize handle (interaction spec 3.3).
fn selection_cursor_shape(handle: SelectionHandle) -> CursorShape {
    match handle {
        SelectionHandle::TopLeft | SelectionHandle::BottomRight => CursorShape::SizeNwse,
        SelectionHandle::TopRight | SelectionHandle::BottomLeft => CursorShape::SizeNesw,
        SelectionHandle::Top | SelectionHandle::Bottom => CursorShape::SizeNs,
        SelectionHandle::Left | SelectionHandle::Right => CursorShape::SizeWe,
    }
}

fn handle_center(selection: RectI, handle: SelectionHandle) -> PointI {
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
fn selection_handle_rects(selection: RectI, size: i32) -> [(SelectionHandle, RectI); 8] {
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
fn hit_test_selection_handle(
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
fn pointer_assist_target(phase: Phase, capture: &CaptureState, index: usize) -> Option<PointI> {
    let resize_handle = capture
        .adjust
        .as_ref()
        .and_then(|adjust| match adjust.kind {
            AdjustKind::Resize(handle) => Some(handle),
            AdjustKind::Move => None,
        });
    pointer_assist_position(
        phase,
        capture.cursor_monitor,
        capture.cursor,
        resize_handle,
        capture.selection,
        index,
    )
}

fn pointer_assist_position(
    phase: Phase,
    cursor_monitor: Option<usize>,
    cursor: Option<PointI>,
    resize_handle: Option<SelectionHandle>,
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
            let handle = resize_handle?;
            let selection = selection?;
            Some(selection_resize_endpoint(selection, handle, cursor))
        }
        _ => None,
    }
}

fn selection_resize_endpoint(selection: RectI, handle: SelectionHandle, cursor: PointI) -> PointI {
    if selection.is_empty() {
        return cursor;
    }
    let max_x = selection.right.saturating_sub(1);
    let max_y = selection.bottom.saturating_sub(1);
    match handle {
        SelectionHandle::TopLeft => PointI::new(selection.left, selection.top),
        SelectionHandle::Top => PointI::new(cursor.x.clamp(selection.left, max_x), selection.top),
        SelectionHandle::TopRight => PointI::new(max_x, selection.top),
        SelectionHandle::Right => PointI::new(max_x, cursor.y.clamp(selection.top, max_y)),
        SelectionHandle::BottomRight => PointI::new(max_x, max_y),
        SelectionHandle::Bottom => PointI::new(cursor.x.clamp(selection.left, max_x), max_y),
        SelectionHandle::BottomLeft => PointI::new(selection.left, max_y),
        SelectionHandle::Left => PointI::new(selection.left, cursor.y.clamp(selection.top, max_y)),
    }
}

/// Computes the updated selection for a move/resize gesture from its snapshot,
/// clamped to the monitor canvas with a minimum size of 1×1 physical pixels.
/// The result is always recomputed from `start` so dragging past the opposite
/// edge and back cannot drift or collapse the gesture.
fn adjust_selection_rect(start: RectI, kind: AdjustKind, delta: PointI, canvas: RectI) -> RectI {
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
                    left = (start.left.saturating_add(delta.x))
                        .clamp(canvas.left, start.right.saturating_sub(1));
                }
                SelectionHandle::TopRight
                | SelectionHandle::Right
                | SelectionHandle::BottomRight => {
                    right = (start.right.saturating_add(delta.x))
                        .clamp(start.left.saturating_add(1), canvas.right);
                }
                _ => {}
            }
            match handle {
                SelectionHandle::TopLeft | SelectionHandle::Top | SelectionHandle::TopRight => {
                    top = (start.top.saturating_add(delta.y))
                        .clamp(canvas.top, start.bottom.saturating_sub(1));
                }
                SelectionHandle::BottomLeft
                | SelectionHandle::Bottom
                | SelectionHandle::BottomRight => {
                    bottom = (start.bottom.saturating_add(delta.y))
                        .clamp(start.top.saturating_add(1), canvas.bottom);
                }
                _ => {}
            }
            RectI::new(left, top, right, bottom)
        }
    }
}

fn annotation_tool_for_shape(shape: &AnnotationShape) -> Option<AnnotationTool> {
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

fn point_handle_rect(center: PointI, size: i32) -> RectI {
    let half = size / 2;
    RectI::from_xywh(center.x - half, center.y - half, size, size)
}

fn annotation_handle_rects(annotation: &Annotation, size: i32) -> Vec<RectI> {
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

fn hit_test_annotation_handle(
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

fn annotation_hit_tolerance(style: &AnnotationStyle, dpi: u32) -> i32 {
    style
        .effective_stroke_width()
        .saturating_add(1)
        .saturating_div(2)
        .saturating_add(scale_dip(4, dpi).max(2))
}

fn hit_test_annotation(annotations: &[Annotation], point: PointI, dpi: u32) -> Option<usize> {
    annotations
        .iter()
        .enumerate()
        .rev()
        .find(|(_, annotation)| {
            annotation.hit_test(point, annotation_hit_tolerance(&annotation.style, dpi))
        })
        .map(|(index, _)| index)
}

fn clamp_translation(delta: PointI, bounds: RectI, canvas: RectI) -> PointI {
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

fn resize_stroke_points(points: &mut [PointI], start: RectI, updated: RectI) {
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

fn adjust_annotation(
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
            {
                if let Some(source) = mosaic_source {
                    let block_size = *block_size;
                    *blocks = sample_mosaic_blocks(source, *bounds, block_size);
                }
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
                adjust_selection_rect(start_bounds, AdjustKind::Resize(handle), delta, canvas);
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

fn style_edit_from_origin(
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

fn editing_hint(selection: Option<RectI>, selected: bool) -> String {
    if selected && selection.is_some() {
        "已选中标注 · 拖动移动，拖动手柄调整· 修改样式后同步选中标注 · Delete 删除 · 点击空白处Esc 取消选中"
            .to_owned()
    } else {
        selection_hint(selection)
    }
}

type ToolbarButtonSpec = (
    ToolbarCommand,
    ToolbarIcon,
    &'static str,
    i32,
    bool,
    bool,
    bool,
    bool,
);

fn toolbar_buttons(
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
            ToolbarCommand::Copy,
            ToolbarIcon::Copy,
            "复制",
            TOOLBAR_COPY_WIDTH_DIP,
            true,
            true,
            true,
            true,
        ),
        (
            ToolbarCommand::Pin,
            ToolbarIcon::Pin,
            "贴图",
            TOOLBAR_PIN_WIDTH_DIP,
            true,
            false,
            true,
            true,
        ),
        (
            ToolbarCommand::Save,
            ToolbarIcon::Save,
            "保存",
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

fn build_panel_layout(kind: StylePanelKind, dpi: u32) -> BuiltPanelLayout {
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
            let items = ANNOTATION_PRESET_COLORS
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
            let picker_gap = scale_dip(TOOLBAR_COLOR_PICKER_GAP_DIP, dpi).max(0);
            let area_top = items_top.saturating_add(cell).saturating_add(picker_gap);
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

fn stroke_slider_fraction(slider: &ToolbarSliderLayout, width_dip: i32) -> f32 {
    let span = slider.max_dip.saturating_sub(slider.min_dip).max(1);
    ((width_dip - slider.min_dip) as f32 / span as f32).clamp(0.0, 1.0)
}

fn stroke_slider_width(slider: &ToolbarSliderLayout, point: PointI) -> i32 {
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

fn color_picker_sv(area: RectI, point: PointI) -> (f32, f32) {
    let width = area.width().max(1) as f32;
    let height = area.height().max(1) as f32;
    let saturation = (point.x.saturating_sub(area.left) as f32 / width).clamp(0.0, 1.0);
    let value = (1.0 - point.y.saturating_sub(area.top) as f32 / height).clamp(0.0, 1.0);
    (saturation, value)
}

fn color_picker_hue(track: RectI, point: PointI) -> f32 {
    let width = track.width().max(1) as f32;
    let fraction = (point.x.saturating_sub(track.left) as f32 / width).clamp(0.0, 1.0);
    fraction * 360.0
}

fn argb_to_hsv(color: u32) -> (f32, f32, f32) {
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

fn build_toolbar_layout(
    can_undo: bool,
    can_redo: bool,
    can_delete: bool,
    panel_kind: Option<StylePanelKind>,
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

    let built = build_panel_layout(kind, dpi);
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

fn hit_test_toolbar_controls(
    buttons: &[ToolbarButton],
    panel: Option<&ToolbarPanelLayout>,
    point: PointI,
) -> Option<ToolbarHit> {
    if let Some(panel) = panel {
        if panel.bounds.contains_point(point) {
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
    }
    buttons
        .iter()
        .position(|button| button.enabled && button.bounds.contains_point(point))
        .map(ToolbarHit::Main)
}

fn toolbar_position(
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

fn selection_hint(selection: Option<RectI>) -> String {
    match selection {
        Some(selection) => format!(
            "{}×{} · 拖动调整选区，工具栏选择工具标注 · Enter/Ctrl+C 复制 · Ctrl+S 保存 · Esc 取消",
            selection.width(),
            selection.height()
        ),
        None => DEFAULT_OVERLAY_HINT.to_owned(),
    }
}

pub(crate) fn run() -> Result<(), StartupError> {
    let command = StartupCommand::parse(std::env::args().skip(1))
        .map_err(|error| StartupError::Arguments(error.to_string()))?;
    let instance = SingleInstance::acquire()?;
    if command == StartupCommand::Shutdown {
        if !instance.is_primary() {
            let message = single_instance::command_message()?;
            single_instance::deliver_command(message, single_instance::COMMAND_SHUTDOWN)?;
        }
        return Ok(());
    }
    if !instance.is_primary() {
        if let Some(forwarded) = command.forwarded_command() {
            let message = single_instance::command_message()?;
            single_instance::deliver_command(message, forwarded)?;
        }
        return Ok(());
    }

    let context = initialize()?;
    if let Err(error) = single_instance::create_command_token() {
        log::warn!("single-instance command token unavailable: {error}");
    }
    let command_message = match single_instance::command_message() {
        Ok(message) => message,
        Err(error) => {
            log::warn!("single-instance command message unavailable: {error}");
            0
        }
    };
    let app = Rc::new(RefCell::new(App::new(context)?));
    {
        let mut app_state = app.borrow_mut();
        app_state._instance = Some(instance);
        app_state.command_message = command_message;
        app_state.this = Rc::downgrade(&app);
    }
    app.borrow_mut().create_ui(!command.starts_hidden())?;
    app.borrow_mut().apply_startup_command(command);
    let loop_result = run_message_loop();
    app.borrow_mut().shutdown();
    loop_result.map_err(StartupError::Platform)
}

impl App {
    fn apply_startup_command(&mut self, command: StartupCommand) {
        match command {
            StartupCommand::Show | StartupCommand::Background | StartupCommand::Shutdown => {}
            StartupCommand::Capture => self.start_capture(),
            StartupCommand::Settings => self.open_settings(),
            StartupCommand::PinClipboard => self.try_pin_from_clipboard(),
        }
    }
}

fn overlay_canvas(capture: &CaptureState, index: usize) -> Option<RectI> {
    let slot = capture.slots.get(index)?;
    Some(RectI::from_origin_size(
        PointI::new(0, 0),
        SizeU::new(slot.frame.width(), slot.frame.height()),
    ))
}

/// Returns the topmost snapshot window under `pointer`, clipped to `monitor`.
fn window_region_at(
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
fn refined_preview_rect(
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
fn preview_for_pointer(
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

fn drag_threshold_crossed(anchor: PointI, current: PointI, threshold: PointI) -> bool {
    let dx = (current.x - anchor.x).unsigned_abs();
    let dy = (current.y - anchor.y).unsigned_abs();
    dx >= threshold.x as u32 || dy >= threshold.y as u32
}

fn find_pin_with_source<'a>(
    pins: impl IntoIterator<Item = (u64, &'a Arc<Bitmap>)>,
    source: &Arc<Bitmap>,
) -> Option<u64> {
    pins.into_iter()
        .find(|(_, existing)| Arc::ptr_eq(existing, source) || existing.as_ref() == source.as_ref())
        .map(|(id, _)| id)
}

fn text_pin_limit_error(text: &str) -> Option<String> {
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

fn prepare_pin_input(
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
            prepare_text_pin(text, text_dpi)
        }
        PinPrepareInput::History(CopyHistoryEntry::Image { png, .. }) => {
            let _com = ComApartment::initialize().map_err(|error| error.to_string())?;
            let image = decode_png_scaled(&png, 0).map_err(|error| error.to_string())?;
            if cancel.is_cancelled() {
                return Err("读取已取消".to_owned());
            }
            Ok(PreparedClipboardPin::Image { image, png: None })
        }
        PinPrepareInput::History(CopyHistoryEntry::Text(text)) => {
            prepare_text_pin(text.as_ref().clone(), text_dpi)
        }
    }
}

fn prepare_text_pin(text: String, text_dpi: u32) -> Result<PreparedClipboardPin, String> {
    if let Some(message) = text_pin_limit_error(&text) {
        return Err(message);
    }
    let image = render_text_pin(&text, text_dpi).map_err(|error| error.to_string())?;
    Ok(PreparedClipboardPin::Text { text, image })
}

fn pin_content_key(pin: &PinState) -> Option<HistoryKey> {
    if let Some(text) = pin.text.as_ref() {
        Some(HistoryKey::Text(text.as_ref().clone()))
    } else {
        pin.fingerprint.map(HistoryKey::Image)
    }
}

/// Stable 128-bit content fingerprint over dimensions and BGRA bytes. It only
/// scopes copy-history deduplication and skipping; pin duplicate checks still
/// compare the full bitmap.
fn bitmap_fingerprint(image: &Bitmap) -> ImageFingerprint {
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

fn pin_shadow_padding(dpi: u32) -> i32 {
    scale_dip(PIN_SHADOW_PADDING_DIP, dpi).max(2)
}

/// Computes displayed physical pixel dimensions for a pin at `zoom_percent`,
/// rejecting sizes above the safety limits before allocating bitmaps.
/// Maps a pin opacity percentage to the layered window's constant alpha.
fn pin_constant_alpha(opacity_percent: i32) -> u8 {
    let percent = opacity_percent
        .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
        .max(0) as u32;
    ((percent * 255 + 50) / 100).min(255) as u8
}

/// Position of a pin after zooming so the image point under `cursor` stays
/// at the same screen coordinate (interaction spec 5). Pure math: no work-area
/// clamp, because the on-screen cursor already anchors the pin visibly.
fn anchored_zoom_position(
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

/// One wheel notch changes a bounded pin value by `step`, never leaving the
/// `[min, max]` range (interaction spec 5).
fn stepped_pin_value(current: i32, steps: i32, step: i32, min: i32, max: i32) -> i32 {
    current
        .saturating_add(steps.saturating_mul(step))
        .clamp(min, max)
}

fn pin_display_dimensions(source: &Bitmap, zoom_percent: i32) -> Result<(u32, u32), String> {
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
fn fit_pin_edit_dimensions(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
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

fn pin_auto_fit_zoom(source: &Bitmap, work_area: RectI) -> i32 {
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

fn pin_hotkey_action(phase: Phase, gesture_in_progress: bool) -> PinHotkeyAction {
    match phase {
        Phase::Idle => PinHotkeyAction::PinClipboard,
        Phase::Editing if !gesture_in_progress => PinHotkeyAction::PinCapture,
        Phase::Selecting if gesture_in_progress => PinHotkeyAction::PinLiveSelection,
        _ => PinHotkeyAction::Ignore,
    }
}

fn pin_image_rect(pin: &PinState) -> RectI {
    RectI::from_xywh(
        pin.position.x,
        pin.position.y,
        i32::try_from(pin.display_size.width).unwrap_or(0),
        i32::try_from(pin.display_size.height).unwrap_or(0),
    )
}

fn pin_resize_band(dpi: u32, rect: RectI) -> i32 {
    let preferred = scale_dip(6, dpi.max(96)).max(2);
    preferred
        .min((rect.width() / 3).max(1))
        .min((rect.height() / 3).max(1))
}

fn hit_test_pin_resize(rect: RectI, point: PointI, band: i32) -> Option<SelectionHandle> {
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

fn pin_resize_anchor(rect: RectI, handle: SelectionHandle) -> PointI {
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

fn pin_resize_target_zoom(resize: PinResize, cursor: PointI) -> i32 {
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

fn pin_frame_bounds(position: PointI, display_size: SizeU, padding: i32) -> RectI {
    let width = i32::try_from(display_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(display_size.height).unwrap_or(i32::MAX);
    RectI::from_xywh(
        position.x.saturating_sub(padding),
        position.y.saturating_sub(padding),
        width.saturating_add(padding.saturating_mul(2)),
        height.saturating_add(padding.saturating_mul(2)),
    )
}

fn clamp_pin_position(position: PointI, display_size: SizeU, work_area: RectI) -> PointI {
    let width = i32::try_from(display_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(display_size.height).unwrap_or(i32::MAX);
    let max_x = work_area.right.saturating_sub(width).max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);
    PointI::new(
        position.x.clamp(work_area.left, max_x),
        position.y.clamp(work_area.top, max_y),
    )
}

fn pin_monitor_at(point: PointI, monitors: &[MonitorInfo]) -> Option<&MonitorInfo> {
    monitors
        .iter()
        .find(|monitor| {
            monitor.bounds.contains_point(point) || monitor.work_area.contains_point(point)
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
        .or_else(|| monitors.first())
}

fn nearest_pin_work_area(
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

fn tray_tooltip(hotkey: &str, pin_hotkey: Option<&str>) -> String {
    match pin_hotkey {
        Some(pin) => format!("Dimple ·{hotkey} 截图，{pin} 贴图"),
        None => format!("Dimple ·{hotkey} 截图"),
    }
}

fn canvas_window_bounds(client_width_dip: i32, client_height_dip: i32) -> RectI {
    if let Ok(monitors) = enumerate_monitors() {
        if let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary) {
            let dpi = primary.dpi.max(96);
            let client_width = scale_dip(client_width_dip, dpi);
            let client_height = scale_dip(client_height_dip, dpi);
            let (outer_width, outer_height) =
                match outer_size_for_client(WindowKind::Canvas, client_width, client_height, dpi) {
                    Ok(size) => size,
                    Err(error) => {
                        log::warn!("failed to measure window frame: {error}");
                        (client_width, client_height)
                    }
                };
            let work = primary.work_area;
            // Dock to the bottom-right of the work area, clear of the taskbar
            // (ADR-0026); clamp keeps an oversized window inside the work area.
            let x = (work.right - outer_width).max(work.left);
            let y = (work.bottom - outer_height).max(work.top);
            return RectI::from_xywh(x, y, outer_width, outer_height);
        }
    }
    RectI::from_xywh(
        160,
        160,
        scale_dip(client_width_dip, 96),
        scale_dip(client_height_dip, 96),
    )
}

fn main_window_bounds() -> RectI {
    canvas_window_bounds(MAIN_CLIENT_WIDTH_DIP, MAIN_CLIENT_HEIGHT_DIP)
}

fn history_panel_bounds() -> RectI {
    if let Ok(monitors) = enumerate_monitors() {
        if let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary) {
            return primary.bounds;
        }
    }
    RectI::from_xywh(0, 0, scale_dip(1280, 96), scale_dip(720, 96))
}

fn format_history_bytes(bytes: usize) -> String {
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

fn history_text_meta(text: &str) -> String {
    let chars = text.chars().count();
    let lines = if text.is_empty() {
        1
    } else {
        text.lines().count().max(1)
    };
    format!("{chars} 字 · {lines} 行")
}

fn history_text_summary(text: &str, max_chars: usize) -> String {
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

fn history_preview_text(text: &str) -> String {
    if text.chars().count() <= HISTORY_PREVIEW_TEXT_MAX_CHARS {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(HISTORY_PREVIEW_TEXT_MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

fn history_next_selection(index: usize, remaining: usize) -> Option<usize> {
    if remaining == 0 {
        None
    } else {
        Some(index.min(remaining - 1))
    }
}

fn history_preview_result_applies(
    visible: bool,
    selected: Option<&HistoryKey>,
    preview_key: Option<&HistoryKey>,
    key: &HistoryKey,
) -> bool {
    visible && selected == Some(key) && preview_key == Some(key)
}

fn history_thumbnail_result_applies(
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("test-tmp")
            });
        let path = root.join(format!(
            "dimple-save-test-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create save test directory");
        path
    }

    fn region(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
        WindowRegion {
            bounds: RectI::new(left, top, right, bottom),
            kind: WindowRegionKind::Candidate,
            window: 1,
        }
    }

    fn blocker(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
        WindowRegion {
            bounds: RectI::new(left, top, right, bottom),
            kind: WindowRegionKind::Blocker,
            window: 0,
        }
    }

    fn ignored(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
        WindowRegion {
            bounds: RectI::new(left, top, right, bottom),
            kind: WindowRegionKind::Ignored,
            window: 0,
        }
    }

    fn preview_rect_at(regions: &[WindowRegion], monitor: RectI, pointer: PointI) -> Option<RectI> {
        let window = window_region_at(regions, monitor, pointer)?;
        refined_preview_rect(&window, None, monitor, pointer)
    }

    #[test]
    fn hover_region_picks_the_topmost_window_under_the_pointer() {
        let monitor = RectI::new(0, 0, 100, 100);
        let regions = [region(10, 10, 80, 80), region(20, 20, 60, 60)];

        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(30, 30)),
            Some(RectI::new(10, 10, 80, 80))
        );
        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(70, 70)),
            Some(RectI::new(10, 10, 80, 80))
        );
        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(90, 90)),
            None
        );
    }

    #[test]
    fn hover_region_skips_ignored_surfaces_but_respects_blockers() {
        let monitor = RectI::new(0, 0, 100, 100);
        let ignored_overlay = ignored(0, 0, 100, 100);
        let candidate = region(10, 10, 50, 50);
        let blocker = blocker(0, 0, 100, 100);

        assert_eq!(
            preview_rect_at(&[ignored_overlay, candidate], monitor, PointI::new(20, 20)),
            Some(RectI::new(10, 10, 50, 50))
        );
        assert_eq!(
            preview_rect_at(&[blocker, candidate], monitor, PointI::new(20, 20)),
            None
        );
        assert_eq!(
            preview_rect_at(
                &[ignored_overlay, candidate, blocker],
                monitor,
                PointI::new(20, 20)
            ),
            Some(RectI::new(10, 10, 50, 50))
        );
    }

    #[test]
    fn hover_region_clips_to_the_monitor_and_converts_to_local_pixels() {
        let monitor = RectI::new(100, 200, 300, 400);
        let regions = [region(80, 180, 350, 450)];

        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(150, 250)),
            Some(RectI::new(0, 0, 200, 200))
        );
    }

    #[test]
    fn hover_region_handles_negative_monitor_origins_and_outside_points() {
        let monitor = RectI::new(-1920, 0, 0, 1080);
        let regions = [region(-1900, 100, -100, 500)];

        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(-1800, 200)),
            Some(RectI::new(20, 100, 1820, 500))
        );
        assert_eq!(
            preview_rect_at(&regions, monitor, PointI::new(10, 200)),
            None
        );
    }

    #[test]
    fn refined_preview_selects_the_smallest_subregion_under_the_pointer() {
        let monitor = RectI::new(0, 0, 1000, 800);
        let window = region(100, 100, 900, 700);
        let refinement = WindowRefinement::Ready(vec![
            RectI::new(100, 100, 400, 700),
            RectI::new(400, 100, 900, 500),
            RectI::new(420, 120, 600, 300),
        ]);

        // Sidebar region.
        assert_eq!(
            refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(200, 400)),
            Some(RectI::new(100, 100, 400, 700))
        );
        // Editor region outside the inner group.
        assert_eq!(
            refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(700, 400)),
            Some(RectI::new(400, 100, 900, 500))
        );
        // Nested group wins over the larger editor region.
        assert_eq!(
            refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(500, 200)),
            Some(RectI::new(420, 120, 600, 300))
        );
        // Gaps inside the window fall back to the whole window.
        assert_eq!(
            refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(700, 600)),
            Some(RectI::new(100, 100, 900, 700))
        );
    }

    #[test]
    fn refined_preview_falls_back_while_pending_unavailable_or_without_hit() {
        let monitor = RectI::new(0, 0, 1000, 800);
        let window = region(100, 100, 900, 700);
        let pointer = PointI::new(200, 200);

        assert_eq!(
            refined_preview_rect(&window, Some(&WindowRefinement::Pending), monitor, pointer),
            Some(RectI::new(100, 100, 900, 700))
        );
        assert_eq!(
            refined_preview_rect(
                &window,
                Some(&WindowRefinement::Unavailable),
                monitor,
                pointer
            ),
            Some(RectI::new(100, 100, 900, 700))
        );
        let empty = WindowRefinement::Ready(Vec::new());
        assert_eq!(
            refined_preview_rect(&window, Some(&empty), monitor, pointer),
            Some(RectI::new(100, 100, 900, 700))
        );
    }

    #[test]
    fn refined_preview_clips_subregions_to_the_monitor_and_window() {
        let monitor = RectI::new(100, 200, 300, 400);
        let window = region(80, 180, 350, 450);
        // A stale/oversized subregion is clipped to both the window and monitor.
        let refinement = WindowRefinement::Ready(vec![RectI::new(0, 0, 400, 500)]);

        assert_eq!(
            refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(150, 250)),
            Some(RectI::new(0, 0, 200, 200))
        );
        // A subregion outside the monitor never becomes a preview.
        let off_monitor = WindowRefinement::Ready(vec![RectI::new(250, 300, 340, 440)]);
        assert_eq!(
            refined_preview_rect(&window, Some(&off_monitor), monitor, PointI::new(150, 250)),
            Some(RectI::new(0, 0, 200, 200))
        );
    }

    #[test]
    fn drag_threshold_requires_movement_in_either_axis() {
        let threshold = PointI::new(4, 4);
        let anchor = PointI::new(10, 10);

        assert!(!drag_threshold_crossed(
            anchor,
            PointI::new(13, 13),
            threshold
        ));
        assert!(drag_threshold_crossed(
            anchor,
            PointI::new(14, 10),
            threshold
        ));
        assert!(drag_threshold_crossed(
            anchor,
            PointI::new(10, 14),
            threshold
        ));
        assert!(drag_threshold_crossed(
            anchor,
            PointI::new(5, 10),
            threshold
        ));
    }

    #[test]
    fn selection_hint_shows_dimensions_and_save_action() {
        assert_eq!(selection_hint(None), DEFAULT_OVERLAY_HINT);
        assert_eq!(
            selection_hint(Some(RectI::new(10, 20, 110, 70))),
            "100×50 · 拖动调整选区，工具栏选择工具标注 · Enter/Ctrl+C 复制 · Ctrl+S 保存 · Esc 取消"
        );
    }

    #[test]
    fn selection_handles_are_hit_by_the_nearest_center() {
        let selection = RectI::new(10, 10, 50, 40);

        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(49, 39), 6),
            Some(SelectionHandle::BottomRight)
        );
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(52, 42), 6),
            Some(SelectionHandle::BottomRight)
        );
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(29, 8), 6),
            Some(SelectionHandle::Top)
        );
        // A corner point near both the corner and the top edge picks the
        // nearer center (and corners win ties).
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(13, 10), 6),
            Some(SelectionHandle::TopLeft)
        );
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(30, 25), 6),
            None
        );
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(49, 39), 2),
            Some(SelectionHandle::BottomRight)
        );
        assert_eq!(
            hit_test_selection_handle(selection, PointI::new(45, 35), 2),
            None
        );

        // Degenerate selections resolve overlapping centers to a corner.
        let tiny = RectI::new(0, 0, 2, 2);
        assert_eq!(
            hit_test_selection_handle(tiny, PointI::new(0, 0), 8),
            Some(SelectionHandle::TopLeft)
        );
    }

    #[test]
    fn adjust_selection_rect_moves_within_the_canvas() {
        let canvas = RectI::new(0, 0, 100, 80);
        let start = RectI::new(10, 10, 50, 40);

        assert_eq!(
            adjust_selection_rect(start, AdjustKind::Move, PointI::new(5, -3), canvas),
            RectI::new(15, 7, 55, 37)
        );
        assert_eq!(
            adjust_selection_rect(start, AdjustKind::Move, PointI::new(-100, -100), canvas),
            RectI::new(0, 0, 40, 30)
        );
        assert_eq!(
            adjust_selection_rect(start, AdjustKind::Move, PointI::new(100, 100), canvas),
            RectI::new(60, 50, 100, 80)
        );
    }

    #[test]
    fn selection_resize_endpoint_locks_corners_and_follows_dragged_edges() {
        // Half-open selection [20, 120) x [40, 100): the last included pixel
        // is (119, 99).
        let selection = RectI::new(20, 40, 120, 100);

        // Corner handles ignore the grab offset inside the handle.
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::TopLeft, PointI::new(26, 46)),
            PointI::new(20, 40)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::TopRight, PointI::new(113, 44)),
            PointI::new(119, 40)
        );
        assert_eq!(
            selection_resize_endpoint(
                selection,
                SelectionHandle::BottomRight,
                PointI::new(113, 95)
            ),
            PointI::new(119, 99)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::BottomLeft, PointI::new(24, 95)),
            PointI::new(20, 99)
        );

        // Edge handles slide along the dragged axis and clamp to the range.
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Top, PointI::new(77, 44)),
            PointI::new(77, 40)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Top, PointI::new(150, 44)),
            PointI::new(119, 40)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Bottom, PointI::new(77, 96)),
            PointI::new(77, 99)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Left, PointI::new(24, 70)),
            PointI::new(20, 70)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Left, PointI::new(24, 120)),
            PointI::new(20, 99)
        );
        assert_eq!(
            selection_resize_endpoint(selection, SelectionHandle::Right, PointI::new(113, 70)),
            PointI::new(119, 70)
        );

        assert_eq!(
            selection_resize_endpoint(
                RectI::new(0, 0, 0, 0),
                SelectionHandle::BottomRight,
                PointI::new(5, 6)
            ),
            PointI::new(5, 6)
        );
    }

    #[test]
    fn pointer_assist_locks_onto_the_resize_endpoint_only_on_its_monitor() {
        let selection = RectI::new(100, 200, 300, 260);
        let cursor = PointI::new(106, 206);

        // Selecting: follows the raw cursor on its own monitor.
        assert_eq!(
            pointer_assist_position(Phase::Selecting, Some(1), Some(cursor), None, None, 1),
            Some(cursor)
        );
        assert_eq!(
            pointer_assist_position(Phase::Selecting, Some(1), Some(cursor), None, None, 0),
            None
        );

        // Editing with a resize gesture: locks onto the handle's endpoint
        // even though the cursor sits inside the handle.
        assert_eq!(
            pointer_assist_position(
                Phase::Editing,
                Some(0),
                Some(cursor),
                Some(SelectionHandle::TopLeft),
                Some(selection),
                0
            ),
            Some(PointI::new(100, 200))
        );
        assert_eq!(
            pointer_assist_position(
                Phase::Editing,
                Some(0),
                Some(cursor),
                Some(SelectionHandle::BottomRight),
                Some(selection),
                0
            ),
            Some(PointI::new(299, 259))
        );

        // Editing without resizing the selection (move gesture / no gesture)
        // hides the magnifier.
        assert_eq!(
            pointer_assist_position(
                Phase::Editing,
                Some(0),
                Some(cursor),
                None,
                Some(selection),
                0
            ),
            None
        );

        // Other phases never show it.
        assert_eq!(
            pointer_assist_position(
                Phase::Copying,
                Some(0),
                Some(cursor),
                Some(SelectionHandle::TopLeft),
                Some(selection),
                0
            ),
            None
        );
    }

    #[test]
    fn adjust_selection_rect_resizes_each_edge_with_a_minimum_size() {
        let canvas = RectI::new(0, 0, 100, 80);
        let start = RectI::new(20, 20, 60, 50);

        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::TopLeft),
                PointI::new(10, 5),
                canvas
            ),
            RectI::new(30, 25, 60, 50)
        );
        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::BottomRight),
                PointI::new(100, 100),
                canvas
            ),
            RectI::new(20, 20, 100, 80)
        );
        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::Left),
                PointI::new(-100, 0),
                canvas
            ),
            RectI::new(0, 20, 60, 50)
        );
        // Dragging past the opposite edge clamps to 1×1 instead of inverting.
        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::Right),
                PointI::new(-1000, 0),
                canvas
            ),
            RectI::new(20, 20, 21, 50)
        );
        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::Top),
                PointI::new(0, -1000),
                canvas
            ),
            RectI::new(20, 0, 60, 50)
        );
        // The gesture is recomputed from the snapshot, so it recovers after
        // overshooting.
        assert_eq!(
            adjust_selection_rect(
                start,
                AdjustKind::Resize(SelectionHandle::Right),
                PointI::new(5, 0),
                canvas
            ),
            RectI::new(20, 20, 65, 50)
        );
    }

    #[test]
    fn tool_toggle_returns_to_adjust_mode() {
        assert_eq!(
            next_annotation_tool(None, AnnotationTool::Rectangle),
            Some(AnnotationTool::Rectangle)
        );
        assert_eq!(
            next_annotation_tool(Some(AnnotationTool::Rectangle), AnnotationTool::Rectangle),
            None
        );
        assert_eq!(
            next_annotation_tool(Some(AnnotationTool::Rectangle), AnnotationTool::Ellipse),
            Some(AnnotationTool::Ellipse)
        );
    }

    #[test]
    fn save_destination_requires_a_png_extension() {
        let dir = PathBuf::from(r"C:\screenshots");

        assert_eq!(
            normalize_png_destination(dir.join("shot.png")).expect("png path"),
            dir.join("shot.png")
        );
        assert_eq!(
            normalize_png_destination(dir.join("shot.PNG")).expect("uppercase png path"),
            dir.join("shot.PNG")
        );
        assert_eq!(
            normalize_png_destination(dir.join("shot")).expect("extensionless path"),
            dir.join("shot.png")
        );
        assert!(normalize_png_destination(dir.join("shot.jpg")).is_err());
        assert!(normalize_png_destination(PathBuf::from(r"C:\")).is_err());
    }

    #[test]
    fn save_worker_writes_a_png_temporary_file() {
        let dir = test_dir("worker-success");
        let destination = dir.join("shot.png");
        let image = Bitmap::from_bgra8(2, 2, vec![255; 16]).expect("test image");

        let temporary = save_image_to_temp(&image, &destination).expect("write temporary png");
        assert_eq!(temporary, temp_save_path(&destination));
        let bytes = fs::read(&temporary).expect("read temporary png");
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(!destination.exists());
        fs::remove_dir_all(dir).expect("remove save test directory");
    }

    #[test]
    fn toolbar_layout_lists_all_actions_and_tracks_history_enablement() {
        let (buttons, width, height) = toolbar_buttons(false, false, false, 96);
        assert_eq!(buttons.len(), 18);
        assert_eq!(width, 742);
        assert_eq!(height, 44);
        assert_eq!(
            buttons.first().map(|button| button.command),
            Some(ToolbarCommand::Selection)
        );
        assert_eq!(
            buttons.last().map(|button| button.command),
            Some(ToolbarCommand::Cancel)
        );
        assert!(
            buttons
                .iter()
                .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Text))
        );
        assert!(
            buttons
                .iter()
                .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Highlighter))
        );
        assert!(
            buttons
                .iter()
                .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Mosaic))
        );
        assert!(buttons.iter().any(
            |button| button.command == ToolbarCommand::ToggleStylePanel(StylePanelKind::Color)
        ));
        assert!(buttons.iter().any(|button| {
            button.command == ToolbarCommand::ToggleStylePanel(StylePanelKind::StrokeWidth)
        }));
        let delete = buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Delete)
            .expect("delete button");
        assert_eq!(delete.label, "删除");
        assert!(!delete.enabled);
        assert!(!delete.starts_group);
        let copy = buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Copy)
            .expect("copy button");
        assert!(copy.primary);
        assert!(copy.show_label);
        assert_eq!(copy.label, "复制");
        assert_eq!(
            buttons.iter().filter(|button| button.starts_group).count(),
            4
        );
        assert_eq!(buttons[0].bounds, RectI::new(6, 6, 38, 38));
        assert_eq!(buttons[8].bounds, RectI::new(286, 6, 318, 38));
        assert_eq!(buttons[13].bounds, RectI::new(480, 6, 512, 38));
        assert_eq!(buttons[14].bounds, RectI::new(522, 6, 594, 38));
        assert_eq!(buttons[15].bounds, RectI::new(596, 6, 668, 38));
        assert_eq!(buttons[16].bounds, RectI::new(670, 6, 702, 38));
        assert_eq!(buttons[17].bounds, RectI::new(704, 6, 736, 38));
        let pin = buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Pin)
            .expect("pin button");
        assert!(pin.primary);
        assert!(pin.show_label);
        assert_eq!(pin.label, "贴图");

        let undo = buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Undo)
            .expect("undo button");
        let redo = buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Redo)
            .expect("redo button");
        assert!(!undo.enabled);
        assert!(!redo.enabled);

        let (buttons, width, height) = toolbar_buttons(true, true, true, 192);
        assert_eq!(width, 1484);
        assert_eq!(height, 88);
        assert!(
            buttons
                .iter()
                .find(|button| button.command == ToolbarCommand::Undo)
                .is_some_and(|button| button.enabled)
        );
        assert!(
            buttons
                .iter()
                .find(|button| button.command == ToolbarCommand::Redo)
                .is_some_and(|button| button.enabled)
        );
        assert!(
            buttons
                .iter()
                .find(|button| button.command == ToolbarCommand::Delete)
                .is_some_and(|button| button.enabled)
        );
        assert!(buttons.iter().all(|button| !button.bounds.is_empty()));
    }

    #[test]
    fn style_panel_layout_lists_presets_picker_and_stroke_options() {
        let color_panel = build_panel_layout(StylePanelKind::Color, 96);
        assert_eq!(color_panel.title, "颜色");
        assert_eq!(color_panel.width, 300);
        assert_eq!(color_panel.height, 214);
        assert_eq!(color_panel.items.len(), 5);
        assert!(color_panel.slider.is_none());
        assert_eq!(color_panel.items.len(), ANNOTATION_PRESET_COLORS.len());
        for (index, item) in color_panel.items.iter().enumerate() {
            let color = ANNOTATION_PRESET_COLORS[index];
            assert_eq!(item.command, ToolbarCommand::SelectColor(color));
            assert_eq!(item.entry, ToolbarPanelEntryLayout::Swatch(color));
            let left = 10 + index as i32 * 32;
            assert_eq!(item.bounds, RectI::new(left, 28, left + 26, 54));
        }
        let picker = color_panel.color_picker.expect("color picker");
        assert_eq!(picker.area, RectI::new(10, 64, 290, 184));
        assert_eq!(picker.hue, RectI::new(10, 192, 290, 206));
        assert_eq!(picker.hue_hit, RectI::new(10, 185, 290, 213));

        let stroke_panel = build_panel_layout(StylePanelKind::StrokeWidth, 96);
        assert_eq!(stroke_panel.title, "线条粗细");
        assert_eq!(stroke_panel.width, 300);
        assert_eq!(stroke_panel.height, 104);
        assert!(stroke_panel.color_picker.is_none());
        assert_eq!(
            stroke_panel.items.len(),
            ANNOTATION_STROKE_WIDTH_PRESETS_DIP.len()
        );
        for (index, item) in stroke_panel.items.iter().enumerate() {
            let width_dip = ANNOTATION_STROKE_WIDTH_PRESETS_DIP[index];
            assert_eq!(item.command, ToolbarCommand::SelectStrokeWidth(width_dip));
            assert_eq!(item.entry, ToolbarPanelEntryLayout::Stroke(width_dip));
            let left = 10 + index as i32 * 72;
            assert_eq!(item.bounds, RectI::new(left, 28, left + 64, 56));
        }
        let slider = stroke_panel.slider.expect("stroke slider");
        assert_eq!(slider.track, RectI::new(19, 68, 281, 96));
        assert_eq!(slider.min_dip, 1);
        assert_eq!(slider.max_dip, 24);
    }

    #[test]
    fn hsv_conversion_and_picker_mapping_stay_clamped() {
        let (hue, saturation, value) = argb_to_hsv(DEFAULT_ANNOTATION_COLOR);
        assert!((hue - 3.188).abs() < 0.01, "hue = {hue}");
        assert!((saturation - 207.0 / 255.0).abs() < 0.001);
        assert!((value - 1.0).abs() < 0.001);
        assert_eq!(
            hsv_to_argb(hue, saturation, value),
            DEFAULT_ANNOTATION_COLOR
        );
        assert_eq!(argb_to_hsv(0xFFFF0000), (0.0, 1.0, 1.0));
        assert_eq!(argb_to_hsv(0xFF00FF00), (120.0, 1.0, 1.0));
        assert_eq!(argb_to_hsv(0xFF0000FF), (240.0, 1.0, 1.0));
        let (gray_hue, gray_saturation, gray_value) = argb_to_hsv(0xFF808080);
        assert_eq!(gray_hue, 0.0);
        assert_eq!(gray_saturation, 0.0);
        assert!((gray_value - 128.0 / 255.0).abs() < 0.001);
        assert_eq!(argb_to_hsv(0xFF000000), (0.0, 0.0, 0.0));

        let panel = build_panel_layout(StylePanelKind::Color, 96);
        let picker = panel.color_picker.expect("color picker");
        assert_eq!(
            color_picker_sv(picker.area, PointI::new(picker.area.left, picker.area.top)),
            (0.0, 1.0)
        );
        assert_eq!(
            color_picker_sv(
                picker.area,
                PointI::new(picker.area.right, picker.area.bottom)
            ),
            (1.0, 0.0)
        );
        assert_eq!(
            color_picker_sv(
                picker.area,
                PointI::new(picker.area.left - 50, picker.area.top - 50)
            ),
            (0.0, 1.0)
        );
        assert_eq!(
            color_picker_sv(
                picker.area,
                PointI::new(picker.area.right + 50, picker.area.bottom + 50)
            ),
            (1.0, 0.0)
        );
        let center = PointI::new(
            picker.area.left + picker.area.width() / 2,
            picker.area.top + picker.area.height() / 2,
        );
        let (mid_saturation, mid_value) = color_picker_sv(picker.area, center);
        assert!((mid_saturation - 0.5).abs() < 0.001);
        assert!((mid_value - 0.5).abs() < 0.001);

        assert_eq!(
            color_picker_hue(picker.hue, PointI::new(picker.hue.left, 0)),
            0.0
        );
        assert_eq!(
            color_picker_hue(picker.hue, PointI::new(picker.hue.right, 0)),
            360.0
        );
        let hue_mid = picker.hue.left + picker.hue.width() / 2;
        assert!((color_picker_hue(picker.hue, PointI::new(hue_mid, 0)) - 180.0).abs() < 0.001);
        assert_eq!(
            color_picker_hue(picker.hue, PointI::new(picker.hue.left - 50, 0)),
            0.0
        );
        assert_eq!(
            color_picker_hue(picker.hue, PointI::new(picker.hue.right + 50, 0)),
            360.0
        );
    }

    #[test]
    fn stroke_slider_maps_pointer_x_to_a_clamped_width() {
        let panel = build_panel_layout(StylePanelKind::StrokeWidth, 96);
        let slider = panel.slider.expect("stroke slider");
        let y = slider.track.top + 2;
        assert_eq!(
            stroke_slider_width(&slider, PointI::new(slider.track.left, y)),
            1
        );
        assert_eq!(
            stroke_slider_width(&slider, PointI::new(slider.track.right, y)),
            24
        );
        assert_eq!(
            stroke_slider_width(&slider, PointI::new(slider.track.left - 40, y)),
            1
        );
        assert_eq!(
            stroke_slider_width(&slider, PointI::new(slider.track.right + 40, y)),
            24
        );
        let midpoint = slider.track.left + (slider.track.right - slider.track.left) / 2;
        let mid_width = stroke_slider_width(&slider, PointI::new(midpoint, y));
        assert!((12..=13).contains(&mid_width), "mid width = {mid_width}");
        assert_eq!(stroke_slider_fraction(&slider, 1), 0.0);
        assert_eq!(stroke_slider_fraction(&slider, 24), 1.0);
        assert!((stroke_slider_fraction(&slider, 12) - 11.0 / 23.0).abs() < 0.001);
    }

    #[test]
    fn toolbar_layout_expands_style_panels_within_the_work_area() {
        let work = RectI::new(0, 0, 1000, 800);
        let selection = RectI::new(100, 100, 300, 200);

        let without_panel = build_toolbar_layout(false, false, false, None, selection, work, 96);
        assert!(without_panel.panel.is_none());
        assert_eq!(without_panel.width, 742);
        assert_eq!(without_panel.height, 44);
        assert_eq!(without_panel.bounds, RectI::new(100, 208, 842, 252));
        assert_eq!(without_panel.row_bounds, RectI::new(0, 0, 742, 44));
        assert_eq!(without_panel.buttons[0].bounds, RectI::new(6, 6, 38, 38));

        let with_panel = build_toolbar_layout(
            false,
            false,
            false,
            Some(StylePanelKind::Color),
            selection,
            work,
            96,
        );
        let panel = with_panel.panel.as_ref().expect("color panel");
        assert_eq!(with_panel.width, 742);
        assert_eq!(with_panel.height, 264);
        assert_eq!(with_panel.bounds, RectI::new(100, 208, 842, 472));
        assert_eq!(with_panel.row_bounds, RectI::new(0, 0, 742, 44));
        assert_eq!(panel.kind, StylePanelKind::Color);
        assert_eq!(panel.title, "颜色");
        assert_eq!(panel.bounds, RectI::new(195, 50, 495, 264));
        assert_eq!(panel.items[0].bounds, RectI::new(205, 78, 231, 104));
        let picker = panel.color_picker.as_ref().expect("color picker");
        assert_eq!(picker.area, RectI::new(205, 114, 485, 234));
        assert_eq!(picker.hue, RectI::new(205, 242, 485, 256));
        assert_eq!(picker.hue_hit, RectI::new(205, 235, 485, 263));
        assert_eq!(with_panel.buttons[0].bounds, RectI::new(6, 6, 38, 38));

        let low_selection = RectI::new(100, 740, 300, 790);
        let above = build_toolbar_layout(
            false,
            false,
            false,
            Some(StylePanelKind::StrokeWidth),
            low_selection,
            work,
            96,
        );
        let panel = above.panel.as_ref().expect("stroke panel");
        assert_eq!(above.height, 154);
        assert_eq!(above.bounds, RectI::new(100, 578, 842, 732));
        assert_eq!(above.row_bounds, RectI::new(0, 110, 742, 154));
        assert_eq!(above.buttons[0].bounds, RectI::new(6, 116, 38, 148));
        assert_eq!(panel.bounds, RectI::new(233, 0, 533, 104));
        assert_eq!(
            panel.slider.as_ref().expect("slider").track,
            RectI::new(252, 68, 514, 96)
        );
    }

    #[test]
    fn toolbar_hit_testing_respects_enablement_and_panel_bounds() {
        let (buttons, _, _) = toolbar_buttons(false, false, false, 96);
        assert_eq!(
            hit_test_toolbar_controls(&buttons, None, PointI::new(6, 6)),
            Some(ToolbarHit::Main(0))
        );
        // A point past the last button hits nothing, and a disabled button is
        // never actionable (layout-independent checks).
        let past_end = buttons
            .last()
            .map(|button| button.bounds.right + 5)
            .unwrap_or(0);
        assert_eq!(
            hit_test_toolbar_controls(&buttons, None, PointI::new(past_end, 10)),
            None
        );
        let disabled = buttons
            .iter()
            .position(|button| !button.enabled)
            .expect("a disabled button");
        let bounds = buttons[disabled].bounds;
        assert_eq!(
            hit_test_toolbar_controls(&buttons, None, PointI::new(bounds.left + 2, bounds.top + 2)),
            None
        );

        let work = RectI::new(0, 0, 1000, 800);
        let selection = RectI::new(100, 100, 300, 200);
        let layout = build_toolbar_layout(
            false,
            false,
            false,
            Some(StylePanelKind::Color),
            selection,
            work,
            96,
        );
        let panel = layout.panel.as_ref().expect("panel");
        let item_point = PointI::new(
            panel.items[2].bounds.left + 1,
            panel.items[2].bounds.top + 1,
        );
        assert_eq!(
            hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), item_point),
            Some(ToolbarHit::Panel(2))
        );
        let picker = panel.color_picker.as_ref().expect("color picker");
        assert_eq!(
            hit_test_toolbar_controls(
                &layout.buttons,
                layout.panel.as_ref(),
                PointI::new(picker.area.left + 5, picker.area.top + 5)
            ),
            Some(ToolbarHit::ColorArea)
        );
        assert_eq!(
            hit_test_toolbar_controls(
                &layout.buttons,
                layout.panel.as_ref(),
                PointI::new(picker.hue.left + 5, picker.hue.top + 2)
            ),
            Some(ToolbarHit::HueBar)
        );
        assert_eq!(
            hit_test_toolbar_controls(
                &layout.buttons,
                layout.panel.as_ref(),
                PointI::new(picker.hue.left + 5, picker.hue.top - 3)
            ),
            Some(ToolbarHit::HueBar)
        );
        assert_eq!(
            hit_test_toolbar_controls(
                &layout.buttons,
                layout.panel.as_ref(),
                PointI::new(panel.bounds.left + 1, panel.bounds.top + 1)
            ),
            None
        );
        assert_eq!(
            hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), PointI::new(7, 7)),
            Some(ToolbarHit::Main(0))
        );
        assert_eq!(
            hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), PointI::new(300, 47)),
            None
        );

        let stroke = build_toolbar_layout(
            false,
            false,
            false,
            Some(StylePanelKind::StrokeWidth),
            selection,
            work,
            96,
        );
        let stroke_panel = stroke.panel.as_ref().expect("stroke panel");
        let option_point = PointI::new(
            stroke_panel.items[0].bounds.left + 2,
            stroke_panel.items[0].bounds.top + 2,
        );
        assert_eq!(
            hit_test_toolbar_controls(&stroke.buttons, stroke.panel.as_ref(), option_point),
            Some(ToolbarHit::Panel(0))
        );
        let track = stroke_panel.slider.as_ref().expect("slider").track;
        assert_eq!(
            hit_test_toolbar_controls(
                &stroke.buttons,
                stroke.panel.as_ref(),
                PointI::new(track.left + 10, track.top + 2)
            ),
            Some(ToolbarHit::Slider)
        );
        assert_eq!(
            hit_test_toolbar_controls(
                &stroke.buttons,
                stroke.panel.as_ref(),
                PointI::new(track.left - 2, track.top + 2)
            ),
            Some(ToolbarHit::Slider)
        );
        assert_eq!(
            hit_test_toolbar_controls(
                &stroke.buttons,
                stroke.panel.as_ref(),
                PointI::new(stroke_panel.bounds.left + 1, stroke_panel.bounds.top + 1)
            ),
            None
        );
    }

    #[test]
    fn toolbar_prefers_below_then_above_and_stays_in_the_work_area() {
        let work = RectI::new(0, 0, 1000, 800);
        let selection = RectI::new(100, 100, 300, 200);
        assert_eq!(
            toolbar_position(selection, work, 200, 40, 96),
            RectI::new(100, 208, 300, 248)
        );

        let low_selection = RectI::new(100, 740, 300, 790);
        assert_eq!(
            toolbar_position(low_selection, work, 200, 40, 96),
            RectI::new(100, 692, 300, 732)
        );

        let full_selection = RectI::new(0, 0, 1000, 800);
        assert_eq!(
            toolbar_position(full_selection, work, 200, 40, 96),
            RectI::new(8, 752, 208, 792)
        );
    }

    #[test]
    fn annotation_style_scales_stroke_and_drafts_clamp_to_the_selection() {
        let red = DEFAULT_ANNOTATION_COLOR;
        assert_eq!(
            annotation_style(AnnotationTool::Rectangle, red, 3, 96).stroke_width,
            3
        );
        assert_eq!(
            annotation_style(AnnotationTool::Rectangle, red, 3, 192).stroke_width,
            6
        );
        let highlight = annotation_style(AnnotationTool::Highlighter, red, 3, 96);
        assert_eq!(highlight.stroke_width, 12);
        assert_eq!(highlight.color, 0x66FF3B30);
        assert_eq!(mosaic_block_size(96), 12);
        assert_eq!(mosaic_block_size(192), 24);

        let selection = RectI::new(0, 0, 50, 40);
        assert_eq!(
            clamp_point(PointI::new(-5, 100), selection),
            PointI::new(0, 39)
        );

        let mut draft = Annotation::rectangle(
            RectI::new(0, 0, 0, 0),
            annotation_style(AnnotationTool::Rectangle, red, 3, 96),
        );
        update_draft_shape(
            &mut draft,
            PointI::new(5, 5),
            PointI::new(60, 60),
            selection,
            None,
            false,
            &mut None,
        );
        assert_eq!(
            draft.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(5, 5, 50, 40)
            }
        );

        let source = Bitmap::from_bgra8(4, 4, vec![255; 64]).expect("mosaic source");
        let mut mosaic = Annotation::mosaic(RectI::new(0, 0, 2, 2), 2, vec![0xFF000000]);
        update_draft_shape(
            &mut mosaic,
            PointI::new(1, 1),
            PointI::new(3, 3),
            selection,
            Some(&source),
            false,
            &mut None,
        );
        assert_eq!(
            mosaic.shape,
            AnnotationShape::Mosaic {
                bounds: RectI::new(1, 1, 4, 4),
                block_size: 2,
                blocks: vec![0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF],
            }
        );
    }

    #[test]
    fn shift_constrains_selection_drag_to_a_square() {
        let canvas = RectI::new(0, 0, 100, 80);

        let square = selection_endpoint(PointI::new(10, 10), PointI::new(40, 25), canvas, true);
        assert_eq!(square, PointI::new(40, 40));
        assert_eq!(
            RectI::from_inclusive_points(PointI::new(10, 10), square, canvas),
            Some(RectI::new(10, 10, 41, 41))
        );

        let clamped = selection_endpoint(PointI::new(70, 10), PointI::new(90, 60), canvas, true);
        assert_eq!(clamped, PointI::new(99, 39));
        assert_eq!(
            RectI::from_inclusive_points(PointI::new(70, 10), clamped, canvas),
            Some(RectI::new(70, 10, 100, 40))
        );

        let free = selection_endpoint(PointI::new(10, 10), PointI::new(40, 25), canvas, false);
        assert_eq!(free, PointI::new(40, 25));
    }

    #[test]
    fn shift_constrains_rectangles_and_ellipses_to_squares() {
        let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
        let bounds = RectI::new(0, 0, 100, 80);

        let mut rectangle = Annotation::rectangle(RectI::new(10, 10, 10, 10), style);
        update_draft_shape(
            &mut rectangle,
            PointI::new(10, 10),
            PointI::new(40, 25),
            bounds,
            None,
            true,
            &mut None,
        );
        assert_eq!(
            rectangle.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(10, 10, 41, 41)
            }
        );

        let mut ellipse = Annotation::ellipse(RectI::new(10, 10, 10, 10), style);
        update_draft_shape(
            &mut ellipse,
            PointI::new(80, 60),
            PointI::new(30, 45),
            bounds,
            None,
            true,
            &mut None,
        );
        assert_eq!(
            ellipse.shape,
            AnnotationShape::Ellipse {
                bounds: RectI::new(30, 10, 81, 61)
            }
        );

        let mut clamped = Annotation::rectangle(RectI::new(5, 5, 5, 5), style);
        update_draft_shape(
            &mut clamped,
            PointI::new(5, 5),
            PointI::new(45, 35),
            RectI::new(0, 0, 50, 40),
            None,
            true,
            &mut None,
        );
        assert_eq!(
            clamped.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(5, 5, 40, 40)
            }
        );
    }

    #[test]
    fn shift_locks_the_current_line_angle_instead_of_snapping() {
        let style = annotation_style(AnnotationTool::Line, DEFAULT_ANNOTATION_COLOR, 3, 96);
        let bounds = RectI::new(0, 0, 200, 200);
        let anchor = PointI::new(50, 40);

        let mut lock = None;
        let mut line = Annotation::line(anchor, anchor, style);
        update_draft_shape(
            &mut line,
            anchor,
            PointI::new(62, 56),
            bounds,
            None,
            false,
            &mut lock,
        );
        assert_eq!(
            line.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(62, 56)
            }
        );
        assert!(lock.is_none());

        update_draft_shape(
            &mut line,
            anchor,
            PointI::new(90, 80),
            bounds,
            None,
            true,
            &mut lock,
        );
        assert_eq!(
            line.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(84, 85)
            }
        );

        update_draft_shape(
            &mut line,
            anchor,
            PointI::new(60, 90),
            bounds,
            None,
            true,
            &mut lock,
        );
        assert_eq!(
            line.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(78, 77)
            }
        );

        update_draft_shape(
            &mut line,
            anchor,
            PointI::new(70, 50),
            bounds,
            None,
            false,
            &mut lock,
        );
        assert!(lock.is_none());
        assert_eq!(
            line.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(70, 50)
            }
        );

        let mut arrow = Annotation::arrow(anchor, anchor, style);
        let mut arrow_lock = None;
        update_draft_shape(
            &mut arrow,
            anchor,
            PointI::new(62, 56),
            bounds,
            None,
            false,
            &mut arrow_lock,
        );
        update_draft_shape(
            &mut arrow,
            anchor,
            PointI::new(90, 80),
            bounds,
            None,
            true,
            &mut arrow_lock,
        );
        assert_eq!(
            arrow.shape,
            AnnotationShape::Arrow {
                start: anchor,
                end: PointI::new(84, 85)
            }
        );

        let clamp_bounds = RectI::new(0, 0, 100, 80);
        let mut clamped = Annotation::arrow(anchor, anchor, style);
        let mut clamped_lock = None;
        update_draft_shape(
            &mut clamped,
            anchor,
            PointI::new(62, 56),
            clamp_bounds,
            None,
            false,
            &mut clamped_lock,
        );
        update_draft_shape(
            &mut clamped,
            anchor,
            PointI::new(99, 79),
            clamp_bounds,
            None,
            true,
            &mut clamped_lock,
        );
        assert_eq!(
            clamped.shape,
            AnnotationShape::Arrow {
                start: anchor,
                end: PointI::new(79, 79)
            }
        );

        let mut fresh = Annotation::line(anchor, anchor, style);
        let mut fresh_lock = None;
        update_draft_shape(
            &mut fresh,
            anchor,
            PointI::new(80, 80),
            bounds,
            None,
            true,
            &mut fresh_lock,
        );
        assert_eq!(
            fresh.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(80, 80)
            }
        );
        update_draft_shape(
            &mut fresh,
            anchor,
            PointI::new(50, 79),
            bounds,
            None,
            true,
            &mut fresh_lock,
        );
        assert_eq!(
            fresh.shape,
            AnnotationShape::Line {
                start: anchor,
                end: PointI::new(69, 65)
            }
        );
    }

    #[test]
    fn shift_turns_pen_and_highlighter_strokes_into_straight_lines() {
        let style = annotation_style(AnnotationTool::Pen, DEFAULT_ANNOTATION_COLOR, 3, 96);
        let bounds = RectI::new(0, 0, 100, 80);
        let anchor = PointI::new(10, 10);

        let mut pen = Annotation::pen(vec![anchor], style);
        let mut lock = None;
        update_draft_shape(
            &mut pen,
            anchor,
            PointI::new(20, 15),
            bounds,
            None,
            false,
            &mut lock,
        );
        update_draft_shape(
            &mut pen,
            anchor,
            PointI::new(30, 18),
            bounds,
            None,
            false,
            &mut lock,
        );
        assert_eq!(
            pen.shape,
            AnnotationShape::Pen {
                points: vec![anchor, PointI::new(20, 15), PointI::new(30, 18)]
            }
        );

        update_draft_shape(
            &mut pen,
            anchor,
            PointI::new(60, 40),
            bounds,
            None,
            true,
            &mut lock,
        );
        assert_eq!(
            pen.shape,
            AnnotationShape::Pen {
                points: vec![anchor, PointI::new(60, 40)]
            }
        );

        update_draft_shape(
            &mut pen,
            anchor,
            PointI::new(70, 45),
            bounds,
            None,
            true,
            &mut lock,
        );
        assert_eq!(
            pen.shape,
            AnnotationShape::Pen {
                points: vec![anchor, PointI::new(70, 45)]
            }
        );

        let mut highlight = Annotation::highlight(vec![anchor, PointI::new(15, 12)], style);
        update_draft_shape(
            &mut highlight,
            anchor,
            PointI::new(50, 30),
            bounds,
            None,
            true,
            &mut lock,
        );
        assert_eq!(
            highlight.shape,
            AnnotationShape::Highlight {
                points: vec![anchor, PointI::new(50, 30)]
            }
        );
    }

    #[test]
    fn save_worker_failure_leaves_no_temporary_file() {
        let dir = test_dir("worker-failure");
        let destination = dir.join("missing").join("shot.png");
        let image = Bitmap::from_bgra8(1, 1, vec![255; 4]).expect("test image");

        let failure = save_image_to_temp(&image, &destination).expect_err("write should fail");
        assert_eq!(failure.summary, "目标文件夹不存在");
        assert!(!temp_save_path(&destination).exists());
        fs::remove_dir_all(dir).expect("remove save test directory");
    }

    #[test]
    fn annotation_handles_and_hit_testing_follow_z_order_and_line_endpoints() {
        let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
        let rect = Annotation::rectangle(RectI::new(10, 10, 30, 30), style);
        let handles = annotation_handle_rects(&rect, 8);
        assert_eq!(handles.len(), 8);
        assert_eq!(handles[0], point_handle_rect(PointI::new(10, 10), 8));
        assert_eq!(
            hit_test_annotation_handle(&rect, PointI::new(10, 10), 8),
            Some(AnnotationHandle::Box(SelectionHandle::TopLeft))
        );
        assert_eq!(
            hit_test_annotation_handle(&rect, PointI::new(30, 30), 8),
            Some(AnnotationHandle::Box(SelectionHandle::BottomRight))
        );
        assert_eq!(
            hit_test_annotation_handle(&rect, PointI::new(20, 20), 8),
            None
        );

        let line = Annotation::line(PointI::new(1, 2), PointI::new(20, 30), style);
        assert_eq!(
            annotation_handle_rects(&line, 8),
            vec![
                point_handle_rect(PointI::new(1, 2), 8),
                point_handle_rect(PointI::new(20, 30), 8)
            ]
        );
        assert_eq!(
            hit_test_annotation_handle(&line, PointI::new(2, 1), 8),
            Some(AnnotationHandle::LineStart)
        );
        assert_eq!(
            hit_test_annotation_handle(&line, PointI::new(21, 29), 8),
            Some(AnnotationHandle::LineEnd)
        );
        assert_eq!(
            hit_test_annotation_handle(&line, PointI::new(10, 16), 8),
            None
        );

        assert_eq!(
            annotation_tool_for_shape(&line.shape),
            Some(AnnotationTool::Line)
        );
        assert_eq!(
            annotation_tool_for_shape(&rect.shape),
            Some(AnnotationTool::Rectangle)
        );

        let lower = Annotation::rectangle(RectI::new(0, 0, 8, 8), style);
        let upper = Annotation::rectangle(RectI::new(10, 10, 30, 45), style);
        let overlay_line = Annotation::line(PointI::new(15, 15), PointI::new(35, 15), style);
        let annotations = vec![lower, upper, overlay_line];
        assert_eq!(
            hit_test_annotation(&annotations, PointI::new(4, 4), 96),
            Some(0)
        );
        // Hollow rectangle interiors do not block shapes above or below them.
        assert_eq!(
            hit_test_annotation(&annotations, PointI::new(20, 35), 96),
            None
        );
        assert_eq!(
            hit_test_annotation(&annotations, PointI::new(20, 15), 96),
            Some(2)
        );
        assert_eq!(
            hit_test_annotation(&annotations, PointI::new(10, 30), 96),
            Some(1)
        );
        assert_eq!(
            hit_test_annotation(&annotations, PointI::new(60, 60), 96),
            None
        );

        let nested = vec![
            Annotation::rectangle(RectI::new(10, 10, 60, 60), style),
            Annotation::text(
                PointI::new(20, 20),
                "inside".to_owned(),
                18,
                dimple_core::TextExtent::new(50, 20),
                style,
            ),
        ];
        assert_eq!(
            hit_test_annotation(&nested, PointI::new(30, 30), 96),
            Some(1)
        );
        assert_eq!(hit_test_annotation(&nested, PointI::new(50, 50), 96), None);

        let far_line = vec![Annotation::line(
            PointI::new(15, 60),
            PointI::new(35, 60),
            style,
        )];
        assert_eq!(
            hit_test_annotation(&far_line, PointI::new(20, 64), 96),
            Some(0)
        );
        assert_eq!(
            hit_test_annotation(&far_line, PointI::new(20, 67), 96),
            None
        );
    }

    #[test]
    fn annotation_adjust_clamps_moves_resizes_shapes_and_mosaics() {
        let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
        let canvas = RectI::new(0, 0, 100, 80);
        let rect = Annotation::rectangle(RectI::new(10, 10, 30, 30), style);

        let moved = adjust_annotation(
            &rect,
            AnnotationAdjustKind::Move,
            PointI::new(200, 200),
            canvas,
            None,
        );
        assert_eq!(
            moved.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(80, 60, 100, 80)
            }
        );
        let moved_back = adjust_annotation(
            &moved,
            AnnotationAdjustKind::Move,
            PointI::new(-500, 0),
            canvas,
            None,
        );
        assert_eq!(
            moved_back.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(0, 60, 20, 80)
            }
        );

        let oversized = Annotation::rectangle(RectI::new(0, 0, 120, 100), style);
        assert_eq!(
            adjust_annotation(
                &oversized,
                AnnotationAdjustKind::Move,
                PointI::new(30, 30),
                canvas,
                None
            ),
            oversized
        );

        let expanded = adjust_annotation(
            &rect,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
            PointI::new(200, 200),
            canvas,
            None,
        );
        assert_eq!(
            expanded.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(10, 10, 100, 80)
            }
        );
        let collapsed = adjust_annotation(
            &rect,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::Left)),
            PointI::new(50, 0),
            canvas,
            None,
        );
        assert_eq!(
            collapsed.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(29, 10, 30, 30)
            }
        );

        let ellipse = Annotation::ellipse(RectI::new(10, 10, 30, 30), style);
        let clipped_ellipse = adjust_annotation(
            &ellipse,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::Top)),
            PointI::new(0, 25),
            canvas,
            None,
        );
        assert_eq!(
            clipped_ellipse.shape,
            AnnotationShape::Ellipse {
                bounds: RectI::new(10, 29, 30, 30)
            }
        );

        let line = Annotation::line(PointI::new(5, 5), PointI::new(40, 40), style);
        let moved_line = adjust_annotation(
            &line,
            AnnotationAdjustKind::Move,
            PointI::new(-20, 30),
            canvas,
            None,
        );
        assert_eq!(
            moved_line.shape,
            AnnotationShape::Line {
                start: PointI::new(0, 35),
                end: PointI::new(35, 70)
            }
        );
        let start_line = adjust_annotation(
            &line,
            AnnotationAdjustKind::Resize(AnnotationHandle::LineStart),
            PointI::new(-100, -100),
            canvas,
            None,
        );
        assert_eq!(
            start_line.shape,
            AnnotationShape::Line {
                start: PointI::new(0, 0),
                end: PointI::new(40, 40)
            }
        );
        let arrow = Annotation::arrow(PointI::new(5, 5), PointI::new(40, 40), style);
        let end_arrow = adjust_annotation(
            &arrow,
            AnnotationAdjustKind::Resize(AnnotationHandle::LineEnd),
            PointI::new(100, 100),
            canvas,
            None,
        );
        assert_eq!(
            end_arrow.shape,
            AnnotationShape::Arrow {
                start: PointI::new(5, 5),
                end: PointI::new(99, 79)
            }
        );

        let pen = Annotation::pen(
            vec![
                PointI::new(10, 10),
                PointI::new(20, 10),
                PointI::new(30, 30),
            ],
            style,
        );
        let scaled_pen = adjust_annotation(
            &pen,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
            PointI::new(21, 21),
            canvas,
            None,
        );
        assert_eq!(
            scaled_pen.shape,
            AnnotationShape::Pen {
                points: vec![
                    PointI::new(10, 10),
                    PointI::new(31, 10),
                    PointI::new(51, 51)
                ]
            }
        );

        let vertical = Annotation::pen(vec![PointI::new(10, 10), PointI::new(10, 30)], style);
        let translated_vertical = adjust_annotation(
            &vertical,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::TopLeft)),
            PointI::new(-5, -5),
            canvas,
            None,
        );
        assert_eq!(
            translated_vertical.shape,
            AnnotationShape::Pen {
                points: vec![PointI::new(5, 5), PointI::new(5, 30)]
            }
        );

        let mut source = Bitmap::new(4, 4).expect("mosaic source");
        for (index, pixel) in source.data_mut().chunks_exact_mut(4).enumerate() {
            let x = index % 4;
            if x < 2 {
                pixel.copy_from_slice(&[0, 0, 200, 255]);
            } else {
                pixel.copy_from_slice(&[200, 0, 0, 255]);
            }
        }
        let mosaic_canvas = RectI::new(0, 0, 4, 4);
        let mosaic = Annotation::mosaic(RectI::new(0, 0, 2, 2), 2, vec![0xFF000000]);
        let moved_mosaic = adjust_annotation(
            &mosaic,
            AnnotationAdjustKind::Move,
            PointI::new(3, 0),
            mosaic_canvas,
            Some(&source),
        );
        assert_eq!(
            moved_mosaic.shape,
            AnnotationShape::Mosaic {
                bounds: RectI::new(2, 0, 4, 2),
                block_size: 2,
                blocks: vec![0xFF0000C8]
            }
        );
        let resized_mosaic = adjust_annotation(
            &mosaic,
            AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
            PointI::new(2, 2),
            mosaic_canvas,
            Some(&source),
        );
        assert_eq!(
            resized_mosaic.shape,
            AnnotationShape::Mosaic {
                bounds: RectI::new(0, 0, 4, 4),
                block_size: 2,
                blocks: vec![0xFFC80000, 0xFF0000C8, 0xFFC80000, 0xFF0000C8]
            }
        );
        let moved_without_source = adjust_annotation(
            &mosaic,
            AnnotationAdjustKind::Move,
            PointI::new(2, 0),
            mosaic_canvas,
            None,
        );
        assert_eq!(
            moved_without_source.shape,
            AnnotationShape::Mosaic {
                bounds: RectI::new(2, 0, 4, 2),
                block_size: 2,
                blocks: vec![0xFF000000]
            }
        );
    }

    #[test]
    fn style_reedit_helpers_preserve_highlight_and_merge_continuous_edits() {
        let base = DEFAULT_ANNOTATION_COLOR;
        let highlight = annotation_style(AnnotationTool::Highlighter, base, 4, 96);
        assert_eq!(
            highlight.color,
            (HIGHLIGHTER_ALPHA << 24) | (base & 0x00FF_FFFF)
        );
        assert_eq!(highlight.stroke_width, 16);
        assert_eq!(opaque_annotation_color(highlight.color), base);
        assert_eq!(
            style_width_dip_from_stroke(AnnotationTool::Highlighter, 16, 96),
            4
        );
        assert_eq!(
            style_width_dip_from_stroke(AnnotationTool::Highlighter, 32, 192),
            4
        );
        assert_eq!(
            style_width_dip_from_stroke(AnnotationTool::Rectangle, 6, 192),
            3
        );
        assert_eq!(
            style_width_dip_from_stroke(AnnotationTool::Rectangle, 100, 96),
            ANNOTATION_STROKE_WIDTH_MAX_DIP
        );
        let updated_highlight = annotation_style(AnnotationTool::Highlighter, 0xFF00FF00, 5, 96);
        assert_eq!(updated_highlight.color, 0x6600FF00);
        assert_eq!(updated_highlight.stroke_width, 20);

        let before = Annotation::rectangle(
            RectI::new(0, 0, 10, 10),
            annotation_style(AnnotationTool::Rectangle, base, 3, 96),
        );
        let mut annotations = vec![before.clone()];
        let origin = StyleEditOrigin {
            index: 0,
            before: before.clone(),
        };
        annotations[0].style = annotation_style(AnnotationTool::Rectangle, 0xFF00FF00, 3, 96);
        annotations[0].style = annotation_style(AnnotationTool::Rectangle, 0xFF00FF00, 5, 96);
        let edit = style_edit_from_origin(origin, &annotations).expect("style replace");
        assert_eq!(edit, (0, before, annotations[0].clone()));

        let unchanged_origin = StyleEditOrigin {
            index: 0,
            before: annotations[0].clone(),
        };
        assert_eq!(style_edit_from_origin(unchanged_origin, &annotations), None);
        let stale_origin = StyleEditOrigin {
            index: 9,
            before: annotations[0].clone(),
        };
        assert_eq!(style_edit_from_origin(stale_origin, &annotations), None);
    }

    #[test]
    fn editing_hint_reflects_annotation_selection() {
        let selection = Some(RectI::new(0, 0, 20, 10));
        assert_eq!(editing_hint(selection, false), selection_hint(selection));
        let selected = editing_hint(selection, true);
        assert!(selected.contains("Delete"));
        assert!(selected.contains("取消选中"));
        assert_eq!(editing_hint(None, true), DEFAULT_OVERLAY_HINT);
    }

    #[test]
    fn pin_helpers_clamp_dimensions_fit_and_requested_zoom() {
        let source = Bitmap::from_bgra8(200, 100, vec![0; 200 * 100 * 4]).expect("bitmap");
        assert_eq!(
            pin_display_dimensions(&source, 100).expect("100%"),
            (200, 100)
        );
        assert_eq!(
            pin_display_dimensions(&source, 150).expect("150%"),
            (300, 150)
        );
        assert_eq!(
            pin_display_dimensions(&source, PIN_ZOOM_MIN).expect("minimum zoom"),
            (50, 25)
        );
        assert_eq!(
            pin_display_dimensions(&source, PIN_ZOOM_MAX).expect("800%"),
            (1600, 800)
        );
        // Shrunk pins keep a visible floor; at 100% the mapping stays 1:1.
        let tiny = Bitmap::from_bgra8(4, 4, vec![0; 64]).expect("tiny");
        assert_eq!(pin_display_dimensions(&tiny, PIN_ZOOM_MIN).unwrap(), (8, 8));
        assert_eq!(pin_display_dimensions(&tiny, 100).unwrap(), (4, 4));
        let huge = Bitmap::from_bgra8(4096, 4096, vec![0; 4096 * 4096 * 4]).expect("huge");
        assert!(pin_display_dimensions(&huge, PIN_ZOOM_MAX).is_err());

        let work = RectI::new(0, 0, 1200, 800);
        assert_eq!(pin_auto_fit_zoom(&source, work), 100);
        let large = Bitmap::from_bgra8(2400, 1600, vec![0; 2400 * 1600 * 4]).expect("large");
        assert_eq!(pin_auto_fit_zoom(&large, work), 50);
        let tall = Bitmap::from_bgra8(100, 3200, vec![0; 100 * 3200 * 4]).expect("tall");
        assert_eq!(pin_auto_fit_zoom(&tall, work), 25);
    }

    #[test]
    fn anchored_zoom_keeps_the_cursor_point_fixed_and_off_screen_parts_out() {
        // The pin was moved so its left half sits off-screen (negative x).
        let position = PointI::new(-300, 100);
        let cursor = PointI::new(50, 200); // over the visible right half
        let rel = PointI::new(cursor.x - position.x, cursor.y - position.y); // (350, 100)

        // Zoom in: the image point under the cursor must not move.
        let zoomed = anchored_zoom_position(position, cursor, 100, 200);
        assert_eq!(
            PointI::new(zoomed.x + rel.x * 2, zoomed.y + rel.y * 2),
            cursor,
            "anchor point drifted"
        );
        // Off-screen content stays off-screen instead of snapping back.
        assert!(zoomed.x < 0);

        // Zoom out keeps the anchor too, and never flips the sign toward
        // pulling the pin fully on-screen.
        let shrunk = anchored_zoom_position(position, cursor, 100, 50);
        assert_eq!(
            PointI::new(shrunk.x + rel.x / 2, shrunk.y + rel.y / 2),
            cursor,
            "anchor point drifted on zoom out"
        );
        assert!(shrunk.x < 0);

        // On-screen pin stays on-screen when anchored (cursor on-screen).
        let inside = anchored_zoom_position(PointI::new(100, 100), PointI::new(150, 150), 100, 300);
        assert!(inside.x <= 150 && inside.y <= 150);
    }

    #[test]
    fn pin_wheel_steps_stay_within_bounds() {
        // Zoom: 25%–800%, one notch is 10 points; both directions clamp.
        assert_eq!(
            stepped_pin_value(100, 1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
            110
        );
        assert_eq!(
            stepped_pin_value(100, -1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
            90
        );
        assert_eq!(
            stepped_pin_value(30, -1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
            PIN_ZOOM_MIN
        );
        assert_eq!(
            stepped_pin_value(795, 1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
            PIN_ZOOM_MAX
        );
        // Opacity: 20%–100%; the pin can never become invisible.
        assert_eq!(
            stepped_pin_value(100, -1, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
            90
        );
        assert_eq!(
            stepped_pin_value(25, -3, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
            PIN_OPACITY_MIN
        );
        assert_eq!(
            stepped_pin_value(95, 5, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
            PIN_OPACITY_MAX
        );
        // Constant alpha mirrors the percentage onto 0–255.
        assert_eq!(pin_constant_alpha(PIN_OPACITY_DEFAULT), 255);
        assert_eq!(pin_constant_alpha(PIN_OPACITY_MIN), 51);
        assert_eq!(pin_constant_alpha(50), 128);
    }

    #[test]
    fn pin_source_deduplication_matches_identical_pixels() {
        let source =
            Arc::new(Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("bitmap"));
        let same = Arc::new((*source).clone());
        let different =
            Arc::new(Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 9]).expect("bitmap"));
        let pins = [(7, &source)];
        let existing = || pins.iter().map(|(id, source)| (*id, *source));
        assert_eq!(find_pin_with_source(existing(), &same), Some(7));
        assert_eq!(find_pin_with_source(existing(), &different), None);
    }

    fn history_image(first: u64, bytes: usize) -> CopyHistoryEntry {
        CopyHistoryEntry::Image {
            png: Arc::new(vec![0u8; bytes]),
            fingerprint: ImageFingerprint {
                width: 2,
                height: 2,
                first,
                second: 0,
            },
        }
    }

    fn history_text(text: &str) -> CopyHistoryEntry {
        CopyHistoryEntry::Text(Arc::new(text.to_owned()))
    }

    #[test]
    fn bitmap_fingerprint_tracks_dimensions_and_pixels() {
        let image = Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("valid bitmap");
        let same = image.clone();
        let changed = Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 9]).expect("valid bitmap");
        let resized = Bitmap::from_bgra8(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("valid bitmap");
        assert_eq!(bitmap_fingerprint(&image), bitmap_fingerprint(&same));
        assert_ne!(bitmap_fingerprint(&image), bitmap_fingerprint(&changed));
        assert_ne!(bitmap_fingerprint(&image), bitmap_fingerprint(&resized));
    }

    #[test]
    fn copy_history_deduplicates_moves_to_front_and_keeps_types_apart() {
        let mut history = CopyHistory::default();
        history.record(history_image(1, 10));
        history.record(history_text("hello"));
        history.record(history_image(2, 20));
        assert_eq!(history.entries.len(), 3);

        // Re-copying existing content refreshes it to the front without
        // duplicating and releases the old payload size.
        history.record(history_image(1, 30));
        assert_eq!(history.entries.len(), 3);
        assert!(
            history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: 1,
                second: 0,
            }))
        );
        assert_eq!(history.bytes, 30 + "hello".len() + 20);

        history.record(history_text("hello"));
        assert_eq!(history.entries.len(), 3);
        assert_eq!(history.bytes, 30 + "hello".len() + 20);
        assert!(matches!(history.entries[0], CopyHistoryEntry::Text(_)));
        // Text and image fingerprints never collide in the same namespace.
        assert!(
            history
                .entries
                .iter()
                .filter(|entry| matches!(entry, CopyHistoryEntry::Image { .. }))
                .count()
                == 2
        );
    }

    #[test]
    fn copy_history_evicts_old_entries_and_skips_oversized_payloads() {
        let mut history = CopyHistory::default();
        for index in 0..(COPY_HISTORY_MAX_ENTRIES + 4) {
            history.record(history_image(index as u64, 8));
        }
        assert_eq!(history.entries.len(), COPY_HISTORY_MAX_ENTRIES);
        assert!(
            history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: (COPY_HISTORY_MAX_ENTRIES + 3) as u64,
                second: 0,
            }))
        );

        // Oldest entries are dropped once the compressed byte budget is hit.
        let mut size_history = CopyHistory::default();
        let half = COPY_HISTORY_MAX_BYTES / 2 + 1024;
        size_history.record(history_image(1, half));
        size_history.record(history_image(2, half));
        assert_eq!(size_history.entries.len(), 1);
        assert!(
            size_history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: 2,
                second: 0,
            }))
        );

        // A single payload beyond the total budget is not cached at all;
        // pinning still works through the current clipboard.
        let mut oversized = CopyHistory::default();
        oversized.record(history_image(3, COPY_HISTORY_MAX_BYTES + 1));
        assert!(oversized.is_empty());
        assert_eq!(oversized.bytes, 0);
    }

    #[test]
    fn copy_history_next_unpinned_skips_tried_and_pinned_entries() {
        let mut history = CopyHistory::default();
        history.record(history_image(1, 4));
        history.record(history_image(2, 4));
        history.record(history_image(3, 4));
        // Newest first: 3, 2, 1.
        let key2 = HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 2,
            second: 0,
        });
        let key1 = HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 1,
            second: 0,
        });
        let next = history
            .next_unpinned(
                &[HistoryKey::Image(ImageFingerprint {
                    width: 2,
                    height: 2,
                    first: 3,
                    second: 0,
                })],
                |entry| entry.matches_key(&key2),
            )
            .expect("older unpinned entry");
        assert!(next.matches_key(&key1));
        assert!(history.has_entry_other_than(&key2));
        assert!(
            history
                .next_unpinned(&[], |entry| entry.matches_key(&key1)
                    || entry.matches_key(&key2)
                    || entry.matches_key(&HistoryKey::Image(ImageFingerprint {
                        width: 2,
                        height: 2,
                        first: 3,
                        second: 0,
                    })))
                .is_none()
        );
        let single = HistoryKey::Text("x".to_owned());
        history.clear();
        history.record(history_text("x"));
        assert!(!history.has_entry_other_than(&single));
    }

    #[test]
    fn copy_history_remove_updates_bytes_and_index_lookup() {
        let mut history = CopyHistory::default();
        history.record(history_image(1, 10));
        history.record(history_text("hello"));
        history.record(history_image(2, 20));
        assert_eq!(history.len(), 3);
        assert_eq!(history.get(1).map(CopyHistoryEntry::key), history.key_at(1));
        let text_key = history.key_at(1).expect("text key");
        assert_eq!(history.index_of(&text_key), Some(1));
        let bytes_before = history.bytes;
        let removed = history.remove(1).expect("removed entry");
        assert!(matches!(removed, CopyHistoryEntry::Text(_)));
        assert_eq!(history.len(), 2);
        assert_eq!(history.bytes, bytes_before - "hello".len());
        assert_eq!(history.index_of(&text_key), None);
        assert_eq!(
            history.key_at(1),
            Some(HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: 1,
                second: 0,
            }))
        );
        assert!(history.remove(9).is_none());
        assert_eq!(history.len(), 2);
        assert_eq!(
            history.remove(0).map(|entry| entry.key()),
            Some(HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: 2,
                second: 0,
            }))
        );
        history.clear();
        assert!(history.is_empty());
        assert_eq!(history.len(), 0);
        assert_eq!(history.bytes, 0);
        assert_eq!(history.key_at(0), None);
    }

    #[test]
    fn history_text_helpers_summarize_and_truncate() {
        assert_eq!(format_history_bytes(512), "512 B");
        assert_eq!(format_history_bytes(1536), "1.5 KB");
        assert_eq!(format_history_bytes(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(history_text_meta(""), "0 字 · 1 行");
        assert_eq!(history_text_meta("abc"), "3 字 · 1 行");
        assert_eq!(history_text_meta("a\nb\nc"), "5 字 · 3 行");
        assert_eq!(history_text_summary("  hello \n world ", 80), "hello world");
        assert_eq!(history_text_summary(" \t\n ", 80), "（空白文字）");
        assert_eq!(history_text_summary("abcdef", 4), "abcd…");
        assert_eq!(history_text_summary("ab cd", 3), "ab…");
        let long = "字".repeat(HISTORY_PREVIEW_TEXT_MAX_CHARS + 10);
        let preview = history_preview_text(&long);
        assert_eq!(preview.chars().count(), HISTORY_PREVIEW_TEXT_MAX_CHARS + 1);
        assert!(preview.ends_with('…'));
        let short = "短文字";
        assert_eq!(history_preview_text(short), short);
    }

    #[test]
    fn history_selection_and_stale_preview_results_are_bounded() {
        assert_eq!(history_next_selection(2, 0), None);
        assert_eq!(history_next_selection(0, 2), Some(0));
        assert_eq!(history_next_selection(2, 2), Some(1));
        assert_eq!(history_next_selection(9, 3), Some(2));

        let selected = HistoryKey::Text("selected".to_owned());
        let stale = HistoryKey::Text("stale".to_owned());
        assert!(history_preview_result_applies(
            true,
            Some(&selected),
            Some(&selected),
            &selected
        ));
        assert!(!history_preview_result_applies(
            false,
            Some(&selected),
            Some(&selected),
            &selected
        ));
        assert!(!history_preview_result_applies(
            true,
            Some(&selected),
            Some(&selected),
            &stale
        ));
        assert!(!history_preview_result_applies(
            true,
            Some(&stale),
            Some(&selected),
            &selected
        ));
        assert!(!history_preview_result_applies(
            true,
            None,
            Some(&selected),
            &selected
        ));
    }

    #[test]
    fn stale_history_thumbnail_results_are_filtered() {
        let key = ImageFingerprint {
            width: 2,
            height: 2,
            first: 1,
            second: 2,
        };
        let other = ImageFingerprint {
            width: 2,
            height: 2,
            first: 3,
            second: 4,
        };
        let mut history = CopyHistory::default();
        history.record(CopyHistoryEntry::Image {
            png: Arc::new(vec![1]),
            fingerprint: key,
        });
        assert!(history_thumbnail_result_applies(true, &history, &key));
        assert!(!history_thumbnail_result_applies(false, &history, &key));
        assert!(!history_thumbnail_result_applies(true, &history, &other));
        history.clear();
        assert!(!history_thumbnail_result_applies(true, &history, &key));
    }

    #[test]
    fn pin_hotkey_pins_selection_while_editing_and_clipboard_when_idle() {
        assert_eq!(
            pin_hotkey_action(Phase::Idle, false),
            PinHotkeyAction::PinClipboard
        );
        assert_eq!(
            pin_hotkey_action(Phase::Editing, false),
            PinHotkeyAction::PinCapture
        );
        assert_eq!(
            pin_hotkey_action(Phase::Editing, true),
            PinHotkeyAction::Ignore
        );
        assert_eq!(
            pin_hotkey_action(Phase::Capturing, false),
            PinHotkeyAction::Ignore
        );
        assert_eq!(
            pin_hotkey_action(Phase::Selecting, false),
            PinHotkeyAction::Ignore
        );
        assert_eq!(
            pin_hotkey_action(Phase::Selecting, true),
            PinHotkeyAction::PinLiveSelection
        );
        assert_eq!(
            pin_hotkey_action(Phase::Copying, false),
            PinHotkeyAction::Ignore
        );
        assert_eq!(
            pin_hotkey_action(Phase::Saving, false),
            PinHotkeyAction::Ignore
        );
    }

    #[test]
    fn pin_edit_canvas_fits_without_upscaling() {
        assert_eq!(fit_pin_edit_dimensions(800, 600, 1920, 1080), (800, 600));
        assert_eq!(
            fit_pin_edit_dimensions(3840, 2160, 1920, 1080),
            (1920, 1080)
        );
        let (width, height) = fit_pin_edit_dimensions(4000, 2000, 1920, 1080);
        assert_eq!(width, 1920);
        assert_eq!(height, 960);
        assert_eq!(fit_pin_edit_dimensions(1, 1, 0, 0), (1, 1));
    }

    #[test]
    fn pin_edge_hit_test_prioritizes_corners_and_clamps_small_bands() {
        let rect = RectI::new(100, 100, 300, 220);
        assert_eq!(
            hit_test_pin_resize(rect, PointI::new(102, 110), 6),
            Some(SelectionHandle::Left)
        );
        assert_eq!(
            hit_test_pin_resize(rect, PointI::new(102, 102), 6),
            Some(SelectionHandle::TopLeft)
        );
        assert_eq!(
            hit_test_pin_resize(rect, PointI::new(298, 218), 6),
            Some(SelectionHandle::BottomRight)
        );
        assert_eq!(
            hit_test_pin_resize(rect, PointI::new(200, 103), 6),
            Some(SelectionHandle::Top)
        );
        assert_eq!(hit_test_pin_resize(rect, PointI::new(200, 160), 6), None);
        assert_eq!(pin_resize_band(96, RectI::new(0, 0, 8, 8)), 2);
        assert_eq!(hit_test_pin_resize(rect, PointI::new(99, 100), 6), None);
    }

    #[test]
    fn pin_edge_resize_preserves_aspect_anchor_and_bounds() {
        let rect = RectI::new(100, 100, 300, 200);
        let resize = |handle| PinResize {
            handle,
            anchor: pin_resize_anchor(rect, handle),
            start_zoom: 100,
            start_rect: rect,
        };
        assert_eq!(
            pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(400, 300)),
            200
        );
        assert_eq!(
            pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(400, 250)),
            150
        );
        assert_eq!(
            pin_resize_target_zoom(resize(SelectionHandle::Left), PointI::new(50, 160)),
            125
        );
        assert_eq!(
            pin_resize_target_zoom(
                resize(SelectionHandle::BottomRight),
                PointI::new(1000, 1000)
            ),
            PIN_ZOOM_MAX
        );
        assert_eq!(
            pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(100, 100)),
            PIN_ZOOM_MIN
        );
        assert_eq!(
            pin_resize_anchor(rect, SelectionHandle::TopLeft),
            PointI::new(300, 200)
        );
        assert_eq!(
            pin_resize_anchor(rect, SelectionHandle::Right),
            PointI::new(100, 150)
        );
    }

    #[test]
    fn pin_positions_clamp_frame_bounds_and_work_area_selection() {
        let work = RectI::new(100, 50, 900, 650);
        let size = SizeU::new(300, 200);
        assert_eq!(
            clamp_pin_position(PointI::new(0, 0), size, work),
            PointI::new(100, 50)
        );
        assert_eq!(
            clamp_pin_position(PointI::new(1000, 1000), size, work),
            PointI::new(600, 450)
        );
        assert_eq!(
            clamp_pin_position(PointI::new(400, 300), size, work),
            PointI::new(400, 300)
        );
        assert_eq!(
            pin_frame_bounds(PointI::new(400, 300), size, 12),
            RectI::new(388, 288, 712, 512)
        );
        assert_eq!(pin_shadow_padding(96), 12);
        assert_eq!(pin_shadow_padding(144), 18);

        let monitors = vec![
            MonitorInfo {
                device_name: "A".to_owned(),
                bounds: RectI::new(0, 0, 1920, 1080),
                work_area: RectI::new(0, 0, 1920, 1040),
                dpi: 96,
                is_primary: true,
            },
            MonitorInfo {
                device_name: "B".to_owned(),
                bounds: RectI::new(1920, 0, 3840, 1080),
                work_area: RectI::new(1920, 0, 3840, 1040),
                dpi: 144,
                is_primary: false,
            },
        ];
        assert_eq!(
            nearest_pin_work_area(PointI::new(1950, 100), size, &monitors),
            Some(RectI::new(1920, 0, 3840, 1040))
        );
        assert_eq!(
            nearest_pin_work_area(PointI::new(100, 100000), size, &monitors),
            Some(RectI::new(0, 0, 1920, 1040))
        );
        assert_eq!(
            pin_monitor_at(PointI::new(2000, 100), &monitors).map(|monitor| monitor.dpi),
            Some(144)
        );
    }

    #[test]
    fn text_pin_limits_reject_only_overlong_content() {
        assert!(text_pin_limit_error(&"x".repeat(MAX_TEXT_PIN_CHARS)).is_none());
        assert!(text_pin_limit_error(&"x".repeat(MAX_TEXT_PIN_CHARS + 1)).is_some());
        assert!(text_pin_limit_error(&"x\n".repeat(MAX_TEXT_PIN_LINES)).is_none());
        assert!(text_pin_limit_error(&"x\n".repeat(MAX_TEXT_PIN_LINES + 1)).is_some());
        // A tab expands to four display characters, so limits use the same
        // normalized text that the renderer sees.
        assert!(text_pin_limit_error(&"\t".repeat(MAX_TEXT_PIN_CHARS / 4)).is_none());
        assert!(text_pin_limit_error(&"\t".repeat(MAX_TEXT_PIN_CHARS / 4 + 1)).is_some());
    }

    #[test]
    fn tray_tooltip_mentions_pin_hotkey_only_when_configured() {
        assert_eq!(tray_tooltip("Alt+D", None), "Dimple ·Alt+D 截图");
        assert_eq!(
            tray_tooltip("Alt+D", Some("Alt+P")),
            "Dimple ·Alt+D 截图，Alt+P 贴图"
        );
    }

    #[test]
    fn pending_hotkey_conflicts_allow_swapping_before_save() {
        let capture = HotkeyBinding::parse("Alt+D").expect("capture hotkey");
        let pin = HotkeyBinding::parse("Alt+P").expect("pin hotkey");
        let history = HotkeyBinding::parse("Alt+H").expect("history hotkey");
        let mut pending_capture = capture;
        let mut pending_pin = Some(pin);
        let mut pending_history = Some(history);

        assert!(pending_hotkey_conflict(
            HotkeyField::Capture,
            pin,
            pending_capture,
            pending_pin,
            pending_history
        ));
        assert!(pending_hotkey_conflict(
            HotkeyField::Capture,
            history,
            pending_capture,
            pending_pin,
            pending_history
        ));
        assert!(pending_hotkey_conflict(
            HotkeyField::Pin,
            history,
            pending_capture,
            pending_pin,
            pending_history
        ));
        pending_capture = pin;
        assert!(!pending_hotkey_conflict(
            HotkeyField::Pin,
            capture,
            pending_capture,
            pending_pin,
            pending_history
        ));
        pending_pin = Some(capture);

        assert_eq!(pending_capture, pin);
        assert_eq!(pending_pin, Some(capture));
        assert!(!pending_hotkey_conflict(
            HotkeyField::Capture,
            pending_capture,
            pending_capture,
            pending_pin,
            pending_history
        ));
        assert!(!pending_hotkey_conflict(
            HotkeyField::Pin,
            capture,
            pending_capture,
            pending_pin,
            pending_history
        ));
        assert!(pending_hotkey_conflict(
            HotkeyField::Pin,
            pin,
            pending_capture,
            pending_pin,
            pending_history
        ));

        // Rotating all three hotkeys must be accepted in any order.
        assert!(pending_hotkey_conflict(
            HotkeyField::History,
            capture,
            pending_capture,
            pending_pin,
            pending_history
        ));
        pending_capture = history;
        assert!(!pending_hotkey_conflict(
            HotkeyField::History,
            pin,
            pending_capture,
            pending_pin,
            pending_history
        ));
        pending_history = Some(pin);
        assert_eq!(pending_capture, history);
        assert_eq!(pending_pin, Some(capture));
        assert_eq!(pending_history, Some(pin));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn hotkey_swap_through_ui_controls_rebinds_all_actions() {
        let dir = test_dir("hotkey-swap-ui");
        let mut config = crate::AppConfig::default();
        config.hotkeys.capture = "Ctrl+Alt+Shift+F9".to_owned();
        config.hotkeys.pin_clipboard = Some("Ctrl+Alt+Shift+F10".to_owned());
        config.hotkeys.history = Some("Ctrl+Alt+Shift+F11".to_owned());
        config.check_updates_on_start = false;
        let paths = crate::AppPaths {
            data_dir: dir.clone(),
            settings_file: dir.join("settings.json"),
            logs_dir: dir.join("logs"),
            log_file: dir.join("logs").join("dimple.log"),
        };
        let context = AppContext {
            paths,
            config,
            config_source: crate::ConfigSource::Defaults,
            logging_error: None,
            _com: ComApartment::initialize().expect("initialize COM"),
        };
        let app = Rc::new(RefCell::new(App::new(context).expect("create app")));
        {
            let mut state = app.borrow_mut();
            state.this = Rc::downgrade(&app);
        }
        app.borrow_mut().create_ui(false).expect("create ui");
        let handle = app.borrow().main_handle.expect("main handle");
        let size = handle.client_size().expect("client size");
        let dpi = handle.dpi();
        let old_capture = app.borrow().capture_hotkey;
        let old_pin = app.borrow().pin_hotkey.expect("initial pin hotkey");
        let old_history = app.borrow().history_hotkey.expect("initial history hotkey");
        let old_capture_id = app.borrow().capture_hotkey_id.expect("capture registered");
        let old_pin_id = app.borrow().pin_hotkey_id.expect("pin registered");
        let old_history_id = app.borrow().history_hotkey_id.expect("history registered");

        let click = |rect: RectI| {
            let x = rect.left + rect.width() / 2;
            let y = rect.top + rect.height() / 2;
            let mut state = app.borrow_mut();
            for kind in [
                WindowEventKind::MouseDown {
                    x,
                    y,
                    modifiers: KeyModifiers::default(),
                },
                WindowEventKind::MouseUp {
                    x,
                    y,
                    modifiers: KeyModifiers::default(),
                },
            ] {
                state.on_main_event(WindowEvent { handle, kind });
            }
        };
        let press_hotkey = |binding: HotkeyBinding| {
            let modifiers = KeyModifiers {
                control: binding.modifiers() & 0x0002 != 0,
                alt: binding.modifiers() & 0x0001 != 0,
                shift: binding.modifiers() & 0x0004 != 0,
                win: binding.modifiers() & 0x0008 != 0,
            };
            app.borrow_mut().on_main_event(WindowEvent {
                handle,
                kind: WindowEventKind::KeyDown {
                    virtual_key: binding.virtual_key(),
                    modifiers,
                },
            });
        };

        click(tab_bar_layout(size.width, dpi).hotkey);
        assert_eq!(app.borrow().active_tab, MainTab::Hotkey);
        let layout = hotkey_layout(size.width, size.height, dpi);
        click(layout.hotkey);
        assert!(app.borrow().settings.as_ref().is_some_and(|s| s.recording));
        press_hotkey(old_pin);
        {
            let state = app.borrow();
            let settings = state.settings.as_ref().expect("settings");
            assert!(!settings.recording, "first swap candidate must be accepted");
            assert_eq!(settings.pending_capture, old_pin);
            assert_eq!(settings.pending_pin, Some(old_pin));
            assert!(settings.status.contains("相同"));
        }

        click(layout.pin_hotkey);
        assert!(app.borrow().settings.as_ref().is_some_and(|s| s.recording));
        press_hotkey(old_history);
        {
            let state = app.borrow();
            let settings = state.settings.as_ref().expect("settings");
            assert!(
                !settings.recording,
                "pin rotation candidate must be accepted"
            );
            assert_eq!(settings.pending_pin, Some(old_history));
            assert!(settings.status.contains("相同"));
        }

        click(layout.history_hotkey);
        assert!(app.borrow().settings.as_ref().is_some_and(|s| s.recording));
        press_hotkey(old_capture);
        {
            let state = app.borrow();
            let settings = state.settings.as_ref().expect("settings");
            assert!(
                !settings.recording,
                "history rotation candidate must be accepted"
            );
            assert_eq!(settings.pending_history, Some(old_capture));
            assert!(!settings.status.contains("相同"));
        }

        click(layout.rect(HotkeyControl::Save));
        {
            let state = app.borrow();
            assert_eq!(state.active_tab, MainTab::Home);
            assert!(state.settings.is_none());
            assert_eq!(state.capture_hotkey, old_pin);
            assert_eq!(state.pin_hotkey, Some(old_history));
            assert_eq!(state.history_hotkey, Some(old_capture));
            assert_ne!(state.capture_hotkey_id, Some(old_capture_id));
            assert_ne!(state.pin_hotkey_id, Some(old_pin_id));
            assert_ne!(state.history_hotkey_id, Some(old_history_id));
            assert!(state.capture_hotkey_id.is_some());
            assert!(state.pin_hotkey_id.is_some());
            assert!(state.history_hotkey_id.is_some());
            assert!(state.main_status.contains("设置已保存"));
        }
        let loaded = crate::AppConfig::load(&dir.join("settings.json")).expect("load saved config");
        assert_eq!(loaded.config.hotkeys.capture, "Ctrl+Alt+Shift+F10");
        assert_eq!(
            loaded.config.hotkeys.pin_clipboard.as_deref(),
            Some("Ctrl+Alt+Shift+F11")
        );
        assert_eq!(
            loaded.config.hotkeys.history.as_deref(),
            Some("Ctrl+Alt+Shift+F9")
        );
        app.borrow_mut().shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
