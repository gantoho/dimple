//! Application composition root: App state, shared protocol, startup and feature slices.

#[path = "features/mod.rs"]
mod features;
#[path = "ui/mod.rs"]
mod ui;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use crate::app::features::dialog::DialogIcon;
use dimple_core::{Bitmap, PointI, RectI};
use dimple_render::{GpuContext, RenderError, encode_png};
use dimple_win::app_ui::{HistoryAction, MainControl, MainTab};
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::ime::ImeState;
use dimple_win::layered::LayeredWindowSurface;
use dimple_win::os::ComApartment;
use dimple_win::single_instance;
use dimple_win::single_instance::SingleInstance;
use dimple_win::text_input::TextInput;
use dimple_win::theme;
use dimple_win::theme::Theme;
use dimple_win::tray::TrayIcon;
use dimple_win::update::ReleaseInfo;
use dimple_win::window::{Window, WindowHandle, run_message_loop};

use crate::app::features::capture::{CaptureResult, CaptureState, PendingRefinement};
use crate::app::features::editor::{AnnotationTool, TextEditInfo};
use crate::app::features::history::{
    CopyHistory, HistoryBackdrop, HistoryEditState, HistoryImageEditState, HistoryKey,
    HistoryPreviewDrag, HistoryPreviewState, HistoryThumbnailEntry, HomeRecentThumbnailEntry,
    ImageFingerprint, PendingClipboardImage, PendingHistoryAnchor, PendingHistoryBackdrop,
    PendingHistoryCopy, PendingHistoryPreview, PendingHistorySave, PendingHistoryThumbnail,
    now_unix_seconds,
};
use crate::app::features::pin::{
    PendingPinRequest, PendingPinSave, PendingPinZoom, PinCopyState, PinState,
};
use crate::app::features::preferences::{HOTKEY_FIELD_COUNT, HotkeyConflict, SettingsUi};
use crate::app::features::update::{PreparedUpdate, UpdateOutcome};
use crate::app::ui::toolbar::argb_to_hsv;
use crate::cli::StartupCommand;
use crate::jobs::{JobHandle, JobToken};
use crate::{AppContext, StartupError, initialize};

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
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_0: u32 = 0x30;
const VK_A: u32 = 0x41;
const VK_C: u32 = 0x43;
const VK_D: u32 = 0x44;
const VK_E: u32 = 0x45;
const VK_F: u32 = 0x46;
const VK_I: u32 = 0x49;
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
const MSG_PIN_ZOOM_READY: u32 = APP_MESSAGE_BASE + 32;
const MSG_HISTORY_COPY_READY: u32 = APP_MESSAGE_BASE + 33;
const MSG_CLIPBOARD_HISTORY_READY: u32 = APP_MESSAGE_BASE + 34;
const MSG_HISTORY_ANCHOR_READY: u32 = APP_MESSAGE_BASE + 35;
const MSG_HISTORY_SAVE_READY: u32 = APP_MESSAGE_BASE + 36;

/// Pointer-drag state shared by the history and settings scrollbars.
#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct ScrollbarDrag {
    pub(in crate::app) track: RectI,
    pub(in crate::app) thumb_height: i32,
    pub(in crate::app) grab_offset: i32,
    pub(in crate::app) max_scroll: usize,
}

