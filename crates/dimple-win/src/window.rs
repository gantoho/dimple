//! A small native window host with a queued event model.
//!
//! Window procedures never call application handlers directly. They validate
//! Win32 messages and append typed events to a thread-local queue; the message
//! loop drains that queue after `DispatchMessageW` returns. This avoids holding
//! a mutable application borrow while Win32 code (window positioning, menus,
//! dialogs, capture) can enter nested message loops.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use dimple_core::{RectI, SizeU};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_WINDOW, ClientToScreen, EndPaint, GetSysColorBrush, HDC, InvalidateRect,
    PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, ReleaseCapture, SendInput, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_F4, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GUITHREADINFO, GWLP_USERDATA, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetGUIThreadInfo, GetMessageW, GetShellWindow, GetSystemMetrics, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, HTCLIENT, IDC_ARROW, IDI_APPLICATION, IsIconic,
    IsWindow, IsWindowVisible, LoadCursorW, LoadIconW, MSG, PostMessageW, PostQuitMessage,
    PostThreadMessageW, RegisterClassW, SC_CLOSE, SC_MINIMIZE, SHOW_WINDOW_CMD, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_IME_SETCONTEXT,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSCOMMAND, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};
use crate::util::wide_string;

const WINDOW_CLASS_NAME: &str = "DimpleNativeWindow";
/// Private thread message used to wake `GetMessageW` after a window procedure
/// queued an event from a message that was sent rather than posted.
const EVENT_WAKE_MESSAGE: u32 = WM_APP + 0x3F00;

/// The visual/interaction class of a native top-level window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    /// Full-screen opaque overlay; topmost, no taskbar or Alt-Tab entry.
    Overlay,
    /// Per-pixel-alpha pin window; topmost, no taskbar or Alt-Tab entry.
    Pin,
    /// Per-pixel-alpha editor toolbar; topmost, no taskbar or Alt-Tab entry.
    Toolbar,
    /// Always-shown off-screen helper used as the tray menu owner.
    TrayMenuHost,
    /// Ordinary caption window, intended for settings and development spikes.
    Standard,
    /// Fixed-size frameless tray popup with a self-drawn client area (main
    /// control and settings interface, ADR-0008, ADR-0026, ADR-0081); topmost
    /// tool window with no taskbar or Alt-Tab entry.
    Canvas,
    /// Frameless topmost side panel with a self-drawn client area (copy
    /// history, ADR-0033); no taskbar or Alt-Tab entry.
    HistoryPanel,
}

/// Computes the outer window size that yields the requested client size at
/// `dpi` for the given window kind.
pub fn outer_size_for_client(
    kind: WindowKind,
    client_width: i32,
    client_height: i32,
    dpi: u32,
) -> Result<(i32, i32), WinError> {
    if client_width <= 0 || client_height <= 0 {
        return Err(WinError::invalid("client size"));
    }
    let (style, ex_style) = styles_for(kind);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: client_width,
        bottom: client_height,
    };
    // SAFETY: `rect` is a valid in/out RECT and `dpi` is checked to be positive.
    unsafe { AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi.max(96)) }
        .context("AdjustWindowRectExForDpi")?;
    Ok((
        rect.right.saturating_sub(rect.left),
        rect.bottom.saturating_sub(rect.top),
    ))
}

/// Off-screen 1x1 bounds for a helper window that must be visible to own
/// modal UI without ever appearing on screen.
pub fn offscreen_helper_bounds() -> RectI {
    // SAFETY: GetSystemMetrics has no pointer arguments and only reads the
    // virtual-screen origin.
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    // SAFETY: Same contract as above.
    let top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let x = left.saturating_sub(64);
    let y = top.saturating_sub(64);
    RectI::new(x, y, x.saturating_add(1), y.saturating_add(1))
}

/// Creation parameters for a native window.
#[derive(Clone, Copy, Debug)]
pub struct WindowConfig<'a> {
    pub title: &'a str,
    pub bounds: RectI,
    pub kind: WindowKind,
    pub visible: bool,
}

/// Cursor shapes Dimple shows over its own client areas, e.g. while the user
/// adjusts a selection (interaction spec 3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Default,
    Move,
    SizeNwse,
    SizeNesw,
    SizeNs,
    SizeWe,
}

/// Returns the raw handle of the foreground window (0 when unavailable).
pub fn foreground_window_raw() -> isize {
    // SAFETY: Side-effect-free query; the handle is only compared by value.
    unsafe { GetForegroundWindow().0 as isize }
}

/// Returns the current foreground window when it belongs to another process
/// and is a normal app window suitable for receiving a paste shortcut.
///
/// Shell surfaces (tray, desktop, worker windows) and Dimple's own windows
/// are excluded so compact clipboard activation never injects Ctrl+V into
/// Dimple or the taskbar (ADR-0058).
pub fn foreground_paste_target() -> Option<WindowHandle> {
    // SAFETY: All calls are side-effect-free queries on the foreground handle.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut process_id = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        if process_id == 0 || process_id == GetCurrentProcessId() {
            return None;
        }
        if hwnd == GetShellWindow() {
            return None;
        }
        let mut class_name = [0u16; 64];
        let length = GetClassNameW(hwnd, &mut class_name);
        if length > 0 {
            let class = String::from_utf16_lossy(&class_name[..length as usize]);
            if matches!(
                class.as_str(),
                "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW"
            ) {
                return None;
            }
        }
        Some(WindowHandle::from_hwnd(hwnd))
    }
}

/// Screen-space physical rectangle of the focused input caret or focused input
/// control in a foreground window (ADR-0061).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForegroundInputAnchor {
    pub rect: RectI,
    /// True when the rectangle comes from a native caret or an edit-like
    /// control; false for a generic focused child surface.
    pub from_input: bool,
}

/// Returns the screen-space physical rectangle of the focused input caret or
/// focused input control in `target`, used to position the compact clipboard
/// near where text will be entered (ADR-0061).
///
/// A native caret rectangle wins; otherwise the focused child control's window
/// rectangle is used even when it fills most of the target client area (for
/// example a multi-line editor), so an active input field takes precedence over
/// the mouse cursor. Returns `None` only when no caret or focused child control
/// is available.
pub fn foreground_input_anchor(target: WindowHandle) -> Option<ForegroundInputAnchor> {
    // SAFETY: All calls are read-only queries on a live target handle and
    // stack-owned output structures.
    unsafe {
        let hwnd = target.hwnd();
        let thread_id = GetWindowThreadProcessId(hwnd, None);
        if thread_id == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(thread_id, &mut info).is_err() {
            return None;
        }
        if !info.hwndCaret.0.is_null() {
            let caret = info.rcCaret;
            if caret.right > caret.left && caret.bottom > caret.top {
                let mut top_left = POINT {
                    x: caret.left,
                    y: caret.top,
                };
                let mut bottom_right = POINT {
                    x: caret.right,
                    y: caret.bottom,
                };
                if ClientToScreen(info.hwndCaret, &mut top_left).as_bool()
                    && ClientToScreen(info.hwndCaret, &mut bottom_right).as_bool()
                {
                    let rect = RectI::new(
                        top_left.x.min(bottom_right.x),
                        top_left.y.min(bottom_right.y),
                        top_left.x.max(bottom_right.x),
                        top_left.y.max(bottom_right.y),
                    );
                    if rect.width() > 0 && rect.height() > 0 {
                        return Some(ForegroundInputAnchor {
                            rect,
                            from_input: true,
                        });
                    }
                }
            }
        }
        if !info.hwndFocus.0.is_null() {
            let focus_is_target = info.hwndFocus == hwnd;
            let input_control = window_class_name(info.hwndFocus)
                .as_deref()
                .is_some_and(is_input_control_class);
            if (!focus_is_target || input_control)
                && let Some(rect) = window_screen_rect(info.hwndFocus)
            {
                return Some(ForegroundInputAnchor {
                    rect,
                    from_input: input_control,
                });
            }
        }
        None
    }
}

