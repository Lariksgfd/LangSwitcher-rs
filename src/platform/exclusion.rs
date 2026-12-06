//! Кэш исключений foreground-процесса и его резолв в UI-потоке.
//!
//! LL-хук вызывает только [`hook_excluded`]: атомарный кэш и, при промахе,
//! запрос UI-потоку. `OpenProcess`, чтение реестра и аллокации живут здесь
//! и выполняются исключительно в [`resolve`] на UI-потоке.

use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::platform::process;

/// Результат решения по foreground-процессу для хука.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheLookup {
    Hit(bool),
    Pending,
    Request,
}

/// Атомарный кэш: без блокировок, `OpenProcess` и аллокаций.
pub struct ExclusionCache {
    hwnd: AtomicIsize,
    pid: AtomicU32,
    excluded: AtomicBool,
    pending_hwnd: AtomicIsize,
    pending_pid: AtomicU32,
}

impl ExclusionCache {
    pub const fn new() -> Self {
        Self {
            hwnd: AtomicIsize::new(0),
            pid: AtomicU32::new(0),
            excluded: AtomicBool::new(false),
            pending_hwnd: AtomicIsize::new(0),
            pending_pid: AtomicU32::new(0),
        }
    }

    pub fn lookup(&self, hwnd: isize, pid: u32) -> CacheLookup {
        if hwnd == 0 || pid == 0 {
            return CacheLookup::Hit(false);
        }
        if self.hwnd.load(Ordering::Acquire) == hwnd && self.pid.load(Ordering::Acquire) == pid {
            return CacheLookup::Hit(self.excluded.load(Ordering::Acquire));
        }
        if self.pid.load(Ordering::Acquire) == pid {
            // Другое окно того же процесса: имя exe не изменилось.
            self.hwnd.store(hwnd, Ordering::Release);
            return CacheLookup::Hit(self.excluded.load(Ordering::Acquire));
        }
        if self.pending_hwnd.load(Ordering::Acquire) == hwnd
            && self.pending_pid.load(Ordering::Acquire) == pid
        {
            return CacheLookup::Pending;
        }

        self.pending_hwnd.store(hwnd, Ordering::Release);
        self.pending_pid.store(pid, Ordering::Release);
        CacheLookup::Request
    }

    pub fn complete(&self, hwnd: isize, pid: u32, excluded: bool) {
        if self.pending_hwnd.load(Ordering::Acquire) != hwnd
            || self.pending_pid.load(Ordering::Acquire) != pid
        {
            return;
        }
        self.hwnd.store(hwnd, Ordering::Release);
        self.pid.store(pid, Ordering::Release);
        self.excluded.store(excluded, Ordering::Release);
        self.pending_hwnd.store(0, Ordering::Release);
        self.pending_pid.store(0, Ordering::Release);
    }

    pub fn clear_pending(&self, hwnd: isize, pid: u32) {
        if self.pending_hwnd.load(Ordering::Acquire) == hwnd
            && self.pending_pid.load(Ordering::Acquire) == pid
        {
            self.pending_hwnd.store(0, Ordering::Release);
            self.pending_pid.store(0, Ordering::Release);
        }
    }

