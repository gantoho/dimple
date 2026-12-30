//! Native multi-line text entry for the text annotation tool (interaction
//! spec 3.5).
//!
//! The control is a standard EDIT window so the input method renders its own
//! composition preview and candidate panel (TSF input methods never render
//! that UI for custom-drawn windows) and Chinese IME input, caret, selection,
//! copy/paste and multi-line editing come from the system. The window is
//! color-keyed transparent so the typed text floats on the frozen screenshot
//! in the annotation color without a visible input box. The color key is kept
//! close to the annotation color so anti-aliased glyph edges do not pick up a
//! strong foreign-colored halo. A full-window region keeps every pixel of the
//! input clickable despite the color-key transparency.
//!
//! The input auto-sizes to its content (including an active IME composition)
//! and never soft-wraps: Enter inserts a line break, long lines grow right.
//!
//! A subclass forwards three session-level decisions to the owner window:
//! `MSG_TEXT_COMMIT` (Ctrl+Enter), `MSG_TEXT_CANCEL` (Esc or a right-click
//! without dragging) and `MSG_TEXT_MOVED` (after a right-drag). Commit and
//! cancel are suppressed while an IME composition is active so the input
//! method keeps ownership of these keys.

use dimple_core::{PointI, RectI};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateRectRgn, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CALCRECT, DT_EXPANDTABS, DT_NOPREFIX, DT_SINGLELINE, DeleteObject, DrawTextW,
    FF_DONTCARE, GetDC, GetStockObject, GetTextMetricsW, HBRUSH, HDC, HFONT, HGDIOBJ,
    InvalidateRect, NULL_PEN, OUT_DEFAULT_PRECIS, ReleaseDC, RoundRect, ScreenToClient,
    SelectObject, SetBkColor, SetTextColor, SetWindowRgn, TEXTMETRICW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETRECT, EM_LINESCROLL, EM_SCROLLCARET,
    EM_SETRECTNP, EM_SETSEL,
};
use windows::Win32::UI::Input::Ime::{
    GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_A, VK_CONTROL, VK_DOWN,
    VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_WANTRETURN, GWLP_USERDATA, GWLP_WNDPROC,
    GetClientRect, GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, LWA_COLORKEY, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    WINDOW_STYLE, WM_CAPTURECHANGED, WM_CHAR, WM_CLEAR, WM_CUT, WM_IME_CHAR, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_PASTE, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETFONT, WM_SETTEXT, WM_SIZE, WM_UNDO, WNDPROC, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::error::{WinError, WinResultExt};
use crate::window::WindowHandle;

/// Inset between the text area and the input window edge, in physical pixels.
/// The annotation anchors at the text area, not at the window edge.
pub const TEXT_PADDING: i32 = 3;

/// Posted to the owner window when the user commits the text (Ctrl+Enter).
pub const MSG_TEXT_COMMIT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 20;
/// Posted to the owner window when the user abandons the text (Esc or a
/// right-click without dragging).
pub const MSG_TEXT_CANCEL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 21;
/// Posted after a right-drag move. Low 32 bits of `wparam` carry the new x
/// origin, high 32 bits carry the session message token; `lparam` carries y.
pub const MSG_TEXT_MOVED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 22;
/// Posted to the owner after the search input's text changes.
pub const MSG_SEARCH_CHANGED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 23;
/// Posted to the owner when Enter is pressed in the search input.
pub const MSG_SEARCH_COMMIT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 24;
/// Posted to the owner after the search input loses keyboard focus.
pub const MSG_SEARCH_BLUR: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 25;

/// Posts a search notification carrying the session message token in `lparam`.
///
/// SAFETY: `state` must point to the live subclass state of a search input
/// whose `notify` window remains valid for the posted message.
unsafe fn post_search_notify(state: &SubclassState, message: u32) {
    // SAFETY: The caller guarantees the live state and owner handle.
    let _ = unsafe {
        PostMessageW(
            Some(state.notify),
            message,
            WPARAM(0),
            LPARAM(state.message_token as isize),
        )
    };
}

thread_local! {
    /// Colors of the active text input: (background brush handle, text color,
    /// background color). `WM_CTLCOLOREDIT` is delivered to the input's owner
    /// window (see `owner_ctl_color`), not to the EDIT itself.
    static ACTIVE_COLORS: std::cell::Cell<Option<(usize, u32, u32)>> =
        const { std::cell::Cell::new(None) };
}

/// Paints the active text input in its configured text and background colors.
///
/// Called from the owner window's `WM_CTLCOLOREDIT` handling; returns the
/// brush matching the background (color-keyed for transparent annotation
/// inputs, solid for opaque boxed inputs such as history text editing).
pub(crate) fn owner_ctl_color(hdc: HDC) -> Option<LRESULT> {
    ACTIVE_COLORS.with(|colors| {
        let (brush, text_color, background_color) = colors.get()?;
        // SAFETY: The DC belongs to the control being painted; the brush is
        // owned by the active `TextInput` for the duration of its lifetime.
        unsafe {
            let _ = SetTextColor(hdc, COLORREF(text_color));
            let _ = SetBkColor(hdc, COLORREF(background_color));
        }
        Some(LRESULT(brush as isize))
    })
}

/// Converts an `0xAARRGGBB` annotation color to a GDI `COLORREF`.
fn colorref_from_argb(argb: u32) -> COLORREF {
    let red = (argb >> 16) & 0xFF;
    let green = (argb >> 8) & 0xFF;
    let blue = argb & 0xFF;
    COLORREF(red | (green << 8) | (blue << 16))
}

/// Chooses the color-key behind the text.
///
/// Color-keyed layered windows only make exact key pixels transparent, so
/// anti-aliased glyph edges are blended with the key color. Keeping the key
/// near the annotation color turns that blend into a subtle shade of the same
/// color instead of a visible foreign-colored halo; the fixed offset keeps
/// opaque glyph pixels distinct from the key.
fn key_color_for(colorref: COLORREF) -> COLORREF {
    let red = colorref.0 & 0xFF;
    let green = (colorref.0 >> 8) & 0xFF;
    let blue = (colorref.0 >> 16) & 0xFF;
    let (red, green, blue) = if red.max(green).max(blue) > 80 {
        (
            red.saturating_sub(48),
            green.saturating_sub(48),
            blue.saturating_sub(48),
        )
    } else {
        (
            (red + 96).min(255),
            (green + 96).min(255),
            (blue + 96).min(255),
        )
    };
    COLORREF(red | (green << 8) | (blue << 16))
}

fn normalize_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The formatted text of an EDIT control, normalized to `\n` line breaks.
fn window_text(hwnd: HWND) -> String {
    // SAFETY: The control is live while this function is called.
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = GetWindowTextW(hwnd, &mut buffer);
        let raw = String::from_utf16_lossy(&buffer[..written as usize]);
        normalize_line_breaks(&raw)
    }
}