fn window_screen_rect(hwnd: HWND) -> Option<RectI> {
    let mut window_rect = RECT::default();
    // SAFETY: `hwnd` is a live focused control handle owned by a GUI thread;
    // GetWindowRect writes into the stack-owned RECT.
    if unsafe { GetWindowRect(hwnd, &mut window_rect) }.is_err() {
        return None;
    }
    let rect = RectI::new(
        window_rect.left,
        window_rect.top,
        window_rect.right,
        window_rect.bottom,
    );
    (rect.width() > 0 && rect.height() > 0).then_some(rect)
}

fn window_class_name(hwnd: HWND) -> Option<String> {
    let mut class_name = [0u16; 128];
    // SAFETY: `hwnd` is a valid window handle; GetClassNameW writes at most
    // the provided buffer length into the stack-owned array.
    let length = unsafe { GetClassNameW(hwnd, &mut class_name) };

    (length > 0).then(|| String::from_utf16_lossy(&class_name[..length as usize]))
}

fn is_input_control_class(class: &str) -> bool {
    let lower = class.to_ascii_lowercase();
    lower.contains("edit") || lower.contains("scintilla") || lower.contains("textbox")
}

/// Synthesizes a Ctrl+V key chord into the current foreground window.
pub fn send_paste_shortcut() -> Result<(), WinError> {
    let key = |virtual_key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: virtual_key,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    // SAFETY: The input array is valid for its length and SendInput copies it.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(WinError::last_os_error("SendInput(Ctrl+V)"))
    }
}

/// Returns the raw owner handle of the window behind `raw` (0 when none).
pub fn window_owner_raw(raw: isize) -> isize {
    // SAFETY: Side-effect-free query on a handle value.
    unsafe {
        GetWindow(
            HWND(raw as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::GW_OWNER,
        )
        .map(|owner| owner.0 as isize)
        .unwrap_or(0)
    }
}

thread_local! {
    static CURSOR_SHAPE: std::cell::Cell<CursorShape> =
        const { std::cell::Cell::new(CursorShape::Default) };
}

/// Requests `shape` for Dimple's client areas.
///
/// The cursor is applied immediately and re-applied on `WM_SETCURSOR`: the
/// application's hit-testing runs after the mouse move was queued, so waiting
/// for the next `WM_SETCURSOR` alone would lag one move behind.
pub fn set_cursor_shape(shape: CursorShape) {
    CURSOR_SHAPE.with(|current| current.set(shape));
    // SAFETY: Shared system cursor handles; calling `SetCursor` on the UI
    // thread only affects this thread's cursor.
    unsafe {
        let cursor = current_cursor().or_else(|| LoadCursorW(None, IDC_ARROW).ok());
        if let Some(cursor) = cursor {
            SetCursor(Some(cursor));
        }
    }
}

fn current_cursor() -> Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR> {
    use windows::Win32::UI::WindowsAndMessaging::{
        HCURSOR, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    };
    let id = match CURSOR_SHAPE.with(|current| current.get()) {
        CursorShape::Default => return None,
        CursorShape::Move => IDC_SIZEALL,
        CursorShape::SizeNwse => IDC_SIZENWSE,
        CursorShape::SizeNesw => IDC_SIZENESW,
        CursorShape::SizeNs => IDC_SIZENS,
        CursorShape::SizeWe => IDC_SIZEWE,
    };
    // SAFETY: Standard shared system cursors; `id` is a MAKEINTRESOURCE id.
    let cursor: HCURSOR = unsafe { LoadCursorW(None, id) }.ok()?;
    Some(cursor)
}

/// A handle that can be copied and posted to from worker threads.
///
/// Windows handles raw values are process-local; keeping only the integer here
/// avoids exposing `HWND` to feature code while still allowing safe posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowHandle {
    raw: isize,
}

impl WindowHandle {
    fn from_hwnd(hwnd: HWND) -> Self {
        Self {
            raw: hwnd.0 as isize,
        }
    }

    pub(crate) fn hwnd(self) -> HWND {
        HWND(self.raw as *mut c_void)
    }

    /// Raw handle value for the rendering layer, which constructs its own
    /// swap chain from the same HWND.
    pub const fn raw_handle(self) -> isize {
        self.raw
    }

    pub fn is_valid(self) -> bool {
        window_is_valid(self.hwnd())
    }

    pub fn invalidate(self) -> Result<(), WinError> {
        // SAFETY: Invalidating an invalid HWND fails cleanly; ownership stays
        // with the window, not this handle.
        let invalidated = unsafe { InvalidateRect(Some(self.hwnd()), None, false) };
        if invalidated.as_bool() {
            Ok(())
        } else {
            Err(WinError::last_os_error("InvalidateRect"))
        }
    }

