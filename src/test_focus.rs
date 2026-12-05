//! Надёжная активация тестовых окон для `--hooktest`/`--correcttest`.
//!
//! Windows не даёт фоновому процессу забрать foreground обычным
//! `SetForegroundWindow`. Здесь используется `AttachThreadInput` к текущему
//! foreground и владельцу тестового окна; вложение снимается guard'ом даже
//! при раннем выходе или панике.
//!
//! В боевом коде (`app.rs`) этот модуль не используется.

use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowThreadProcessId, SW_SHOW, SetForegroundWindow, ShowWindow,
};

const FOCUS_STEP: Duration = Duration::from_millis(30);
const FOCUS_TIMEOUT: Duration = Duration::from_secs(3);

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
    let mut thread = 0u32;
    unsafe {
        GetWindowThreadProcessId(target, Some(&mut thread));
    }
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

fn activate_once(target: HWND, focus: Option<HWND>) -> bool {
    if target.is_invalid() {
        return false;
    }

    let foreground = unsafe { GetForegroundWindow() };
    let mut foreground_thread = 0u32;
    if !foreground.is_invalid() {
        unsafe {
            GetWindowThreadProcessId(foreground, Some(&mut foreground_thread));
        }
    }
    let mut target_thread = 0u32;
    unsafe {
        GetWindowThreadProcessId(target, Some(&mut target_thread));
    }

    let current = unsafe { GetCurrentThreadId() };
    let threads = attachment_targets(current, &[foreground_thread, target_thread]);
    let _guard = attach_threads(threads);

    unsafe {
        let _ = ShowWindow(target, SW_SHOW);
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        let _ = SetActiveWindow(target);
        let _ = SetFocus(Some(focus.unwrap_or(target)));
    }
    is_active(target, focus)
}

/// Показывает/активирует окно и ждёт foreground (+ фокус, если задан).
pub fn activate_window(target: HWND, focus: Option<HWND>, timeout: Duration) -> bool {
    poll_until(
        timeout,
        FOCUS_STEP,
        || activate_once(target, focus),
        thread::sleep,
    )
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