impl ScrollbarDrag {
    /// Maps a pointer client Y coordinate to a scroll offset within
    /// `0..=max_scroll`, preserving the initial grab offset inside the thumb.
    pub(in crate::app) fn offset_for_pointer(&self, pointer_y: i32) -> usize {
        let travel = self.track.height().saturating_sub(self.thumb_height);
        if travel <= 0 || self.max_scroll == 0 {
            return 0;
        }
        let thumb_top = pointer_y
            .saturating_sub(self.grab_offset)
            .clamp(self.track.top, self.track.top + travel);
        let distance = i64::from(thumb_top - self.track.top);
        let max = self.max_scroll as i64;
        let offset = (distance * max + i64::from(travel) / 2) / i64::from(travel);
        offset.clamp(0, max) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Capturing,
    Selecting,
    Editing,
    Copying,
    Saving,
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
    ownership: PendingSaveOwnership,
    destination: PathBuf,
    cancel_requested: bool,
    close_after_save: bool,
}

const SAVE_OWNERSHIP_PENDING: u8 = 0;
const SAVE_OWNERSHIP_ACCEPTED: u8 = 1;
const SAVE_OWNERSHIP_ABANDONED: u8 = 2;

/// Coordinates temporary-file cleanup between a save worker and the UI thread.
/// After a successful channel send the worker claims the result; if the UI
/// abandoned the save first, the worker removes the temporary file itself. If
/// the worker claimed it first, the abandoning UI thread drains and removes it.
#[derive(Clone)]
pub(in crate::app) struct PendingSaveOwnership {
    state: Arc<AtomicU8>,
}

impl PendingSaveOwnership {
    pub(in crate::app) fn new() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(SAVE_OWNERSHIP_PENDING)),
        }
    }

    /// Called by the worker after a successful send. Returns `true` when the
    /// UI still owns the result; `false` means the UI abandoned it and the
    /// worker must clean up the temporary file.
    pub(in crate::app) fn worker_accepted(&self) -> bool {
        self.state
            .compare_exchange(
                SAVE_OWNERSHIP_PENDING,
                SAVE_OWNERSHIP_ACCEPTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Called by the UI when discarding a pending save. Returns `true` when the
    /// worker already accepted its sent result, so the UI must drain the
    /// channel and clean up the temporary file.
    pub(in crate::app) fn abandon(&self) -> bool {
        match self.state.compare_exchange(
            SAVE_OWNERSHIP_PENDING,
            SAVE_OWNERSHIP_ABANDONED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => false,
            Err(SAVE_OWNERSHIP_ACCEPTED) => true,
            Err(_) => false,
        }
    }
}

enum Effect {
    /// GPUI-rendered application message dialog (ADR-0082, ADR-0083).
    Alert {
        title: String,
        message: String,
        icon: DialogIcon,
        scrollable: bool,
    },
    /// Ask before starting the detached updater for an already downloaded
    /// release. Executed only after the App borrow is released (ADR-0066).
    ConfirmUpdateInstall {
        version: String,
    },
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
    HistoryMenu {
        owner: WindowHandle,
        key: HistoryKey,
    },
    HistorySaveDialog {
        key: HistoryKey,
    },
    TrayMenu {
        anchor: Option<(i32, i32)>,
    },
    /// Opens the GPUI-rendered About modal dialog after releasing the App
    /// borrow (ADR-0082).
    ShowAboutDialog,
}

struct CopyPayload {
    dib: Vec<u8>,
    png: Vec<u8>,
    fingerprint: ImageFingerprint,
}

type CopyResult = Result<CopyPayload, String>;

/// Failure while building a frame. Render errors stay typed so the caller can
/// distinguish a lost graphics device from an ordinary composition error.
#[derive(Debug)]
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

/// Update flow state kept separate from capture and pin state. The receiver
/// and its job handle describe the single in-flight network task; `prepared`
/// is the downloaded package waiting for explicit user confirmation.
#[derive(Default)]
struct UpdateUiState {
    pending: Option<Receiver<UpdateOutcome>>,
    pending_job: Option<JobHandle>,
    /// A newer published release found by the update check (ADR-0024).
    available: Option<ReleaseInfo>,
    busy: bool,
    /// True while `busy` denotes a download rather than a metadata check.
    downloading: bool,
    /// Whether the in-flight update check was started silently at startup.
    check_quiet: bool,
    prepared: Option<PreparedUpdate>,
    downloaded: u64,
    download_total: Option<u64>,
}

/// All live pin windows and their bounded background work. Keeping these
/// fields together makes it explicit that a pending prepare/copy/save/zoom
/// belongs to the pin subsystem rather than to the capture session.
struct PinUiState {
    pending_request: Option<PendingPinRequest>,
    pending_request_job: Option<JobHandle>,
    pending_copy: Option<PinCopyState>,
    pending_copy_job: Option<JobHandle>,
    pending_save: Option<PendingPinSave>,
    /// One zoom frame rendering per pin. A newer request replaces the queued
    /// target instead of stacking another job, so dragging or wheeling never
    /// builds an unbounded backlog of full-image rescales.
    pending_zoom: HashMap<u64, PendingPinZoom>,
    pins: Vec<PinState>,
    next_id: u64,
}

impl Default for PinUiState {
    fn default() -> Self {
        Self {
            pending_request: None,
            pending_request_job: None,
            pending_copy: None,
            pending_copy_job: None,
            pending_save: None,
            pending_zoom: HashMap::new(),
            pins: Vec::new(),
            next_id: 1,
        }
    }
}

/// Clipboard history and its overlay/compact window state. Preview and
/// thumbnail tasks are intentionally owned here so hiding the panel can drop
/// every decoded bitmap and cancellation handle as one unit.
struct HistoryUiState {
    store: CopyHistory,
    /// Clipboard sequence produced by Dimple's own publish; its notification
    /// is ignored so history is not reordered (ADR-0056).
    own_clipboard_sequence: Option<u32>,
    pending_clipboard_image: Option<PendingClipboardImage>,
    window: Option<Window>,
    handle: Option<WindowHandle>,
    /// Reusable layered DIB while the history window is visible.
    surface: Option<LayeredWindowSurface>,
    visible: bool,
    /// Whether the history window currently receives activation; compact mode
    /// hides on a true -> false transition so a click on blank space outside
    /// the panel dismisses it without reacting to transient show/modals.
    activated: bool,
    /// Physical bounds of the currently visible full-screen history overlay
    /// on its chosen monitor. Kept while visible so cursor movement to another
    /// monitor cannot make painting/repositioning switch monitors mid-session.
    bounds: Option<RectI>,
    edit: Option<HistoryEditState>,
    /// Native single-line search EDIT over the header field. Dropped while the
    /// text-edit card or the panel itself is hidden; the query/matches remain
    /// so the field can be recreated with the same filter.
    search_input: Option<TextInput>,
    search_query: String,
    /// Raw history indices matching the trimmed query, or `None` when the
    /// query is empty and the full store is visible.
    search_matches: Option<Vec<usize>>,
    /// Set when a history entry is recorded while the panel is hidden; the
    /// next open selects the newest entry instead of remembering the old one.
    select_latest_on_open: bool,
    /// True while the window is showing the compact clipboard panel (ADR-0057).
    compact: bool,
    /// Compact mode closes after a row-triggered copy completes.
    close_after_copy: bool,
    scroll_drag: Option<ScrollbarDrag>,
    /// Previously foreground external window that receives Ctrl+V after a
    /// compact clipboard activation copies an entry (ADR-0058).
    paste_target: Option<WindowHandle>,
    /// Screen-space focused input caret/control or cursor anchor used to place
    /// the compact clipboard near where text will be entered (ADR-0061).
    input_anchor: Option<RectI>,
    selected: Option<HistoryKey>,
    scroll: usize,
    hovered: Option<HistoryAction>,
    pressed: Option<HistoryAction>,
    backdrop_pressed: bool,
    clear_confirm: bool,
    status: String,
    preview: Option<HistoryPreviewState>,
    pending_preview: Option<PendingHistoryPreview>,
    /// Set while an image entry is being decoded/prepared for image re-edit.
    pending_image_edit: Option<HistoryKey>,
    preview_zoom: f32,
    preview_pan: PointI,
    preview_drag: Option<HistoryPreviewDrag>,
    pending_copy: Option<PendingHistoryCopy>,
    pending_save: Option<PendingHistorySave>,
    backdrop: Option<HistoryBackdrop>,
    pending_backdrop: Option<PendingHistoryBackdrop>,
    pending_anchor: Option<PendingHistoryAnchor>,
    thumbnails: Vec<HistoryThumbnailEntry>,
    pending_thumbnails: Vec<PendingHistoryThumbnail>,
    home_thumbnails: Vec<HomeRecentThumbnailEntry>,
    pending_home_thumbnails: Vec<PendingHistoryThumbnail>,
}

impl Default for HistoryUiState {
    fn default() -> Self {
        Self {
            store: CopyHistory::default(),
            own_clipboard_sequence: None,
            pending_clipboard_image: None,
            window: None,
            handle: None,
            surface: None,
            visible: false,
            activated: false,
            bounds: None,
            edit: None,
            search_input: None,
            search_query: String::new(),
            search_matches: None,
            select_latest_on_open: false,
            compact: false,
            close_after_copy: false,
            scroll_drag: None,
            paste_target: None,
            input_anchor: None,
            selected: None,
            scroll: 0,
            hovered: None,
            pressed: None,
            backdrop_pressed: false,
            clear_confirm: false,
            status: String::new(),
            preview: None,
            pending_preview: None,
            pending_image_edit: None,
            preview_zoom: 1.0,
            preview_pan: PointI::default(),
            preview_drag: None,
            pending_copy: None,
            pending_save: None,
            backdrop: None,
            pending_backdrop: None,
            pending_anchor: None,
            thumbnails: Vec::new(),
            pending_thumbnails: Vec::new(),
            home_thumbnails: Vec::new(),
            pending_home_thumbnails: Vec::new(),
        }
    }
}

/// Effective global hotkey bindings, registration slots and persistent
/// conflict markers. A binding and its id are updated as one transaction.
struct HotkeyUiState {
    capture: HotkeyBinding,
    /// Registration ids currently bound to each binding, or `None` while
    /// unregistered. Two ids per action allow a candidate to be registered
    /// before the old binding is released.
    capture_id: Option<i32>,
    pin: Option<HotkeyBinding>,
    pin_id: Option<i32>,
    history: Option<HotkeyBinding>,
    history_id: Option<i32>,
    toggle_main: Option<HotkeyBinding>,
    toggle_main_id: Option<i32>,
    close_pins: Option<HotkeyBinding>,
    close_pins_id: Option<i32>,
    open_settings: Option<HotkeyBinding>,
    open_settings_id: Option<i32>,
    /// Persistent conflict state shown on the hotkey page, including
    /// cross-application registration failures (ADR-0055).
    conflicts: [Option<HotkeyConflict>; HOTKEY_FIELD_COUNT],
}

impl Default for HotkeyUiState {
    fn default() -> Self {
        Self {
            capture: HotkeyBinding::default(),
            capture_id: None,
            pin: None,
            pin_id: None,
            history: None,
            history_id: None,
            toggle_main: None,
            toggle_main_id: None,
            close_pins: None,
            close_pins_id: None,
            open_settings: None,
            open_settings_id: None,
            conflicts: std::array::from_fn(|_| None),
        }
    }
}

/// Main-window, tray and settings-page presentation state. None of this
/// belongs to a capture session or background task.
struct ShellUiState {
    main_window: Option<Window>,
    tray_menu_host: Option<Window>,
    main_handle: Option<WindowHandle>,
    main_visible: bool,
    /// True after the tray popup's own activation arrived; the initial
    /// inactive notification while showing must not dismiss it.
    main_activated: bool,
    /// When the tray popup was dismissed by losing activation, used to keep
    /// the tray click that caused the dismissal from immediately reopening it.
    main_dismissed_at: Option<Instant>,
    active_tab: MainTab,
    main_hovered: Option<MainControl>,
    main_pressed: Option<MainControl>,
    main_focused: Option<MainControl>,
    theme: Theme,
    settings: Option<SettingsUi>,
    tray: Option<TrayIcon>,
    taskbar_created_message: u32,
    /// Vertical scroll offset of the settings page in physical pixels.
    settings_scroll: i32,
    settings_scroll_drag: Option<ScrollbarDrag>,
    last_tray_activate: Option<Instant>,
}

impl Default for ShellUiState {
    fn default() -> Self {
        Self {
            main_window: None,
            tray_menu_host: None,
            main_handle: None,
            main_visible: false,
            main_activated: false,
            main_dismissed_at: None,
            active_tab: MainTab::Home,
            main_hovered: None,
            main_pressed: None,
            main_focused: None,
            theme: theme::system_theme(),
            settings: None,
            tray: None,
            taskbar_created_message: 0,
            settings_scroll: 0,
            settings_scroll_drag: None,
            last_tray_activate: None,
        }
    }
}

/// Application composition root. Feature-owned state lives in the small
/// substructures below; the remaining top-level fields are process wiring,
/// the active capture/save session, and the pending-Effect queue.
struct App {
    context: AppContext,
    this: Weak<RefCell<App>>,
    _instance: Option<SingleInstance>,
    command_message: u32,
    message_token: usize,
    exiting: bool,
    effects: Vec<Effect>,

    shell: ShellUiState,
    hotkeys: HotkeyUiState,
    update: UpdateUiState,
    pin_ui: PinUiState,
    history: HistoryUiState,

    // Active capture, editing, copy and save session. These remain on App
    // because their state machine is the single modal owner of the UI thread.
    phase: Phase,
    /// Pin being edited by the current capture-style editor session. The pin
    /// window stays hidden until this session commits or is cancelled.
    editing_pin_id: Option<u64>,
    editing_history_image: Option<HistoryImageEditState>,
    reopen_history_after_edit: Option<HistoryImageEditState>,
    restore_main: bool,
    pending_capture: Option<Receiver<CaptureResult>>,
    pending_capture_job: Option<JobHandle>,
    pending_refinement: Option<PendingRefinement>,
    next_capture_id: u64,
    pending_copy: Option<Receiver<CopyResult>>,
    pending_copy_job: Option<JobHandle>,
    pending_save: Option<SavingState>,
    copy_sequence: u32,
    last_save_dir: Option<PathBuf>,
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
    gpu: Option<GpuContext>,
}

impl App {
    fn new(context: AppContext) -> Result<Self, StartupError> {
        let annotation_color =
            crate::config::normalize_annotation_color(context.config.annotation_color);
        let annotation_width_dip =
            crate::config::normalize_annotation_width(context.config.annotation_width);
        let (annotation_hue, annotation_saturation, annotation_value) =
            argb_to_hsv(annotation_color);
        let mut app = Self {
            context,
            this: Weak::new(),
            _instance: None,
            command_message: 0,
            message_token: 0,
            shell: ShellUiState::default(),
            hotkeys: HotkeyUiState::default(),
            phase: Phase::Idle,
            editing_pin_id: None,
            editing_history_image: None,
            reopen_history_after_edit: None,
            restore_main: false,
            pending_capture: None,
            pending_capture_job: None,
            pending_refinement: None,
            next_capture_id: 1,
            pending_copy: None,
            pending_copy_job: None,
            update: UpdateUiState::default(),
            pending_save: None,
            pin_ui: PinUiState::default(),
            history: HistoryUiState::default(),
            copy_sequence: 0,
            last_save_dir: None,
            effects: Vec::new(),
            capture: None,
            annotation_tool: None,
            ime_modes: None,
            text_edit: None,
            annotation_color,
            annotation_width_dip,
            annotation_hue,
            annotation_saturation,
            annotation_value,
            gpu: None,
            exiting: false,
        };
        if app.context.config.record_copy_history {
            match features::history_persistence::load_history(&app.context.paths.data_dir) {
                Ok(store) => {
                    if !store.is_empty() {
                        log::info!("restored {} persisted copy history entries", store.len());
                    }
                    app.history.store = store;
                    if !app.history.store.is_empty() {
                        app.apply_copy_history_retention(now_unix_seconds());
                        // Also migrates v1 manifests and applies the current
                        // retention policy to stale metadata on startup.
                        app.persist_copy_history();
                    }
                }
                Err(error) => {
                    log::warn!("failed to restore persisted copy history: {error}");
                }
            }
        } else if let Err(error) =
            features::history_persistence::clear_history(&app.context.paths.data_dir)
        {
            log::warn!("failed to clear copy history while recording is disabled: {error}");
        }
        Ok(app)
    }
}

const PENDING_SAVE_DIR: &str = "pending-saves";
static TEMP_SAVE_SERIAL: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
fn test_pending_save_root() -> PathBuf {
    std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target")
                .join("test-tmp")
        })
}

