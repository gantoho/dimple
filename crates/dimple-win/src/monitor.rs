//! Monitor enumeration and per-monitor DPI information.

use std::mem::size_of;

use dimple_core::RectI;
use windows::Win32::Foundation::{FALSE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::error::{WinError, WinResultExt};

/// A display in the current virtual desktop.
///
/// Bounds are physical pixels. The handle is intentionally not retained: all
/// v1 capture and overlay paths work from the bounds and DPI snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub device_name: String,
    pub bounds: RectI,
    pub work_area: RectI,
    pub dpi: u32,
    pub is_primary: bool,
}

#[derive(Default)]
struct EnumContext {
    monitors: Vec<MonitorInfo>,
    error: Option<WinError>,
}

/// Enumerates all active displays in the current desktop.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>, WinError> {
    let mut context = EnumContext::default();
    let context_ptr = std::ptr::addr_of_mut!(context).cast::<core::ffi::c_void>();

    // SAFETY: `context` lives for the duration of the call. The callback only
    // accesses it through the supplied pointer, and Win32 invokes it
    // synchronously before EnumDisplayMonitors returns.
    let result = unsafe {
        EnumDisplayMonitors(None, None, Some(enum_monitor), LPARAM(context_ptr as isize))
    };

    if !result.as_bool() {
        if let Some(error) = context.error {
            return Err(error);
        }
        return Err(WinError::last_os_error("EnumDisplayMonitors"));
    }

    if let Some(error) = context.error {
        return Err(error);
    }
    if context.monitors.is_empty() {
        return Err(WinError::invalid("EnumDisplayMonitors"));
    }

    Ok(context.monitors)
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    lparam: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: The callback is only installed by `enumerate_monitors`, which
    // passes a pointer to a live EnumContext and waits for completion.
    let context = unsafe { &mut *(lparam.0 as *mut EnumContext) };

    match query_monitor(monitor) {
        Ok(info) => {
            context.monitors.push(info);
            TRUE
        }
        Err(error) => {
            context.error = Some(error);
            FALSE
        }
    }
}

fn query_monitor(monitor: HMONITOR) -> Result<MonitorInfo, WinError> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    // SAFETY: info is a correctly sized MONITORINFOEXW with cbSize initialized;
    // Windows fills only fields that fit in that size.
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) };
    if !ok.as_bool() {
        return Err(WinError::last_os_error("GetMonitorInfoW"));
    }

    let mut dpi_x = 0;
    let mut dpi_y = 0;
    // SAFETY: Both out-pointers are valid for the duration of the call.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .context("GetDpiForMonitor")?;

    if dpi_x == 0 || dpi_y == 0 {
        return Err(WinError::invalid("GetDpiForMonitor"));
    }

    let name_end = info
        .szDevice
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(info.szDevice.len());

    Ok(MonitorInfo {
        device_name: String::from_utf16_lossy(&info.szDevice[..name_end]),
        bounds: RectI::new(
            info.monitorInfo.rcMonitor.left,
            info.monitorInfo.rcMonitor.top,
            info.monitorInfo.rcMonitor.right,
            info.monitorInfo.rcMonitor.bottom,
        ),
        work_area: RectI::new(
            info.monitorInfo.rcWork.left,
            info.monitorInfo.rcWork.top,
            info.monitorInfo.rcWork.right,
            info.monitorInfo.rcWork.bottom,
        ),
        dpi: dpi_x,
        is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn enumerates_at_least_one_monitor_with_valid_geometry() {
        let monitors = enumerate_monitors().expect("monitor enumeration");
        assert!(!monitors.is_empty());
        assert!(monitors.iter().any(|monitor| monitor.is_primary));

        for monitor in &monitors {
            assert!(!monitor.device_name.is_empty());
            assert!(monitor.bounds.width() > 0);
            assert!(monitor.bounds.height() > 0);
            assert!(monitor.work_area.width() > 0);
            assert!(monitor.work_area.height() > 0);
            assert!(monitor.dpi >= 96);
        }
    }
}
