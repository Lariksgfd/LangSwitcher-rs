//! Применение раскладки к активному окну без `AttachThreadInput`.
//!
//! `request_layout` — неблокирующий путь для UI-потока: постит
//! `WM_INPUTLANGCHANGEREQUEST` с `INPUTLANGCHANGE_SYSCHARSET` в foreground и
//! focused child, применяет `ActivateKeyboardLayout(KLF_SETFORPROCESS)` к
//! своему потоку и сразу возвращается. Проверка точного `HKL` и fallback
//! `wParam=0` выполняются в worker-потоке с номером поколения: новый запрос
//! или restore отменяет старый worker до того, как тот успеет отправить
//! fallback. Перед fallback дополнительно проверяется, что foreground и
//! focus-hwnd не изменились.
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

/// Тестируемый seam вокруг Win32-постинга и проверки раскладки.
trait LayoutIo {
    fn post(&self, target: Hkl, request: u32);
    fn verify(&self, target: Hkl, generation: u64) -> bool;
    fn is_target_current(&self) -> bool;
}

/// Продакшн-реализация: captured foreground/focus и Win32 post/verify.
struct Win32LayoutIo {
    foreground_raw: isize,
    focus_raw: isize,
    thread_id: u32,
}

impl Win32LayoutIo {
    fn new(foreground: HWND, focus: HWND, thread_id: u32) -> Self {
        Self {
            foreground_raw: foreground.0 as isize,
            focus_raw: focus.0 as isize,
            thread_id,
        }
    }

    fn foreground(&self) -> HWND {
        HWND(self.foreground_raw as *mut c_void)
    }

    fn focus(&self) -> HWND {
        HWND(self.focus_raw as *mut c_void)
    }
}

impl LayoutIo for Win32LayoutIo {
    fn post(&self, target: Hkl, request: u32) {
        post_request(self.foreground(), self.focus(), target, request);
    }

    fn verify(&self, target: Hkl, generation: u64) -> bool {
        verify_exact(self.thread_id, target, generation)
    }

    fn is_target_current(&self) -> bool {
        let foreground = self.foreground();
        if unsafe { GetForegroundWindow() } != foreground {
            return false;
        }

        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(self.thread_id, &mut info) }.is_err() {
            return false;
        }
        info.hwndFocus == self.focus()
    }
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
    let Some((foreground, focus, thread_id)) = resolve_target(window) else {
        return false;
    };
    let io = Win32LayoutIo::new(foreground, focus, thread_id);

    let _request = lock_request();
    let generation = next_generation();
    log::info!("request: {} -> tid {thread_id}", lang_of(target).label());
    io.post(target, INPUTLANGCHANGE_SYSCHARSET);
    let _ = unsafe { ActivateKeyboardLayout(target.to_win32(), KLF_SETFORPROCESS) };

    let spawned = spawn_verify(io, target, generation);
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
    let Some((foreground, focus, thread_id)) = resolve_target(window) else {
        return false;
    };
    let io = Win32LayoutIo::new(foreground, focus, thread_id);

    let generation = {
        let _request = lock_request();
        let generation = next_generation();
        log::info!("apply: {} -> tid {thread_id}", lang_of(target).label());
        io.post(target, INPUTLANGCHANGE_SYSCHARSET);
        let _ = unsafe { ActivateKeyboardLayout(target.to_win32(), KLF_SETFORPROCESS) };
        generation
    };

    if io.verify(target, generation) {
        log::info!("apply: {} ok", lang_of(target).label());
        return true;
    }

    if !try_fallback_guarded(&io, target, generation) {
        log::warn!("apply: {} fallback не отправлен", lang_of(target).label());
        return false;
    }

    let ok = io.verify(target, generation);
    if ok {
        log::info!("apply: {} ok (fallback)", lang_of(target).label());
    } else if generation_is_current(generation) {
        log::warn!("apply: {} не применился", lang_of(target).label());
    }
    ok
}

/// Отменяет активные проверки и ждёт их завершения (shutdown).
///
/// Ждёт `done` не дольше `timeout`. Если worker не завершился, handles
/// отпускаются без `join` (detach): процесс завершится ОС, shutdown не виснет.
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
        log::warn!("layout workers: таймаут {timeout:?}, {count} worker(s) detach без join");
        return;
    }

    for worker in workers {
        if worker.handle.join().is_err() {
            log::error!("layout worker panic");
        }
    }
    log::info!("layout workers: остановлено {count}");
}

