//! Application composition root: App state, shared protocol, startup and feature slices.

#[path = "features/mod.rs"]
mod features;
#[path = "ui/mod.rs"]
mod ui;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use dimple_core::{Bitmap, PointI, RectI};
use dimple_render::{GpuContext, RenderError, encode_png};
use dimple_win::app_ui::{HistoryAction, MainControl, MainTab};
use dimple_win::dialog::DialogIcon;
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::ime::ImeState;
use dimple_win::os::ComApartment;
use dimple_win::single_instance;
use dimple_win::single_instance::SingleInstance;
use dimple_win::theme;
use dimple_win::theme::Theme;
use dimple_win::tray::TrayIcon;
use dimple_win::update::ReleaseInfo;
use dimple_win::window::{Window, WindowHandle, run_message_loop};

use crate::app::features::capture::{CaptureResult, CaptureState, PendingRefinement};
use crate::app::features::editor::{AnnotationTool, TextEditInfo};
use crate::app::features::history::{
    CopyHistory, HistoryBackdrop, HistoryEditState, HistoryKey, HistoryPreviewDrag,
    HistoryPreviewState, HistoryThumbnailEntry, ImageFingerprint, PendingClipboardImage,
    PendingHistoryAnchor, PendingHistoryBackdrop, PendingHistoryCopy, PendingHistoryPreview,
    PendingHistoryThumbnail,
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
    destination: PathBuf,
    cancel_requested: bool,
    close_after_save: bool,
}