/// Encodes `text` with CRLF line breaks for `WM_SETTEXT`, NUL-terminated.
fn wide_text_for_edit(text: &str) -> Vec<u16> {
    let normalized = normalize_line_breaks(text);
    let mut wide = Vec::with_capacity(normalized.len() + 1);
    for (index, line) in normalized.split('\n').enumerate() {
        if index > 0 {
            wide.push(b'\r' as u16);
            wide.push(b'\n' as u16);
        }
        wide.extend(line.encode_utf16());
    }
    wide.push(0);
    wide
}

/// Reads the active IME composition string, if any, for sizing.
fn composition_text(hwnd: HWND) -> Vec<u16> {
    // SAFETY: `hwnd` is the live EDIT control; the composition buffer is
    // allocated with the byte count reported by the input method.
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_invalid() {
            return Vec::new();
        }
        let bytes = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0);
        let mut buffer = Vec::new();
        if bytes > 0 {
            buffer.resize((bytes as usize).div_ceil(2), 0);
            let copied = ImmGetCompositionStringW(
                context,
                GCS_COMPSTR,
                Some(buffer.as_mut_ptr().cast()),
                bytes as u32,
            );
            if copied > 0 {
                buffer.truncate((copied as usize) / 2);
            } else {
                buffer.clear();
            }
        }
        let _ = ImmReleaseContext(hwnd, context);
        buffer
    }
}

/// Keeps every input pixel hit-testable despite color-key transparency.
fn apply_full_region(hwnd: HWND, width: i32, height: i32) {
    // SAFETY: The region is freshly created and handed to the window; if the
    // call fails it is still owned here and deleted.
    unsafe {
        let region = CreateRectRgn(0, 0, width.max(1), height.max(1));
        if !region.is_invalid() && SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
}

const MEASURE_FORMAT: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT =
    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
        DT_CALCRECT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_EXPANDTABS.0,
    );

fn measure_width(dc: HDC, buffer: &mut [u16]) -> i32 {
    if buffer.is_empty() {
        return 0;
    }
    let mut rect = RECT::default();
    // SAFETY: `dc` has the text font selected and `buffer` is live.
    unsafe {
        let _ = DrawTextW(dc, buffer, &mut rect, MEASURE_FORMAT);
    }
    (rect.right - rect.left).max(0)
}

