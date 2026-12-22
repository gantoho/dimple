//! Bounded UI Automation snapshot of panel-like regions inside a window.
//!
//! ADR-0030: called only from the fixed single-thread UIA worker so the UI
//! thread never blocks on cross-process COM. Results are screen physical pixel
//! rectangles clipped to the frozen top-level window bounds.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use dimple_core::RectI;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTreeWalker,
    UIA_CONTROLTYPE_ID, UIA_DataGridControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_ListControlTypeId, UIA_MenuBarControlTypeId,
    UIA_PaneControlTypeId, UIA_StatusBarControlTypeId, UIA_TableControlTypeId,
    UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
use windows::core::Interface;

use crate::error::{WinError, WinResultExt};
use crate::window_regions::{is_cloaked, window_bounds};

/// Elements smaller than this in either axis are rows/labels, not panels.
const MIN_ELEMENT_EDGE: i32 = 32;
const MAX_DEPTH: u32 = 16;
const MAX_ELEMENTS: usize = 500;
const TIME_BUDGET: Duration = Duration::from_millis(2000);
const CONNECTION_TIMEOUT_MS: u32 = 1_000;
const TRANSACTION_TIMEOUT_MS: u32 = 2_000;
const QUERY_ATTEMPTS: usize = 3;
const RETRY_DELAY: Duration = Duration::from_millis(200);

/// Container and content-area control types selectable as finer regions.
const ACCEPTED_CONTROL_TYPES: &[UIA_CONTROLTYPE_ID] = &[
    UIA_PaneControlTypeId,
    UIA_GroupControlTypeId,
    UIA_DocumentControlTypeId,
    UIA_ListControlTypeId,
    UIA_TreeControlTypeId,
    UIA_TableControlTypeId,
    UIA_DataGridControlTypeId,
    UIA_ToolBarControlTypeId,
    UIA_StatusBarControlTypeId,
    UIA_MenuBarControlTypeId,
    UIA_EditControlTypeId,
];

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: this guard owns the successful CoInitializeEx call on this
        // thread and is the only path that uninitializes COM here.
        unsafe { CoUninitialize() };
    }
}

/// Collects visible panel-like subregions inside `window` in screen physical
/// pixels, clipped to `expected_bounds` (the bounds frozen at capture time).
///
/// Returns an empty list when the window cannot be queried, its live bounds no
/// longer match the frozen snapshot, the time/element budget is exhausted, or
/// `cancelled` turns true. Any error only degrades to whole-window selection.
pub fn window_subregions(
    window: isize,
    expected_bounds: RectI,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<RectI>, WinError> {
    if window == 0 || cancelled() {
        return Ok(Vec::new());
    }
    let hwnd = HWND(window as *mut core::ffi::c_void);
    if !window_still_matches(hwnd, expected_bounds) {
        return Ok(Vec::new());
    }

    // SAFETY: `None` requests a fresh MTA COM apartment for this worker thread.
    let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED | COINIT_DISABLE_OLE1DDE) };
    result.ok().context("CoInitializeEx")?;
    let _guard = ComGuard;

    let automation = create_automation()?;
    // SAFETY: `automation` is a live IUIAutomation instance on this thread.
    let walker = unsafe { automation.ControlViewWalker() }.context("ControlViewWalker")?;

    let mut budget = Budget::new();
    let mut subregions = Vec::new();
    for attempt in 0..QUERY_ATTEMPTS {
        if attempt > 0 && !pause_before_retry(&budget, &cancelled) {
            break;
        }
        if !window_still_matches(hwnd, expected_bounds) {
            return Ok(Vec::new());
        }
        // SAFETY: hwnd comes from the capture snapshot; the call only reads the
        // window's accessibility provider and is bounded by COM timeouts.
        let root = unsafe { automation.ElementFromHandle(hwnd) }.context("ElementFromHandle")?;
        subregions = collect_subregions(&walker, &root, expected_bounds, &mut budget, &cancelled);
        if !subregions.is_empty() || budget.exhausted(&cancelled) {
            break;
        }
        // Some Chromium/Electron windows build their accessibility tree
        // asynchronously: the first query only sees shallow placeholder panes,
        // and the populated tree appears shortly afterwards.
    }
    if cancelled() || !window_still_matches(hwnd, expected_bounds) {
        return Ok(Vec::new());
    }
    Ok(subregions)
}