    /// Posts an application-defined message (`WM_APP` and above).
    ///
    /// Worker threads use this to wake the UI thread after publishing a result
    /// through a Rust channel; the handler receives it as
    /// [`WindowEventKind::AppMessage`] during normal event dispatch.
    pub fn post_app_message(
        self,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> Result<(), WinError> {
        if message < WM_APP {
            return Err(WinError::invalid("PostMessageW application message"));
        }
        // SAFETY: Posting a message does not dereference the HWND in this
        // thread. The target window may already be gone, in which case the
        // API returns the corresponding error.
        unsafe { PostMessageW(Some(self.hwnd()), message, WPARAM(wparam), LPARAM(lparam)) }
            .context("PostMessageW(WM_APP)")
    }

    pub fn destroy(self) -> Result<(), WinError> {
        if !window_is_valid(self.hwnd()) {
            return Ok(());
        }
        // SAFETY: The handle refers to a live window in this process.
        unsafe { DestroyWindow(self.hwnd()) }.context("DestroyWindow")?;
        Ok(())
    }

    pub fn show(self) {
        show_window_visible(self.hwnd(), SW_SHOW);
    }

    /// Shows a window without taking foreground activation. A toolbar uses
    /// this when it first appears so keyboard shortcuts continue to reach the
    /// capture overlay until the user clicks the toolbar.
    pub fn show_inactive(self) {
        show_window_visible(self.hwnd(), SW_SHOWNOACTIVATE);
    }

    pub fn hide(self) {
        // SAFETY: See `show`; a hidden window does not own any Rust state here.
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
    }

    /// Shows the window, restoring it when it is minimized.
    ///
    /// `SW_SHOW` alone leaves a minimized window minimized, so an iconic
    /// window is restored with `SW_RESTORE` to make it pop back up.
    pub fn show_restored(self) {
        // SAFETY: ShowWindow tolerates stale HWNDs; IsIconic only reads state.
        let iconized = unsafe { IsIconic(self.hwnd()) }.as_bool();
        let command = if iconized { SW_RESTORE } else { SW_SHOW };
        show_window_visible(self.hwnd(), command);
    }

    /// Minimizes the window to the taskbar.
    pub fn minimize(self) {
        // SAFETY: See `show`; a stale HWND is tolerated.
        let _ = unsafe { ShowWindow(self.hwnd(), SW_MINIMIZE) };
    }

    /// Brings this top-level window to the foreground and gives it focus.
    ///
    /// `SetForegroundWindow` is denied when another process holds the
    /// foreground rights (for example after a shell tray click). The standard
    /// remedy is to attach to the current foreground thread's input queue,
    /// retry the activation, and detach again.
    pub fn activate(self) -> bool {
        let hwnd = self.hwnd();
        // SAFETY: Thread/window identities only; the attachment is released
        // before returning.
        unsafe {
            if GetForegroundWindow() == hwnd {
                return true;
            }
            // SAFETY: SetForegroundWindow is a best-effort foreground request.
            if SetForegroundWindow(hwnd).as_bool() {
                return true;
            }
            let foreground = GetForegroundWindow();
            let foreground_thread = if foreground.is_invalid() {
                let shell = GetShellWindow();
                if shell.is_invalid() {
                    0
                } else {
                    GetWindowThreadProcessId(shell, None)
                }
            } else {
                GetWindowThreadProcessId(foreground, None)
            };
            let current_thread = GetCurrentThreadId();
            let attached = foreground_thread != 0
                && foreground_thread != current_thread
                && AttachThreadInput(foreground_thread, current_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let mut activated = SetForegroundWindow(hwnd).as_bool();
            if !activated {
                // When the foreground window already belongs to this thread
                // the direct call can still be refused; raising the window
                // first makes the retry succeed.
                let _ = ShowWindow(hwnd, SW_SHOW);
                activated = SetForegroundWindow(hwnd).as_bool();
            }
            if attached {
                let _ = AttachThreadInput(foreground_thread, current_thread, false);
            }
            activated
        }
    }

    /// Gives keyboard focus to this top-level window.
    ///
    /// The settings window uses this after starting hotkey recording so key
    /// presses go to the window procedure instead of a child button.
    pub fn focus(self) -> Result<(), WinError> {
        // SAFETY: The handle is used as an opaque window identity on this UI
        // thread; an invalid handle fails cleanly.
        unsafe { SetFocus(Some(self.hwnd())) }.context("SetFocus")?;
        Ok(())
    }

    pub fn move_to(self, bounds: RectI) -> Result<(), WinError> {
        if bounds.width() <= 0 || bounds.height() <= 0 {
            return Err(WinError::invalid("SetWindowPos bounds"));
        }
        // SAFETY: The handle is used as an opaque window identity; the call
        // does not dereference Rust memory.
        unsafe {
            SetWindowPos(
                self.hwnd(),
                None,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .context("SetWindowPos")
    }

    /// Moves the window without resizing it. Used for drag gestures where the
    /// layered surface size stays unchanged and only the position changes.
    pub fn move_to_position(self, position: dimple_core::PointI) -> Result<(), WinError> {
        // SAFETY: The handle is used as an opaque window identity; the call
        // does not dereference Rust memory.
        unsafe {
            SetWindowPos(
                self.hwnd(),
                None,
                position.x,
                position.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .context("SetWindowPos")
    }

    pub fn client_size(self) -> Result<SizeU, WinError> {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out-pointer for GetClientRect.
        unsafe { GetClientRect(self.hwnd(), &mut rect) }.context("GetClientRect")?;
        Ok(SizeU::new(
            u32::try_from(rect.right.saturating_sub(rect.left)).unwrap_or(0),
            u32::try_from(rect.bottom.saturating_sub(rect.top)).unwrap_or(0),
        ))
    }

    /// Enables or disables the window for mouse and keyboard input. A modal
    /// GPUI dialog disables its owner while it is open (ADR-0082, ADR-0083).
    pub fn set_enabled(self, enabled: bool) {
        // SAFETY: The handle is an opaque window identity on the UI thread; a
        // stale handle fails cleanly and EnableWindow has no other preconditions.
        unsafe {
            let _ = EnableWindow(self.hwnd(), enabled);
        }
    }

    /// Returns whether this window is currently the foreground window.
    pub fn is_foreground(self) -> bool {
        // SAFETY: GetForegroundWindow only reads the foreground handle.
        unsafe { GetForegroundWindow() == self.hwnd() }
    }

    /// Returns the window DPI, falling back to 96 if the system reports none.
    pub fn dpi(self) -> u32 {
        // SAFETY: GetDpiForWindow reads DPI for a valid HWND; a stale handle
        // returns 0 and does not dereference Rust memory.
        let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
        if dpi == 0 { 96 } else { dpi }
    }
}

/// A typed message delivered to a [`Window`] handler on the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowEvent {
    pub handle: WindowHandle,
    pub kind: WindowEventKind,
}

/// Modifier state captured with a keyboard event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowEventKind {
    Paint,
    Close,
    /// The user asked to minimize the window (SC_MINIMIZE). The application
    /// decides between hiding to the tray and a real taskbar minimize.
    Minimize,
    KeyDown {
        virtual_key: u32,
        modifiers: KeyModifiers,
    },
    /// A key was released; the capture session uses this to refresh Shift
    /// selection constraints and re-close the IME keyboard (ADR-0021).
    KeyUp {
        virtual_key: u32,
        modifiers: KeyModifiers,
    },
    /// The window gained or lost foreground activation.
    Activated {
        active: bool,
    },
    MouseDown {
        x: i32,
        y: i32,
        modifiers: KeyModifiers,
    },
    MouseUp {
        x: i32,
        y: i32,
        modifiers: KeyModifiers,
    },
    MouseDoubleClick {
        x: i32,
        y: i32,
        modifiers: KeyModifiers,
    },
    MouseMove {
        x: i32,
        y: i32,
        modifiers: KeyModifiers,
    },
    /// The pointer left a window that requested leave tracking (toolbar).
    MouseLeave,
    MouseRightUp {
        x: i32,
        y: i32,
        modifiers: KeyModifiers,
    },
    MouseWheel {
        delta: i32,
        modifiers: KeyModifiers,
    },
    Size {
        width: u32,
        height: u32,
    },
    /// Notification from a child control (WM_COMMAND).
    Command {
        control_id: u16,
        notification_code: u16,
    },
    /// The system color/theme or other settings changed (WM_SETTINGCHANGE).
    SettingChanged,
    /// Display topology, resolution, or work area changed.
    DisplayChanged,
    /// Another application (or Dimple itself) changed the system clipboard.
    /// The main window uses this to record external copies in history.
    ClipboardChanged,
    /// The window's monitor DPI changed (WM_DPICHANGED).
    DpiChanged {
        dpi: u32,
    },
    /// A registered global hotkey fired (WM_HOTKEY).
    HotKey {
        id: i32,
    },
    /// An application-defined message (`WM_APP` and above), including tray
    /// callbacks and worker-thread wakeups.
    AppMessage {
        message: u32,
        wparam: usize,
        lparam: isize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoredWindowKind {
    Overlay = 1,
    Pin = 2,
    Standard = 3,
    Toolbar = 4,
    TrayMenuHost = 5,
    Canvas = 6,
    HistoryPanel = 7,
}

impl From<WindowKind> for StoredWindowKind {
    fn from(kind: WindowKind) -> Self {
        match kind {
            WindowKind::Overlay => Self::Overlay,
            WindowKind::Pin => Self::Pin,
            WindowKind::Toolbar => Self::Toolbar,
            WindowKind::TrayMenuHost => Self::TrayMenuHost,
            WindowKind::Standard => Self::Standard,
            WindowKind::Canvas => Self::Canvas,
            WindowKind::HistoryPanel => Self::HistoryPanel,
        }
    }
}

fn stored_window_kind(hwnd: HWND) -> Option<StoredWindowKind> {
    // SAFETY: GWLP_USERDATA is process-owned window storage and is only read
    // from this window's own procedure on the UI thread.
    let value = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    match value {
        1 => Some(StoredWindowKind::Overlay),
        2 => Some(StoredWindowKind::Pin),
        3 => Some(StoredWindowKind::Standard),
        4 => Some(StoredWindowKind::Toolbar),
        5 => Some(StoredWindowKind::TrayMenuHost),
        6 => Some(StoredWindowKind::Canvas),
        7 => Some(StoredWindowKind::HistoryPanel),
        _ => None,
    }
}

type WindowHandler = Box<dyn FnMut(WindowEvent)>;

#[derive(Default)]
struct Runtime {
    handlers: HashMap<isize, WindowHandler>,
    events: VecDeque<WindowEvent>,
    wake_pending: bool,
    modal_depth: u32,
}

thread_local! {
    static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::default());
}

/// A live native window. Dropping it destroys the window and its handler.
pub struct Window {
    hwnd: HWND,
}

impl Window {
    pub fn create(
        config: &WindowConfig<'_>,
        handler: impl FnMut(WindowEvent) + 'static,
    ) -> Result<Self, WinError> {
        Self::create_inner(config, None, handler)
    }

    /// Creates a top-level window owned by another window.
    ///
    /// Owned windows stay above their owner when both are topmost. The capture
    /// toolbar uses this so activating or raising the full-screen overlay never
    /// hides the toolbar during editing.
    pub fn create_owned(
        config: &WindowConfig<'_>,
        owner: WindowHandle,
        handler: impl FnMut(WindowEvent) + 'static,
    ) -> Result<Self, WinError> {
        Self::create_inner(config, Some(owner), handler)
    }

    fn create_inner(
        config: &WindowConfig<'_>,
        owner: Option<WindowHandle>,
        handler: impl FnMut(WindowEvent) + 'static,
    ) -> Result<Self, WinError> {
        let width = config.bounds.width();
        let height = config.bounds.height();
        if width <= 0 || height <= 0 {
            return Err(WinError::invalid("window bounds"));
        }

        let (style, ex_style) = styles_for(config.kind);
        let class_name = wide_string(WINDOW_CLASS_NAME);
        let title = wide_string(config.title);
        let instance: HINSTANCE = module_instance()?;

        ensure_class_registered(instance, &class_name)?;

        // SAFETY: The class has been registered in this process. All pointers
        // passed here point to buffers that outlive the call. The new window
        // starts hidden and no user data pointer is required.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                config.bounds.left,
                config.bounds.top,
                width,
                height,
                owner.map(|owner| owner.hwnd()),
                None,
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW")?;

        // Win11 rounds frameless corners (ADR-0026); the attribute does not
        // exist on Windows 10, where the call fails harmlessly and the window
        // stays square — capability probing, not a hard requirement.
        if matches!(config.kind, WindowKind::Canvas) {
            let preference: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            // SAFETY: The window is valid; the attribute takes a plain value.
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &preference as *const _ as *const _,
                    std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
                )
            };
        }

        let handle = WindowHandle::from_hwnd(hwnd);
        // SAFETY: The window is live and owned by this thread. The stored value
        // is a small enum code read by this window's own procedure for
        // background handling.
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                StoredWindowKind::from(config.kind) as isize,
            )
        };
        register_handler(handle, Box::new(handler));
        if matches!(config.kind, WindowKind::Canvas) {
            // SAFETY: The window is live on the UI thread; Windows releases the
            // listener automatically if the window is destroyed.
            let _ = unsafe { AddClipboardFormatListener(hwnd) };
        }

        let window = Self { hwnd };
        if config.visible {
            window.handle().show();
        }
        Ok(window)
    }

    pub fn handle(&self) -> WindowHandle {
        WindowHandle::from_hwnd(self.hwnd)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let handle = self.handle();
        unregister_handler(handle);
        if window_is_valid(self.hwnd) {
            // SAFETY: Removing a listener that may not be registered is a
            // harmless failure; the window is still live here.
            let _ = unsafe { RemoveClipboardFormatListener(self.hwnd) };
            // SAFETY: The HWND is live and owned by this Window. Destroying it
            // can queue messages, but no handler is registered for them.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Runs the thread's Win32 message loop and dispatches queued window events.
pub fn run_message_loop() -> Result<(), WinError> {
    loop {
        dispatch_pending_events();
        // A nested modal loop (menu, dialog) can consume the wake message
        // without this loop seeing it. Clear the flag once the queue is empty
        // so the next sent-message event posts a fresh wake-up.
        RUNTIME.with(|runtime| {
            runtime.borrow_mut().wake_pending = false;
        });

        let mut message = MSG::default();
        // SAFETY: `message` is a valid MSG buffer and no synchronous error
        // can outlive this call.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == 0 {
            return Ok(());
        }
        if result.0 == -1 {
            return Err(WinError::last_os_error("GetMessageW"));
        }
        if message.hwnd.is_invalid() && message.message == EVENT_WAKE_MESSAGE {
            RUNTIME.with(|runtime| {
                runtime.borrow_mut().wake_pending = false;
            });
            dispatch_pending_events();
            continue;
        }

        // SAFETY: `message` was filled by GetMessageW and remains valid for
        // the translate/dispatch pair.
        unsafe {
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }

        dispatch_pending_events();
    }
}

/// A modal Win32 loop (menu, file dialog) temporarily suspends input delivery
/// to Dimple's own windows while leaving background-task completion messages
/// queued. This is deliberately narrower than clearing the whole event queue:
/// dropping a task completion would strand its pending receiver forever.
pub struct ModalScope;

impl ModalScope {
    pub fn enter() -> Self {
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            // Events queued just before the modal opened are already stale
            // user input; keep task completions and repaints.
            runtime
                .events
                .retain(|event| !is_modal_blocked_event(&event.kind));
            runtime.modal_depth = runtime.modal_depth.saturating_add(1);
        });
        Self
    }
}

impl Drop for ModalScope {
    fn drop(&mut self) {
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.modal_depth = runtime.modal_depth.saturating_sub(1);
        });
    }
}

