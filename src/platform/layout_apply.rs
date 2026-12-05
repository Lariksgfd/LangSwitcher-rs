//! Применение раскладки к активному окну без `AttachThreadInput`.
//!
//! `request_layout` — неблокирующий путь для UI-потока: постит
//! `WM_INPUTLANGCHANGEREQUEST` с `INPUTLANGCHANGE_SYSCHARSET` в foreground и
//! focused child, применяет `ActivateKeyboardLayout(KLF_SETFORPROCESS)` к
//! своему потоку и сразу возвращается. Проверка точного `HKL` и fallback
//! `wParam=0` выполняются в worker-потоке с номером поколения: новый запрос
//! или restore отменяет старый worker до того, как тот успеет отправить
//! fallback.
//!
//! `apply_layout_blocking` с теми же проверками оставлен для `--selftest` и
//! `--hooktest`, где блокировка допустима и нужен синхронный результат.

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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

/// Сериализует выдачу поколений, начальный post и fallback старого worker.
static REQUEST_LOCK: Mutex<()> = Mutex::new(());
/// Каждый запрос/restore увеличивает поколение; worker сверяет своё.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Активный worker и уже заменённые, но ещё не завершившиеся worker'ы.
static WORKERS: Mutex<WorkerPool> = Mutex::new(WorkerPool {
    active: None,
    retired: Vec::new(),
});