/// Resizes the input to fit its current text and IME composition without
/// wrapping, keeping the top-left corner anchored.
fn update_layout(hwnd: HWND, font: HFONT, font_px: i32, composing: bool) {
    // SAFETY: `hwnd` is the live EDIT control; GetDC returns a DC that is
    // released before returning.
    let dc = unsafe { GetDC(Some(hwnd)) };
    if dc.0.is_null() {
        return;
    }
    // SAFETY: `font` is the control's live font and `dc` is valid for this
    // call; the previous object is restored before releasing the DC.
    let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    let mut metrics = TEXTMETRICW::default();
    let has_metrics = if !previous.is_invalid() {
        // SAFETY: The DC has the control's font selected and `metrics` is a
        // valid out-pointer.
        unsafe { GetTextMetricsW(dc, &mut metrics) }.as_bool()
    } else {
        false
    };
    let line_height = if has_metrics {
        (metrics.tmHeight + metrics.tmExternalLeading).max(font_px)
    } else {
        font_px
    };

    let text = window_text(hwnd);
    let mut lines = 0i32;
    let mut max_width = 0i32;
    for line in text.split('\n') {
        lines = lines.saturating_add(1);
        let mut buffer: Vec<u16> = line.encode_utf16().collect();
        max_width = max_width.max(measure_width(dc, &mut buffer));
    }
    if composing {
        let mut buffer = composition_text(hwnd);
        if !buffer.is_empty() {
            // The composition preview grows from the caret; reserving its
            // width on the widest line plus a caret allowance is enough for
            // the control to lay out without clipping.
            let preview = measure_width(dc, &mut buffer);
            max_width = max_width.saturating_add(preview.saturating_add(font_px));
        }
    }
    if !previous.is_invalid() {
        // SAFETY: Restores the DC's original font before releasing the DC.
        unsafe {
            let _ = SelectObject(dc, previous);
        }
    }
    // SAFETY: The DC came from GetDC(Some(hwnd)).
    unsafe {
        let _ = ReleaseDC(Some(hwnd), dc);
    }

    let padding = TEXT_PADDING.max(0);
    let minimum_width = font_px.saturating_mul(2);
    let inner_width = max_width.saturating_add(2).max(minimum_width).max(1);
    let inner_height = line_height
        .saturating_mul(lines.max(1))
        .saturating_add(2)
        .max(1);
    let width = inner_width.saturating_add(padding.saturating_mul(2));
    let height = inner_height.saturating_add(padding.saturating_mul(2));

    let mut current = RECT::default();
    // SAFETY: `current` is a valid out-pointer and the window is live.
    let _ = unsafe { GetWindowRect(hwnd, &mut current) };
    if current.right.saturating_sub(current.left) != width
        || current.bottom.saturating_sub(current.top) != height
    {
        // SAFETY: Resizing keeps the top-left corner and z-order/activation.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
    apply_full_region(hwnd, width, height);

    let mut text_rect = RECT {
        left: padding,
        top: padding,
        right: width.saturating_sub(padding).max(padding + inner_width),
        bottom: height.saturating_sub(padding).max(padding + inner_height),
    };
    // SAFETY: `text_rect` is a valid RECT for the synchronous call; the
    // control is multiline so the formatting rectangle applies.
    unsafe {
        let _ = SendMessageW(
            hwnd,
            EM_SETRECTNP,
            Some(WPARAM(0)),
            Some(LPARAM(std::ptr::addr_of_mut!(text_rect) as isize)),
        );
        let _ = SendMessageW(hwnd, EM_SCROLLCARET, Some(WPARAM(0)), Some(LPARAM(0)));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoxedScrollbarGeometry {
    track_left: i32,
    track_top: i32,
    track_right: i32,
    track_bottom: i32,
    thumb_top: i32,
    thumb_height: i32,
    max_first_line: i32,
}

/// Width of the right-hand gutter reserved for the app-drawn scrollbar. The
/// native EDIT never creates a nonclient scrollbar, so its white classic bar
/// cannot appear regardless of theme or text length.
fn boxed_scrollbar_gutter(font_px: i32) -> i32 {
    (font_px.max(1).saturating_mul(2) / 3).max(10)
}

/// Slim themed scrollbar geometry for the boxed editor. Returns `None` when
/// the wrapped line count fits in the visible line count, which is the single
/// source of truth for both painting and pointer hit testing.
fn boxed_scrollbar_geometry(
    client_width: i32,
    client_height: i32,
    line_height: i32,
    total_lines: i32,
    first_visible: i32,
    font_px: i32,
) -> Option<BoxedScrollbarGeometry> {
    if client_width <= 0
        || client_height <= 0
        || line_height <= 0
        || total_lines <= 0
        || font_px <= 0
    {
        return None;
    }
    let visible_lines = (client_height / line_height).max(1);
    if total_lines <= visible_lines {
        return None;
    }
    let gutter = boxed_scrollbar_gutter(font_px);
    let track_width = ((font_px.saturating_mul(27).saturating_add(50)) / 100)
        .max(3)
        .min((gutter - 2).max(1));
    let inset = (gutter - track_width) / 2;
    let track_left = client_width
        .saturating_sub(inset)
        .saturating_sub(track_width);
    let track_right = track_left.saturating_add(track_width);
    let track_inset = (font_px / 6).max(2);
    let track_top = track_inset;
    let track_bottom = client_height.saturating_sub(track_inset);
    let track_height = track_bottom - track_top;
    if track_height <= 0 || track_right <= track_left || track_left < 0 {
        return None;
    }
    let min_thumb = font_px.saturating_mul(2).max(12).min(track_height);
    let thumb_height = ((track_height as i64 * visible_lines as i64 / total_lines as i64) as i32)
        .max(min_thumb)
        .min(track_height);
    let max_first_line = total_lines - visible_lines;
    let first_visible = first_visible.clamp(0, max_first_line);
    let travel = track_height - thumb_height;
    let thumb_top = track_top
        + if travel > 0 {
            ((travel as i64 * first_visible as i64 + max_first_line as i64 / 2)
                / max_first_line as i64) as i32
        } else {
            0
        };
    Some(BoxedScrollbarGeometry {
        track_left,
        track_top,
        track_right,
        track_bottom,
        thumb_top,
        thumb_height,
        max_first_line,
    })
}

unsafe fn boxed_line_height(hwnd: HWND, state: &SubclassState) -> i32 {
    // SAFETY: `hwnd` and `state.font` belong to the live EDIT control.
    let dc = unsafe { GetDC(Some(hwnd)) };
    if dc.0.is_null() {
        return state.font_px.max(1);
    }
    // SAFETY: The font is selected only for the synchronous metrics query and
    // the previous GDI object is restored before releasing the DC.
    let previous = unsafe { SelectObject(dc, HGDIOBJ(state.font.0)) };
    let mut metrics = TEXTMETRICW::default();
    let has_metrics = if !previous.is_invalid() {
        // SAFETY: The DC has the control's font selected and `metrics` is a
        // valid out-pointer.
        unsafe { GetTextMetricsW(dc, &mut metrics) }.as_bool()
    } else {
        false
    };
    let line_height = if has_metrics {
        (metrics.tmHeight + metrics.tmExternalLeading).max(state.font_px.max(1))
    } else {
        state.font_px.max(1)
    };
    if !previous.is_invalid() {
        // SAFETY: Restores the DC's previous font before releasing it.
        unsafe {
            let _ = SelectObject(dc, previous);
        }
    }
    // SAFETY: The DC came from GetDC(Some(hwnd)).
    unsafe {
        let _ = ReleaseDC(Some(hwnd), dc);
    }
    line_height
}

unsafe fn boxed_scrollbar_for_window(
    hwnd: HWND,
    state: &SubclassState,
) -> Option<BoxedScrollbarGeometry> {
    let mut client = RECT::default();
    // SAFETY: `client` is a valid out-pointer for the live window.
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
        return None;
    }
    // SAFETY: The live multiline EDIT returns its wrapped line count and
    // first visible line for these read-only messages.
    let total_lines =
        unsafe { SendMessageW(hwnd, EM_GETLINECOUNT, Some(WPARAM(0)), Some(LPARAM(0))) }.0 as i32;
    // SAFETY: Same live-control query as above.
    let first_visible = unsafe {
        SendMessageW(
            hwnd,
            EM_GETFIRSTVISIBLELINE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
    }
    .0 as i32;
    // SAFETY: The font metrics query only borrows the live control state.
    let line_height = unsafe { boxed_line_height(hwnd, state) };
    boxed_scrollbar_geometry(
        client.right,
        client.bottom,
        line_height,
        total_lines,
        first_visible,
        state.font_px,
    )
}

/// Keeps the wrapped-text formatting rectangle clear of the right gutter.
/// Called after the control is created and whenever its size changes.
unsafe fn update_boxed_format_rect(hwnd: HWND, state: &SubclassState) {
    if state.auto_size {
        return;
    }
    let mut client = RECT::default();
    // SAFETY: `client` is a valid out-pointer for the live window.
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
        return;
    }
    let mut text_rect = RECT::default();
    // SAFETY: `text_rect` is a valid out-pointer; the EDIT is multiline.
    unsafe {
        let _ = SendMessageW(
            hwnd,
            EM_GETRECT,
            Some(WPARAM(0)),
            Some(LPARAM(std::ptr::addr_of_mut!(text_rect) as isize)),
        );
    }
    let gutter = boxed_scrollbar_gutter(state.font_px);
    let right = client.right.saturating_sub(gutter).max(text_rect.left + 1);
    if text_rect.right == right {
        return;
    }
    text_rect.right = right;
    // SAFETY: The RECT lives for the synchronous EM_SETRECTNP call.
    unsafe {
        let _ = SendMessageW(
            hwnd,
            EM_SETRECTNP,
            Some(WPARAM(0)),
            Some(LPARAM(std::ptr::addr_of_mut!(text_rect) as isize)),
        );
    }
}

unsafe fn invalidate_boxed_scrollbar(hwnd: HWND) {
    // SAFETY: Invalidating a live window with a null rectangle requests only
    // a repaint; no pointer outlives this call.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn scroll_boxed_to_first_line(hwnd: HWND, state: &SubclassState, target_first: i32) {
    // SAFETY: The geometry helper only reads the live control and its state.
    let Some(geometry) = (unsafe { boxed_scrollbar_for_window(hwnd, state) }) else {
        return;
    };
    let target = target_first.clamp(0, geometry.max_first_line);
    // SAFETY: Read the current first visible line from the live control.
    let current = unsafe {
        SendMessageW(
            hwnd,
            EM_GETFIRSTVISIBLELINE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
    }
    .0 as i32;
    let delta = target - current;
    if delta != 0 {
        // SAFETY: EM_LINESCROLL takes the signed vertical delta in lParam.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                EM_LINESCROLL,
                Some(WPARAM(0)),
                Some(LPARAM(delta as isize)),
            );
        }
    }
    // SAFETY: Repaint the live control after scrolling.
    unsafe {
        invalidate_boxed_scrollbar(hwnd);
    }
}

fn boxed_scrollbar_first_line(geometry: &BoxedScrollbarGeometry, pointer_y: i32, grab: i32) -> i32 {
    let travel = geometry
        .track_bottom
        .saturating_sub(geometry.track_top)
        .saturating_sub(geometry.thumb_height);
    if travel <= 0 || geometry.max_first_line <= 0 {
        return 0;
    }
    let top = pointer_y
        .saturating_sub(grab)
        .saturating_sub(geometry.track_top)
        .clamp(0, travel);
    ((top as i64 * geometry.max_first_line as i64 + travel as i64 / 2) / travel as i64) as i32
}

/// Handles an EDIT client click on the app-drawn scrollbar; returns true when
/// the press was consumed so the default text-selection handling is skipped.
unsafe fn start_boxed_scrollbar_drag(
    hwnd: HWND,
    state: &mut SubclassState,
    lparam: LPARAM,
) -> bool {
    // SAFETY: Reading the live control's scrollbar state needs no ownership.
    let Some(geometry) = (unsafe { boxed_scrollbar_for_window(hwnd, state) }) else {
        return false;
    };
    let x = lparam.0 as i32 as i16 as i32;
    let y = (lparam.0 >> 16) as i32 as i16 as i32;
    if x < geometry.track_left
        || x >= geometry.track_right
        || y < geometry.track_top
        || y >= geometry.track_bottom
    {
        return false;
    }
    let on_thumb = y >= geometry.thumb_top && y < geometry.thumb_top + geometry.thumb_height;
    let grab = if on_thumb {
        y - geometry.thumb_top
    } else {
        geometry.thumb_height / 2
    };
    state.boxed_scroll_drag = Some(grab);
    if !on_thumb {
        let target = boxed_scrollbar_first_line(&geometry, y, grab);
        // SAFETY: The live control can scroll to the computed first line.
        unsafe {
            scroll_boxed_to_first_line(hwnd, state, target);
        }
    }
    // SAFETY: Capturing the pointer for the live EDIT keeps drag events here.
    unsafe {
        let _ = SetCapture(hwnd);
        invalidate_boxed_scrollbar(hwnd);
    }
    true
}

unsafe fn drag_boxed_scrollbar(hwnd: HWND, state: &mut SubclassState, lparam: LPARAM) {
    let Some(grab) = state.boxed_scroll_drag else {
        return;
    };
    // SAFETY: Read geometry only; scrolling is sent after the immutable query.
    let Some(geometry) = (unsafe { boxed_scrollbar_for_window(hwnd, state) }) else {
        return;
    };
    let y = (lparam.0 >> 16) as i32 as i16 as i32;
    let target = boxed_scrollbar_first_line(&geometry, y, grab);
    // SAFETY: The pointer is captured and the live control owns the scrollbar.
    unsafe {
        scroll_boxed_to_first_line(hwnd, state, target);
    }
}

unsafe fn draw_boxed_scrollbar_bar(
    dc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: COLORREF,
) {
    if right <= left || bottom <= top {
        return;
    }
    // SAFETY: A plain solid brush is created and released in this function.
    let brush = unsafe { CreateSolidBrush(color) };
    if brush.is_invalid() {
        return;
    }
    // SAFETY: The brush and stock null pen are selected only for the
    // synchronous RoundRect call; both previous objects are restored.
    let previous_brush = unsafe { SelectObject(dc, HGDIOBJ(brush.0)) };
    // SAFETY: The stock null pen is a process-owned GDI object used only to
    // suppress the outline for this synchronous rounded-rectangle draw.
    let null_pen = unsafe { GetStockObject(NULL_PEN) };
    // SAFETY: Select the temporary null pen into the valid live DC.
    let previous_pen = unsafe { SelectObject(dc, null_pen) };
    let radius = ((right - left) / 2).max(1);
    // SAFETY: The DC and rounded rectangle coordinates are valid for this call.
    unsafe {
        let _ = RoundRect(dc, left, top, right, bottom, radius * 2, radius * 2);
    }
    if !previous_pen.is_invalid() {
        // SAFETY: Restores the prior pen before the DC is released.
        unsafe {
            let _ = SelectObject(dc, previous_pen);
        }
    }
    if !previous_brush.is_invalid() {
        // SAFETY: Restores the prior brush before the created brush is freed.
        unsafe {
            let _ = SelectObject(dc, previous_brush);
        }
    }
    // SAFETY: The brush is no longer selected; release its GDI handle.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

unsafe fn draw_boxed_scrollbar(hwnd: HWND, state: &SubclassState) {
    // SAFETY: Geometry and metrics are read from the live control.
    let Some(geometry) = (unsafe { boxed_scrollbar_for_window(hwnd, state) }) else {
        return;
    };
    // SAFETY: The DC is obtained for this live EDIT and released below.
    let dc = unsafe { GetDC(Some(hwnd)) };
    if dc.0.is_null() {
        return;
    }
    // SAFETY: Both rounded bars are drawn into the live DC.
    unsafe {
        draw_boxed_scrollbar_bar(
            dc,
            geometry.track_left,
            geometry.track_top,
            geometry.track_right,
            geometry.track_bottom,
            state.scrollbar_track,
        );
        draw_boxed_scrollbar_bar(
            dc,
            geometry.track_left,
            geometry.thumb_top,
            geometry.track_right,
            geometry.thumb_top + geometry.thumb_height,
            state.scrollbar_thumb,
        );
        let _ = ReleaseDC(Some(hwnd), dc);
    }
}

struct SubclassState {
    original: WNDPROC,
    notify: HWND,
    message_token: usize,
    composing: bool,
    suppress_commit_newline: bool,
    /// Transparent annotation input grows with its content; opaque boxed
    /// inputs keep their caller-provided bounds and scroll instead.
    auto_size: bool,
    /// Single-line opaque search input: no scrollbar, no multiline formatting,
    /// Enter commits and text changes notify the owner.
    search_mode: bool,
    key_brush: HBRUSH,
    font: HFONT,
    font_px: i32,
    scrollbar_track: COLORREF,
    scrollbar_thumb: COLORREF,
    /// Pointer offset inside the scrollbar thumb during a boxed-mode drag.
    boxed_scroll_drag: Option<i32>,
    dragging: bool,
    drag_moved: bool,
    last_mouse: (i32, i32),
}

/// Colors shared by the opaque history-edit box and its app-drawn scrollbar.
#[derive(Clone, Copy, Debug)]
pub struct BoxedInputColors {
    pub text_argb: u32,
    pub background_argb: u32,
    pub scrollbar_track_argb: u32,
    pub scrollbar_thumb_argb: u32,
}

/// A live EDIT window on top of a capture overlay.
pub struct TextInput {
    hwnd: HWND,
    state: *mut SubclassState,
}

impl TextInput {
    /// Creates the transparent input as an owned popup of `parent` and routes
    /// commit/cancel/move events to `notify`. `font_px` is the font size and
    /// `text_color_argb` the `0xAARRGGBB` text color in physical pixels.
    pub fn create(
        parent: WindowHandle,
        bounds: RectI,
        font_px: i32,
        text_color_argb: u32,
        notify: WindowHandle,
        message_token: usize,
    ) -> Result<Self, WinError> {
        // SAFETY: A null module name asks for this executable's module handle,
        // which is process-lifetime and only converted to HINSTANCE.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .context("GetModuleHandleW(text input)")?
            .into();
        let font_px = font_px.max(1);
        let style = WINDOW_STYLE(
            (WS_POPUP | WS_VISIBLE).0
                | (ES_MULTILINE | ES_AUTOHSCROLL | ES_NOHIDESEL | ES_WANTRETURN) as u32,
        );
        // SAFETY: All string pointers are live for the call; `parent` is the
        // popup's owner, keeping the input above the overlay (flip-model swap
        // chains do not compose child windows).
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
                w!("EDIT"),
                w!(""),
                style,
                bounds.left,
                bounds.top,
                bounds.width().max(1),
                bounds.height().max(1),
                Some(parent.hwnd()),
                None,
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW(EDIT)")?;

        // SAFETY: The font parameters are plain values; the handle is owned
        // by the subclass state and deleted on destroy.
        let font = unsafe {
            windows::Win32::Graphics::Gdi::CreateFontW(
                -font_px,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            )
        };
        // SAFETY: The font handle is valid for this control's lifetime.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        let text_color = colorref_from_argb(text_color_argb);
        let key_color = key_color_for(text_color);
        // SAFETY: The brush is a plain GDI object owned by the subclass state.
        let key_brush = unsafe { CreateSolidBrush(key_color) };
        if font.is_invalid() || key_brush.is_invalid() {
            // SAFETY: The window was created just above and is still owned;
            // delete whichever GDI objects were created.
            unsafe {
                if !key_brush.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(key_brush.0));
                }
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                let _ = DestroyWindow(hwnd);
            }
            return Err(WinError::last_os_error("Create text input resources"));
        }
        // SAFETY: The key color is dynamic for this input; keyed-out pixels
        // become fully transparent.
        if let Err(error) = unsafe { SetLayeredWindowAttributes(hwnd, key_color, 0, LWA_COLORKEY) }
        {
            // SAFETY: The window was created above and has no subclass state;
            // release the resources and destroy it on failure.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(key_brush.0));
                let _ = DeleteObject(HGDIOBJ(font.0));
                let _ = DestroyWindow(hwnd);
            }
            return Err(WinError::api(
                "SetLayeredWindowAttributes(text input)",
                error,
            ));
        }

        ACTIVE_COLORS
            .with(|colors| colors.set(Some((key_brush.0 as usize, text_color.0, key_color.0))));

        let state = Box::into_raw(Box::new(SubclassState {
            original: None,
            notify: notify.hwnd(),
            message_token,
            composing: false,
            suppress_commit_newline: false,
            auto_size: true,
            search_mode: false,
            key_brush,
            font,
            font_px,
            scrollbar_track: COLORREF(0),
            scrollbar_thumb: COLORREF(0),
            boxed_scroll_drag: None,
            dragging: false,
            drag_moved: false,
            last_mouse: (0, 0),
        }));
        // SAFETY: GWLP_USERDATA is process-owned storage on a control created
        // here; the replaced window procedure is kept for delegation.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let previous =
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, subclass_proc as *const () as isize);
            if previous == 0 {
                let error = WinError::last_os_error("SetWindowLongPtrW(text input)");
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let key_brush = (*state).key_brush;
                let font = (*state).font;
                drop(Box::from_raw(state));
                let _ = DestroyWindow(hwnd);
                let _ = DeleteObject(HGDIOBJ(key_brush.0));
                let _ = DeleteObject(HGDIOBJ(font.0));
                ACTIVE_COLORS.with(|colors| {
                    if colors
                        .get()
                        .is_some_and(|(brush, _, _)| brush == key_brush.0 as usize)
                    {
                        colors.set(None);
                    }
                });
                return Err(error);
            }
            let previous: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                std::mem::transmute(previous);
            (*state).original = Some(previous);
        }
        update_layout(hwnd, font, font_px, false);
        Ok(Self { hwnd, state })
    }

    /// Creates an opaque, fixed-size multi-line EDIT popup with its own
    /// background and scrollbar, used for re-editing history text without
    /// resizing or exceeding the panel. Commit/cancel shortcuts and IME
    /// behavior match [`TextInput::create`].
    pub fn create_box(
        parent: WindowHandle,
        bounds: RectI,
        font_px: i32,
        colors: BoxedInputColors,
        notify: WindowHandle,
        message_token: usize,
    ) -> Result<Self, WinError> {
        Self::create_opaque(
            parent,
            bounds,
            font_px,
            colors,
            notify,
            message_token,
            false,
        )
    }

    /// Creates an opaque single-line EDIT popup for in-panel search. Text
    /// changes post [`MSG_SEARCH_CHANGED`], Enter posts [`MSG_SEARCH_COMMIT`]
    /// and Esc posts [`MSG_TEXT_CANCEL`]; IME composition and paste work as in
    /// the other native inputs.
    pub fn create_search(
        parent: WindowHandle,
        bounds: RectI,
        font_px: i32,
        colors: BoxedInputColors,
        notify: WindowHandle,
        message_token: usize,
    ) -> Result<Self, WinError> {
        Self::create_opaque(parent, bounds, font_px, colors, notify, message_token, true)
    }

    fn create_opaque(
        parent: WindowHandle,
        bounds: RectI,
        font_px: i32,
        colors: BoxedInputColors,
        notify: WindowHandle,
        message_token: usize,
        search_mode: bool,
    ) -> Result<Self, WinError> {
        // SAFETY: A null module name asks for this executable's module handle,
        // which is process-lifetime and only converted to HINSTANCE.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .context("GetModuleHandleW(text input)")?
            .into();
        let font_px = font_px.max(1);
        let style = if search_mode {
            WINDOW_STYLE((WS_POPUP | WS_VISIBLE).0 | (ES_AUTOHSCROLL | ES_NOHIDESEL) as u32)
        } else {
            WINDOW_STYLE(
                (WS_POPUP | WS_VISIBLE).0
                    | (ES_MULTILINE | ES_AUTOVSCROLL | ES_NOHIDESEL | ES_WANTRETURN) as u32,
            )
        };
        // SAFETY: All string pointers are live for the call; `parent` owns the
        // popup and `bounds` is a fixed physical-pixel rectangle.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("EDIT"),
                w!(""),
                style,
                bounds.left,
                bounds.top,
                bounds.width().max(1),
                bounds.height().max(1),
                Some(parent.hwnd()),
                None,
                Some(instance),
                None,
            )
        }
        .context(if search_mode {
            "CreateWindowExW(EDIT search)"
        } else {
            "CreateWindowExW(EDIT box)"
        })?;

        // SAFETY: The font parameters are plain values; the handle is owned by
        // the subclass state and deleted on destroy.
        let font = unsafe {
            windows::Win32::Graphics::Gdi::CreateFontW(
                -font_px,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            )
        };
        // SAFETY: The font handle is valid for this control's lifetime.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        let text_color = colorref_from_argb(colors.text_argb);
        let background_color = colorref_from_argb(colors.background_argb);
        // SAFETY: The brush is a plain GDI object owned by the subclass state.
        let background_brush = unsafe { CreateSolidBrush(background_color) };
        if font.is_invalid() || background_brush.is_invalid() {
            // SAFETY: The window was created just above and is still owned;
            // delete whichever GDI objects were created.
            unsafe {
                if !background_brush.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(background_brush.0));
                }
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                let _ = DestroyWindow(hwnd);
            }
            return Err(WinError::last_os_error("Create text input box resources"));
        }

        ACTIVE_COLORS.with(|colors| {
            colors.set(Some((
                background_brush.0 as usize,
                text_color.0,
                background_color.0,
            )))
        });

        if search_mode {
            let cue: Vec<u16> = "搜索剪贴板内容"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: The cue string is NUL-terminated and live for the call.
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    0x1501, // EM_SETCUEBANNER
                    Some(WPARAM(1)),
                    Some(LPARAM(cue.as_ptr() as isize)),
                );
            }
        }
        let state = Box::into_raw(Box::new(SubclassState {
            original: None,
            notify: notify.hwnd(),
            message_token,
            composing: false,
            suppress_commit_newline: false,
            auto_size: false,
            search_mode,
            key_brush: background_brush,
            font,
            font_px,
            scrollbar_track: colorref_from_argb(colors.scrollbar_track_argb),
            scrollbar_thumb: colorref_from_argb(colors.scrollbar_thumb_argb),
            boxed_scroll_drag: None,
            dragging: false,
            drag_moved: false,
            last_mouse: (0, 0),
        }));
        // SAFETY: Same subclass installation contract as `create`.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let previous =
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, subclass_proc as *const () as isize);
            if previous == 0 {
                let error = WinError::last_os_error("SetWindowLongPtrW(text input box)");
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let key_brush = (*state).key_brush;
                let font = (*state).font;
                drop(Box::from_raw(state));
                let _ = DestroyWindow(hwnd);
                let _ = DeleteObject(HGDIOBJ(key_brush.0));
                let _ = DeleteObject(HGDIOBJ(font.0));
                ACTIVE_COLORS.with(|colors| {
                    if colors
                        .get()
                        .is_some_and(|(brush, _, _)| brush == key_brush.0 as usize)
                    {
                        colors.set(None);
                    }
                });
                return Err(error);
            }
            let previous: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                std::mem::transmute(previous);
            (*state).original = Some(previous);
        }
        if !search_mode {
            // SAFETY: `state` belongs to the live EDIT and `font` was installed
            // above; the helper only adjusts the multiline formatting rectangle.
            unsafe {
                update_boxed_format_rect(hwnd, &*state);
            }
        }
        Ok(Self { hwnd, state })
    }

    /// The raw window handle, used to recognize the input as a session
    /// window while it is open (interaction spec 3.1).
    pub fn raw_hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Whether this input currently owns keyboard focus.
    pub fn has_focus(&self) -> bool {
        // SAFETY: GetFocus only reads the calling thread's focus window.
        unsafe { GetFocus() == self.hwnd }
    }

    /// The current text as typed by the user, with `\n` line breaks.
    pub fn text(&self) -> String {
        window_text(self.hwnd)
    }

    /// Replaces the control's content and places the caret at the end.
    pub fn set_text(&self, text: &str) -> Result<(), WinError> {
        let wide = wide_text_for_edit(text);
        // SAFETY: The control is live while this struct owns it; the UTF-16
        // buffer is NUL-terminated and lives for the synchronous call.
        unsafe { SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr())) }
            .context("SetWindowTextW(text input)")?;
        // SAFETY: The subclass state lives as long as the control.
        let (font, font_px, composing, auto_size, search_mode) = unsafe {
            let state = &*self.state;
            (
                state.font,
                state.font_px,
                state.composing,
                state.auto_size,
                state.search_mode,
            )
        };
        if auto_size {
            update_layout(self.hwnd, font, font_px, composing);
        } else if !search_mode {
            // SAFETY: The control is live while this struct owns it.
            unsafe {
                invalidate_boxed_scrollbar(self.hwnd);
            }
        }
        // SAFETY: Selects through the end of the text; EM_SETSEL treats -1 as
        // "end of text".
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                EM_SETSEL,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(-1)),
            );
        }
        Ok(())
    }

    /// Moves or resizes the control without activating it or changing its
    /// z-order, e.g. to follow a repositioned host panel.
    pub fn move_to(&self, bounds: RectI) {
        // SAFETY: The control is live while this struct owns it.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                bounds.left,
                bounds.top,
                bounds.width().max(1),
                bounds.height().max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Gives the control keyboard focus and scrolls the caret into view.
    pub fn focus(&self) {
        // SAFETY: The control is live while this struct owns it.
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
            let _ = SendMessageW(self.hwnd, EM_SCROLLCARET, Some(WPARAM(0)), Some(LPARAM(0)));
            invalidate_boxed_scrollbar(self.hwnd);
        }
    }

    /// Focuses the control and places the caret nearest to `screen`, e.g. the
    /// click position that re-opened an existing text primitive.
    pub fn focus_at_screen(&self, screen: PointI) {
        let mut point = POINT {
            x: screen.x,
            y: screen.y,
        };
        // SAFETY: ScreenToClient only reads/writes `point` for the live HWND.
        if unsafe { ScreenToClient(self.hwnd, &mut point) }.as_bool() {
            let packed = (((point.y as u16) as usize) << 16) | (point.x as u16) as usize;
            // SAFETY: EM_CHARFROMPOS packs client coordinates into lParam.
            let result = unsafe {
                SendMessageW(
                    self.hwnd,
                    windows::Win32::UI::Controls::EM_CHARFROMPOS,
                    Some(WPARAM(0)),
                    Some(LPARAM(packed as isize)),
                )
            };
            let index = (result.0 as u32) & 0xFFFF;
            if index != 0xFFFF {
                let index = index as isize;
                // SAFETY: Sets the caret at the character nearest the click.
                unsafe {
                    let _ = SendMessageW(
                        self.hwnd,
                        EM_SETSEL,
                        Some(WPARAM(index as usize)),
                        Some(LPARAM(index)),
                    );
                }
            }
        }
        self.focus();
    }

    /// The current screen rectangle of the input window.
    pub fn bounds(&self) -> Result<RectI, WinError> {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out-pointer and the control is live.
        unsafe { GetWindowRect(self.hwnd, &mut rect) }.context("GetWindowRect(text input)")?;
        Ok(RectI::new(rect.left, rect.top, rect.right, rect.bottom))
    }

    /// Destroys the control and restores the previous window procedure.
    pub fn destroy(mut self) -> Result<(), WinError> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), WinError> {
        if self.state.is_null() {
            return Ok(());
        }
        // SAFETY: `self.state` is non-null and owned by this struct until it is
        // freed below.
        let key_brush = unsafe { (*self.state).key_brush };
        ACTIVE_COLORS.with(|colors| {
            if colors
                .get()
                .is_some_and(|(brush, _, _)| brush == key_brush.0 as usize)
            {
                colors.set(None);
            }
        });
        // SAFETY: Both handles are owned by this struct; the subclass state is
        // freed only after the window no longer references it. The original
        // procedure is restored before destruction so no message reaches the
        // subclass after its state is released.
        unsafe {
            let original = (*self.state).original;
            if let Some(procedure) = original {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_WNDPROC, procedure as usize as isize);
            }
            let result = DestroyWindow(self.hwnd).context("DestroyWindow(text input)");
            let font = (*self.state).font;
            drop(Box::from_raw(self.state));
            self.state = std::ptr::null_mut();
            let _ = DeleteObject(HGDIOBJ(key_brush.0));
            let _ = DeleteObject(HGDIOBJ(font.0));
            result
        }
    }
}