fn is_modal_blocked_event(kind: &WindowEventKind) -> bool {
    matches!(
        kind,
        WindowEventKind::KeyDown { .. }
            | WindowEventKind::KeyUp { .. }
            | WindowEventKind::MouseDown { .. }
            | WindowEventKind::MouseUp { .. }
            | WindowEventKind::MouseDoubleClick { .. }
            | WindowEventKind::MouseMove { .. }
            | WindowEventKind::MouseLeave
            | WindowEventKind::MouseRightUp { .. }
            | WindowEventKind::MouseWheel { .. }
            | WindowEventKind::HotKey { .. }
            | WindowEventKind::Close
            | WindowEventKind::Minimize
            | WindowEventKind::Command { .. }
            | WindowEventKind::Activated { .. }
    )
}

/// Requests that the current message loop return after draining the current
/// event batch.
pub fn request_quit() {
    // SAFETY: PostQuitMessage posts to the current thread's message queue.
    unsafe {
        PostQuitMessage(0);
    }
}

fn dispatch_pending_events() {
    loop {
        let event = RUNTIME.with(|runtime| runtime.borrow_mut().events.pop_front());
        let Some(event) = event else {
            break;
        };

        // Temporarily remove the handler. If an event handler triggers a
        // nested Win32 message loop, further messages are only queued; they
        // cannot re-enter this handler while it is running.
        let handler =
            RUNTIME.with(|runtime| runtime.borrow_mut().handlers.remove(&event.handle.raw));
        let Some(mut handler) = handler else {
            continue;
        };

        if !event.handle.is_valid() {
            continue;
        }

        let handle = event.handle;
        let outcome = catch_unwind(AssertUnwindSafe(|| handler(event)));
        if outcome.is_err() {
            // A Rust panic must not unwind through a Win32 window procedure.
            // In release builds panic=abort; this guard covers debug builds.
            std::process::abort();
        }

        let still_alive = handle.is_valid();
        if still_alive {
            RUNTIME.with(|runtime| {
                runtime.borrow_mut().handlers.insert(handle.raw, handler);
            });
        }
    }
}