#[cfg(test)]
fn save_image_to_temp(image: &Bitmap, destination: &Path) -> SaveResult {
    let root = test_pending_save_root();
    save_image_to_temp_with_cancel(image, destination, None, Some(&root))
}

fn save_image_to_temp_with_cancel(
    image: &Bitmap,
    destination: &Path,
    cancel: Option<&JobToken>,
    pending_root: Option<&Path>,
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
    save_png_bytes_to_temp_with_cancel(&png, destination, cancel, pending_root)
}

/// Writes already-encoded PNG bytes through the same sibling temporary file
/// and crash-recovery marker path as capture/pin saves. History images use this
/// to preserve their original compressed bytes without a decode/re-encode.
fn save_png_bytes_to_temp_with_cancel(
    png: &[u8],
    destination: &Path,
    cancel: Option<&JobToken>,
    pending_root: Option<&Path>,
) -> SaveResult {
    if cancel.is_some_and(JobToken::is_cancelled) {
        return Err(SaveFailure::new(
            "保存已取消",
            "save canceled before file write",
        ));
    }
    let temporary = temp_save_path(destination);
    if let Some(root) = pending_root {
        register_pending_save(root, &temporary);
    }
    if let Err(error) = fs::write(&temporary, png) {
        let _ = fs::remove_file(&temporary);
        if let Some(root) = pending_root {
            clear_pending_save_marker(root, &temporary);
        }
        return Err(SaveFailure::new(
            io_error_summary(&error),
            format!("failed to write {}: {error}", path_label(&temporary)),
        ));
    }
    Ok(temporary)
}