fn pause_before_retry(budget: &Budget, cancelled: &impl Fn() -> bool) -> bool {
    let now = Instant::now();
    if now >= budget.deadline || cancelled() {
        return false;
    }
    let until = (now + RETRY_DELAY).min(budget.deadline);
    while Instant::now() < until {
        if cancelled() {
            return false;
        }
        let remaining = until.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
    !cancelled() && Instant::now() < budget.deadline
}

fn create_automation() -> Result<IUIAutomation, WinError> {
    // SAFETY: CUIAutomation is a registered in-process COM class; no interface
    // pointer is passed in and the returned interface is owned by this thread.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .context("CoCreateInstance(CUIAutomation)")?;
    // IUIAutomation2 is Windows 8+; when missing the module's own element and
    // time budgets still bound the walk.
    if let Ok(automation2) = automation.cast::<IUIAutomation2>() {
        // SAFETY: best-effort timeout tuning on a live IUIAutomation2.
        unsafe {
            let _ = automation2.SetConnectionTimeout(CONNECTION_TIMEOUT_MS);
            let _ = automation2.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS);
        }
    }
    Ok(automation)
}

fn window_still_matches(hwnd: HWND, expected_bounds: RectI) -> bool {
    // SAFETY: hwnd is a captured window handle queried read-only; failure or a
    // destroyed window simply treats the snapshot as stale.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return false;
    }
    if is_cloaked(hwnd) {
        return false;
    }
    window_bounds(hwnd) == Some(expected_bounds)
}

struct Budget {
    processed: usize,
    deadline: Instant,
}

impl Budget {
    fn new() -> Self {
        Self {
            processed: 0,
            deadline: Instant::now() + TIME_BUDGET,
        }
    }

    fn exhausted(&self, cancelled: &impl Fn() -> bool) -> bool {
        self.processed >= MAX_ELEMENTS || Instant::now() >= self.deadline || cancelled()
    }
}

fn collect_subregions(
    walker: &IUIAutomationTreeWalker,
    root: &IUIAutomationElement,
    window_bounds: RectI,
    budget: &mut Budget,
    cancelled: &impl Fn() -> bool,
) -> Vec<RectI> {
    let mut queue: VecDeque<(IUIAutomationElement, u32)> = VecDeque::new();
    queue.push_back((root.clone(), 0));
    let mut regions: Vec<RectI> = Vec::new();

    while let Some((element, depth)) = queue.pop_front() {
        if budget.exhausted(cancelled) {
            break;
        }
        budget.processed += 1;

        if depth > 0
            && let Some(region) = element_region(&element, window_bounds)
            && !regions.contains(&region)
        {
            regions.push(region);
        }
        if depth >= MAX_DEPTH {
            continue;
        }

        // SAFETY: walker and element are live COM interfaces in the current
        // apartment; a failing child query ends this branch.
        let Ok(first_child) = (unsafe { walker.GetFirstChildElement(&element) }) else {
            continue;
        };
        let mut child = first_child;
        loop {
            if budget.exhausted(cancelled) || budget.processed + queue.len() >= MAX_ELEMENTS {
                break;
            }
            // SAFETY: `child` is a live element returned by the walker;
            // fetching the next sibling is read-only.
            let next = unsafe { walker.GetNextSiblingElement(&child) }.ok();
            queue.push_back((child, depth + 1));
            match next {
                Some(sibling) => child = sibling,
                None => break,
            }
        }
    }

    regions
}