fn register_handler(handle: WindowHandle, handler: WindowHandler) {
    RUNTIME.with(|runtime| {
        runtime.borrow_mut().handlers.insert(handle.raw, handler);
    });
}

fn unregister_handler(handle: WindowHandle) {
    RUNTIME.with(|runtime| {
        runtime.borrow_mut().handlers.remove(&handle.raw);
    });
}

fn queue_event(event: WindowEvent) {
    let queued = RUNTIME
        .try_with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            if runtime.modal_depth > 0 && is_modal_blocked_event(&event.kind) {
                return false;
            }
            // Coalesce consecutive moves for the same window: handlers only
            // depend on the latest cursor position, and a slow paint must not
            // force a backlog of stale positions to be processed one by one.
            if matches!(event.kind, WindowEventKind::MouseMove { .. })
                && let Some(last) = runtime.events.back_mut()
                && last.handle == event.handle
                && matches!(last.kind, WindowEventKind::MouseMove { .. })
            {
                *last = event;
                return true;
            }
            runtime.events.push_back(event);
            true
        })
        .unwrap_or(false);
    if queued {
        wake_message_loop();
    }
}

/// Wakes a thread blocked in `GetMessageW`.
///
/// `GetMessageW` processes messages sent from other threads internally and
/// keeps waiting. Shell tray callbacks arrive this way, so without a posted
/// wake-up message the event queued by the window procedure is not dispatched
/// until an unrelated posted message happens to arrive.
fn wake_message_loop() {
    let should_post = RUNTIME
        .try_with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            if runtime.wake_pending {
                false
            } else {
                runtime.wake_pending = true;
                true
            }
        })
        .unwrap_or(false);
    if !should_post {
        return;
    }
    // SAFETY: Posting a parameterless private thread message only wakes this
    // thread's message retrieval loop; no pointer crosses the call.
    if unsafe {
        PostThreadMessageW(
            GetCurrentThreadId(),
            EVENT_WAKE_MESSAGE,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .is_err()
    {
        let _ = RUNTIME.try_with(|runtime| {
            runtime.borrow_mut().wake_pending = false;
        });
    }
}

fn styles_for(kind: WindowKind) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    match kind {
        WindowKind::Overlay => (WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW),
        WindowKind::Pin => (WS_POPUP, WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW),
        WindowKind::Toolbar => (WS_POPUP, WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW),
        WindowKind::TrayMenuHost => (WS_POPUP, WS_EX_TOOLWINDOW),
        WindowKind::Standard => (WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0)),
        // The main interface is a frameless topmost tray popup (ADR-0026,
        // ADR-0081): no caption, system buttons or title-bar drag, and the
        // tool-window style keeps it out of the taskbar and Alt-Tab. Window
        // actions live in the self-drawn header.
        WindowKind::Canvas => (WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST),
        WindowKind::HistoryPanel => (WS_POPUP, WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW),
    }
}

fn show_window_visible(hwnd: HWND, command: SHOW_WINDOW_CMD) {
    // SAFETY: ShowWindow tolerates stale HWNDs; the owning Window has not been
    // dropped in normal usage.
    let _ = unsafe { ShowWindow(hwnd, command) };
    // SAFETY: IsWindowVisible only reads state. The first ShowWindow call on a
    // never-shown window can honor STARTUPINFO's hidden state even when a
    // different command is passed; SWP_SHOWWINDOW always marks it visible.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        // SAFETY: `hwnd` is the same live window passed to ShowWindow above;
        // SetWindowPos only toggles visibility without moving or resizing it.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }
    // SAFETY: UpdateWindow sends WM_PAINT now if the window is dirty; our
    // window procedure queues a Paint event instead of invoking the handler.
    unsafe {
        let _ = UpdateWindow(hwnd);
    }
}

fn module_instance() -> Result<HINSTANCE, WinError> {
    // SAFETY: A null module name asks for the executable's module handle. The
    // returned handle is process-lifetime and is only converted to HINSTANCE.
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    Ok(module.into())
}

#[allow(clippy::manual_dangling_ptr)]
fn ensure_class_registered(instance: HINSTANCE, class_name: &[u16]) -> Result<(), WinError> {
    // SAFETY: The cursor is a shared system cursor; failure is reported as an
    // error instead of storing an invalid handle.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.context("LoadCursorW")?;
    // SAFETY: The returned brush is a process-lifetime system color brush. It
    // is used only for Standard windows; overlays and pins intercept erasing.
    let background = unsafe { GetSysColorBrush(COLOR_WINDOW) };
    // SAFETY: Resource id 1 is the application icon embedded by build.rs;
    // LoadIconW returns a shared icon handle that must not be destroyed. Fall
    // back to the stock application icon when the resource is unavailable.
    let class_icon = match unsafe { LoadIconW(Some(instance), PCWSTR(1usize as *const u16)) } {
        Ok(icon) => icon,
        Err(_) => {
            // SAFETY: The stock application icon is always available and shared.
            unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
        }
    };

    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hIcon: class_icon,
        hCursor: cursor,
        hbrBackground: background,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..WNDCLASSW::default()
    };

    // SAFETY: `class` and its class-name buffer are alive for this call.
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        // SAFETY: No intervening fallible Rust code runs between the failed
        // RegisterClassW call and this GetLastError read.
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(WinError::api(
                "RegisterClassW",
                windows::core::Error::from_thread(),
            ));
        }
    }
    Ok(())
}