enum Effect {
    /// Native system message dialog (ADR-0048).
    Alert {
        title: String,
        message: String,
        icon: DialogIcon,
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
    TrayMenu {
        anchor: Option<(i32, i32)>,
    },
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
    toggle_main_hotkey: Option<HotkeyBinding>,
    toggle_main_hotkey_id: Option<i32>,
    close_pins_hotkey: Option<HotkeyBinding>,
    close_pins_hotkey_id: Option<i32>,
    open_settings_hotkey: Option<HotkeyBinding>,
    open_settings_hotkey_id: Option<i32>,
    /// Persistent hotkey conflict state shown on the hotkey page while the
    /// conflict lasts, including cross-application registration failures
    /// (ADR-0055).
    hotkey_conflicts: [Option<HotkeyConflict>; HOTKEY_FIELD_COUNT],
    /// Vertical scroll offset of the settings page in physical pixels.
    settings_scroll: i32,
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
    /// Whether the in-flight update check was started silently at startup.
    update_check_quiet: bool,
    prepared_update: Option<PreparedUpdate>,
    pending_save: Option<SavingState>,
    pending_pin_clipboard: Option<PendingPinRequest>,
    pending_pin_clipboard_job: Option<JobHandle>,
    pending_pin_copy: Option<PinCopyState>,
    pending_pin_copy_job: Option<JobHandle>,
    pending_pin_save: Option<PendingPinSave>,
    /// One zoom frame rendering per pin. A newer request replaces the queued
    /// target instead of stacking another job, so dragging or wheeling never
    /// builds an unbounded backlog of full-image rescales.
    pending_pin_zoom: HashMap<u64, PendingPinZoom>,
    copy_history: CopyHistory,
    /// Clipboard sequence produced by Dimple's own publish; its clipboard
    /// notification is ignored so history is not reordered (ADR-0056).
    own_clipboard_sequence: Option<u32>,
    pending_clipboard_image: Option<PendingClipboardImage>,
    _history_window: Option<Window>,
    history_handle: Option<WindowHandle>,
    history_visible: bool,
    history_edit: Option<HistoryEditState>,
    /// True while the history window is showing the compact clipboard panel
    /// (ADR-0057).
    history_compact: bool,
    /// Compact mode closes after a row-triggered copy completes.
    history_close_after_copy: bool,
    history_scroll_drag: Option<ScrollbarDrag>,
    settings_scroll_drag: Option<ScrollbarDrag>,
    /// Previously foreground external window that receives Ctrl+V after a
    /// compact clipboard activation copies an entry (ADR-0058).
    history_paste_target: Option<WindowHandle>,
    /// Screen-space focused input caret/control or cursor anchor used to place
    /// the compact clipboard near where text will be entered (ADR-0061).
    history_input_anchor: Option<RectI>,
    history_selected: Option<HistoryKey>,
    history_scroll: usize,
    history_hovered: Option<HistoryAction>,
    history_pressed: Option<HistoryAction>,
    history_backdrop_pressed: bool,
    history_clear_confirm: bool,
    history_status: String,
    history_preview: Option<HistoryPreviewState>,
    pending_history_preview: Option<PendingHistoryPreview>,
    history_preview_zoom: f32,
    history_preview_pan: PointI,
    history_preview_drag: Option<HistoryPreviewDrag>,
    pending_history_copy: Option<PendingHistoryCopy>,
    history_backdrop: Option<HistoryBackdrop>,
    pending_history_backdrop: Option<PendingHistoryBackdrop>,
    pending_history_anchor: Option<PendingHistoryAnchor>,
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

impl App {
    fn new(context: AppContext) -> Result<Self, StartupError> {
        let annotation_color =
            crate::config::normalize_annotation_color(context.config.annotation_color);
        let annotation_width_dip =
            crate::config::normalize_annotation_width(context.config.annotation_width);
        let (annotation_hue, annotation_saturation, annotation_value) =
            argb_to_hsv(annotation_color);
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
            toggle_main_hotkey: None,
            toggle_main_hotkey_id: None,
            close_pins_hotkey: None,
            close_pins_hotkey_id: None,
            open_settings_hotkey: None,
            open_settings_hotkey_id: None,
            hotkey_conflicts: std::array::from_fn(|_| None),
            settings_scroll: 0,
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
            update_check_quiet: false,
            prepared_update: None,
            pending_save: None,
            pending_pin_clipboard: None,
            pending_pin_clipboard_job: None,
            pending_pin_copy: None,
            pending_pin_copy_job: None,
            pending_pin_save: None,
            pending_pin_zoom: HashMap::new(),
            copy_history: CopyHistory::default(),
            own_clipboard_sequence: None,
            pending_clipboard_image: None,
            _history_window: None,
            history_handle: None,
            history_visible: false,
            history_edit: None,
            history_compact: false,
            history_close_after_copy: false,
            history_scroll_drag: None,
            settings_scroll_drag: None,
            history_paste_target: None,
            history_input_anchor: None,
            history_selected: None,
            history_scroll: 0,
            history_hovered: None,
            history_pressed: None,
            history_backdrop_pressed: false,
            history_clear_confirm: false,
            history_status: String::new(),
            history_preview: None,
            pending_history_preview: None,
            history_preview_zoom: 1.0,
            history_preview_pan: PointI::default(),
            history_preview_drag: None,
            pending_history_copy: None,
            history_backdrop: None,
            pending_history_backdrop: None,
            pending_history_anchor: None,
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
            annotation_color,
            annotation_width_dip,
            annotation_hue,
            annotation_saturation,
            annotation_value,
            last_tray_activate: None,
            gpu: None,
            exiting: false,
        })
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
    if let Err(error) = fs::write(&temporary, &png) {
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
    let hash = fnv1a64(temporary.to_string_lossy().as_bytes());
    pending_save_marker_dir(data_dir).join(format!("{hash:016x}.marker"))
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
    fs::write(&marker, temporary.to_string_lossy().as_bytes()).ok()?;
    Some(marker)
}

/// Removes the crash-recovery marker once a save's temporary file was renamed
/// or removed by the UI thread.
pub(in crate::app) fn clear_pending_save_marker(data_dir: &Path, temporary: &Path) {
    let _ = fs::remove_file(pending_save_marker_path(data_dir, temporary));
}

fn is_managed_temp_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".tmp") else {
        return false;
    };
    let mut parts = stem.rsplitn(3, '.');
    let (Some(serial), Some(pid), Some(base)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !base.is_empty()
        && !pid.is_empty()
        && !serial.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && serial.bytes().all(|byte| byte.is_ascii_digit())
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
        if let Ok(content) = fs::read_to_string(&marker) {
            let temporary = PathBuf::from(content.trim());
            if is_managed_temp_path(&temporary) && fs::remove_file(&temporary).is_ok() {
                cleaned += 1;
            }
        }
        let _ = fs::remove_file(&marker);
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

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
