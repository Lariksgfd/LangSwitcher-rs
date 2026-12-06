//! Прогрев кэша исключений по `EVENT_SYSTEM_FOREGROUND`.
//!
//! Out-of-context WinEvent hook ставится на UI-поток; колбэк лишь просит
//! контроллер резолвить новый foreground. На корректность хука это не
//! влияет: при промахе кэша LL-хук сам отправит запрос.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT};

use crate::platform::hook;

/// Живой WinEvent hook; снимается в `Drop`.
pub struct ForegroundEvents {
    hook: HWINEVENTHOOK,
}

impl ForegroundEvents {
    /// Ставит out-of-context hook. `None`, если система отказала: это
    /// только warm-up, без него хука-резолва достаточно для корректности.
    pub fn install() -> Option<Self> {
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.0.is_null() {
            log::warn!("WinEvent hook foreground не установлен");
            return None;
        }
        log::info!("WinEvent hook foreground установлен");
        Some(Self { hook })
    }
}

impl Drop for ForegroundEvents {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.hook);
        }
        log::info!("WinEvent hook foreground снят");
    }
}

unsafe extern "system" fn event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        hook::clear_stale_corrector_held();
        hook::request_foreground_resolution();
    }
}