fn window_is_valid(hwnd: HWND) -> bool {
    // SAFETY: IsWindow accepts any handle value and does not dereference it.
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

fn current_key_modifiers() -> KeyModifiers {
    // SAFETY: GetKeyState reads this thread's message-synchronized keyboard
    // state and has no pointer preconditions.
    let pressed = |key: u16| unsafe { GetKeyState(i32::from(key)) < 0 };
    KeyModifiers {
        control: pressed(VK_CONTROL.0),
        alt: pressed(VK_MENU.0),
        shift: pressed(VK_SHIFT.0),
        win: pressed(VK_LWIN.0) || pressed(VK_RWIN.0),
    }
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as usize;
    let x = (raw & 0xFFFF) as u16 as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn validate_paint(hwnd: HWND) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: The window procedure only calls this in response to WM_PAINT.
    // BeginPaint/EndPaint validate the update region without rendering; actual
    // GPU drawing happens when the queued Paint event is dispatched.
    unsafe {
        let _ = BeginPaint(hwnd, &mut paint);
        let _ = EndPaint(hwnd, &paint);
    }
}

fn default_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: This is the default handling for messages this window class does
    // not intercept. All handles are supplied by Windows.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handle = WindowHandle::from_hwnd(hwnd);
    let event = |kind| WindowEvent { handle, kind };

    match message {
        WM_ERASEBKGND => {
            if stored_window_kind(hwnd) == Some(StoredWindowKind::Standard) {
                default_proc(hwnd, message, wparam, lparam)
            } else {
                LRESULT(1)
            }
        }
        WM_PAINT => {
            validate_paint(hwnd);
            queue_event(event(WindowEventKind::Paint));
            LRESULT(0)
        }
        WM_CLOSE => {
            // The application decides whether closing cancels a capture, closes
            // a pin, or exits. Do not let DefWindowProc destroy the window here.
            queue_event(event(WindowEventKind::Close));
            LRESULT(0)
        }
        WM_SYSCOMMAND => {
            // Minimize is an application policy decision (hide to tray vs.
            // taskbar minimize), so it never reaches DefWindowProc directly.
            if (wparam.0 & 0xFFF0) == SC_MINIMIZE as usize {
                queue_event(event(WindowEventKind::Minimize));
                LRESULT(0)
            } else if stored_window_kind(hwnd) == Some(StoredWindowKind::Pin)
                && (wparam.0 & 0xFFF0) == SC_CLOSE as usize
            {
                // Pins close via Alt+Shift+D, double-click, or the context
                // menu; Alt+F4 / SC_CLOSE is ignored (ADR-0054).
                LRESULT(0)
            } else {
                default_proc(hwnd, message, wparam, lparam)
            }
        }
        WM_SETCURSOR => {
            // Client-area cursor is driven by the application (e.g. selection
            // adjustment cursors); everything else falls through.
            let hit_test = (lparam.0 as u32) & 0xFFFF;
            if hit_test == HTCLIENT
                && let Some(cursor) = current_cursor()
            {
                // SAFETY: `cursor` is a shared system cursor handle.
                unsafe { SetCursor(Some(cursor)) };
                return LRESULT(1);
            }
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_IME_SETCONTEXT => {
            // Never let an input method attach to Dimple's own windows (the
            // same mechanism Qt/Snipaste uses): swallowing this message keeps
            // letter keys as plain WM_KEYDOWN instead of pinyin composition
            // (ADR-0021). Text editing runs on a native EDIT popup, which
            // owns its input-method behavior and is unaffected.
            LRESULT(0)
        }
        WM_KEYDOWN => {
            queue_event(event(WindowEventKind::KeyDown {
                virtual_key: wparam.0 as u32,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        WM_KEYUP => {
            queue_event(event(WindowEventKind::KeyUp {
                virtual_key: wparam.0 as u32,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        // A text input (an owned popup EDIT) asks its owner for its colors;
        // paint it transparently in the annotation color so it floats on the
        // frozen screenshot (see `text_input::owner_ctl_color`).
        WM_CTLCOLOREDIT => {
            match crate::text_input::owner_ctl_color(HDC(wparam.0 as *mut core::ffi::c_void)) {
                Some(result) => result,
                None => default_proc(hwnd, message, wparam, lparam),
            }
        }
        WM_SYSKEYDOWN => {
            let virtual_key = wparam.0 as u32;
            let modifiers = current_key_modifiers();
            if stored_window_kind(hwnd) == Some(StoredWindowKind::Pin)
                && virtual_key == VK_F4.0 as u32
                && modifiers.alt
            {
                // Alt+F4 must not close pins (ADR-0054).
                return LRESULT(0);
            }
            queue_event(event(WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            }));
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_ACTIVATE => {
            queue_event(event(WindowEventKind::Activated {
                active: (wparam.0 & 0xFFFF) != 0,
            }));
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_xy(lparam);
            let kind = stored_window_kind(hwnd);
            if message == WM_LBUTTONDBLCLK && kind == Some(StoredWindowKind::Pin) {
                queue_event(event(WindowEventKind::MouseDoubleClick {
                    x,
                    y,
                    modifiers: current_key_modifiers(),
                }));
                return LRESULT(0);
            }
            if matches!(
                kind,
                Some(StoredWindowKind::Canvas | StoredWindowKind::HistoryPanel)
            ) {
                // A self-drawn top-level window has no child controls to take
                // focus, so give it focus explicitly before queueing the click.
                // SAFETY: SetFocus receives the current message's live HWND.
                let _ = unsafe { SetFocus(Some(hwnd)) };
            }
            // SAFETY: SetCapture receives a valid window handle from the
            // current message. The corresponding mouse-up releases capture.
            unsafe {
                SetCapture(hwnd);
            }
            queue_event(event(WindowEventKind::MouseDown {
                x,
                y,
                modifiers: current_key_modifiers(),
            }));
            if message == WM_LBUTTONDBLCLK && kind == Some(StoredWindowKind::Overlay) {
                // The overlay keeps its normal press handling (selection and
                // annotation gestures rely on the second press) and also gets
                // the double-click so text primitives can be re-opened for
                // editing (interaction spec 3.5).
                queue_event(event(WindowEventKind::MouseDoubleClick {
                    x,
                    y,
                    modifiers: current_key_modifiers(),
                }));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: ReleaseCapture takes no arguments; it releases capture
            // owned by this thread.
            unsafe {
                let _ = ReleaseCapture();
            }
            let (x, y) = lparam_xy(lparam);
            queue_event(event(WindowEventKind::MouseUp {
                x,
                y,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if matches!(
                stored_window_kind(hwnd),
                Some(
                    StoredWindowKind::Toolbar
                        | StoredWindowKind::Canvas
                        | StoredWindowKind::HistoryPanel
                        | StoredWindowKind::Pin
                )
            ) {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `tracking` is a valid TRACKMOUSEEVENT for this window.
                // Repeated calls simply refresh the leave request.
                let _ = unsafe { TrackMouseEvent(&mut tracking) };
            }
            let (x, y) = lparam_xy(lparam);
            queue_event(event(WindowEventKind::MouseMove {
                x,
                y,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            queue_event(event(WindowEventKind::MouseLeave));
            LRESULT(0)
        }
        WM_COMMAND => {
            let raw = wparam.0;
            let control_id = (raw & 0xFFFF) as u16;
            let notification_code = ((raw >> 16) & 0xFFFF) as u16;
            queue_event(event(WindowEventKind::Command {
                control_id,
                notification_code,
            }));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            queue_event(event(WindowEventKind::MouseRightUp {
                x,
                y,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            queue_event(event(WindowEventKind::MouseWheel {
                delta,
                modifiers: current_key_modifiers(),
            }));
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            queue_event(event(WindowEventKind::SettingChanged));
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_CLIPBOARDUPDATE => {
            queue_event(event(WindowEventKind::ClipboardChanged));
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            queue_event(event(WindowEventKind::DisplayChanged));
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_DPICHANGED
            if matches!(
                stored_window_kind(hwnd),
                Some(
                    StoredWindowKind::Pin
                        | StoredWindowKind::Overlay
                        | StoredWindowKind::Toolbar
                        | StoredWindowKind::Canvas
                        | StoredWindowKind::HistoryPanel
                )
            ) =>
        {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            queue_event(event(WindowEventKind::DpiChanged { dpi }));
            LRESULT(0)
        }
        WM_SIZE => {
            let result = default_proc(hwnd, message, wparam, lparam);
            let raw = lparam.0 as usize;
            let width = (raw & 0xFFFF) as u32;
            let height = ((raw >> 16) & 0xFFFF) as u32;
            queue_event(event(WindowEventKind::Size { width, height }));
            result
        }
        WM_NCDESTROY => {
            unregister_handler(handle);
            default_proc(hwnd, message, wparam, lparam)
        }
        WM_HOTKEY => {
            queue_event(event(WindowEventKind::HotKey {
                id: wparam.0 as i32,
            }));
            LRESULT(0)
        }
        _ if message >= WM_APP => {
            let is_instance_command = crate::single_instance::is_command_message(message);
            if is_instance_command
                && (!crate::single_instance::is_valid_command(wparam.0 as u32)
                    || !crate::single_instance::is_valid_command_token(lparam.0))
            {
                return LRESULT(0);
            }
            queue_event(event(WindowEventKind::AppMessage {
                message,
                wparam: wparam.0,
                lparam: lparam.0,
            }));
            if is_instance_command {
                LRESULT(crate::single_instance::INSTANCE_COMMAND_ACK)
            } else {
                LRESULT(0)
            }
        }
        _ => default_proc(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_control_classes_are_recognized_for_top_level_focus_anchor() {
        assert!(is_input_control_class("Edit"));
        assert!(is_input_control_class("RichEdit50W"));
        assert!(is_input_control_class("RichEditD2DPT"));
        assert!(is_input_control_class("Scintilla"));
        assert!(is_input_control_class(
            "WindowsForms10.EDIT.app.0.141b42a_r6_ad1"
        ));
        assert!(!is_input_control_class("Chrome_RenderWidgetHostHWND"));
        assert!(!is_input_control_class("Notepad"));
        assert!(!is_input_control_class(""));
    }

    #[test]
    fn mouse_coordinates_are_signed_16_bit_values() {
        let packed = LPARAM(((50u16 as usize) << 16 | 0xFFF6u16 as usize) as isize);
        assert_eq!(lparam_xy(packed), (-10, 50));
    }

    #[test]
    fn modal_scope_blocks_input_but_keeps_task_completions() {
        let before = RUNTIME.with(|runtime| runtime.borrow().modal_depth);
        let handle = WindowHandle { raw: 0x1234 };
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.events.clear();
            runtime.events.push_back(WindowEvent {
                handle,
                kind: WindowEventKind::HotKey { id: 1 },
            });
            runtime.events.push_back(WindowEvent {
                handle,
                kind: WindowEventKind::AppMessage {
                    message: 0x800A,
                    wparam: 0,
                    lparam: 0,
                },
            });
        });
        {
            let _scope = ModalScope::enter();
            let after = RUNTIME.with(|runtime| runtime.borrow().modal_depth);
            assert_eq!(after, before + 1);
            RUNTIME.with(|runtime| {
                let runtime = runtime.borrow();
                assert_eq!(runtime.events.len(), 1);
                assert!(matches!(
                    runtime.events.front().map(|event| &event.kind),
                    Some(WindowEventKind::AppMessage { .. })
                ));
            });
        }
        assert_eq!(RUNTIME.with(|runtime| runtime.borrow().modal_depth), before);
        assert!(is_modal_blocked_event(&WindowEventKind::HotKey { id: 1 }));
        assert!(is_modal_blocked_event(&WindowEventKind::KeyDown {
            virtual_key: 0x41,
            modifiers: KeyModifiers::default(),
        }));
        assert!(!is_modal_blocked_event(&WindowEventKind::AppMessage {
            message: 0x800A,
            wparam: 0,
            lparam: 0,
        }));
        assert!(!is_modal_blocked_event(&WindowEventKind::Paint));
        RUNTIME.with(|runtime| runtime.borrow_mut().events.clear());
    }

    #[test]
    fn queue_event_filters_input_while_modal_scope_is_active() {
        let handle = WindowHandle { raw: 0x4321 };
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.events.clear();
            runtime.modal_depth = 0;
        });
        {
            let _scope = ModalScope::enter();
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::HotKey { id: 7 },
            });
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::KeyDown {
                    virtual_key: 0x41,
                    modifiers: KeyModifiers::default(),
                },
            });
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::MouseDown {
                    x: 1,
                    y: 2,
                    modifiers: KeyModifiers::default(),
                },
            });
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::Close,
            });
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::AppMessage {
                    message: 0x800A,
                    wparam: 0,
                    lparam: 0,
                },
            });
            queue_event(WindowEvent {
                handle,
                kind: WindowEventKind::Paint,
            });
            RUNTIME.with(|runtime| {
                let runtime = runtime.borrow();
                let kinds: Vec<_> = runtime.events.iter().map(|event| &event.kind).collect();
                assert_eq!(kinds.len(), 2);
                assert!(matches!(kinds[0], WindowEventKind::AppMessage { .. }));
                assert!(matches!(kinds[1], WindowEventKind::Paint));
            });
        }
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.events.clear();
            runtime.wake_pending = false;
        });
    }

    #[test]
    fn queue_event_coalesces_consecutive_mouse_moves_per_window() {
        let first = WindowHandle { raw: 0x4321 };
        let second = WindowHandle { raw: 0x5678 };
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.events.clear();
            runtime.modal_depth = 0;
        });
        let mouse_move = |handle, x, y| WindowEvent {
            handle,
            kind: WindowEventKind::MouseMove {
                x,
                y,
                modifiers: KeyModifiers::default(),
            },
        };
        queue_event(mouse_move(first, 1, 1));
        queue_event(mouse_move(first, 2, 2));
        queue_event(mouse_move(second, 3, 3));
        queue_event(WindowEvent {
            handle: first,
            kind: WindowEventKind::MouseDown {
                x: 4,
                y: 4,
                modifiers: KeyModifiers::default(),
            },
        });
        queue_event(mouse_move(first, 5, 5));
        queue_event(mouse_move(first, 6, 6));
        RUNTIME.with(|runtime| {
            let runtime = runtime.borrow();
            let events: Vec<_> = runtime.events.iter().collect();
            assert_eq!(events.len(), 4);
            assert_eq!(events[0].handle, first);
            assert_eq!(
                events[0].kind,
                WindowEventKind::MouseMove {
                    x: 2,
                    y: 2,
                    modifiers: KeyModifiers::default(),
                }
            );
            assert_eq!(events[1].handle, second);
            assert!(matches!(events[2].kind, WindowEventKind::MouseDown { .. }));
            assert_eq!(
                events[3].kind,
                WindowEventKind::MouseMove {
                    x: 6,
                    y: 6,
                    modifiers: KeyModifiers::default(),
                }
            );
        });
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.events.clear();
            runtime.wake_pending = false;
        });
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn owned_window_reports_its_owner() {
        use std::ffi::c_void;
        use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};

        let config = WindowConfig {
            title: "Dimple owner",
            bounds: RectI::new(40, 40, 400, 300),
            kind: WindowKind::Overlay,
            visible: false,
        };
        let owner = Window::create(&config, |_| {}).expect("create owner");
        let owned = Window::create_owned(
            &WindowConfig {
                title: "Dimple owned",
                bounds: RectI::new(60, 60, 260, 120),
                kind: WindowKind::Toolbar,
                visible: false,
            },
            owner.handle(),
            |_| {},
        )
        .expect("create owned");

        let owner_hwnd = HWND(owner.handle().raw_handle() as *mut c_void);
        let owned_hwnd = HWND(owned.handle().raw_handle() as *mut c_void);
        // SAFETY: Both windows are live on this thread and GW_OWNER queries an
        // opaque window relationship without dereferencing Rust memory.
        let actual = unsafe { GetWindow(owned_hwnd, GW_OWNER) }.expect("query owner");
        assert_eq!(actual, owner_hwnd);
    }

    #[test]
    fn canvas_is_a_frameless_topmost_tool_window() {
        let (style, ex_style) = styles_for(WindowKind::Canvas);
        assert_eq!(style.0 & WS_POPUP.0, WS_POPUP.0);
        assert_ne!(ex_style.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ex_style.0 & WS_EX_TOPMOST.0, 0);
        assert_eq!(ex_style.0 & WS_EX_LAYERED.0, 0);
    }

    #[test]
    fn command_id_and_notification_are_split() {
        let wparam = WPARAM((7usize << 16) | 42usize);
        let raw = wparam.0;
        assert_eq!((raw & 0xFFFF) as u16, 42);
        assert_eq!(((raw >> 16) & 0xFFFF) as u16, 7);
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn pin_double_click_is_queued_while_other_windows_keep_mouse_down() {
        use std::ffi::c_void;
        use std::sync::{Arc, Mutex};
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        let pin_events = Arc::new(Mutex::new(Vec::new()));
        let pin_sink = Arc::clone(&pin_events);
        let pin = Window::create(
            &WindowConfig {
                title: "Dimple pin",
                bounds: RectI::new(40, 40, 200, 160),
                kind: WindowKind::Pin,
                visible: false,
            },
            move |event| pin_sink.lock().expect("lock pin events").push(event.kind),
        )
        .expect("create pin window");
        let pin_hwnd = HWND(pin.handle().raw_handle() as *mut c_void);
        // SAFETY: The window is live on this thread; SendMessageW dispatches
        // synchronously to its window procedure and returns the LRESULT.
        unsafe {
            let _ = SendMessageW(pin_hwnd, WM_LBUTTONDBLCLK, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        dispatch_pending_events();
        let events = pin_events.lock().expect("lock pin events");
        assert!(
            events
                .iter()
                .any(|kind| matches!(kind, WindowEventKind::MouseDoubleClick { x: 0, y: 0, .. })),
            "pin did not receive a double-click event: {events:?}"
        );

        let overlay_events = Arc::new(Mutex::new(Vec::new()));
        let overlay_sink = Arc::clone(&overlay_events);
        let overlay = Window::create(
            &WindowConfig {
                title: "Dimple overlay",
                bounds: RectI::new(40, 40, 200, 160),
                kind: WindowKind::Overlay,
                visible: false,
            },
            move |event| {
                overlay_sink
                    .lock()
                    .expect("lock overlay events")
                    .push(event.kind)
            },
        )
        .expect("create overlay window");
        let overlay_hwnd = HWND(overlay.handle().raw_handle() as *mut c_void);
        // SAFETY: The window is live on this thread; SendMessageW dispatches
        // synchronously to its window procedure and returns the LRESULT.
        unsafe {
            let _ = SendMessageW(
                overlay_hwnd,
                WM_LBUTTONDBLCLK,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        dispatch_pending_events();
        let events = overlay_events.lock().expect("lock overlay events");
        assert!(
            events
                .iter()
                .any(|kind| matches!(kind, WindowEventKind::MouseDown { x: 0, y: 0, .. })),
            "non-pin window did not keep mouse-down behavior: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|kind| matches!(kind, WindowEventKind::MouseDoubleClick { x: 0, y: 0, .. })),
            "overlay did not receive the double-click event: {events:?}"
        );
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn display_and_dpi_messages_are_queued_for_overlay_windows() {
        use std::ffi::c_void;
        use std::sync::{Arc, Mutex};
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageW, WM_DISPLAYCHANGE, WM_DPICHANGED,
        };

        for kind in [
            WindowKind::Overlay,
            WindowKind::Toolbar,
            WindowKind::Pin,
            WindowKind::Canvas,
            WindowKind::HistoryPanel,
        ] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&events);
            let window = Window::create(
                &WindowConfig {
                    title: "Dimple display message probe",
                    bounds: RectI::new(0, 0, 64, 64),
                    kind,
                    visible: false,
                },
                move |event| sink.lock().expect("lock events").push(event.kind),
            )
            .expect("create hidden probe window");
            let hwnd = HWND(window.handle().raw_handle() as *mut c_void);
            // SAFETY: The window is live on this thread; WM_DISPLAYCHANGE does
            // not read its parameters and the WM_DPICHANGED handler only reads
            // the low word of wParam.
            unsafe {
                let _ = SendMessageW(hwnd, WM_DISPLAYCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
                let dpi = WPARAM(((120usize) << 16) | 120);
                let _ = SendMessageW(hwnd, WM_DPICHANGED, Some(dpi), Some(LPARAM(0)));
            }
            dispatch_pending_events();
            let recorded = events.lock().expect("lock events");
            assert!(
                recorded
                    .iter()
                    .any(|kind| matches!(kind, WindowEventKind::DisplayChanged)),
                "{kind:?} did not queue DisplayChanged: {recorded:?}"
            );
            assert!(
                recorded
                    .iter()
                    .any(|kind| matches!(kind, WindowEventKind::DpiChanged { dpi: 120 })),
                "{kind:?} did not queue DpiChanged(120): {recorded:?}"
            );
        }
    }
}
