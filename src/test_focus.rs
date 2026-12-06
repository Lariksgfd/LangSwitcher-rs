//! Надёжная активация тестовых окон для `--hooktest`/`--correcttest`.
//!
//! Windows foreground-lock не даёт фоновому процессу забрать foreground
//! обычным `SetForegroundWindow`. Для тестов используется классический трюк:
//! инжект `VK_MENU` (Alt) down, затем `SetForegroundWindow` и обязательный
//! Alt up через RAII-guard. `AttachThreadInput` к текущему foreground и
//! владельцу окна дополнительно помогает фокусу. Всё это только тестовая
//! обвязка; в боевом коде (`app.rs`) модуль не используется.
//!
//! Полный `--hooktest` всё равно нельзя запускать, когда в foreground игра
//! в exclusive-fullscreen: Alt-трюк и смена фокуса там нежелательны.

use std::mem::size_of;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    SetActiveWindow, SetFocus, VIRTUAL_KEY, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DispatchMessageW, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, SW_SHOW, SetForegroundWindow,
    ShowWindow, TranslateMessage, WM_QUIT,
};

const FOCUS_STEP: Duration = Duration::from_millis(30);
const FOCUS_TIMEOUT: Duration = Duration::from_secs(3);
const ALT_DOWN_SETTLE: Duration = Duration::from_millis(30);
const ALT_UP_SETTLE: Duration = Duration::from_millis(25);
const DUMMY_VK: u16 = 0xE8;

/// Уникальные чужие thread id, к которым нужно присоединиться.
pub fn attachment_targets(own: u32, threads: &[u32]) -> Vec<u32> {
    let mut targets = Vec::new();
    for &thread in threads {
        if thread != 0 && thread != own && !targets.contains(&thread) {
            targets.push(thread);
        }
    }
    targets
}

/// Снимает `AttachThreadInput` для всех присоединённых потоков при `Drop`.
pub struct DetachGuard<F: FnMut(u32)> {
    threads: Vec<u32>,
    detach: F,
}

impl<F: FnMut(u32)> DetachGuard<F> {
    fn new(threads: Vec<u32>, detach: F) -> Self {
        Self { threads, detach }
    }
}

impl<F: FnMut(u32)> Drop for DetachGuard<F> {
    fn drop(&mut self) {
        for thread in &self.threads {
            (self.detach)(*thread);
        }
    }
}