fn element_region(element: &IUIAutomationElement, window_bounds: RectI) -> Option<RectI> {
    // SAFETY: read-only property queries on a live element; unreadable
    // elements are skipped as unavailable.
    let offscreen = unsafe { element.CurrentIsOffscreen() }
        .map(|value| value.as_bool())
        .unwrap_or(true);
    if offscreen {
        return None;
    }
    // SAFETY: read-only property query on a live element.
    let control_type = unsafe { element.CurrentControlType() }.ok()?;
    if !is_accepted_control_type(control_type) {
        return None;
    }
    // SAFETY: read-only property query on a live element.
    let rect = unsafe { element.CurrentBoundingRectangle() }.ok()?;
    let bounds = RectI::new(rect.left, rect.top, rect.right, rect.bottom);
    let region = accepted_region(bounds, window_bounds)?;
    // Bars must actually span horizontally: reject small square proxies such
    // as the title-bar system menu that some window classes expose as MenuBar.
    if is_bar_control_type(control_type) && region.width() < region.height().saturating_mul(2) {
        return None;
    }
    Some(region)
}

fn is_accepted_control_type(control_type: UIA_CONTROLTYPE_ID) -> bool {
    ACCEPTED_CONTROL_TYPES.contains(&control_type)
}

fn is_bar_control_type(control_type: UIA_CONTROLTYPE_ID) -> bool {
    control_type == UIA_ToolBarControlTypeId
        || control_type == UIA_StatusBarControlTypeId
        || control_type == UIA_MenuBarControlTypeId
}

/// Clips an element rectangle to the frozen window bounds and rejects regions
/// that are too small, equal to the whole window, or invalid.
fn accepted_region(bounds: RectI, window_bounds: RectI) -> Option<RectI> {
    let clipped = bounds.intersect(&window_bounds)?;
    if clipped.width() < MIN_ELEMENT_EDGE || clipped.height() < MIN_ELEMENT_EDGE {
        return None;
    }
    if clipped == window_bounds {
        return None;
    }
    Some(clipped)
}

#[cfg(test)]
mod tests {
    use dimple_core::PointI;

    use super::*;

