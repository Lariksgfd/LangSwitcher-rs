//! Глобальный `WH_KEYBOARD_LL` хук.
//!
//! В колбэке только атомарные чтения/записи, проверки и `PostMessageW`:
//! никакой отрисовки, логов, аллокаций и мьютексов. Вся тяжёлая работа
//! (применение раскладки, индикатор, звук) выполняется в UI-потоке по
//! сообщению `WM_APP_SWITCH`.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};

use thiserror::Error;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, PostMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use crate::config::HotkeyKey;
use crate::core::lang::Hkl;
use crate::core::layouts::{LayoutSet, next_layout_for};
use crate::platform::controller::{
    WM_APP_CORRECT, WM_APP_HIDE, WM_APP_RESOLVE_PROCESS, WM_APP_SWITCH,
};
use crate::platform::exclusion;
use crate::platform::layout_apply::foreground_layout;

const DUMMY_VK: u16 = 0xE8;
const VK_PAUSE_CODE: u32 = 0x13;
const VK_SCROLL_CODE: u32 = 0x91;

static HOOK: AtomicIsize = AtomicIsize::new(0);
static TARGET: AtomicIsize = AtomicIsize::new(0);
static LAYOUT_EN: AtomicIsize = AtomicIsize::new(0);
static LAYOUT_RU: AtomicIsize = AtomicIsize::new(0);
static LAYOUT_UK: AtomicIsize = AtomicIsize::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static SHIFT_DOWN: AtomicBool = AtomicBool::new(false);
static SPACE_HELD: AtomicBool = AtomicBool::new(false);
static HIGHLIGHT: AtomicIsize = AtomicIsize::new(0);
static TEST_MODE: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(true);
static CORRECTOR_ENABLED: AtomicBool = AtomicBool::new(true);
static CORRECTOR_SHORT_HELD: AtomicBool = AtomicBool::new(false);
static CORRECTOR_LONG_HELD: AtomicBool = AtomicBool::new(false);
static HOTKEY_SHORT_VK: AtomicU32 = AtomicU32::new(VK_PAUSE_CODE);
static HOTKEY_SHORT_WORDS: AtomicUsize = AtomicUsize::new(1);
static HOTKEY_LONG_VK: AtomicU32 = AtomicU32::new(VK_SCROLL_CODE);
static HOTKEY_LONG_WORDS: AtomicUsize = AtomicUsize::new(10);

/// Ошибка установки хука.
#[derive(Debug, Error)]
pub enum HookError {
    #[error("не удалось установить WH_KEYBOARD_LL: {0}")]
    Install(#[from] windows::core::Error),
    #[error("хук уже установлен")]
    AlreadyInstalled,
}

/// Живой хук; снимается в `Drop`.
pub struct Hook;

impl Hook {
    /// Ставит глобальный хук и направляет команды в `target_hwnd`.
    ///
    /// `test_mode` обрабатывает и injected-события — это нужно `--hooktest`.
    /// Флаг `ENABLED` не меняется: владелец обязан вызвать [`set_enabled`]
    /// до установки, иначе `enabled=false` из конфига потеряется.
    pub fn install(target_hwnd: HWND, test_mode: bool) -> Result<Self, HookError> {
        if HOOK.load(Ordering::Acquire) != 0 {
            return Err(HookError::AlreadyInstalled);
        }

        prepare_install(target_hwnd, test_mode);

        let module = unsafe { GetModuleHandleW(None) }
            .ok()
            .map(|module| HINSTANCE(module.0));
        let hook =
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_proc), module, 0) } {
                Ok(hook) => hook,
                Err(error) => {
                    TARGET.store(0, Ordering::Release);
                    return Err(HookError::Install(error));
                }
            };
        HOOK.store(hook.0 as isize, Ordering::Release);
        log::info!("хук WH_KEYBOARD_LL установлен");
        Ok(Self)
    }
}

/// Сбрасывает состояние и запоминает target/test-mode, не трогая `ENABLED`.
fn prepare_install(target_hwnd: HWND, test_mode: bool) {
    reset_state();
    exclusion::reset_cache();
    TARGET.store(target_hwnd.0 as isize, Ordering::Release);
    TEST_MODE.store(test_mode, Ordering::Release);
}

