//! Выбор монитора и DPI-масштаб для индикатора.

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
};

use crate::config::MonitorMode;

const BASE_DPI: f64 = 96.0;

/// Область монитора в физических пикселях и его масштаб.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorArea {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// Центр области для окна заданного физического размера.
pub fn center(area: &MonitorArea, width: i32, height: i32) -> (i32, i32) {
    let x = area.left + (area.width - width) / 2;
    let y = area.top + (area.height - height) / 2;
    (x, y)
}

/// Область монитора: foreground-окна или под курсором (по конфигу).
pub fn area(mode: MonitorMode) -> MonitorArea {
    if let Some(monitor) = select_monitor(mode)
        && let Some(info) = monitor_info(monitor)
    {
        return MonitorArea {
            left: info.rcMonitor.left,
            top: info.rcMonitor.top,
            width: info.rcMonitor.right - info.rcMonitor.left,
            height: info.rcMonitor.bottom - info.rcMonitor.top,
            scale: scale_for_monitor(monitor),
        };
    }

    MonitorArea {
        left: 0,
        top: 0,
        width: unsafe { GetSystemMetrics(SM_CXSCREEN) },
        height: unsafe { GetSystemMetrics(SM_CYSCREEN) },
        scale: system_scale(),
    }
}

fn select_monitor(mode: MonitorMode) -> Option<HMONITOR> {
    match mode {
        MonitorMode::Cursor => cursor_monitor().or_else(foreground_monitor),
        MonitorMode::Foreground => foreground_monitor().or_else(cursor_monitor),
    }
}

fn foreground_monitor() -> Option<HMONITOR> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return None;
    }
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    (!monitor.0.is_null()).then_some(monitor)
}

fn cursor_monitor() -> Option<HMONITOR> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    (!monitor.0.is_null()).then_some(monitor)
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(monitor, &mut info) }.0 != 0).then_some(info)
}

/// Масштаб для DPI (96 = 1.0); нулевой DPI трактуется как 96.
pub fn scale_from_dpi(dpi: u32) -> f64 {
    if dpi == 0 {
        1.0
    } else {
        f64::from(dpi) / BASE_DPI
    }
}

fn scale_for_monitor(monitor: HMONITOR) -> f64 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        return scale_from_dpi(dpi_x);
    }
    system_scale()
}

fn system_scale() -> f64 {
    scale_from_dpi(unsafe { GetDpiForSystem() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area_at(left: i32, top: i32, width: i32, height: i32) -> MonitorArea {
        MonitorArea {
            left,
            top,
            width,
            height,
            scale: 1.0,
        }
    }

    #[test]
    fn dpi_scale_maps_common_values() {
        assert_eq!(scale_from_dpi(96), 1.0);
        assert_eq!(scale_from_dpi(120), 1.25);
        assert_eq!(scale_from_dpi(144), 1.5);
        assert_eq!(scale_from_dpi(192), 2.0);
        assert_eq!(scale_from_dpi(0), 1.0);
    }

    #[test]
    fn centers_on_primary_monitor() {
        assert_eq!(center(&area_at(0, 0, 1920, 1080), 140, 100), (890, 490));
    }

    #[test]
    fn respects_monitor_offset() {
        assert_eq!(
            center(&area_at(-1920, 0, 1920, 1080), 200, 100),
            (-1060, 490)
        );
        assert_eq!(
            center(&area_at(1920, 100, 2560, 1440), 140, 100),
            (3130, 770)
        );
    }

    #[test]
    fn oversized_window_gets_negative_offset() {
        assert_eq!(center(&area_at(0, 0, 100, 100), 140, 120), (-20, -10));
    }
}