fn resolve_target(window: Option<HWND>) -> Option<(HWND, HWND, u32)> {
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

    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let focus = if unsafe { GetGUIThreadInfo(thread_id, &mut info) }.is_ok() {
        info.hwndFocus
    } else {
        HWND(std::ptr::null_mut())
    };
    Some((foreground, focus, thread_id))
}

fn spawn_verify<I>(io: I, target: Hkl, generation: u64) -> io::Result<WorkerEntry>
where
    I: LayoutIo + Send + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    let done_worker = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name("layout-verify".to_string())
        .spawn(move || {
            let _done = WorkerDone(done_worker);
            run_verify_with_io(&io, target, generation);
        })?;

    Ok(WorkerEntry { done, handle })
}

fn run_verify_with_io(io: &dyn LayoutIo, target: Hkl, generation: u64) {
    if !generation_is_current(generation) {
        return;
    }

    if io.verify(target, generation) {
        log::info!("request: {} ok", lang_of(target).label());
        return;
    }

    if !try_fallback_guarded(io, target, generation) {
        return;
    }

    if io.verify(target, generation) {
        log::info!("request: {} ok (fallback)", lang_of(target).label());
    } else if generation_is_current(generation) {
        log::warn!("request: {} не применился", lang_of(target).label());
    }
}