impl Drop for Hook {
    fn drop(&mut self) {
        let raw = HOOK.swap(0, Ordering::AcqRel);
        if raw != 0 {
            unsafe {
                let _ = UnhookWindowsHookEx(HHOOK(raw as *mut c_void));
            }
            log::info!("хук WH_KEYBOARD_LL снят");
        }
        TARGET.store(0, Ordering::Release);
        reset_state();
    }
}

/// Обновляет кэш раскладок после старта или `--reload`.
pub fn set_layouts(layouts: &LayoutSet) {
    LAYOUT_EN.store(layouts.en.unwrap_or(Hkl::NONE).raw(), Ordering::Release);
    LAYOUT_RU.store(layouts.ru.unwrap_or(Hkl::NONE).raw(), Ordering::Release);
    LAYOUT_UK.store(layouts.uk.unwrap_or(Hkl::NONE).raw(), Ordering::Release);
}

/// Включает или выключает обработку Win+Space без снятия хука.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Release);
    if !enabled {
        reset_state();
        post(WM_APP_HIDE, 0);
    }
}

/// Сбрасывает залипшие флаги корректора, если клавиша уже физически отпущена.
pub fn clear_stale_corrector_held() {
    for (vk_atom, held_atom) in [
        (&HOTKEY_SHORT_VK, &CORRECTOR_SHORT_HELD),
        (&HOTKEY_LONG_VK, &CORRECTOR_LONG_HELD),
    ] {
        let vk = vk_atom.load(Ordering::Acquire);
        if vk != 0
            && held_atom.load(Ordering::Acquire)
            && !physical_key_down(VIRTUAL_KEY(vk as u16))
        {
            held_atom.store(false, Ordering::Release);
        }
    }
}

/// Включает/выключает перехват Pause/ScrollLock по конфигу corrector.enabled.
pub fn set_corrector_enabled(enabled: bool) {
    CORRECTOR_ENABLED.store(enabled, Ordering::Release);
    if !enabled {
        CORRECTOR_SHORT_HELD.store(false, Ordering::Release);
        CORRECTOR_LONG_HELD.store(false, Ordering::Release);
    }
}

/// Настраивает клавиши и длины автозамены из конфига.
pub fn set_corrector_hotkeys(
    short: HotkeyKey,
    short_words: usize,
    long: HotkeyKey,
    long_words: usize,
) {
    HOTKEY_SHORT_VK.store(hotkey_vk(short), Ordering::Release);
    HOTKEY_SHORT_WORDS.store(short_words.clamp(1, 200), Ordering::Release);
    HOTKEY_LONG_VK.store(hotkey_vk(long), Ordering::Release);
    HOTKEY_LONG_WORDS.store(long_words.clamp(1, 200), Ordering::Release);
}

/// Обновляет список исключений, сбрасывает кэш и просит UI-поток
/// резолвить текущий foreground.
pub fn set_excluded_processes(patterns: &[String]) {
    exclusion::set_patterns(patterns);
    request_foreground_resolution();
}

/// Исключён ли текущий foreground-процесс. Только атомарный кэш и
/// `PostMessage`: при промахе хук не резолвит процесс сам.
pub fn foreground_excluded() -> bool {
    let Some((hwnd, pid)) = exclusion::foreground_identity() else {
        exclusion::reset_cache();
        return false;
    };
    exclusion::hook_excluded(hwnd, pid, |hwnd, pid| {
        if !post_resolve_process(hwnd, pid) {
            exclusion::clear_pending(hwnd, pid);
        }
    })
}

/// Просит UI-поток заполнить кэш для текущего foreground (warm-up по
/// `EVENT_SYSTEM_FOREGROUND` и после `--reload`).
pub fn request_foreground_resolution() {
    exclusion::request_current(post_resolve_process);
}

fn post_resolve_process(hwnd: isize, pid: u32) -> bool {
    let target = TARGET.load(Ordering::Acquire);
    if target == 0 {
        return false;
    }
    unsafe {
        PostMessageW(
            Some(HWND(target as *mut c_void)),
            WM_APP_RESOLVE_PROCESS,
            WPARAM(hwnd as usize),
            LPARAM(pid as isize),
        )
        .is_ok()
    }
}