    pub fn reset(&self) {
        self.hwnd.store(0, Ordering::Release);
        self.pid.store(0, Ordering::Release);
        self.excluded.store(false, Ordering::Release);
        self.pending_hwnd.store(0, Ordering::Release);
        self.pending_pid.store(0, Ordering::Release);
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> (isize, u32, bool, isize, u32) {
        (
            self.hwnd.load(Ordering::Acquire),
            self.pid.load(Ordering::Acquire),
            self.excluded.load(Ordering::Acquire),
            self.pending_hwnd.load(Ordering::Acquire),
            self.pending_pid.load(Ordering::Acquire),
        )
    }
}

static CACHE: ExclusionCache = ExclusionCache::new();
static EXCLUDED_PROCESSES: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Заменяет список исключений и сбрасывает кэш. Вызывается на UI-потоке
/// при старте и `--reload`.
pub fn set_patterns(patterns: &[String]) {
    if let Ok(mut guard) = EXCLUDED_PROCESSES.write() {
        *guard = patterns.to_vec();
    }
    CACHE.reset();
}

/// Только атомарное чтение кэша для LL-хука. `Request` означает, что хук
/// обязан отправить запрос UI-потоку; резолва здесь нет.
pub fn hook_excluded<F: FnMut(isize, u32)>(hwnd: isize, pid: u32, request: F) -> bool {
    cached_excluded(&CACHE, hwnd, pid, request)
}

fn cached_excluded<F: FnMut(isize, u32)>(
    cache: &ExclusionCache,
    hwnd: isize,
    pid: u32,
    mut request: F,
) -> bool {
    match cache.lookup(hwnd, pid) {
        CacheLookup::Hit(excluded) => excluded,
        CacheLookup::Pending => false,
        CacheLookup::Request => {
            request(hwnd, pid);
            false
        }
    }
}

/// `HWND/PID` текущего foreground; быстрые Win32-вызовы без открытия процесса.
pub fn foreground_identity() -> Option<(isize, u32)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    (pid != 0).then_some((hwnd.0 as isize, pid))
}

/// Отправляет запрос на резолв, если для этого foreground ещё нет pending.
/// `post` возвращает `false`, если сообщение не ушло — тогда pending
/// снимается, чтобы следующее событие попробовало снова.
pub fn request_for<F: FnMut(isize, u32) -> bool>(hwnd: isize, pid: u32, mut post: F) {
    if CACHE.lookup(hwnd, pid) == CacheLookup::Request && !post(hwnd, pid) {
        CACHE.clear_pending(hwnd, pid);
    }
}

/// То же для текущего foreground (warm-up по `EVENT_SYSTEM_FOREGROUND`).
pub fn request_current<F: FnMut(isize, u32) -> bool>(post: F) {
    if let Some((hwnd, pid)) = foreground_identity() {
        request_for(hwnd, pid, post);
    }
}

pub fn clear_pending(hwnd: isize, pid: u32) {
    CACHE.clear_pending(hwnd, pid);
}

pub fn reset_cache() {
    CACHE.reset();
}

/// Резолв имени процесса и matcher. Только UI-поток; в LL-хуке не
/// вызывается.
pub fn resolve(hwnd: isize, pid: u32) {
    if foreground_identity() != Some((hwnd, pid)) {
        CACHE.clear_pending(hwnd, pid);
        return;
    }

    let patterns = match EXCLUDED_PROCESSES.try_read() {
        Ok(patterns) => patterns.clone(),
        Err(_) => {
            CACHE.clear_pending(hwnd, pid);
            return;
        }
    };
    let excluded = process::exe_name_for_pid(pid)
        .map(|name| process::any_match(&patterns, &name))
        .unwrap_or(false);
    CACHE.complete(hwnd, pid, excluded);
    log::debug!("исключение процесса pid={pid}: excluded={excluded}");
}

#[cfg(test)]
pub fn cache_snapshot() -> (isize, u32, bool, isize, u32) {
    CACHE.snapshot()
}

#[cfg(test)]
pub fn reset_global_cache() {
    CACHE.reset();
}