fn temp_save_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    let serial = TEMP_SAVE_SERIAL.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{}.tmp", std::process::id(), serial));
    PathBuf::from(name)
}

fn pending_save_marker_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(PENDING_SAVE_DIR)
}

fn pending_save_marker_path(data_dir: &Path, temporary: &Path) -> PathBuf {
    let hash = fnv1a64(&encode_path_bytes(temporary));
    pending_save_marker_dir(data_dir).join(format!("{hash:016x}.marker"))
}

/// Lossless UTF-16LE encoding for recovery markers. Windows paths are
/// `OsString`s and may contain unpaired UTF-16 units; `to_string_lossy()`
/// would replace those units and make the recorded temporary path unusable.
fn encode_path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn decode_path_bytes(bytes: &[u8]) -> Option<PathBuf> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Some(PathBuf::from(OsString::from_wide(&units)))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn register_pending_save(data_dir: &Path, temporary: &Path) -> Option<PathBuf> {
    let dir = pending_save_marker_dir(data_dir);
    fs::create_dir_all(&dir).ok()?;
    let marker = pending_save_marker_path(data_dir, temporary);
    fs::write(&marker, encode_path_bytes(temporary)).ok()?;
    Some(marker)
}

/// Removes the crash-recovery marker once a save's temporary file was renamed
/// or removed by the UI thread.
pub(in crate::app) fn clear_pending_save_marker(data_dir: &Path, temporary: &Path) {
    let _ = fs::remove_file(pending_save_marker_path(data_dir, temporary));
}