fn hotkey_vk(key: HotkeyKey) -> u32 {
    match key {
        HotkeyKey::Pause => VK_PAUSE_CODE,
        HotkeyKey::ScrollLock => VK_SCROLL_CODE,
        HotkeyKey::Disabled => 0,
    }
}

/// `true`, пока физически зажат Win. Нужно индикатору для страховочного таймера.
pub fn win_down() -> bool {
    WIN_DOWN.load(Ordering::Acquire)
}

fn reset_state() {
    WIN_DOWN.store(false, Ordering::Release);
    SHIFT_DOWN.store(false, Ordering::Release);
    SPACE_HELD.store(false, Ordering::Release);
    HIGHLIGHT.store(0, Ordering::Release);
    CORRECTOR_SHORT_HELD.store(false, Ordering::Release);
    CORRECTOR_LONG_HELD.store(false, Ordering::Release);
}

unsafe extern "system" fn low_level_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ENABLED.load(Ordering::Relaxed) {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = event.flags.contains(LLKHF_INJECTED);
        if injected && !TEST_MODE.load(Ordering::Relaxed) {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }

        let message = wparam.0 as u32;
        let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let up = message == WM_KEYUP || message == WM_SYSKEYUP;
        let vk = event.vkCode;

        if is_win_key(vk) {
            if down {
                WIN_DOWN.store(true, Ordering::Release);
            } else if up {
                WIN_DOWN.store(false, Ordering::Release);
                SPACE_HELD.store(false, Ordering::Release);
                HIGHLIGHT.store(0, Ordering::Release);
                post(WM_APP_HIDE, 0);
            }
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }

        if is_shift_key(vk) {
            if down {
                SHIFT_DOWN.store(true, Ordering::Release);
            } else if up {
                SHIFT_DOWN.store(false, Ordering::Release);
            }
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }

        let short = HotkeyBinding {
            vk: HOTKEY_SHORT_VK.load(Ordering::Relaxed),
            words: HOTKEY_SHORT_WORDS.load(Ordering::Relaxed),
        };
        let long = HotkeyBinding {
            vk: HOTKEY_LONG_VK.load(Ordering::Relaxed),
            words: HOTKEY_LONG_WORDS.load(Ordering::Relaxed),
        };
        let is_hotkey = (short.vk != 0 && vk == short.vk) || (long.vk != 0 && vk == long.vk);
        if is_hotkey
            && let Some(action) = corrector_action(
                vk,
                down,
                up,
                CORRECTOR_ENABLED.load(Ordering::Relaxed),
                foreground_excluded(),
                has_blocking_modifier(),
                short,
                long,
                &CORRECTOR_SHORT_HELD,
                &CORRECTOR_LONG_HELD,
            )
        {
            return match action {
                CorrectorAction::Pass => unsafe { CallNextHookEx(None, code, wparam, lparam) },
                CorrectorAction::Swallow => LRESULT(1),
                CorrectorAction::Post(words) => {
                    post(WM_APP_CORRECT, words);
                    LRESULT(1)
                }
            };
        }

        if vk == u32::from(VK_SPACE.0) {
            if down && handle_space_down() {
                return LRESULT(1);
            }
            if up && SPACE_HELD.swap(false, Ordering::AcqRel) {
                return LRESULT(1);
            }
        }
    }

    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Обрабатывает Space down при зажатом Win. `true` — событие нужно проглотить.
