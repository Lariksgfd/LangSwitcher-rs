//! `--selftest`: без установки хука проверяет индикатор и применение раскладки
//! к собственному тестовому окну.

use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, IDC_ARROW, LoadCursorW, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SC_KEYMENU, SW_SHOW, SetForegroundWindow, ShowWindow,
    TranslateMessage, WM_QUIT, WM_SYSCOMMAND, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

use crate::config::Config;
use crate::core::lang::{Hkl, lang_of};
use crate::core::layouts::collect_layouts;
use crate::platform::indicator::Indicator;
use crate::platform::indicator::render::GdiPlus;
use crate::platform::layout_apply::{
    apply_layout_blocking, layout_of_window, request_layout, wait_for_workers,
};

const TEST_CLASS: PCWSTR = w!("LangSwitcherTestTarget");
const TEST_TITLE: PCWSTR = w!("LangSwitcher test target");

/// `0` — PASS, `1` — FAIL.
pub fn run() -> i32 {
    log::info!("selftest start");
    let config = Config::load_or_default(&Config::default_path());

    let _gdiplus = match GdiPlus::new() {
        Ok(gdiplus) => gdiplus,
        Err(error) => {
            log::error!("selftest GDI+: {error}");
            return 1;
        }
    };

    let mut indicator = match Indicator::create(&config) {
        Ok(indicator) => indicator,
        Err(error) => {
            log::error!("selftest indicator: {error}");
            return 1;
        }
    };

    let test_window = match create_test_window() {
        Ok(window) => window,
        Err(error) => {
            log::error!("selftest test window: {error}");
            return 1;
        }
    };

    let layouts = collect_layouts();
    let target = layouts
        .en
        .or(layouts.ru)
        .or(layouts.uk)
        .unwrap_or(Hkl::NONE);
    let mut fails = 0u32;

    indicator.show(target);
    pump_pending();
    thread::sleep(Duration::from_millis(40));
    pump_pending();
    let visible = indicator.is_visible();
    log::info!("indicator shows: {}", if visible { "PASS" } else { "FAIL" });
    if !visible {
        fails += 1;
    }

    indicator.hide();
    let hide_deadline = Instant::now() + Duration::from_millis(600);
    while indicator.is_visible() && Instant::now() < hide_deadline {
        pump_pending();
        thread::sleep(Duration::from_millis(10));
    }
    pump_pending();
    let hidden = !indicator.is_visible();
    log::info!("indicator hides: {}", if hidden { "PASS" } else { "FAIL" });
    if !hidden {
        fails += 1;
    }

    let original = layout_of_window(test_window);
    log::info!(
        "original layout: {} @ {}",
        lang_of(original).label(),
        hkl_hex(original)
    );

    let probes = [(layouts.ru, "RU"), (layouts.en, "EN"), (layouts.uk, "UA")];
    for (layout, name) in probes {
        let Some(layout) = layout else {
            log::info!("switch {name}: SKIP (not installed)");
            continue;
        };

        let applied = apply_layout_blocking(layout, Some(test_window));
        pump_pending();
        let now = layout_of_window(test_window);
        let pass = now == layout;
        log::info!(
            "switch {name}: {} (apply={}, got={} @ {})",
            if pass { "PASS" } else { "FAIL" },
            applied,
            lang_of(now).label(),
            hkl_hex(now)
        );
        if !pass {
            fails += 1;
        }
    }

    if let Some(en) = layouts.en {
        let requested = request_layout(en, Some(test_window));
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && layout_of_window(test_window) != en {
            pump_pending();
            thread::sleep(Duration::from_millis(10));
        }
        pump_pending();
        let now = layout_of_window(test_window);
        let pass = requested && now == en;
        log::info!(
            "async request EN: {} (requested={}, got={} @ {})",
            if pass { "PASS" } else { "FAIL" },
            requested,
            lang_of(now).label(),
            hkl_hex(now)
        );
        if !pass {
            fails += 1;
        }
    } else {
        log::info!("async request EN: SKIP (not installed)");
    }

    wait_for_workers(Duration::from_millis(1000));

    if original.is_none() {
        log::info!("restore original: SKIP (unknown layout)");
    } else {
        let applied = apply_layout_blocking(original, Some(test_window));
        pump_pending();
        let now = layout_of_window(test_window);
        let restored = now == original;
        log::info!(
            "restore original: {} (apply={}, got={} @ {})",
            if restored { "PASS" } else { "FAIL" },
            applied,
            lang_of(now).label(),
            hkl_hex(now)
        );
        if !restored {
            fails += 1;
        }
    }

    indicator.hide_now();
    destroy_test_window(test_window);
    log::info!(
        "selftest {} ({fails} fails)",
        if fails == 0 { "PASS" } else { "FAIL" }
    );

    if fails == 0 { 0 } else { 1 }
}

fn hkl_hex(hkl: Hkl) -> String {
    format!("0x{:08X}", hkl.raw() as usize)
}

/// Создаёт видимое тестовое окно на текущем потоке. Общее для selftest/hooktest.
pub(crate) fn create_test_window() -> Result<HWND, TestWindowError> {
    let instance = unsafe { GetModuleHandleW(None) }?;
    let hinstance = HINSTANCE(instance.0);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();

    let window_class = WNDCLASSW {
        lpfnWndProc: Some(test_proc),
        hInstance: hinstance,
        hCursor: cursor,
        lpszClassName: TEST_CLASS,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&window_class);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            TEST_CLASS,
            TEST_TITLE,
            WS_OVERLAPPEDWINDOW,
            80,
            80,
            420,
            140,
            None,
            None,
            Some(hinstance),
            None,
        )
    }?;

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    thread::sleep(Duration::from_millis(100));
    log::info!("test window создано");
    Ok(hwnd)
}

/// Уничтожает тестовое окно.
pub(crate) fn destroy_test_window(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn pump_pending() {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.0 != 0 {
        if message.message == WM_QUIT {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn test_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_SYSCOMMAND && (wparam.0 & 0xFFF0) == SC_KEYMENU as usize {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Ошибка тестового окна.
#[derive(Debug, Error)]
pub enum TestWindowError {
    #[error("тестовое окно: {0}")]
    Windows(#[from] windows::core::Error),
}
