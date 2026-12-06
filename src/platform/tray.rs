//! Опциональная иконка в системном трее (по умолчанию выключена).
//!
//! Иконка создаётся на скрытом окне-контроллере и не активирует приложение.
//! Меню: автозапуск вкл/выкл, перечитать конфиг, выход. Все команды уходят
//! через `PostMessageW` в тот же UI-поток, что и `--quit`/`--reload`.

use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetForegroundWindow, IDI_APPLICATION,
    LoadIconW, MF_CHECKED, MF_STRING, PostMessageW, SetForegroundWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};
use windows::core::w;

use crate::platform::autostart;
use crate::platform::controller::{WM_APP_QUIT, WM_APP_RELOAD, WM_APP_TRAY, WM_APP_TRAY_AUTOSTART};

const TRAY_ID: u32 = 1;
const MENU_AUTOSTART: usize = 1;
const MENU_RELOAD: usize = 2;
const MENU_QUIT: usize = 3;
const TIP: &str = "LangSwitcher";

static MENU_OPEN: AtomicBool = AtomicBool::new(false);

struct MenuOpenGuard;

impl Drop for MenuOpenGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

/// Ошибка создания иконки.
#[derive(Debug, Error)]
pub enum TrayError {
    #[error("не удалось загрузить иконку трея: {0}")]
    Icon(#[from] windows::core::Error),
    #[error("Shell_NotifyIcon(NIM_ADD) вернул false")]
    Add,
}

/// Живая иконка трея; удаляется в `Drop`.
pub struct Tray {
    data: NOTIFYICONDATAW,
}

impl Tray {
    /// Добавляет иконку на скрытое окно `owner`.
    pub fn new(owner: HWND) -> Result<Self, TrayError> {
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }?;
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: owner,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        copy_tip(&mut data.szTip, TIP);

        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.0 == 0 {
            return Err(TrayError::Add);
        }
        log::info!("трей: иконка добавлена");
        Ok(Self { data })
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
        }
        log::info!("трей: иконка удалена");
    }
}

/// Обрабатывает клик по иконке (вызывается из WndProc контроллера).
pub fn handle_callback(owner: HWND, lparam: LPARAM) {
    let event = (lparam.0 as usize & 0xFFFF) as u32;
    if event == WM_LBUTTONUP || event == WM_RBUTTONUP {
        show_menu(owner);
    }
}

/// Соответствие пункта меню сообщению приложения (чистая функция для тестов).
pub fn menu_message(command: usize) -> Option<u32> {
    match command {
        MENU_AUTOSTART => Some(WM_APP_TRAY_AUTOSTART),
        MENU_RELOAD => Some(WM_APP_RELOAD),
        MENU_QUIT => Some(WM_APP_QUIT),
        _ => None,
    }
}

fn show_menu(owner: HWND) {
    if MENU_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = MenuOpenGuard;

    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        log::warn!("трей: не удалось создать меню");
        return;
    };

    let autostart_flags = if autostart::is_installed() {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let built = unsafe {
        AppendMenuW(menu, autostart_flags, MENU_AUTOSTART, w!("Автозапуск"))
            .and_then(|()| AppendMenuW(menu, MF_STRING, MENU_RELOAD, w!("Перечитать конфиг")))
            .and_then(|()| AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Выход")))
    };
    if let Err(error) = built {
        log::warn!("трей: не удалось собрать меню: {error}");
        unsafe {
            let _ = DestroyMenu(menu);
        }
        return;
    }

    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        unsafe {
            let _ = DestroyMenu(menu);
        }
        return;
    }

    unsafe {
        // Стандартный приём: foreground нужен, чтобы меню закрывалось по клику
        // вне него. Предыдущий foreground возвращаем, чтобы не отбирать фокус
        // у активного приложения после выбора пункта.
        let previous = GetForegroundWindow();
        let _ = SetForegroundWindow(owner);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            Some(0),
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        if !previous.is_invalid() && previous != owner {
            let _ = SetForegroundWindow(previous);
        }
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        if let Some(message) = menu_message(command.0 as usize) {
            let _ = PostMessageW(Some(owner), message, WPARAM(0), LPARAM(0));
        }
    }
}

fn copy_tip(target: &mut [u16; 128], text: &str) {
    let mut index = 0usize;
    for unit in text.encode_utf16().take(target.len() - 1) {
        target[index] = unit;
        index += 1;
    }
    target[index] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_commands_map_to_app_messages() {
        assert_eq!(menu_message(MENU_AUTOSTART), Some(WM_APP_TRAY_AUTOSTART));
        assert_eq!(menu_message(MENU_RELOAD), Some(WM_APP_RELOAD));
        assert_eq!(menu_message(MENU_QUIT), Some(WM_APP_QUIT));
        assert_eq!(menu_message(0), None);
        assert_eq!(menu_message(999), None);
    }

    #[test]
    fn tip_is_zero_terminated_and_truncated() {
        let mut tip = [0xFFFFu16; 128];
        copy_tip(&mut tip, "LangSwitcher");
        assert_eq!(
            &tip[..12],
            &"LangSwitcher".encode_utf16().collect::<Vec<_>>()[..]
        );
        assert_eq!(tip[12], 0);

        let mut long = [0u16; 128];
        copy_tip(&mut long, &"x".repeat(300));
        assert_eq!(long[126], u16::from(b'x'));
        assert_eq!(long[127], 0);
    }
}