fn handle_space_down() -> bool {
    if !WIN_DOWN.load(Ordering::Acquire)
        && (physical_key_down(VK_LWIN) || physical_key_down(VK_RWIN))
    {
        // Хук мог пропустить Win down (например, стартовал с зажатым Win).
        WIN_DOWN.store(true, Ordering::Release);
    }
    if !WIN_DOWN.load(Ordering::Acquire) {
        return false;
    }

    if !physical_win_down() {
        WIN_DOWN.store(false, Ordering::Release);
        SPACE_HELD.store(false, Ordering::Release);
        HIGHLIGHT.store(0, Ordering::Release);
        post(WM_APP_HIDE, 0);
        return false;
    }

    if foreground_excluded() {
        // Не глотаем хвост прошлой комбинации в исключённом процессе.
        SPACE_HELD.store(false, Ordering::Release);
        HIGHLIGHT.store(0, Ordering::Release);
        return false;
    }

    if SHIFT_DOWN.load(Ordering::Acquire) && !physical_shift_down() {
        SHIFT_DOWN.store(false, Ordering::Release);
    }
    let shift = SHIFT_DOWN.load(Ordering::Acquire) || physical_shift_down();

    if SPACE_HELD.load(Ordering::Acquire) {
        return true;
    }
    SPACE_HELD.store(true, Ordering::Release);

    let highlight = HIGHLIGHT.load(Ordering::Acquire);
    let current = if highlight != 0 {
        Hkl::new(highlight)
    } else {
        foreground_layout()
    };

    let layouts = LayoutSet {
        en: load_layout(&LAYOUT_EN),
        ru: load_layout(&LAYOUT_RU),
        uk: load_layout(&LAYOUT_UK),
    };
    let target = next_layout_for(&layouts, current, shift);

    if shift && layouts.uk.is_none() {
        // UA не установлена: не меняем текущую раскладку и не отдаём
        // комбинацию системному переключателю.
        return true;
    }

    if !shift && target == current {
        // Альтернативы нет — не глотаем, чтобы не ломать системный тумблер.
        SPACE_HELD.store(false, Ordering::Release);
        return false;
    }

    send_dummy_key();
    HIGHLIGHT.store(target.raw(), Ordering::Release);
    post(WM_APP_SWITCH, target.raw() as usize);
    true
}

fn load_layout(value: &AtomicIsize) -> Option<Hkl> {
    let raw = value.load(Ordering::Acquire);
    (raw != 0).then(|| Hkl::new(raw))
}

fn is_win_key(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_shift_key(vk: u32) -> bool {
    vk == u32::from(VK_SHIFT.0) || vk == u32::from(VK_LSHIFT.0) || vk == u32::from(VK_RSHIFT.0)
}

/// Клавиша автозамены и число слов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HotkeyBinding {
    vk: u32,
    words: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CorrectorAction {
    Pass,
    Swallow,
    Post(usize),
}

#[allow(clippy::too_many_arguments)]
fn corrector_action(
    vk: u32,
    down: bool,
    up: bool,
    enabled: bool,
    excluded: bool,
    modifier_down: bool,
    short: HotkeyBinding,
    long: HotkeyBinding,
    short_held: &AtomicBool,
    long_held: &AtomicBool,
) -> Option<CorrectorAction> {
    let (binding, held) = if short.vk != 0 && vk == short.vk {
        (short, short_held)
    } else if long.vk != 0 && vk == long.vk {
        (long, long_held)
    } else {
        return None;
    };

    if !enabled || excluded {
        return Some(CorrectorAction::Pass);
    }
    if down {
        if modifier_down && !held.load(Ordering::Acquire) {
            return Some(CorrectorAction::Pass);
        }
        if held.swap(true, Ordering::AcqRel) {
            Some(CorrectorAction::Swallow)
        } else {
            Some(CorrectorAction::Post(binding.words))
        }
    } else if up {
        if held.swap(false, Ordering::AcqRel) {
            Some(CorrectorAction::Swallow)
        } else {
            Some(CorrectorAction::Pass)
        }
    } else {
        Some(CorrectorAction::Swallow)
    }
}

fn has_blocking_modifier() -> bool {
    physical_key_down(VK_CONTROL)
        || physical_key_down(VK_LCONTROL)
        || physical_key_down(VK_RCONTROL)
        || physical_key_down(VK_MENU)
        || physical_key_down(VK_LMENU)
        || physical_key_down(VK_RMENU)
        || physical_key_down(VK_LWIN)
        || physical_key_down(VK_RWIN)
}

/// `true`, если `LWin` или `RWin` физически нажаты по `GetAsyncKeyState`.
pub fn physical_win_down() -> bool {
    physical_key_down(VK_LWIN) || physical_key_down(VK_RWIN)
}

fn physical_shift_down() -> bool {
    physical_key_down(VK_SHIFT) || physical_key_down(VK_LSHIFT) || physical_key_down(VK_RSHIFT)
}

fn physical_key_down(key: VIRTUAL_KEY) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(key.0)) } as u16 & 0x8000) != 0
}

