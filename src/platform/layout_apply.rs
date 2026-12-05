//! Применение раскладки к активному окну без `AttachThreadInput`.
//!
//! Порядок как в C++-версии: posted `WM_INPUTLANGCHANGEREQUEST` с
//! `INPUTLANGCHANGE_SYSCHARSET` (важно для CEF/Chromium) в foreground и
//! focused child, затем `ActivateKeyboardLayout(KLF_SETFORPROCESS)` для своего
//! потока. После этого 3 попытки проверки `GetKeyboardLayout`; если не вышло —
//! повтор с `wParam=0`. `AttachThreadInput` не используется.

use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyboardLayout, KLF_SETFORPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    INPUTLANGCHANGE_SYSCHARSET, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

use crate::core::lang::{Hkl, lang_of};

const VERIFY_ATTEMPTS: u32 = 3;
const VERIFY_DELAY_MS: u64 = 25;

/// Раскладка окна; `Hkl::NONE`, если окно или поток недоступны.
pub fn layout_of_window(window: HWND) -> Hkl {
    if window.is_invalid() {
        return Hkl::NONE;
    }
    let thread_id = unsafe { GetWindowThreadProcessId(window, None) };
    if thread_id == 0 {
        return Hkl::NONE;
    }
    Hkl::from_win32(unsafe { GetKeyboardLayout(thread_id) })
}

/// Раскладка текущего foreground-окна.
pub fn foreground_layout() -> Hkl {
    layout_of_window(unsafe { GetForegroundWindow() })
}

/// Применяет `target` к `window` (или foreground) и проверяет результат.
///
/// `true` — хотя бы одна проверка увидела нужный язык. Ошибки Win32 не
/// прерывают попытку: сообщение могло не дойти из-за UIPI, но
/// `ActivateKeyboardLayout` мог сработать для своего потока.
pub fn apply_layout(target: Hkl, window: Option<HWND>) -> bool {
    if target.is_none() {
        return false;
    }

    let foreground = window.filter(|hwnd| !hwnd.is_invalid()).or_else(|| {
        let hwnd = unsafe { GetForegroundWindow() };
        (!hwnd.is_invalid()).then_some(hwnd)
    });
    let Some(foreground) = foreground else {
        log::warn!("apply: нет foreground-окна");
        return false;
    };

    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    if thread_id == 0 {
        log::warn!("apply: не удалось получить thread id foreground-окна");
        return false;
    }

    log::info!("apply: {} -> tid {thread_id}", lang_of(target).label());

    post_request(foreground, thread_id, target, INPUTLANGCHANGE_SYSCHARSET);
    let _ = unsafe { ActivateKeyboardLayout(target.to_win32(), KLF_SETFORPROCESS) };

    if verify(thread_id, target) {
        log::info!("apply: {} ok", lang_of(target).label());
        return true;
    }

    log::warn!(
        "apply: {} не подтвердился, повтор с wParam=0",
        lang_of(target).label()
    );
    post_request(foreground, thread_id, target, 0);

    let ok = verify(thread_id, target);
    if ok {
        log::info!("apply: {} ok (fallback)", lang_of(target).label());
    } else {
        log::warn!("apply: {} не применился", lang_of(target).label());
    }
    ok
}

fn post_request(foreground: HWND, thread_id: u32, target: Hkl, request: u32) {
    let lparam = LPARAM(target.raw());
    let wparam = WPARAM(request as usize);

    if let Err(error) =
        unsafe { PostMessageW(Some(foreground), WM_INPUTLANGCHANGEREQUEST, wparam, lparam) }
    {
        log::warn!("apply: не удалось отправить сообщение foreground: {error}");
    }

    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(thread_id, &mut info) }.is_ok()
        && !info.hwndFocus.is_invalid()
        && info.hwndFocus != foreground
        && let Err(error) = unsafe {
            PostMessageW(
                Some(info.hwndFocus),
                WM_INPUTLANGCHANGEREQUEST,
                wparam,
                lparam,
            )
        }
    {
        log::warn!("apply: не удалось отправить сообщение focus-окну: {error}");
    }
}

fn verify(thread_id: u32, target: Hkl) -> bool {
    let wanted = lang_of(target);
    for attempt in 0..VERIFY_ATTEMPTS {
        let current = Hkl::from_win32(unsafe { GetKeyboardLayout(thread_id) });
        if lang_of(current) == wanted {
            return true;
        }
        if attempt + 1 < VERIFY_ATTEMPTS {
            thread::sleep(Duration::from_millis(VERIFY_DELAY_MS));
        }
    }
    false
}