impl Drop for TextInput {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("Dimple failed to release text input: {error}");
        }
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: The state pointer is installed by `TextInput::create` and lives
    // until `TextInput::destroy` restores the original procedure; the
    // delegated calls below use values supplied by the system. The pointer is
    // accessed without holding a reference across calls that can re-enter this
    // procedure (layout sends messages to the same control).
    unsafe {
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SubclassState;
        if state_ptr.is_null() {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        match message {
            WM_IME_STARTCOMPOSITION => {
                (*state_ptr).composing = true;
            }
            WM_IME_ENDCOMPOSITION => {
                (*state_ptr).composing = false;
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                let state = &*state_ptr;
                if state.search_mode {
                    post_search_notify(state, MSG_SEARCH_CHANGED);
                } else if state.auto_size {
                    update_layout(hwnd, state.font, state.font_px, state.composing);
                } else {
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            WM_IME_COMPOSITION => {
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                let state = &*state_ptr;
                if state.search_mode {
                    if wparam.0 & (windows::Win32::UI::Input::Ime::GCS_RESULTSTR.0 as usize) != 0 {
                        post_search_notify(state, MSG_SEARCH_CHANGED);
                    }
                } else if state.auto_size {
                    update_layout(hwnd, state.font, state.font_px, state.composing);
                } else {
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            WM_CHAR => {
                // TranslateMessage queues WM_CHAR before WM_KEYDOWN is
                // dispatched, so the newline from Ctrl+Enter arrives after
                // the commit keydown. Drop exactly that pending newline.
                let suppress = &mut (*state_ptr).suppress_commit_newline;
                if is_suppressed_commit_newline(suppress, wparam.0 as u32) {
                    return LRESULT(0);
                }
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                let state = &*state_ptr;
                if state.search_mode {
                    post_search_notify(state, MSG_SEARCH_CHANGED);
                } else if state.auto_size {
                    update_layout(hwnd, state.font, state.font_px, state.composing);
                } else {
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            WM_KEYUP if wparam.0 as u32 == VK_RETURN.0 as u32 => {
                (*state_ptr).suppress_commit_newline = false;
                return CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
            }
            WM_IME_CHAR | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO | WM_SETTEXT => {
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                if message == WM_SETTEXT && (*state_ptr).search_mode {
                    return result;
                }
                let state = &*state_ptr;
                if state.search_mode {
                    post_search_notify(state, MSG_SEARCH_CHANGED);
                } else if state.auto_size {
                    update_layout(hwnd, state.font, state.font_px, state.composing);
                } else {
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            WM_LBUTTONDOWN if !(*state_ptr).auto_size && !(*state_ptr).search_mode => {
                // SAFETY: The pointer belongs to the live EDIT subclass state
                // for the duration of this synchronous message handler.
                if start_boxed_scrollbar_drag(hwnd, &mut *state_ptr, lparam) {
                    return LRESULT(0);
                }
                return CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
            }
            WM_LBUTTONUP if (*state_ptr).boxed_scroll_drag.is_some() => {
                (*state_ptr).boxed_scroll_drag = None;
                // SAFETY: The pointer was captured for this live EDIT when the
                // scrollbar drag started.
                let _ = ReleaseCapture();
                invalidate_boxed_scrollbar(hwnd);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED if (*state_ptr).boxed_scroll_drag.is_some() => {
                (*state_ptr).boxed_scroll_drag = None;
                invalidate_boxed_scrollbar(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if (*state_ptr).boxed_scroll_drag.is_some() => {
                // SAFETY: The pointer belongs to the live EDIT subclass state
                // for the duration of this synchronous message handler.
                drag_boxed_scrollbar(hwnd, &mut *state_ptr, lparam);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL if !(*state_ptr).auto_size && !(*state_ptr).search_mode => {
                // No native scrollbar is present, so the boxed editor owns
                // wheel scrolling and routes it through the same line-scroll
                // primitive used by keyboard navigation and thumb dragging.
                let delta = (wparam.0 >> 16) as u16 as i16 as i32;
                let steps = delta / 120;
                if steps != 0 {
                    // SAFETY: EM_LINESCROLL takes a signed vertical delta in
                    // lParam; the target is the live multiline EDIT.
                    let _ = SendMessageW(
                        hwnd,
                        EM_LINESCROLL,
                        Some(WPARAM(0)),
                        Some(LPARAM((-steps * 3) as isize)),
                    );
                }
                invalidate_boxed_scrollbar(hwnd);
                return LRESULT(0);
            }
            WM_PAINT => {
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                if !(*state_ptr).auto_size && !(*state_ptr).search_mode {
                    // SAFETY: The subclass state still belongs to this live
                    // EDIT; the custom bar overlays only the right gutter.
                    draw_boxed_scrollbar(hwnd, &*state_ptr);
                }
                return result;
            }
            WM_SIZE => {
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                if !(*state_ptr).auto_size && !(*state_ptr).search_mode {
                    // SAFETY: The live state supplies the font and fixed
                    // control metrics used to keep the gutter clear.
                    update_boxed_format_rect(hwnd, &*state_ptr);
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            // Right-dragging the input moves it over the frozen screenshot; a
            // right-click without dragging cancels the edit (interaction spec
            // 3.5/3.6). Opaque boxed inputs keep the default EDIT behavior.
            WM_RBUTTONDOWN if (*state_ptr).auto_size => {
                (*state_ptr).dragging = true;
                (*state_ptr).drag_moved = false;
                (*state_ptr).last_mouse = (
                    lparam.0 as i32 as i16 as i32,
                    (lparam.0 >> 16) as i32 as i16 as i32,
                );
                let _ = SetCapture(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if (*state_ptr).dragging => {
                let x = lparam.0 as i32 as i16 as i32;
                let y = (lparam.0 >> 16) as i32 as i16 as i32;
                let (last_x, last_y) = (*state_ptr).last_mouse;
                let (dx, dy) = (x - last_x, y - last_y);
                if dx != 0 || dy != 0 {
                    (*state_ptr).last_mouse = (x, y);
                    (*state_ptr).drag_moved = true;
                    let mut rect = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rect);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left + dx,
                        rect.top + dy,
                        0,
                        0,
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE,
                    );
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP if (*state_ptr).dragging => {
                (*state_ptr).dragging = false;
                let moved = (*state_ptr).drag_moved;
                let _ = ReleaseCapture();
                if moved {
                    let mut rect = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rect);
                    let _ = PostMessageW(
                        Some((*state_ptr).notify),
                        MSG_TEXT_MOVED,
                        WPARAM(
                            ((*state_ptr).message_token as u32 as usize) << 32
                                | rect.left as u32 as usize,
                        ),
                        LPARAM(rect.top as isize),
                    );
                } else {
                    let _ = PostMessageW(
                        Some((*state_ptr).notify),
                        MSG_TEXT_CANCEL,
                        WPARAM(0),
                        LPARAM((*state_ptr).message_token as isize),
                    );
                }
                return LRESULT(0);
            }
            WM_KILLFOCUS if (*state_ptr).search_mode => {
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                post_search_notify(&*state_ptr, MSG_SEARCH_BLUR);
                return result;
            }
            WM_KEYDOWN => {
                let key = wparam.0 as u32;
                if (*state_ptr).search_mode && !(*state_ptr).composing {
                    if key == VK_ESCAPE.0 as u32 {
                        post_search_notify(&*state_ptr, MSG_TEXT_CANCEL);
                        return LRESULT(0);
                    }
                    if key == VK_RETURN.0 as u32 {
                        post_search_notify(&*state_ptr, MSG_SEARCH_COMMIT);
                        return LRESULT(0);
                    }
                    if key == VK_UP.0 as u32 || key == VK_DOWN.0 as u32 {
                        // SAFETY: The parent is the history panel for search
                        // inputs; forwarding navigation lets the result list
                        // move while the native EDIT keeps focus and IME.
                        if let Ok(parent) = GetParent(hwnd)
                            && !parent.is_invalid()
                        {
                            let _ = PostMessageW(
                                Some(parent),
                                WM_KEYDOWN,
                                WPARAM(key as usize),
                                lparam,
                            );
                        }
                        return LRESULT(0);
                    }
                }
                if !(*state_ptr).composing {
                    if key == VK_ESCAPE.0 as u32 {
                        let _ = PostMessageW(
                            Some((*state_ptr).notify),
                            MSG_TEXT_CANCEL,
                            WPARAM(0),
                            LPARAM((*state_ptr).message_token as isize),
                        );
                        return LRESULT(0);
                    }
                    // SAFETY: GetKeyState reads this thread's message-
                    // synchronized keyboard state.
                    let control_down = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
                    if control_down && key == VK_A.0 as u32 {
                        let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                        return LRESULT(0);
                    }
                    if key == VK_RETURN.0 as u32 && control_down {
                        (*state_ptr).suppress_commit_newline = true;
                        let _ = PostMessageW(
                            Some((*state_ptr).notify),
                            MSG_TEXT_COMMIT,
                            WPARAM(0),
                            LPARAM((*state_ptr).message_token as isize),
                        );
                        return LRESULT(0);
                    }
                }
                let result = CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam);
                let state = &*state_ptr;
                if state.auto_size {
                    if !state.composing {
                        update_layout(hwnd, state.font, state.font_px, false);
                    }
                } else if !state.search_mode {
                    invalidate_boxed_scrollbar(hwnd);
                }
                return result;
            }
            _ => {}
        }
        // SAFETY: `original` is the procedure replaced during subclassing.
        CallWindowProcW((*state_ptr).original, hwnd, message, wparam, lparam)
    }
}

fn is_suppressed_commit_newline(suppress: &mut bool, ch: u32) -> bool {
    if !*suppress {
        return false;
    }
    *suppress = false;
    matches!(ch, 0x0A | 0x0D)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_newline_is_suppressed_once() {
        let mut suppress = false;
        assert!(!is_suppressed_commit_newline(&mut suppress, 0x0D));
        suppress = true;
        assert!(is_suppressed_commit_newline(&mut suppress, 0x0D));
        assert!(!suppress);
        assert!(!is_suppressed_commit_newline(&mut suppress, 0x0D));

        suppress = true;
        assert!(is_suppressed_commit_newline(&mut suppress, 0x0A));
        suppress = true;
        assert!(!is_suppressed_commit_newline(&mut suppress, 'a' as u32));
        assert!(!suppress);
    }

    #[test]
    fn key_color_stays_distinct_from_text_color() {
        for color in [0xFFFF0000, 0xFFFFFFFF, 0xFF000000, 0xFF808080, 0xFF00FFFE] {
            let text = colorref_from_argb(color);
            let key = key_color_for(text);
            assert_ne!(text, key, "key must not erase solid glyph pixels");
        }
    }

    #[test]
    fn edit_text_line_breaks_are_normalized_both_ways() {
        assert_eq!(normalize_line_breaks("one\r\ntwo\r\n"), "one\ntwo\n");
        assert_eq!(normalize_line_breaks("lone\rcr"), "lone\ncr");
        let wide = wide_text_for_edit("one\ntwo");
        let decoded: String = wide[..wide.len() - 1]
            .iter()
            .map(|unit| char::from_u32(*unit as u32).unwrap_or('?'))
            .collect();
        assert_eq!(decoded, "one\r\ntwo");
    }

    #[test]
    fn boxed_scrollbar_is_hidden_until_wrapped_content_overflows() {
        let line_height = 22;
        let client_height = 220;
        // Ten visible lines: exactly fitting content needs no scrollbar.
        assert!(boxed_scrollbar_geometry(320, client_height, line_height, 10, 0, 15).is_none());
        let overflowing = boxed_scrollbar_geometry(320, client_height, line_height, 30, 0, 15)
            .expect("overflowing wrapped text needs a scrollbar");
        assert!(overflowing.track_left >= 0);
        assert!(overflowing.track_right <= 320);
        assert!(overflowing.track_bottom > overflowing.track_top);
        assert_eq!(overflowing.thumb_top, overflowing.track_top);
        assert!(overflowing.thumb_height < overflowing.track_bottom - overflowing.track_top);

        let at_bottom = boxed_scrollbar_geometry(320, client_height, line_height, 30, 999, 15)
            .expect("overflowing wrapped text needs a scrollbar");
        assert_eq!(
            at_bottom.thumb_top + at_bottom.thumb_height,
            at_bottom.track_bottom
        );

        let half_height = 110;
        assert!(boxed_scrollbar_geometry(320, half_height, line_height, 10, 0, 15).is_some());
        assert!(boxed_scrollbar_geometry(320, half_height, line_height, 5, 0, 15).is_none());
    }

    #[test]
    fn boxed_scrollbar_pointer_mapping_spans_the_scroll_range() {
        let geometry =
            boxed_scrollbar_geometry(320, 220, 22, 30, 0, 15).expect("overflowing geometry");
        let grab = geometry.thumb_height / 2;
        assert_eq!(
            boxed_scrollbar_first_line(&geometry, geometry.track_top + grab, grab),
            0
        );
        assert_eq!(
            boxed_scrollbar_first_line(&geometry, geometry.track_bottom - grab, grab),
            geometry.max_first_line
        );
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn text_input_grows_with_content_without_wrapping() {
        use crate::window::{Window, WindowConfig, WindowKind};

        let owner = Window::create(
            &WindowConfig {
                title: "Dimple text input test",
                bounds: RectI::new(40, 40, 640, 480),
                kind: WindowKind::Overlay,
                visible: false,
            },
            |_| {},
        )
        .expect("create owner window");
        let input = TextInput::create(
            owner.handle(),
            RectI::new(100, 100, 200, 100),
            24,
            0xFFFF3B30,
            owner.handle(),
            0,
        )
        .expect("create text input");
        let initial = input.bounds().expect("initial bounds");
        assert_eq!(input.text(), "");

        input.set_text("你好世界\nsecond").expect("set text");
        assert_eq!(input.text(), "你好世界\nsecond");
        let expanded = input.bounds().expect("expanded bounds");
        assert_eq!(expanded.left, initial.left);
        assert_eq!(expanded.top, initial.top);
        assert!(
            expanded.width() > initial.width(),
            "single lines must grow right instead of wrapping: {initial:?} -> {expanded:?}"
        );
        assert!(
            expanded.height() > initial.height() + 20,
            "newlines must grow the input downward: {initial:?} -> {expanded:?}"
        );

        input.set_text("a\r\nb").expect("normalize input");
        assert_eq!(input.text(), "a\nb");

        input.destroy().expect("destroy text input");
    }
}