fn post(message: u32, payload: usize) {
    let target = TARGET.load(Ordering::Acquire);
    if target == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(target as *mut c_void)),
            message,
            WPARAM(payload),
            LPARAM(0),
        );
    }
}

fn send_dummy_key() {
    let mut inputs = [INPUT::default(); 2];
    inputs[0].r#type = INPUT_KEYBOARD;
    inputs[0].Anonymous.ki = KEYBDINPUT {
        wVk: VIRTUAL_KEY(DUMMY_VK),
        wScan: 0,
        dwFlags: KEYBD_EVENT_FLAGS(0),
        time: 0,
        dwExtraInfo: 0,
    };
    inputs[1].r#type = INPUT_KEYBOARD;
    inputs[1].Anonymous.ki = KEYBDINPUT {
        wVk: VIRTUAL_KEY(DUMMY_VK),
        wScan: 0,
        dwFlags: KEYEVENTF_KEYUP,
        time: 0,
        dwExtraInfo: 0,
    };
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_and_shift_keys_are_recognized() {
        assert!(is_win_key(u32::from(VK_LWIN.0)));
        assert!(is_win_key(u32::from(VK_RWIN.0)));
        assert!(!is_win_key(u32::from(VK_SPACE.0)));
        assert!(is_shift_key(u32::from(VK_SHIFT.0)));
        assert!(is_shift_key(u32::from(VK_LSHIFT.0)));
        assert!(is_shift_key(u32::from(VK_RSHIFT.0)));
        assert!(!is_shift_key(u32::from(VK_LWIN.0)));
    }

    fn bindings() -> (HotkeyBinding, HotkeyBinding) {
        (
            HotkeyBinding {
                vk: VK_PAUSE_CODE,
                words: 1,
            },
            HotkeyBinding {
                vk: VK_SCROLL_CODE,
                words: 10,
            },
        )
    }

    #[test]
    fn hotkey_keys_map_to_virtual_codes() {
        assert_eq!(hotkey_vk(HotkeyKey::Pause), VK_PAUSE_CODE);
        assert_eq!(hotkey_vk(HotkeyKey::ScrollLock), VK_SCROLL_CODE);
        assert_eq!(hotkey_vk(HotkeyKey::Disabled), 0);
    }

    #[test]
    fn corrector_action_debounces_and_keeps_held_per_key() {
        let pause_held = AtomicBool::new(false);
        let scroll_held = AtomicBool::new(false);
        let (short, long) = bindings();

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                false,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));
        assert!(!scroll_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Post(1))
        );
        assert!(pause_held.load(Ordering::Acquire));
        assert!(!scroll_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_SCROLL_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Post(10))
        );
        assert!(pause_held.load(Ordering::Acquire));
        assert!(scroll_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Swallow)
        );
        assert_eq!(
            corrector_action(
                VK_SCROLL_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Swallow)
        );

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                false,
                true,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Swallow)
        );
        assert!(!pause_held.load(Ordering::Acquire));
        assert!(
            scroll_held.load(Ordering::Acquire),
            "up Pause не должен сбрасывать ScrollLock"
        );

        assert_eq!(
            corrector_action(
                VK_SCROLL_CODE,
                false,
                true,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Swallow)
        );
        assert!(!scroll_held.load(Ordering::Acquire));
    }

    #[test]
    fn corrector_passes_through_excluded_or_disabled() {
        let pause_held = AtomicBool::new(false);
        let scroll_held = AtomicBool::new(false);
        let (short, long) = bindings();

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                true,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                false,
                true,
                true,
                true,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        let disabled_long = HotkeyBinding { vk: 0, words: 10 };
        assert_eq!(
            corrector_action(
                VK_SCROLL_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                disabled_long,
                &pause_held,
                &scroll_held
            ),
            None
        );
        assert_eq!(
            corrector_action(
                u32::from(VK_SPACE.0),
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            None
        );
    }

    #[test]
    fn custom_hotkey_words_use_configured_counts() {
        let pause_held = AtomicBool::new(false);
        let scroll_held = AtomicBool::new(false);
        let short = HotkeyBinding {
            vk: VK_PAUSE_CODE,
            words: 3,
        };
        let long = HotkeyBinding {
            vk: VK_SCROLL_CODE,
            words: 100,
        };
        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Post(3))
        );
        assert_eq!(
            corrector_action(
                VK_SCROLL_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Post(100))
        );
    }

    #[test]
    fn set_excluded_processes_resets_global_cache() {
        let _guard = exclusion::GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        exclusion::reset_global_cache();
        let mut requested = false;
        assert!(!exclusion::hook_excluded(0x55, 77, |_, _| {
            requested = true;
        }));
        assert!(requested);

        set_excluded_processes(&["Game.EXE".to_string()]);
        let snapshot = exclusion::cache_snapshot();
        assert_eq!(
            (snapshot.0, snapshot.1, snapshot.2),
            (0, 0, false),
            "reload обязан сбросить HWND/PID/excluded"
        );

        exclusion::reset_global_cache();
        set_excluded_processes(&[]);
    }

    #[test]
    fn layout_atomic_round_trips() {
        let value = AtomicIsize::new(Hkl::NONE.raw());
        assert_eq!(load_layout(&value), None);
        value.store(Hkl::new(0x0419_0419).raw(), Ordering::Release);
        assert_eq!(load_layout(&value), Some(Hkl::new(0x0419_0419)));
    }

    #[test]
    fn install_preparation_keeps_enabled_flag() {
        set_enabled(false);
        prepare_install(HWND(std::ptr::null_mut()), false);
        let preserved = !ENABLED.load(Ordering::Acquire);
        TARGET.store(0, Ordering::Release);
        TEST_MODE.store(false, Ordering::Release);
        set_enabled(true);
        assert!(preserved, "install preparation must not force ENABLED=true");
    }

    #[test]
    fn set_enabled_false_resets_hook_and_corrector_state() {
        WIN_DOWN.store(true, Ordering::Release);
        SHIFT_DOWN.store(true, Ordering::Release);
        SPACE_HELD.store(true, Ordering::Release);
        HIGHLIGHT.store(0x0409_0409, Ordering::Release);
        CORRECTOR_SHORT_HELD.store(true, Ordering::Release);
        CORRECTOR_LONG_HELD.store(true, Ordering::Release);

        set_enabled(false);

        assert!(!WIN_DOWN.load(Ordering::Acquire));
        assert!(!SHIFT_DOWN.load(Ordering::Acquire));
        assert!(!SPACE_HELD.load(Ordering::Acquire));
        assert_eq!(HIGHLIGHT.load(Ordering::Acquire), 0);
        assert!(!CORRECTOR_SHORT_HELD.load(Ordering::Acquire));
        assert!(!CORRECTOR_LONG_HELD.load(Ordering::Acquire));

        set_enabled(true);
    }

    #[test]
    fn corrector_passes_win_pause_and_ctrl_break_without_sticking() {
        let pause_held = AtomicBool::new(false);
        let scroll_held = AtomicBool::new(false);
        let (short, long) = bindings();

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                true,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                true,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                false,
                true,
                true,
                false,
                true,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                false,
                true,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Pass)
        );
        assert!(!pause_held.load(Ordering::Acquire));

        // Обычный старт корректора не ломается, даже если на up модификатор уже зажали.
        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                true,
                false,
                true,
                false,
                false,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Post(1))
        );
        assert!(pause_held.load(Ordering::Acquire));
        assert_eq!(
            corrector_action(
                VK_PAUSE_CODE,
                false,
                true,
                true,
                false,
                true,
                short,
                long,
                &pause_held,
                &scroll_held
            ),
            Some(CorrectorAction::Swallow)
        );
        assert!(!pause_held.load(Ordering::Acquire));
    }
}