struct WorkerEntry {
    done: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

struct WorkerPool {
    active: Option<WorkerEntry>,
    retired: Vec<WorkerEntry>,
}

/// Раскладка окна; `Hkl::NONE`, если окно или поток недоступны.
pub fn layout_of_window(window: HWND) -> Hkl {
    if window.is_invalid() {
        return Hkl::NONE;
    }
    let thread_id = unsafe { GetWindowThreadProcessId(window, None) };
    if thread_id == 0 {
        return Hkl::NONE;
    }
    read_thread_layout(thread_id)
}

/// Раскладка текущего foreground-окна.
pub fn foreground_layout() -> Hkl {
    layout_of_window(unsafe { GetForegroundWindow() })
}

/// Неблокирующий запрос раскладки для UI-потока.
///
/// `true` — worker создан, проверка и fallback выполняются асинхронно.
/// `false` — нет target/foreground либо worker не запустился; fallback не будет.
pub fn request_layout(target: Hkl, window: Option<HWND>) -> bool {
    if target.is_none() {
        return false;
    }
    let Some((foreground, thread_id)) = resolve_target(window) else {
        return false;
    };

    let _request = lock_request();
    let generation = next_generation();
    log::info!("request: {} -> tid {thread_id}", lang_of(target).label());
    post_request(foreground, thread_id, target, INPUTLANGCHANGE_SYSCHARSET);
    let _ = unsafe { ActivateKeyboardLayout(target.to_win32(), KLF_SETFORPROCESS) };

    let spawned = spawn_verify(target, foreground, thread_id, generation);
    handle_spawn_result(spawned)
}

/// Синхронно применяет `target` и проверяет точный `HKL`.
///
/// Только для selftest/hooktest worker-потоков и shutdown: внутри есть
/// короткие `Sleep`, которые нельзя вызывать из UI-потока с LL-хуком.
pub fn apply_layout_blocking(target: Hkl, window: Option<HWND>) -> bool {
    if target.is_none() {
        return false;
    }
    let Some((foreground, thread_id)) = resolve_target(window) else {
        return false;
    };

    let generation = {
        let _request = lock_request();
        let generation = next_generation();
        log::info!("apply: {} -> tid {thread_id}", lang_of(target).label());
        post_request(foreground, thread_id, target, INPUTLANGCHANGE_SYSCHARSET);
        let _ = unsafe { ActivateKeyboardLayout(target.to_win32(), KLF_SETFORPROCESS) };
        generation
    };

    if verify_exact(thread_id, target, generation) {
        log::info!("apply: {} ok", lang_of(target).label());
        return true;
    }

    let _request = lock_request();
    if !generation_is_current(generation) {
        log::warn!("apply: {} прерван новым запросом", lang_of(target).label());
        return false;
    }
    log::warn!(
        "apply: {} не подтвердился, повтор с wParam=0",
        lang_of(target).label()
    );
    post_request(foreground, thread_id, target, 0);
    drop(_request);

    let ok = verify_exact(thread_id, target, generation);
    if ok {
        log::info!("apply: {} ok (fallback)", lang_of(target).label());
    } else if generation_is_current(generation) {
        log::warn!("apply: {} не применился", lang_of(target).label());
    }
    ok
}

/// Отменяет активные проверки и ждёт их завершения (shutdown).
///
/// После таймаута всё равно делает `join`: worker ограничен несколькими
/// короткими `Sleep` и обязан завершиться, а процесс не должен выходить с
/// живым потоком.
pub fn wait_for_workers(timeout: Duration) {
    {
        let _request = lock_request();
        next_generation();
    }

    let workers = take_workers();
    if workers.is_empty() {
        return;
    }

    let count = workers.len();
    let deadline = Instant::now() + timeout;
    for worker in &workers {
        while !worker.done.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    if workers
        .iter()
        .any(|worker| !worker.done.load(Ordering::Acquire))
    {
        log::warn!("layout workers: таймаут ожидания, всё равно join");
    }

    for worker in workers {
        if worker.handle.join().is_err() {
            log::error!("layout worker panic");
        }
    }
    log::info!("layout workers: остановлено {count}");
}

fn resolve_target(window: Option<HWND>) -> Option<(HWND, u32)> {
    let foreground = window.filter(|hwnd| !hwnd.is_invalid()).or_else(|| {
        let hwnd = unsafe { GetForegroundWindow() };
        (!hwnd.is_invalid()).then_some(hwnd)
    });
    let Some(foreground) = foreground else {
        log::warn!("apply: нет foreground-окна");
        return None;
    };

    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    if thread_id == 0 {
        log::warn!("apply: не удалось получить thread id foreground-окна");
        return None;
    }
    Some((foreground, thread_id))
}

fn spawn_verify(
    target: Hkl,
    foreground: HWND,
    thread_id: u32,
    generation: u64,
) -> io::Result<WorkerEntry> {
    let foreground_raw = foreground.0 as isize;
    let done = Arc::new(AtomicBool::new(false));
    let done_worker = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name("layout-verify".to_string())
        .spawn(move || {
            let _done = WorkerDone(done_worker);
            run_verify(target, foreground_raw, thread_id, generation);
        })?;

    Ok(WorkerEntry { done, handle })
}

fn run_verify(target: Hkl, foreground_raw: isize, thread_id: u32, generation: u64) {
    if !generation_is_current(generation) {
        return;
    }
    let foreground = HWND(foreground_raw as *mut c_void);

    if verify_exact(thread_id, target, generation) {
        log::info!("request: {} ok", lang_of(target).label());
        return;
    }
    if !generation_is_current(generation) {
        return;
    }

    {
        let _request = lock_request();
        if !generation_is_current(generation) {
            return;
        }
        log::warn!(
            "request: {} не подтвердился, fallback wParam=0",
            lang_of(target).label()
        );
        post_request(foreground, thread_id, target, 0);
    }

    if verify_exact(thread_id, target, generation) {
        log::info!("request: {} ok (fallback)", lang_of(target).label());
    } else if generation_is_current(generation) {
        log::warn!("request: {} не применился", lang_of(target).label());
    }
}

fn handle_spawn_result(result: io::Result<WorkerEntry>) -> bool {
    match result {
        Ok(worker) => {
            register_worker(worker);
            cleanup_finished_workers();
            true
        }
        Err(error) => {
            log::warn!("request: worker не создан: {error}");
            retire_active_worker();
            cleanup_finished_workers();
            false
        }
    }
}

fn register_worker(worker: WorkerEntry) {
    let mut pool = lock_workers();
    if let Some(active) = pool.active.take() {
        pool.retired.push(active);
    }
    pool.active = Some(worker);
}

fn retire_active_worker() {
    let mut pool = lock_workers();
    if let Some(active) = pool.active.take() {
        pool.retired.push(active);
    }
}

fn cleanup_finished_workers() {
    // Новый запрос не должен join-ить в UI-потоке. Завершённый worker уже
    // не может ничего отправить, поэтому его handle можно просто отпустить.
    let mut pool = lock_workers();
    pool.retired.retain(|worker| !worker.handle.is_finished());
}

fn take_workers() -> Vec<WorkerEntry> {
    let mut pool = lock_workers();
    let mut workers = Vec::new();
    if let Some(active) = pool.active.take() {
        workers.push(active);
    }
    workers.append(&mut pool.retired);
    workers
}

fn lock_request() -> MutexGuard<'static, ()> {
    REQUEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock_workers() -> MutexGuard<'static, WorkerPool> {
    WORKERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Вызывать только под `REQUEST_LOCK`.
fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

fn generation_is_current(generation: u64) -> bool {
    GENERATION.load(Ordering::Acquire) == generation
}

fn read_thread_layout(thread_id: u32) -> Hkl {
    Hkl::from_win32(unsafe { GetKeyboardLayout(thread_id) })
}

/// Сравнение строго по `HKL`, без fallback на семейство языка.
fn same_layout(current: Hkl, target: Hkl) -> bool {
    current == target
}

fn verify_exact(thread_id: u32, target: Hkl, generation: u64) -> bool {
    let mut last = Hkl::NONE;
    let mut saw_same_language = false;

    for attempt in 0..VERIFY_ATTEMPTS {
        if !generation_is_current(generation) {
            return false;
        }

        let current = read_thread_layout(thread_id);
        last = current;
        if same_layout(current, target) {
            return true;
        }
        if lang_of(current) == lang_of(target) {
            saw_same_language = true;
        }

        if attempt + 1 < VERIFY_ATTEMPTS && !cancelable_sleep(VERIFY_DELAY_MS, generation) {
            return false;
        }
    }

    if saw_same_language {
        log::warn!(
            "verify: язык совпал, но HKL отличается: want 0x{:08X}, got 0x{:08X}",
            target.raw() as usize,
            last.raw() as usize
        );
    }
    false
}

/// Сон короткими шагами с проверкой поколения, чтобы отмена срабатывала быстро.
fn cancelable_sleep(millis: u64, generation: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(millis);
    loop {
        if !generation_is_current(generation) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline.saturating_duration_since(now);
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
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

struct WorkerDone(Arc<AtomicBool>);

impl Drop for WorkerDone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn test_guard() -> MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn exact_hkl_is_required() {
        let ru_a = Hkl::new(0x0419_0419);
        let ru_b = Hkl::new(0x0819_0419);
        assert_eq!(lang_of(ru_a), lang_of(ru_b));
        assert!(same_layout(ru_a, ru_a));
        assert!(!same_layout(ru_a, ru_b));
    }

    #[test]
    fn older_generation_cannot_post_fallback() {
        let _guard = test_guard();
        let first = {
            let _request = lock_request();
            next_generation()
        };

        let (signal, ready) = mpsc::channel();
        let worker = thread::spawn(move || {
            ready.recv().unwrap();
            generation_is_current(first)
        });

        let second = {
            let _request = lock_request();
            next_generation()
        };
        assert!(generation_is_current(second));

        signal.send(()).unwrap();
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn shutdown_waits_for_worker() {
        let _guard = test_guard();
        let generation = {
            let _request = lock_request();
            next_generation()
        };

        let done = Arc::new(AtomicBool::new(false));
        let done_worker = Arc::clone(&done);
        let handle = thread::spawn(move || {
            while generation_is_current(generation) {
                thread::sleep(Duration::from_millis(1));
            }
            done_worker.store(true, Ordering::Release);
        });

        register_worker(WorkerEntry {
            done: Arc::clone(&done),
            handle,
        });
        wait_for_workers(Duration::from_millis(500));
        wait_for_workers(Duration::from_millis(100));

        assert!(done.load(Ordering::Acquire));
        let pool = lock_workers();
        assert!(pool.active.is_none());
        assert!(pool.retired.is_empty());
    }

    #[test]
    fn spawn_failure_returns_false_without_active_worker() {
        let _guard = test_guard();
        wait_for_workers(Duration::from_millis(100));

        let accepted = handle_spawn_result(Err(io::Error::other("simulated spawn failure")));
        assert!(!accepted);

        let pool = lock_workers();
        assert!(pool.active.is_none());
        assert!(pool.retired.is_empty());
    }
}