/// Сериализует тесты, которые трогают глобальный кэш/список паттернов.
#[cfg(test)]
pub(crate) static GLOBAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn cache_miss_requests_once_then_uses_resolved_value() {
        let cache = ExclusionCache::new();
        let requests = Cell::new(0usize);
        let mut request = |hwnd, pid| {
            assert_eq!((hwnd, pid), (0x10, 100));
            requests.set(requests.get() + 1);
        };

        assert!(!cached_excluded(&cache, 0x10, 100, &mut request));
        assert_eq!(
            requests.get(),
            1,
            "первый промах должен отправить ровно один запрос"
        );
        assert!(!cached_excluded(&cache, 0x10, 100, &mut request));
        assert_eq!(requests.get(), 1, "пока запрос pending, повторно не спамим");

        cache.complete(0x10, 100, true);
        assert!(cached_excluded(&cache, 0x10, 100, &mut request));
        assert_eq!(requests.get(), 1);

        // Другое окно того же процесса — резолв не нужен.
        assert!(cached_excluded(&cache, 0x20, 100, &mut request));
        assert_eq!(requests.get(), 1);
        assert_eq!(cache.snapshot(), (0x20, 100, true, 0, 0));
    }

    #[test]
    fn cache_ignores_stale_completion_and_reset_requests_again() {
        let cache = ExclusionCache::new();
        let requests = Cell::new(0usize);
        let mut request = |_, _| requests.set(requests.get() + 1);

        assert!(!cached_excluded(&cache, 0x10, 100, &mut request));
        cache.complete(0x99, 999, true);
        assert_eq!(
            cache.lookup(0x10, 100),
            CacheLookup::Pending,
            "чужой ответ не должен закрывать pending"
        );

        cache.reset();
        assert_eq!(cache.snapshot(), (0, 0, false, 0, 0));
        assert!(!cached_excluded(&cache, 0x10, 100, &mut request));
        assert_eq!(requests.get(), 2);

        cache.complete(0x10, 100, false);
        assert!(!cached_excluded(&cache, 0x10, 100, &mut request));
        assert_eq!(requests.get(), 2);
    }

    #[test]
    fn request_for_posts_once_per_pending_foreground() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reset_global_cache();

        let posted = Cell::new(0usize);
        request_for(0x10, 100, |hwnd, pid| {
            assert_eq!((hwnd, pid), (0x10, 100));
            posted.set(posted.get() + 1);
            true
        });
        assert_eq!(posted.get(), 1);

        request_for(0x10, 100, |_, _| {
            posted.set(posted.get() + 1);
            true
        });
        assert_eq!(posted.get(), 1, "pending не должен спамить запросами");

        reset_global_cache();
        request_for(0x10, 100, |_, _| {
            posted.set(posted.get() + 1);
            true
        });
        assert_eq!(posted.get(), 2, "reset должен разрешить новый запрос");

        reset_global_cache();
        request_for(0x20, 200, |_, _| false);
        request_for(0x20, 200, |_, _| {
            posted.set(posted.get() + 1);
            true
        });
        assert_eq!(
            posted.get(),
            3,
            "неудачный post снимает pending для повтора"
        );

        reset_global_cache();
    }

    #[test]
    fn patterns_reload_resets_global_cache() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        reset_global_cache();
        assert_eq!(CACHE.lookup(0x55, 77), CacheLookup::Request);
        CACHE.complete(0x55, 77, true);
        assert_eq!(CACHE.snapshot(), (0x55, 77, true, 0, 0));

        set_patterns(&["Game.EXE".to_string()]);
        let snapshot = CACHE.snapshot();
        assert_eq!(
            (snapshot.0, snapshot.1, snapshot.2),
            (0, 0, false),
            "reload обязан сбросить HWND/PID/excluded"
        );

        reset_global_cache();
        set_patterns(&[]);
    }

    #[test]
    fn reused_hwnd_with_different_pid_misses_cache() {
        let cache = ExclusionCache::new();
        assert_eq!(cache.lookup(0x10, 100), CacheLookup::Request);
        cache.complete(0x10, 100, true);
        assert_eq!(cache.lookup(0x10, 100), CacheLookup::Hit(true));

        assert_eq!(
            cache.lookup(0x10, 200),
            CacheLookup::Request,
            "новый pid при том же HWND не должен получать старый результат"
        );
        cache.complete(0x10, 200, false);
        assert_eq!(cache.lookup(0x10, 200), CacheLookup::Hit(false));
    }
}