/// Drops a save receiver that the UI abandoned after the worker had already
/// sent its result, removing any temporary file it reported.
pub(in crate::app) fn discard_abandoned_save_result(
    receiver: &Receiver<SaveResult>,
    data_dir: &Path,
    context: &'static str,
) {
    match receiver.try_recv() {
        Ok(Ok(temporary)) => {
            let _ = fs::remove_file(&temporary);
            clear_pending_save_marker(data_dir, &temporary);
        }
        Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            log::warn!(
                "{context}: abandoned save result was not available after worker acceptance"
            );
        }
    }
}

fn is_managed_temp_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let units: Vec<u16> = name.encode_wide().collect();
    let suffix: Vec<u16> = ".tmp".encode_utf16().collect();
    if units.len() <= suffix.len() || units[units.len() - suffix.len()..] != suffix[..] {
        return false;
    }
    let stem = &units[..units.len() - suffix.len()];
    let dot = u16::from(b'.');
    let decimal = u16::from(b'0')..=u16::from(b'9');
    let mut parts = stem.rsplitn(3, |unit| *unit == dot);
    let (Some(serial), Some(pid), Some(base)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !base.is_empty()
        && !pid.is_empty()
        && !serial.is_empty()
        && pid.iter().all(|unit| decimal.contains(unit))
        && serial.iter().all(|unit| decimal.contains(unit))
}