    #[test]
    fn accepts_container_and_content_control_types_only() {
        for accepted in [
            UIA_PaneControlTypeId,
            UIA_GroupControlTypeId,
            UIA_DocumentControlTypeId,
            UIA_ListControlTypeId,
            UIA_TreeControlTypeId,
            UIA_TableControlTypeId,
            UIA_DataGridControlTypeId,
            UIA_ToolBarControlTypeId,
            UIA_StatusBarControlTypeId,
            UIA_MenuBarControlTypeId,
            UIA_EditControlTypeId,
        ] {
            assert!(is_accepted_control_type(accepted));
        }
        assert!(!is_accepted_control_type(UIA_CONTROLTYPE_ID(50000)));
        assert!(!is_accepted_control_type(UIA_CONTROLTYPE_ID(50020)));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn detects_child_controls_inside_a_real_window() {
        use std::sync::mpsc;
        use std::thread;
        use std::time::{Duration, Instant};

        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            WINDOW_EX_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
        };
        use windows::core::w;

        use crate::window::{Window, WindowConfig, WindowKind};

        let window = Window::create(
            &WindowConfig {
                title: "Dimple subregion test",
                bounds: RectI::from_xywh(200, 200, 520, 360),
                kind: WindowKind::Standard,
                visible: true,
            },
            |_| {},
        )
        .expect("create a visible test window");
        window.handle().show();
        let parent = HWND(window.handle().raw_handle() as *mut core::ffi::c_void);
        let style = WS_CHILD | WS_VISIBLE | WS_BORDER;
        // SAFETY: parent is a live window in this process; the child EDIT
        // controls are owned by it and destroyed before the window drops.
        let left = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!("left panel"),
                style,
                10,
                10,
                200,
                120,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .expect("create left edit");
        // SAFETY: same as above.
        let right = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!("right panel"),
                style,
                230,
                10,
                220,
                180,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .expect("create right edit");
        thread::sleep(Duration::from_millis(100));
        let expected = window_bounds(parent).expect("snapshot parent bounds");
        let handle = window.handle().raw_handle();

        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let result = window_subregions(handle, expected, || false);
            let _ = sender.send(result);
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let result = loop {
            match receiver.try_recv() {
                Ok(result) => break Some(result),
                Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    // SAFETY: pumping this thread's own message queue keeps the
                    // test window responsive to the UIA provider queries.
                    unsafe {
                        let mut message = MSG::default();
                        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break None,
            }
        };
        let subregions = result
            .expect("UIA query completes")
            .expect("UIA query succeeds");
        let mut left_rect = windows::Win32::Foundation::RECT::default();
        // SAFETY: left is a live child window in this process.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(left, &mut left_rect) }
            .expect("left bounds");
        let mut right_rect = windows::Win32::Foundation::RECT::default();
        // SAFETY: right is a live child window in this process.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(right, &mut right_rect) }
            .expect("right bounds");
        let left = RectI::new(
            left_rect.left,
            left_rect.top,
            left_rect.right,
            left_rect.bottom,
        );
        let right = RectI::new(
            right_rect.left,
            right_rect.top,
            right_rect.right,
            right_rect.bottom,
        );
        assert!(
            subregions
                .iter()
                .any(|region| region.contains_point(PointI::new(
                    (left.left + left.right) / 2,
                    (left.top + left.bottom) / 2
                ))),
            "expected the left edit in {subregions:?}"
        );
        assert!(
            subregions
                .iter()
                .any(|region| region.contains_point(PointI::new(
                    (right.left + right.right) / 2,
                    (right.top + right.bottom) / 2
                ))),
            "expected the right edit in {subregions:?}"
        );
    }

    #[test]
    fn budget_stops_on_cancellation_or_element_limit() {
        let mut budget = Budget::new();
        assert!(!budget.exhausted(&|| false));
        assert!(budget.exhausted(&|| true));
        budget.processed = MAX_ELEMENTS;
        assert!(budget.exhausted(&|| false));
    }

    #[test]
    fn retry_pause_is_skipped_when_cancelled_or_out_of_time() {
        let budget = Budget::new();
        assert!(!pause_before_retry(&budget, &|| true));
        let expired = Budget {
            processed: 0,
            deadline: Instant::now(),
        };
        assert!(!pause_before_retry(&expired, &|| false));
    }

    #[test]
    fn accepted_region_clips_filters_small_and_full_window_rects() {
        let window = RectI::new(100, 100, 900, 700);

        assert_eq!(
            accepted_region(RectI::new(100, 100, 300, 700), window),
            Some(RectI::new(100, 100, 300, 700))
        );
        // Partly outside the window is clipped to the frozen bounds.
        assert_eq!(
            accepted_region(RectI::new(800, 600, 1200, 900), window),
            Some(RectI::new(800, 600, 900, 700))
        );
        // A region equal to the whole window adds nothing over the window itself.
        assert_eq!(
            accepted_region(RectI::new(100, 100, 900, 700), window),
            None
        );
        // Thin strips and single-line rows under the minimum edge are chrome.
        assert_eq!(
            accepted_region(RectI::new(100, 100, 900, 112), window),
            None
        );
        assert_eq!(
            accepted_region(RectI::new(500, 100, 900, 116), window),
            None
        );
        assert_eq!(
            accepted_region(RectI::new(100, 100, 131, 200), window),
            None
        );
        assert_eq!(
            accepted_region(RectI::new(100, 100, 132, 200), window),
            Some(RectI::new(100, 100, 132, 200))
        );
        // Empty or disjoint rectangles are rejected.
        assert_eq!(accepted_region(RectI::new(0, 0, 10, 10), window), None);
        assert_eq!(
            accepted_region(RectI::new(500, 500, 500, 600), window),
            None
        );
    }
}
