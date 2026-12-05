//! Скрытое окно-контроллер: принимает команды от хука и второго экземпляра.
//!
//! Хук и `--quit`/`--reload` не трогают индикатор напрямую: они шлют
//! `WM_APP`-сообщения этому окну. Окно живёт в UI-потоке и передаёт команду
//! обработчику приложения. Это исключает реентерабельность `WndProc`
//! индикатора и лишние блокировки во время отрисовки.

use std::ffi::c_void;
use std::ptr;

use thiserror::Error;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, WM_APP, WM_DESTROY, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::core::lang::Hkl;

/// Класс скрытого окна команд (уникален для Rust-версии).
pub const CONTROLLER_CLASS: PCWSTR = w!("LangSwitcherController");
/// Заголовок скрытого окна; по нему второй экземпляр находит первый.
pub const CONTROLLER_TITLE: PCWSTR = w!("LangSwitcherRust");

pub const WM_APP_SWITCH: u32 = WM_APP + 1;
pub const WM_APP_HIDE: u32 = WM_APP + 2;
pub const WM_APP_CORRECT: u32 = WM_APP + 4;
pub const WM_APP_RELOAD: u32 = WM_APP + 5;
pub const WM_APP_QUIT: u32 = WM_APP + 6;

/// Команда, которую UI-поток исполняет в обычном порядке сообщений.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Switch(Hkl),
    Hide,
    Correct { words: usize },
    ReloadConfig,
    Quit,
}

/// Обработчик команд. Контекст задаёт владелец (обычно указатель на `App`).
pub type CommandHandler = fn(*mut c_void, Command);

struct ControllerState {
    handler: Option<CommandHandler>,
    context: *mut c_void,
}

/// Скрытое top-level окно, которое находит второй экземпляр.
pub struct Controller {
    hwnd: HWND,
    state: Box<ControllerState>,
}

impl Controller {
    /// Создаёт скрытое окно. Оно не показывается и не появляется на панели задач.
    pub fn create() -> Result<Self, ControllerError> {
        let instance = unsafe { GetModuleHandleW(None) }.map_err(ControllerError::Windows)?;
        let hinstance = HINSTANCE(instance.0);

        let window_class = WNDCLASSW {
            lpfnWndProc: Some(controller_proc),
            hInstance: hinstance,
            lpszClassName: CONTROLLER_CLASS,
            ..Default::default()
        };
        unsafe {
            // Класс может быть уже зарегистрирован в этом процессе.
            let _ = RegisterClassW(&window_class);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CONTROLLER_CLASS,
                CONTROLLER_TITLE,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(ControllerError::Windows)?;

        let mut state = Box::new(ControllerState {
            handler: None,
            context: ptr::null_mut(),
        });
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *state as *mut ControllerState).cast::<c_void>() as isize,
            );
        }

        Ok(Self { hwnd, state })
    }

    /// Окно, которому хук и второй экземпляр шлют команды.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Назначает обработчик команд и его контекст.
    pub fn set_handler(&mut self, handler: Option<CommandHandler>, context: *mut c_void) {
        self.state.handler = handler;
        self.state.context = context;
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.state.handler = None;
        self.state.context = ptr::null_mut();
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Ошибка создания скрытого окна.
#[derive(Debug, Error)]
pub enum ControllerError {
    #[error("не удалось создать окно команд: {0}")]
    Windows(#[from] windows::core::Error),
}

unsafe extern "system" fn controller_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }

    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ControllerState;
    if !raw.is_null() {
        let state = unsafe { &*raw };
        let command = match message {
            WM_APP_SWITCH => Some(Command::Switch(Hkl::new(wparam.0 as isize))),
            WM_APP_HIDE => Some(Command::Hide),
            WM_APP_CORRECT => Some(Command::Correct { words: wparam.0 }),
            WM_APP_RELOAD => Some(Command::ReloadConfig),
            WM_APP_QUIT => Some(Command::Quit),
            _ => None,
        };

        if let (Some(command), Some(handler)) = (command, state.handler) {
            handler(state.context, command);
            return LRESULT(0);
        }
    }

    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_constants_do_not_overlap() {
        let messages = [
            WM_APP_SWITCH,
            WM_APP_HIDE,
            WM_APP_CORRECT,
            WM_APP_RELOAD,
            WM_APP_QUIT,
        ];
        for (index, left) in messages.iter().enumerate() {
            for right in &messages[index + 1..] {
                assert_ne!(left, right);
            }
        }
    }

    #[test]
    fn command_payload_round_trips_handle() {
        let hkl = Hkl::new(0x0419_0419);
        assert_eq!(Command::Switch(hkl), Command::Switch(Hkl::new(hkl.raw())));
    }
}