/// Resolves a marker payload to a cleanup candidate. New markers store
/// lossless UTF-16LE; markers written before that change store the old
/// lossy UTF-8 text, which is still safe to recover when the full path was
/// valid Unicode. Invalid hashes and paths outside the managed naming scheme
/// are rejected by the caller.
fn pending_save_cleanup_path(content: &[u8]) -> Option<PathBuf> {
    let candidate =
        |path: PathBuf| (path.is_absolute() && is_managed_temp_path(&path)).then_some(path);
    if let Some(path) = decode_path_bytes(content).and_then(candidate) {
        return Some(path);
    }
    std::str::from_utf8(content)
        .ok()
        .map(PathBuf::from)
        .and_then(candidate)
}

/// Removes temporary PNG files left behind by a previous process that exited
/// without consuming its save (for example a forced termination). Only paths
/// recorded in our marker directory and matching the managed temp-name pattern
/// are deleted; unrelated files are never touched.
pub(in crate::app) fn cleanup_stale_pending_saves(data_dir: &Path) -> usize {
    let dir = pending_save_marker_dir(data_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut cleaned = 0;
    for entry in entries.flatten() {
        let marker = entry.path();
        if marker.extension().and_then(|extension| extension.to_str()) != Some("marker") {
            continue;
        }
        let content = fs::read(&marker).unwrap_or_default();
        let marker_hash = marker
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| u64::from_str_radix(stem, 16).ok());
        let expected_hash = marker_hash == Some(fnv1a64(&content));
        let temporary = if expected_hash {
            pending_save_cleanup_path(&content)
        } else {
            None
        };
        let Some(temporary) = temporary else {
            let _ = fs::remove_file(&marker);
            continue;
        };
        match fs::remove_file(&temporary) {
            Ok(()) => {
                cleaned += 1;
                let _ = fs::remove_file(&marker);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let _ = fs::remove_file(&marker);
            }
            // Keep the marker if deletion failed for another reason (for
            // example a transient sharing violation) so a later launch retries.
            Err(_) => {}
        }
    }
    let _ = fs::remove_dir(&dir);
    cleaned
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
    let cleaned_saves = cleanup_stale_pending_saves(&context.paths.data_dir);
    if cleaned_saves > 0 {
        log::info!("removed {cleaned_saves} stale temporary save file(s)");
    }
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
    {
        let mut app_state = app.borrow_mut();
        app_state.create_ui(!command.starts_hidden())?;
        app_state.apply_startup_command(command);
    }
    // Startup errors/reminders are queued as effects before the message loop
    // starts; run them once now that the window exists.
    loop {
        let effects = app.borrow_mut().take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            features::shell::run_effect(&app, effect);
        }
    }
    let loop_result = run_message_loop();
    app.borrow_mut().shutdown();
    loop_result.map_err(StartupError::Platform)
}

pub(crate) fn show_startup_error_dialog(title: &str, message: &str) {
    features::dialog::show_startup_error_dialog(title, message);
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