fn attach_threads(threads: Vec<u32>) -> DetachGuard<impl FnMut(u32)> {
    let current = unsafe { GetCurrentThreadId() };
    let mut attached = Vec::new();
    for thread in threads {
        if unsafe { AttachThreadInput(current, thread, true) }.0 != 0 {
            attached.push(thread);
        }
    }
    DetachGuard::new(attached, move |thread| unsafe {
        let _ = AttachThreadInput(current, thread, false);
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnlockAction {
    AltDown,
    DummyTap,
    AltUp,
}

/// Alt down/up вокруг `SetForegroundWindow`: RAII гарантирует keyup.
struct AltUnlock<F: FnMut(UnlockAction) -> bool> {
    send: F,
    down_sent: bool,
}

impl<F: FnMut(UnlockAction) -> bool> AltUnlock<F> {
    fn inject(mut send: F) -> Self {
        let down_sent = send(UnlockAction::AltDown);
        Self { send, down_sent }
    }

    fn release(&mut self) {
        if self.down_sent {
            // Dummy key 0xE8 не даёт Windows считать это нажатием голого Alt
            // и открывать системное меню (`SC_KEYMENU`) при отпускании.
            let _ = (self.send)(UnlockAction::DummyTap);
            let _ = (self.send)(UnlockAction::AltUp);
            self.down_sent = false;
        }
    }
}

impl<F: FnMut(UnlockAction) -> bool> Drop for AltUnlock<F> {
    fn drop(&mut self) {
        self.release();
    }
}

fn key_input(vk: VIRTUAL_KEY, down: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if down {
                    KEYBD_EVENT_FLAGS(0)
                } else {
                    KEYEVENTF_KEYUP
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_unlock_action(action: UnlockAction) -> bool {
    match action {
        UnlockAction::AltDown => {
            let inputs = [key_input(VK_MENU, true)];
            unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == 1 }
        }
        UnlockAction::DummyTap => {
            let dummy = VIRTUAL_KEY(DUMMY_VK);
            let inputs = [key_input(dummy, true), key_input(dummy, false)];
            unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == 2 }
        }
        UnlockAction::AltUp => {
            let inputs = [key_input(VK_MENU, false)];
            unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == 1 }
        }
    }
}

/// Ожидание с инъектируемыми часами/сном: тестируется без Win32 и реального
/// таймаута. `check` вызывается до первого `sleep`.
pub fn poll_until<F, S>(timeout: Duration, step: Duration, mut check: F, mut sleep: S) -> bool
where
    F: FnMut() -> bool,
    S: FnMut(Duration),
{
    let step = step.max(Duration::from_millis(1));
    let mut waited = Duration::ZERO;
    loop {
        if check() {
            return true;
        }
        if waited >= timeout {
            return false;
        }
        sleep(step);
        waited += step;
    }
}

/// Фокус окна потока `target`, если поток удалось опросить.
pub fn focused_window(target: HWND) -> Option<HWND> {
    if target.is_invalid() {
        return None;
    }
    // Return value GetWindowThreadProcessId — это THREAD id создателя окна;
    // out-параметр (второй аргумент) — PROCESS id. GetGUIThreadInfo требует
    // именно thread id, поэтому берём return value, а не out-параметр.
    let thread = unsafe { GetWindowThreadProcessId(target, None) };
    if thread == 0 {
        return None;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(thread, &mut info) }.is_err() {
        return None;
    }
    (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus)
}

fn is_active(target: HWND, focus: Option<HWND>) -> bool {
    if unsafe { GetForegroundWindow() } != target {
        return false;
    }
    match focus {
        Some(expected) => focused_window(target) == Some(expected),
        None => true,
    }
}

#[derive(Debug, Clone, Copy)]
struct AttemptReport {
    active: bool,
    foreground: isize,
    target: isize,
    focused: Option<isize>,
    thread: u32,
    set_foreground: Option<bool>,
    set_active: bool,
    set_focus: bool,
}

fn attempt_report(target: HWND, active: bool) -> AttemptReport {
    // Return value — thread id создателя окна, out-параметр — process id.
    let thread = if target.is_invalid() {
        0
    } else {
        unsafe { GetWindowThreadProcessId(target, None) }
    };
    AttemptReport {
        active,
        foreground: unsafe { GetForegroundWindow() }.0 as isize,
        target: target.0 as isize,
        focused: focused_window(target).map(|window| window.0 as isize),
        thread,
        set_foreground: None,
        set_active: false,
        set_focus: false,
    }
}

/// Alt-разблокировка нужна только если окно ещё не foreground. Если target
/// уже foreground, но фокус не тот, достаточно SetActiveWindow/SetFocus.
fn needs_foreground_unlock(foreground_is_target: bool) -> bool {
    !foreground_is_target
}

/// Порядок после Alt down: foreground → Alt up → active → focus. Выделен
/// для проверки, что keyup не уходит после SetFocus.
fn focus_after_unlock<Fg, Rel, Act, Focus>(
    mut set_foreground: Fg,
    mut release_alt: Rel,
    mut set_active: Act,
    mut set_focus: Focus,
) -> (bool, bool, bool)
where
    Fg: FnMut() -> bool,
    Rel: FnMut(),
    Act: FnMut() -> bool,
    Focus: FnMut() -> bool,
{
    let foreground = set_foreground();
    release_alt();
    let active = set_active();
    let focus = set_focus();
    (foreground, active, focus)
}

fn pump_messages() {
    let mut message = MSG::default();
    // WM_QUIT не глотаем: оставляем его в очереди, обрабатывая остальное.
    while unsafe { PeekMessageW(&mut message, None, 0, WM_QUIT - 1, PM_REMOVE) }.0 != 0 {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    while unsafe { PeekMessageW(&mut message, None, WM_QUIT + 1, u32::MAX, PM_REMOVE) }.0 != 0 {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn activate_once(target: HWND, focus: Option<HWND>, allow_alt_unlock: bool) -> AttemptReport {
    if target.is_invalid() {
        return attempt_report(target, false);
    }
    if is_active(target, focus) {
        return attempt_report(target, true);
    }

    let foreground = unsafe { GetForegroundWindow() };
    let foreground_is_target = foreground == target;
    // AttachThreadInput требует thread id: return value, НЕ out-параметр
    // (out-параметр — это process id).
    let foreground_thread = if foreground.is_invalid() {
        0
    } else {
        unsafe { GetWindowThreadProcessId(foreground, None) }
    };
    let target_thread = unsafe { GetWindowThreadProcessId(target, None) };

    let current = unsafe { GetCurrentThreadId() };
    let threads = attachment_targets(current, &[foreground_thread, target_thread]);
    let guard = attach_threads(threads);

    unsafe {
        let _ = ShowWindow(target, SW_SHOW);
        let _ = BringWindowToTop(target);
    }

    let mut report = attempt_report(target, false);
    if allow_alt_unlock && needs_foreground_unlock(foreground_is_target) {
        // Alt down снимает foreground-lock; keyup обязан уйти раньше
        // SetActiveWindow/SetFocus и при ошибке.
        let mut unlock = AltUnlock::inject(send_unlock_action);
        thread::sleep(ALT_DOWN_SETTLE);
        let (set_foreground, set_active, set_focus) = focus_after_unlock(
            || {
                let ok = unsafe { SetForegroundWindow(target) }.0 != 0;
                thread::sleep(ALT_UP_SETTLE);
                ok
            },
            || unlock.release(),
            || unsafe { SetActiveWindow(target) }.is_ok(),
            || unsafe { SetFocus(Some(focus.unwrap_or(target))) }.is_ok(),
        );
        report.set_foreground = Some(set_foreground);
        report.set_active = set_active;
        report.set_focus = set_focus;
    } else {
        if !foreground_is_target {
            report.set_foreground = Some(unsafe { SetForegroundWindow(target) }.0 != 0);
        }
        report.set_active = unsafe { SetActiveWindow(target) }.is_ok();
        report.set_focus = unsafe { SetFocus(Some(focus.unwrap_or(target))) }.is_ok();
    }

    drop(guard);
    pump_messages();

    let mut result = attempt_report(target, is_active(target, focus));
    result.set_foreground = report.set_foreground;
    result.set_active = report.set_active;
    result.set_focus = report.set_focus;
    result
}

/// Показывает/активирует окно и ждёт foreground (+ фокус, если задан).
/// Между попытками обрабатывает очередь сообщений потока-владельца окна.
pub fn activate_window(target: HWND, focus: Option<HWND>, timeout: Duration) -> bool {
    if target.is_invalid() {
        log::warn!("test_focus: невалидный target для активации");
        return false;
    }

    let mut attempts = 0u32;
    let mut last = attempt_report(target, false);
    let success = poll_until(
        timeout,
        FOCUS_STEP,
        || {
            attempts += 1;
            last = activate_once(target, focus, attempts >= 2);
            last.active
        },
        |step| {
            pump_messages();
            thread::sleep(step);
        },
    );
    if success {
        return true;
    }

    let focused = last
        .focused
        .map(|window| format!("0x{window:X}"))
        .unwrap_or_else(|| "None".to_string());
    log::warn!(
        "test_focus: не удалось активировать окно: attempts={attempts} foreground=0x{:X} \
         target=0x{:X} focused={focused} thread={} set_foreground={:?} set_active={} \
         set_focus={}",
        last.foreground,
        last.target,
        last.thread,
        last.set_foreground,
        last.set_active,
        last.set_focus
    );
    false
}

/// Активный тестовый сценарий: окно и нужный child должны получить фокус.
pub fn activate_test_window(target: HWND, focus: HWND) -> bool {
    activate_window(target, Some(focus), FOCUS_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn attachment_targets_excludes_own_and_duplicates() {
        assert_eq!(attachment_targets(7, &[0, 7, 11, 11, 12]), vec![11, 12]);
        assert_eq!(attachment_targets(7, &[]), Vec::<u32>::new());
        assert_eq!(attachment_targets(7, &[0, 7]), Vec::<u32>::new());
    }

    #[test]
    fn detach_guard_calls_detach_for_every_thread_on_drop() {
        let detached = RefCell::new(Vec::new());
        {
            let _guard = DetachGuard::new(vec![11, 12], |thread| {
                detached.borrow_mut().push(thread);
            });
        }
        assert_eq!(*detached.borrow(), vec![11, 12]);
    }

    #[test]
    fn poll_until_returns_true_when_check_succeeds() {
        let attempts = Cell::new(0usize);
        let sleeps = Cell::new(0usize);
        let ok = poll_until(
            Duration::from_millis(100),
            Duration::from_millis(30),
            || {
                attempts.set(attempts.get() + 1);
                attempts.get() >= 3
            },
            |_| sleeps.set(sleeps.get() + 1),
        );
        assert!(ok);
        assert_eq!(sleeps.get(), 2);
    }

    #[test]
    fn unlock_is_not_needed_when_target_is_foreground() {
        assert!(!needs_foreground_unlock(true));
        assert!(needs_foreground_unlock(false));
    }

    #[test]
    fn alt_release_happens_before_active_and_focus() {
        let order = RefCell::new(Vec::new());
        let (foreground, active, focus) = focus_after_unlock(
            || {
                order.borrow_mut().push("foreground");
                true
            },
            || order.borrow_mut().push("release"),
            || {
                order.borrow_mut().push("active");
                true
            },
            || {
                order.borrow_mut().push("focus");
                true
            },
        );

        assert!(foreground);
        assert!(active);
        assert!(focus);
        assert_eq!(
            *order.borrow(),
            vec!["foreground", "release", "active", "focus"]
        );
    }

    #[test]
    fn alt_unlock_releases_on_drop_after_failed_attempt() {
        let calls = RefCell::new(Vec::new());
        {
            let _unlock = AltUnlock::inject(|action| {
                calls.borrow_mut().push(action);
                true
            });
        }
        assert_eq!(
            *calls.borrow(),
            vec![
                UnlockAction::AltDown,
                UnlockAction::DummyTap,
                UnlockAction::AltUp
            ]
        );
    }

    #[test]
    fn alt_unlock_release_is_idempotent() {
        let calls = RefCell::new(Vec::new());
        let mut unlock = AltUnlock::inject(|action| {
            calls.borrow_mut().push(action);
            true
        });
        unlock.release();
        unlock.release();
        drop(unlock);
        assert_eq!(
            *calls.borrow(),
            vec![
                UnlockAction::AltDown,
                UnlockAction::DummyTap,
                UnlockAction::AltUp
            ]
        );
    }

    #[test]
    fn alt_unlock_does_not_release_when_down_failed() {
        let calls = RefCell::new(Vec::new());
        {
            let _unlock = AltUnlock::inject(|action| {
                calls.borrow_mut().push(action);
                false
            });
        }
        assert_eq!(*calls.borrow(), vec![UnlockAction::AltDown]);
    }

    #[test]
    fn poll_until_returns_false_after_timeout() {
        let sleeps = Cell::new(0usize);
        let ok = poll_until(
            Duration::from_millis(100),
            Duration::from_millis(30),
            || false,
            |_| sleeps.set(sleeps.get() + 1),
        );
        assert!(!ok);
        assert!(sleeps.get() >= 1);
    }
}
