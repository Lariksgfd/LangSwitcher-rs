//! Синглтон `Local\LangSwitcher.SingleInstance` и доставка команд первому экземпляру.

use thiserror::Error;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, SetLastError, WIN32_ERROR,
    WPARAM,
};
use windows::Win32::System::Threading::{CreateMutexW, Sleep};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows::core::w;

use crate::platform::controller::{CONTROLLER_CLASS, CONTROLLER_TITLE, WM_APP_QUIT, WM_APP_RELOAD};

const MUTEX_NAME: windows::core::PCWSTR = w!("Local\\LangSwitcher.SingleInstance");
const FIND_ATTEMPTS: usize = 20;
const FIND_DELAY_MS: u32 = 50;

/// Ошибка работы с мьютексом.
#[derive(Debug, Error)]
pub enum SingleInstanceError {
    #[error("не удалось создать мьютекс: {0}")]
    Mutex(#[from] windows::core::Error),
}

/// Результат захвата имени: либо мы первые, либо уже есть другой экземпляр.
pub enum Acquire {
    Primary(InstanceGuard),
    AlreadyRunning,
}

/// Держит мьютекс живым всё время работы первого экземпляра.
pub struct InstanceGuard {
    handle: HANDLE,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Пытается стать единственным экземпляром.
pub fn acquire() -> Result<Acquire, SingleInstanceError> {
    unsafe { SetLastError(WIN32_ERROR(0)) };
    let handle =
        unsafe { CreateMutexW(None, true, MUTEX_NAME) }.map_err(SingleInstanceError::Mutex)?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(Acquire::AlreadyRunning);
    }

    Ok(Acquire::Primary(InstanceGuard { handle }))
}

/// Шлёт `--quit` первому экземпляру. `false` — окно команд не найдено.
pub fn request_quit() -> bool {
    request(WM_APP_QUIT, "quit")
}

/// Шлёт `--reload` первому экземпляру. `false` — окно команд не найдено.
pub fn request_reload() -> bool {
    request(WM_APP_RELOAD, "reload")
}

fn request(message: u32, name: &str) -> bool {
    for attempt in 0..FIND_ATTEMPTS {
        if attempt > 0 {
            unsafe { Sleep(FIND_DELAY_MS) };
        }

        let found = unsafe { FindWindowW(CONTROLLER_CLASS, CONTROLLER_TITLE) };
        if let Ok(hwnd) = found
            && !hwnd.is_invalid()
        {
            match unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) } {
                Ok(()) => {
                    log::info!("команда {name} отправлена работающему экземпляру");
                    return true;
                }
                Err(error) => {
                    log::warn!("не удалось отправить команду {name}: {error}");
                    return false;
                }
            }
        }
    }

    log::warn!("работающий экземпляр не найден (команда {name})");
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::controller::{CONTROLLER_CLASS, CONTROLLER_TITLE};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, MSG, PM_REMOVE, PeekMessageW};

    /// Проверяет доставку `--quit`/`--reload` на живое окно-контроллер без
    /// запуска демона, хука и без реестра. Если настоящий экземпляр уже
    /// запущен, тест пропускается, чтобы не отправить ему quit.
    #[test]
    fn commands_reach_controller_window() {
        if let Ok(existing) = unsafe { FindWindowW(CONTROLLER_CLASS, CONTROLLER_TITLE) }
            && !existing.is_invalid()
        {
            return;
        }
        let controller = crate::platform::controller::Controller::create().unwrap();

        assert!(request_quit(), "quit должен найти окно контроллера");
        assert_eq!(
            take_message(controller.hwnd(), WM_APP_QUIT),
            Some(WM_APP_QUIT)
        );

        assert!(request_reload(), "reload должен найти окно контроллера");
        assert_eq!(
            take_message(controller.hwnd(), WM_APP_RELOAD),
            Some(WM_APP_RELOAD)
        );
    }

    fn take_message(hwnd: HWND, filter: u32) -> Option<u32> {
        let mut message = MSG::default();
        let found = unsafe { PeekMessageW(&mut message, Some(hwnd), filter, filter, PM_REMOVE) };
        (found.0 != 0).then_some(message.message)
    }
}