/// Fallback под `REQUEST_LOCK`: проверяет поколение и актуальность focus.
/// Именно здесь отсекается старый worker после нового запроса/restore.
fn try_fallback_guarded(io: &dyn LayoutIo, target: Hkl, generation: u64) -> bool {
    let _request = lock_request();
    if !generation_is_current(generation) {
        log::debug!(
            "fallback: поколение устарело, {} не отправлен",
            lang_of(target).label()
        );
        return false;
    }
    if !io.is_target_current() {
        log::warn!(
            "fallback: foreground/focus изменился, {} не отправлен",
            lang_of(target).label()
        );
        return false;
    }

    log::warn!(
        "fallback: {} не подтвердился, wParam=0",
        lang_of(target).label()
    );
    io.post(target, 0);
    true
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

fn post_request(foreground: HWND, focus: HWND, target: Hkl, request: u32) {
    let lparam = LPARAM(target.raw());
    let wparam = WPARAM(request as usize);

    if let Err(error) =
        unsafe { PostMessageW(Some(foreground), WM_INPUTLANGCHANGEREQUEST, wparam, lparam) }
    {
        log::warn!("apply: не удалось отправить сообщение foreground: {error}");
    }

    if !focus.is_invalid()
        && focus != foreground
        && let Err(error) =
            unsafe { PostMessageW(Some(focus), WM_INPUTLANGCHANGEREQUEST, wparam, lparam) }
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

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct FakeState {
        posts: Mutex<Vec<(Hkl, u32)>>,
        verify_entered: AtomicBool,
        verify_returned: AtomicBool,
        release: AtomicBool,
        target_current: AtomicBool,
    }

    #[derive(Clone)]
    struct FakeIo {
        state: Arc<FakeState>,
    }

    impl FakeIo {
        fn new() -> Self {
            Self {
                state: Arc::new(FakeState {
                    posts: Mutex::new(Vec::new()),
                    verify_entered: AtomicBool::new(false),
                    verify_returned: AtomicBool::new(false),
                    release: AtomicBool::new(false),
                    target_current: AtomicBool::new(true),
                }),
            }
        }

        fn posts(&self) -> Vec<(Hkl, u32)> {
            self.state
                .posts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn release(&self) {
            self.state.release.store(true, Ordering::Release);
        }

        fn entered(&self) -> bool {
            self.state.verify_entered.load(Ordering::Acquire)
        }

        fn returned(&self) -> bool {
            self.state.verify_returned.load(Ordering::Acquire)
        }
    }

    impl LayoutIo for FakeIo {
        fn post(&self, target: Hkl, request: u32) {
            self.state
                .posts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((target, request));
        }

        fn verify(&self, _target: Hkl, _generation: u64) -> bool {
            self.state.verify_entered.store(true, Ordering::Release);
            // Auto-release не даёт тесту зависнуть, если wait ошибочно join-ит.
            let deadline = Instant::now() + Duration::from_secs(1);
            while !self.state.release.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            self.state.verify_returned.store(true, Ordering::Release);
            false
        }

        fn is_target_current(&self) -> bool {
            self.state.target_current.load(Ordering::Acquire)
        }
    }

    fn test_guard() -> MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin_generation() -> u64 {
        let _request = lock_request();
        next_generation()
    }

    fn wait_until(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !condition() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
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
    fn stale_generation_worker_does_not_post_fallback() {
        let _guard = test_guard();
        wait_for_workers(Duration::from_millis(100));

        let fake = FakeIo::new();
        let first = begin_generation();
        let worker_fake = fake.clone();
        let target = Hkl::new(0x0409_0409);
        let worker = thread::spawn(move || {
            run_verify_with_io(&worker_fake, target, first);
        });

        if !wait_until(|| fake.entered(), Duration::from_millis(500)) {
            fake.release();
            let _ = worker.join();
            panic!("worker не дошёл до verify");
        }

        let second = begin_generation();
        fake.release();
        worker.join().unwrap();

        assert!(generation_is_current(second));
        assert!(
            fake.posts().is_empty(),
            "старый worker отправил fallback после нового поколения"
        );

        let second_target = Hkl::new(0x0419_0419);
        run_verify_with_io(&fake, second_target, second);
        assert_eq!(
            fake.posts(),
            vec![(second_target, 0)],
            "новое поколение должно отправить только свой fallback"
        );
    }

    #[test]
    fn stale_foreground_blocks_fallback() {
        let _guard = test_guard();
        let fake = FakeIo::new();
        fake.release();
        fake.state.target_current.store(false, Ordering::Release);

        let generation = begin_generation();
        run_verify_with_io(&fake, Hkl::new(0x0409_0409), generation);

        assert!(
            fake.posts().is_empty(),
            "fallback отправлен при сменившемся foreground/focus"
        );
    }

    #[test]
    fn shutdown_waits_for_worker() {
        let _guard = test_guard();
        let generation = begin_generation();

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
    fn shutdown_during_spawn_verify_detaches_without_hanging() {
        let _guard = test_guard();
        wait_for_workers(Duration::from_millis(100));

        let fake = FakeIo::new();
        let generation = begin_generation();
        let worker = spawn_verify(fake.clone(), Hkl::new(0x0409_0409), generation).unwrap();
        assert!(handle_spawn_result(Ok(worker)));
        assert!(wait_until(|| fake.entered(), Duration::from_millis(500)));

        let started = Instant::now();
        wait_for_workers(Duration::from_millis(50));
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(40),
            "timeout не выждал: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "wait_for_workers завис на worker: {elapsed:?}"
        );

        fake.release();
        assert!(wait_until(|| fake.returned(), Duration::from_millis(500)));
        let pool = lock_workers();
        assert!(pool.active.is_none());
        assert!(pool.retired.is_empty());
    }

    #[test]
    fn wait_for_workers_timeout_detaches() {
        let _guard = test_guard();
        wait_for_workers(Duration::from_millis(100));

        let release = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let release_worker = Arc::clone(&release);
        let finished_worker = Arc::clone(&finished);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(1);
            while !release_worker.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            finished_worker.store(true, Ordering::Release);
        });

        register_worker(WorkerEntry {
            done: Arc::new(AtomicBool::new(false)),
            handle,
        });

        let started = Instant::now();
        wait_for_workers(Duration::from_millis(50));
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(40),
            "timeout не выждал: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "timeout не сработал: {elapsed:?}"
        );

        let pool = lock_workers();
        assert!(pool.active.is_none());
        assert!(pool.retired.is_empty());
        drop(pool);

        release.store(true, Ordering::Release);
        assert!(wait_until(
            || finished.load(Ordering::Acquire),
            Duration::from_millis(500)
        ));
    }

    #[test]
    fn spawn_failure_with_active_worker_retires_it() {
        let _guard = test_guard();
        wait_for_workers(Duration::from_millis(100));

        let generation = begin_generation();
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

        let accepted = handle_spawn_result(Err(io::Error::other("simulated spawn failure")));
        assert!(!accepted);

        {
            let pool = lock_workers();
            assert!(pool.active.is_none());
            assert_eq!(pool.retired.len(), 1, "старый worker потерян");
        }

        wait_for_workers(Duration::from_millis(500));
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
