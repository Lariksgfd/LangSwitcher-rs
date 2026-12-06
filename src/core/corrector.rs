//! Автозамена: чистые решения, тестируемый I/O seam и worker с отменой.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW,
};

use crate::config::CorrectorConfig;
use crate::core::convert::{build_layout_map_cached, convert_text};
use crate::core::lang::{Hkl, lang_of};
use crate::core::layouts::LayoutSet;
use crate::core::script::{CyrillicDefault, TargetScript, choose_cyrillic_layout, target_script};
use crate::platform::controller::WM_APP_SHOW;
use crate::platform::{clipboard, input, layout_apply};

/// Тайминги и лимиты автозамены из конфига.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorrectorTimings {
    pub selection_retries: u32,
    pub poll_attempts: u32,
    pub poll_ms: u64,
    pub selection_delay_ms: u64,
    pub key_delay_ms: u64,
    pub paste_delay_ms: u64,
}

impl From<&CorrectorConfig> for CorrectorTimings {
    fn from(config: &CorrectorConfig) -> Self {
        Self {
            selection_retries: config.selection_retries.clamp(0, 10) as u32,
            poll_attempts: config.poll_attempts.clamp(1, 100) as u32,
            poll_ms: config.poll_ms.clamp(5, 200) as u64,
            selection_delay_ms: config.selection_delay_ms.clamp(5, 500) as u64,
            key_delay_ms: config.key_delay_ms.clamp(0, 200) as u64,
            paste_delay_ms: config.paste_delay_ms.clamp(50, 2000) as u64,
        }
    }
}

/// Захваченный foreground и focused child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusTarget {
    foreground: isize,
    focus: isize,
}

impl FocusTarget {
    pub const fn new(foreground: isize, focus: isize) -> Self {
        Self { foreground, focus }
    }

    pub const fn foreground(self) -> isize {
        self.foreground
    }

    pub const fn is_same(self, foreground: isize, focus: isize) -> bool {
        self.foreground == foreground && self.focus == focus
    }
}

/// Защита restore: буфер восстанавливается только при неизменившейся sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreGuard {
    sequence: u32,
}

impl RestoreGuard {
    pub const fn new(sequence: u32) -> Self {
        Self { sequence }
    }

    pub const fn should_restore(self, current: u32) -> bool {
        self.sequence == current
    }
}

/// План конвертации: какие карты брать и в какую сторону.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversionPlan {
    pub source: Hkl,
    pub target: Hkl,
    pub direction: TargetScript,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("английская раскладка не установлена")]
    MissingEnglish,
    #[error("кириллическая раскладка не установлена")]
    MissingCyrillic,
}

/// Выбирает source/target по тексту, текущей раскладке и default_cyrillic.
pub fn plan_conversion(
    layouts: &LayoutSet,
    current: Hkl,
    text: &str,
    default_cyrillic: CyrillicDefault,
) -> Result<ConversionPlan, PlanError> {
    let direction = target_script(text);
    match direction {
        TargetScript::Cyrillic => {
            let source = layouts.en.ok_or(PlanError::MissingEnglish)?;
            let target = choose_cyrillic_layout(layouts, current, text, default_cyrillic)
                .ok_or(PlanError::MissingCyrillic)?;
            Ok(ConversionPlan {
                source,
                target,
                direction,
            })
        }
        TargetScript::Latin => {
            let source = choose_cyrillic_layout(layouts, current, text, default_cyrillic)
                .ok_or(PlanError::MissingCyrillic)?;
            let target = layouts.en.ok_or(PlanError::MissingEnglish)?;
            Ok(ConversionPlan {
                source,
                target,
                direction,
            })
        }
    }
}

/// Результат опроса буфера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Text(String),
    Timeout,
    Cancelled,
}

/// Опрос буфера по sequence number с отменой и ограниченным числом попыток.
pub fn poll_copied_text<S, T, D>(
    initial_sequence: u32,
    attempts: u32,
    cancel: &AtomicBool,
    mut delay: D,
    mut sequence: S,
    mut text: T,
) -> PollOutcome
where
    S: FnMut() -> u32,
    T: FnMut() -> Option<String>,
    D: FnMut() -> bool,
{
    let attempts = attempts.max(1);
    for attempt in 0..attempts {
        if is_cancelled(cancel) {
            return PollOutcome::Cancelled;
        }
        if sequence() != initial_sequence
            && let Some(text) = text()
            && !text.is_empty()
        {
            return PollOutcome::Text(text);
        }
        if attempt + 1 < attempts && !delay() {
            return PollOutcome::Cancelled;
        }
    }
    PollOutcome::Timeout
}

#[cfg(windows)]
pub fn capture_focus() -> Option<(FocusTarget, u32)> {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() {
        return None;
    }
    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    if thread_id == 0 {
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

    Some((
        FocusTarget::new(foreground.0 as isize, focus.0 as isize),
        thread_id,
    ))
}

/// Запрос на автозамену, собранный в UI-потоке.
#[derive(Debug, Clone, Copy)]
pub struct CorrectionRequest {
    pub words: usize,
    pub focus: FocusTarget,
    pub thread_id: u32,
    pub current: Hkl,
    pub layouts: LayoutSet,
    pub default_cyrillic: CyrillicDefault,
    pub timings: CorrectorTimings,
    pub notify_hwnd: Option<isize>,
}

#[derive(Debug, Error)]
pub enum CorrectError {
    #[error("фокус сменился")]
    FocusChanged,
    #[error("отменено")]
    Cancelled,
    #[error("снимок буфера недоступен")]
    SnapshotFailed,
    #[error("нет выделенного текста")]
    NoSelection,
    #[error("план конвертации: {0}")]
    Plan(#[from] PlanError),
    #[error("текст не изменился")]
    NoChange,
    #[error("буфер не перезаписан")]
    ClipboardWrite,
    #[error("SendInput не сработал")]
    InputFailed,
    #[error("раскладка не применилась")]
    LayoutApply,
    #[error("вставка не отправлена")]
    PasteFailed,
}

/// I/O seam: production — Win32, тесты — fake без клипборда/SendInput.
trait CorrectorIo {
    type Snapshot;

    fn focus_is_same(&self, focus: FocusTarget, thread_id: u32) -> bool;
    fn release_modifiers(&self) -> bool;
    fn snapshot(&self) -> Option<Self::Snapshot>;
    fn snapshot_is_degraded(&self, snapshot: &Self::Snapshot) -> bool;
    fn snapshot_len(&self, snapshot: &Self::Snapshot) -> usize;
    fn clear(&self) -> bool;
    fn sequence(&self) -> u32;
    fn select_left(&self, words: usize) -> bool;
    fn deselect_right(&self) -> bool;
    fn copy(&self) -> bool;
    fn text(&self) -> Option<String>;
    fn set_text(&self, text: &str) -> clipboard::SetTextOutcome;
    fn restore(&self, snapshot: Self::Snapshot) -> bool;
    fn convert(&self, text: &str, source: Hkl, target: Hkl) -> Option<String>;
    fn switch_layout(&self, target: Hkl, foreground: isize) -> bool;
    fn notify_layout_switched(&self, target: Hkl, notify_hwnd: Option<isize>);
    fn paste(&self) -> bool;
    fn sleep(&self, ms: u64);
}

struct Win32CorrectorIo;

impl CorrectorIo for Win32CorrectorIo {
    type Snapshot = clipboard::ClipboardSnapshot;

    fn focus_is_same(&self, focus: FocusTarget, thread_id: u32) -> bool {
        focus_is_same(focus, thread_id)
    }

    fn release_modifiers(&self) -> bool {
        input::release_modifiers()
    }

    fn snapshot(&self) -> Option<Self::Snapshot> {
        clipboard::snapshot()
    }

    fn snapshot_is_degraded(&self, snapshot: &Self::Snapshot) -> bool {
        snapshot.is_degraded()
    }

    fn snapshot_len(&self, snapshot: &Self::Snapshot) -> usize {
        snapshot.len()
    }

    fn clear(&self) -> bool {
        clipboard::clear()
    }

    fn sequence(&self) -> u32 {
        clipboard::sequence_number()
    }

    fn select_left(&self, words: usize) -> bool {
        input::select_left(words)
    }

    fn deselect_right(&self) -> bool {
        input::deselect_right()
    }

    fn copy(&self) -> bool {
        input::copy()
    }

    fn text(&self) -> Option<String> {
        clipboard::text()
    }

    fn set_text(&self, text: &str) -> clipboard::SetTextOutcome {
        clipboard::set_text(text)
    }

    fn restore(&self, snapshot: Self::Snapshot) -> bool {
        clipboard::restore(snapshot)
    }

    fn convert(&self, text: &str, source: Hkl, target: Hkl) -> Option<String> {
        let source_map = build_layout_map_cached(source);
        let target_map = build_layout_map_cached(target);
        Some(convert_text(text, &source_map, &target_map))
    }

    fn switch_layout(&self, target: Hkl, foreground: isize) -> bool {
        layout_apply::apply_layout_blocking(
            target,
            Some(HWND(foreground as *mut core::ffi::c_void)),
        )
    }

    fn notify_layout_switched(&self, target: Hkl, notify_hwnd: Option<isize>) {
        if let Some(hwnd) = notify_hwnd
            && hwnd != 0
        {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut core::ffi::c_void)),
                    WM_APP_SHOW,
                    WPARAM(target.raw() as usize),
                    LPARAM(0),
                );
            }
        }
    }

    fn paste(&self) -> bool {
        input::paste()
    }

    fn sleep(&self, ms: u64) {
        sleep_ms(ms);
    }
}

/// Worker-сценарий с cancel-токеном; при отмене восстанавливает snapshot сам.
#[cfg(windows)]
pub fn run_cancellable(
    request: CorrectionRequest,
    cancel: Arc<AtomicBool>,
) -> Result<(), CorrectError> {
    let io = Win32CorrectorIo;
    run_with_io(request, &io, &cancel)
}

#[cfg(windows)]
fn run_with_io<I: CorrectorIo>(
    request: CorrectionRequest,
    io: &I,
    cancel: &AtomicBool,
) -> Result<(), CorrectError> {
    log::info!(
        "corrector: start words={} current={} focus={}",
        request.words,
        lang_of(request.current).label(),
        request.focus.foreground()
    );

    if is_cancelled(cancel) {
        return Err(CorrectError::Cancelled);
    }
    check_focus(io, &request)?;
    let _ = io.release_modifiers();
    io.sleep(request.timings.key_delay_ms);

    let mut snapshot = Some(io.snapshot().ok_or_else(|| {
        log::warn!("corrector: snapshot failed; clipboard не тронут");
        CorrectError::SnapshotFailed
    })?);
    if snapshot
        .as_ref()
        .is_some_and(|snapshot| io.snapshot_is_degraded(snapshot))
    {
        log::warn!("corrector: snapshot degraded to text-only");
    }
    if let Some(snapshot) = snapshot.as_ref() {
        log::info!("corrector: snapshot formats={}", io.snapshot_len(snapshot));
    }

    if is_cancelled(cancel) {
        return Err(CorrectError::Cancelled);
    }

    let mut copy_sequence = io.sequence();
    let text = match copy_selection(io, &request, cancel, &mut copy_sequence) {
        Ok(text) => text,
        Err(error) => {
            if matches!(error, CorrectError::NoSelection) {
                maybe_deselect_right(io, &request, cancel);
            }
            restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
            return Err(error);
        }
    };
    log::info!("corrector: copied chars={}", text.chars().count());

    if is_cancelled(cancel) {
        restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
        return Err(CorrectError::Cancelled);
    }
    if !io.focus_is_same(request.focus, request.thread_id) {
        restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
        log::warn!("corrector: focus changed after copy");
        return Err(CorrectError::FocusChanged);
    }

    let plan = match plan_conversion(
        &request.layouts,
        request.current,
        &text,
        request.default_cyrillic,
    ) {
        Ok(plan) => plan,
        Err(error) => {
            restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
            return Err(error.into());
        }
    };
    log::info!(
        "corrector: plan {:?} source={} target={}",
        plan.direction,
        lang_of(plan.source).label(),
        lang_of(plan.target).label()
    );

    let converted = match io.convert(&text, plan.source, plan.target) {
        Some(converted) => converted,
        None => {
            restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
            return Err(CorrectError::LayoutApply);
        }
    };
    log::info!(
        "corrector: converted chars={} (source={})",
        converted.chars().count(),
        text.chars().count()
    );
    if converted.is_empty() || converted == text {
        maybe_deselect_right(io, &request, cancel);
        restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
        return Err(CorrectError::NoChange);
    }

    if is_cancelled(cancel) {
        restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
        return Err(CorrectError::Cancelled);
    }
    if !io.focus_is_same(request.focus, request.thread_id) {
        restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
        log::warn!("corrector: focus changed before clipboard write");
        return Err(CorrectError::FocusChanged);
    }

    match io.set_text(&converted) {
        clipboard::SetTextOutcome::Success => {}
        clipboard::SetTextOutcome::Failed {
            sequence_changed_by_us: true,
        } => {
            let _ = io.release_modifiers();
            if let Some(snapshot) = snapshot.take()
                && !io.restore(snapshot)
            {
                log::warn!("corrector: clipboard restore incomplete after own clear");
            }
            log::warn!("corrector: clipboard write failed after own clear");
            return Err(CorrectError::ClipboardWrite);
        }
        clipboard::SetTextOutcome::Failed {
            sequence_changed_by_us: false,
        } => {
            let _ = io.release_modifiers();
            restore_if_unchanged(io, snapshot.take(), RestoreGuard::new(copy_sequence));
            log::warn!("corrector: clipboard write failed");
            return Err(CorrectError::ClipboardWrite);
        }
    }
    let guard = RestoreGuard::new(io.sequence());

    if is_cancelled(cancel) || !io.focus_is_same(request.focus, request.thread_id) {
        restore_if_unchanged(io, snapshot.take(), guard);
        return Err(if is_cancelled(cancel) {
            CorrectError::Cancelled
        } else {
            CorrectError::FocusChanged
        });
    }
    if io.switch_layout(plan.target, request.focus.foreground()) {
        io.notify_layout_switched(plan.target, request.notify_hwnd);
    } else {
        log::warn!("corrector: раскладка не подтвердилась, продолжаю вставку");
    }
    io.sleep(request.timings.selection_delay_ms);
    if is_cancelled(cancel) || !io.focus_is_same(request.focus, request.thread_id) {
        restore_if_unchanged(io, snapshot.take(), guard);
        return Err(if is_cancelled(cancel) {
            CorrectError::Cancelled
        } else {
            CorrectError::FocusChanged
        });
    }
    if !io.paste() {
        let _ = io.release_modifiers();
        restore_if_unchanged(io, snapshot.take(), guard);
        return Err(CorrectError::PasteFailed);
    }
    io.sleep(request.timings.paste_delay_ms);

    restore_if_unchanged(io, snapshot.take(), guard);
    log::info!("corrector: done");
    Ok(())
}

#[cfg(windows)]
fn copy_selection<I: CorrectorIo>(
    io: &I,
    request: &CorrectionRequest,
    cancel: &AtomicBool,
    sequence: &mut u32,
) -> Result<String, CorrectError> {
    if is_cancelled(cancel) {
        return Err(CorrectError::Cancelled);
    }
    check_focus(io, request)?;
    if !io.select_left(request.words) {
        let _ = io.release_modifiers();
        return Err(CorrectError::InputFailed);
    }
    io.sleep(request.timings.selection_delay_ms);

    for attempt in 0..=request.timings.selection_retries {
        if is_cancelled(cancel) {
            return Err(CorrectError::Cancelled);
        }
        if attempt > 0 {
            check_focus(io, request)?;
            if !io.select_left(1) {
                let _ = io.release_modifiers();
                return Err(CorrectError::InputFailed);
            }
            io.sleep(request.timings.selection_delay_ms);
        }
        if let Some(text) = copy_now(io, request, cancel, sequence)?
            && !text.trim().is_empty()
        {
            return Ok(text);
        }
    }

    Err(CorrectError::NoSelection)
}

#[cfg(windows)]
fn copy_now<I: CorrectorIo>(
    io: &I,
    request: &CorrectionRequest,
    cancel: &AtomicBool,
    sequence: &mut u32,
) -> Result<Option<String>, CorrectError> {
    if is_cancelled(cancel) {
        return Err(CorrectError::Cancelled);
    }
    check_focus(io, request)?;
    if !io.clear() {
        log::warn!("corrector: clipboard clear failed");
        return Ok(None);
    }

    let after_clear = io.sequence();
    *sequence = after_clear;
    if !io.copy() {
        let _ = io.release_modifiers();
        return Err(CorrectError::InputFailed);
    }

    let text = poll_copied_text(
        after_clear,
        request.timings.poll_attempts,
        cancel,
        || sleep_cancelable(io, cancel, request.timings.poll_ms),
        || io.sequence(),
        || io.text(),
    );
    *sequence = io.sequence();

    match text {
        PollOutcome::Text(text) => {
            check_focus(io, request)?;
            Ok(Some(text))
        }
        PollOutcome::Timeout => {
            check_focus(io, request)?;
            Ok(None)
        }
        PollOutcome::Cancelled => Err(CorrectError::Cancelled),
    }
}

#[cfg(windows)]
fn check_focus<I: CorrectorIo>(io: &I, request: &CorrectionRequest) -> Result<(), CorrectError> {
    if io.focus_is_same(request.focus, request.thread_id) {
        Ok(())
    } else {
        log::warn!("corrector: focus changed");
        Err(CorrectError::FocusChanged)
    }
}

fn is_cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Acquire)
}

#[cfg(windows)]
fn maybe_deselect_right<I: CorrectorIo>(io: &I, request: &CorrectionRequest, cancel: &AtomicBool) {
    if !is_cancelled(cancel) && io.focus_is_same(request.focus, request.thread_id) {
        let _ = io.deselect_right();
    }
}

#[cfg(windows)]
fn restore_if_unchanged<I: CorrectorIo>(
    io: &I,
    snapshot: Option<I::Snapshot>,
    guard: RestoreGuard,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    if !guard.should_restore(io.sequence()) {
        log::warn!("corrector: clipboard sequence changed; restore skipped");
        return;
    }
    if !io.restore(snapshot) {
        log::warn!("corrector: clipboard restore incomplete");
    }
}

#[cfg(windows)]
fn focus_is_same(focus: FocusTarget, thread_id: u32) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() {
        return false;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(thread_id, &mut info) }.is_err() {
        return false;
    }
    focus.is_same(foreground.0 as isize, info.hwndFocus.0 as isize)
}

#[cfg(windows)]
fn sleep_ms(ms: u64) {
    if ms > 0 {
        thread::sleep(Duration::from_millis(ms));
    }
}

fn sleep_cancelable<I: CorrectorIo>(io: &I, cancel: &AtomicBool, ms: u64) -> bool {
    let mut remaining = ms;
    while remaining > 0 {
        if is_cancelled(cancel) {
            return false;
        }
        let chunk = remaining.min(5);
        io.sleep(chunk);
        remaining -= chunk;
    }
    !is_cancelled(cancel)
}

/// Слот активного corrector worker с отменой и безопасным shutdown.
pub struct WorkerControl {
    cancel: Arc<AtomicBool>,
    stopping: AtomicBool,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Default for WorkerControl {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerControl {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: AtomicBool::new(false),
            handle: Mutex::new(None),
        }
    }

    /// `true`, если worker ещё не завершился.
    pub fn is_running(&self) -> bool {
        let slot = lock_handle(&self.handle);
        slot.as_ref().is_some_and(|handle| !handle.is_finished())
    }

    /// Запускает worker, если предыдущий завершился. UI не ждёт.
    pub fn start<F>(&self, job: F) -> bool
    where
        F: FnOnce(Arc<AtomicBool>) + Send + 'static,
    {
        if self.stopping.load(Ordering::Acquire) {
            return false;
        }
        let mut slot = lock_handle(&self.handle);
        if let Some(handle) = slot.as_ref()
            && !handle.is_finished()
        {
            return false;
        }
        if let Some(handle) = slot.take() {
            let _ = handle.join();
        }

        self.cancel.store(false, Ordering::Release);
        let cancel = Arc::clone(&self.cancel);
        match thread::Builder::new()
            .name("corrector".to_string())
            .spawn(move || job(cancel))
        {
            Ok(handle) => {
                *slot = Some(handle);
                true
            }
            Err(error) => {
                log::warn!("corrector: worker spawn failed: {error}");
                false
            }
        }
    }

    /// Сигналит отмену и ждёт worker до `timeout`. Snapshot восстанавливает сам worker.
    pub fn shutdown(&self, timeout: Duration) -> bool {
        self.stopping.store(true, Ordering::Release);
        self.cancel.store(true, Ordering::Release);
        let handle = lock_handle(&self.handle).take();
        let Some(handle) = handle else {
            return true;
        };

        let deadline = Instant::now() + timeout;
        while !handle.is_finished() {
            if Instant::now() >= deadline {
                log::warn!("corrector: shutdown timeout {timeout:?}; worker не завершился");
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }

        if handle.join().is_err() {
            log::error!("corrector: worker panic");
            return false;
        }
        true
    }
}

fn lock_handle(handle: &Mutex<Option<JoinHandle<()>>>) -> MutexGuard<'_, Option<JoinHandle<()>>> {
    handle.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, AtomicUsize};

    const EN: Hkl = Hkl::new(0x0409_0409);
    const RU: Hkl = Hkl::new(0x0419_0419);
    const UK: Hkl = Hkl::new(0x0422_0422);

    fn full_set() -> LayoutSet {
        LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: Some(UK),
        }
    }

    fn request() -> CorrectionRequest {
        CorrectionRequest {
            words: 1,
            focus: FocusTarget::new(1, 2),
            thread_id: 3,
            current: EN,
            layouts: full_set(),
            default_cyrillic: CyrillicDefault::Ru,
            timings: CorrectorTimings {
                selection_retries: 0,
                poll_attempts: 1,
                poll_ms: 1,
                selection_delay_ms: 1,
                key_delay_ms: 1,
                paste_delay_ms: 1,
            },
            notify_hwnd: None,
        }
    }

    struct FakeIo {
        focus_script: Mutex<VecDeque<bool>>,
        releases: AtomicUsize,
        snapshots: AtomicUsize,
        clear_ok: AtomicBool,
        clears: AtomicUsize,
        sequence: AtomicU32,
        select_ok: AtomicBool,
        selects: AtomicUsize,
        deselects: AtomicUsize,
        copy_ok: AtomicBool,
        copies: AtomicUsize,
        text: Mutex<Option<String>>,
        text_script: Mutex<VecDeque<Option<String>>>,
        set_ok: AtomicBool,
        set_changes_sequence: AtomicBool,
        set_change_is_own: AtomicBool,
        sets: AtomicUsize,
        restores: AtomicUsize,
        converted: Mutex<Option<String>>,
        switches: AtomicUsize,
        switch_ok: AtomicBool,
        notifications: AtomicUsize,
        pastes: AtomicUsize,
        paste_ok: AtomicBool,
        sleep_ms: AtomicUsize,
        sleeps: AtomicUsize,
    }

    impl FakeIo {
        fn new() -> Self {
            Self {
                focus_script: Mutex::new(VecDeque::new()),
                releases: AtomicUsize::new(0),
                snapshots: AtomicUsize::new(0),
                clear_ok: AtomicBool::new(true),
                clears: AtomicUsize::new(0),
                sequence: AtomicU32::new(0),
                select_ok: AtomicBool::new(true),
                selects: AtomicUsize::new(0),
                deselects: AtomicUsize::new(0),
                copy_ok: AtomicBool::new(true),
                copies: AtomicUsize::new(0),
                text: Mutex::new(Some("ghbdtn".to_string())),
                text_script: Mutex::new(VecDeque::new()),
                set_ok: AtomicBool::new(true),
                set_changes_sequence: AtomicBool::new(false),
                set_change_is_own: AtomicBool::new(false),
                sets: AtomicUsize::new(0),
                restores: AtomicUsize::new(0),
                converted: Mutex::new(Some("привет".to_string())),
                switches: AtomicUsize::new(0),
                switch_ok: AtomicBool::new(true),
                notifications: AtomicUsize::new(0),
                pastes: AtomicUsize::new(0),
                paste_ok: AtomicBool::new(true),
                sleep_ms: AtomicUsize::new(0),
                sleeps: AtomicUsize::new(0),
            }
        }
    }

    impl CorrectorIo for FakeIo {
        type Snapshot = u32;

        fn focus_is_same(&self, _focus: FocusTarget, _thread_id: u32) -> bool {
            self.focus_script
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or(true)
        }

        fn release_modifiers(&self) -> bool {
            self.releases.fetch_add(1, Ordering::AcqRel);
            true
        }

        fn snapshot(&self) -> Option<Self::Snapshot> {
            self.snapshots.fetch_add(1, Ordering::AcqRel);
            Some(1)
        }

        fn snapshot_is_degraded(&self, _snapshot: &Self::Snapshot) -> bool {
            false
        }

        fn snapshot_len(&self, _snapshot: &Self::Snapshot) -> usize {
            1
        }

        fn clear(&self) -> bool {
            self.clears.fetch_add(1, Ordering::AcqRel);
            if self.clear_ok.load(Ordering::Acquire) {
                self.sequence.fetch_add(1, Ordering::AcqRel);
                true
            } else {
                false
            }
        }

        fn sequence(&self) -> u32 {
            self.sequence.load(Ordering::Acquire)
        }

        fn select_left(&self, _words: usize) -> bool {
            self.selects.fetch_add(1, Ordering::AcqRel);
            self.select_ok.load(Ordering::Acquire)
        }

        fn deselect_right(&self) -> bool {
            self.deselects.fetch_add(1, Ordering::AcqRel);
            true
        }

        fn copy(&self) -> bool {
            self.copies.fetch_add(1, Ordering::AcqRel);
            if self.copy_ok.load(Ordering::Acquire) {
                self.sequence.fetch_add(1, Ordering::AcqRel);
                true
            } else {
                false
            }
        }

        fn text(&self) -> Option<String> {
            let mut script = self
                .text_script
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(next) = script.pop_front() {
                return next;
            }
            self.text
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn set_text(&self, _text: &str) -> clipboard::SetTextOutcome {
            self.sets.fetch_add(1, Ordering::AcqRel);
            if self.set_ok.load(Ordering::Acquire) {
                self.sequence.fetch_add(1, Ordering::AcqRel);
                clipboard::SetTextOutcome::Success
            } else if self.set_changes_sequence.load(Ordering::Acquire) {
                self.sequence.fetch_add(1, Ordering::AcqRel);
                clipboard::SetTextOutcome::Failed {
                    sequence_changed_by_us: self.set_change_is_own.load(Ordering::Acquire),
                }
            } else {
                clipboard::SetTextOutcome::Failed {
                    sequence_changed_by_us: false,
                }
            }
        }

        fn restore(&self, _snapshot: Self::Snapshot) -> bool {
            self.restores.fetch_add(1, Ordering::AcqRel);
            true
        }

        fn convert(&self, _text: &str, _source: Hkl, _target: Hkl) -> Option<String> {
            self.converted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn switch_layout(&self, _target: Hkl, _foreground: isize) -> bool {
            self.switches.fetch_add(1, Ordering::AcqRel);
            self.switch_ok.load(Ordering::Acquire)
        }

        fn notify_layout_switched(&self, _target: Hkl, _notify_hwnd: Option<isize>) {
            self.notifications.fetch_add(1, Ordering::AcqRel);
        }

        fn paste(&self) -> bool {
            self.pastes.fetch_add(1, Ordering::AcqRel);
            self.paste_ok.load(Ordering::Acquire)
        }

        fn sleep(&self, _ms: u64) {
            self.sleeps.fetch_add(1, Ordering::AcqRel);
            let delay = self.sleep_ms.load(Ordering::Acquire) as u64;
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
        }
    }

    #[test]
    fn latin_text_plans_to_ru_cyrillic() {
        let plan = plan_conversion(&full_set(), EN, "ghbdtn", CyrillicDefault::Ru).unwrap();
        assert_eq!(plan.source, EN);
        assert_eq!(plan.target, RU);
        assert_eq!(plan.direction, TargetScript::Cyrillic);
    }

    #[test]
    fn cyrillic_text_plans_to_latin() {
        let plan = plan_conversion(&full_set(), RU, "привет", CyrillicDefault::Ru).unwrap();
        assert_eq!(plan.source, RU);
        assert_eq!(plan.target, EN);
        assert_eq!(plan.direction, TargetScript::Latin);
    }

    #[test]
    fn ukrainian_specific_text_selects_uk() {
        let plan = plan_conversion(&full_set(), EN, "їжа", CyrillicDefault::Ru).unwrap();
        assert_eq!(plan.source, UK);
        assert_eq!(plan.target, EN);
        assert_eq!(plan.direction, TargetScript::Latin);

        let plan = plan_conversion(&full_set(), EN, "ghbdtn", CyrillicDefault::Uk).unwrap();
        assert_eq!(plan.target, UK);
    }

    #[test]
    fn current_ukrainian_layout_selects_uk() {
        let plan = plan_conversion(&full_set(), UK, "ghbdtn", CyrillicDefault::Ru).unwrap();
        assert_eq!(plan.target, UK);
    }

    #[test]
    fn missing_layouts_are_errors() {
        let no_en = LayoutSet {
            en: None,
            ru: Some(RU),
            uk: Some(UK),
        };
        assert_eq!(
            plan_conversion(&no_en, RU, "ghbdtn", CyrillicDefault::Ru),
            Err(PlanError::MissingEnglish)
        );

        let no_cyr = LayoutSet {
            en: Some(EN),
            ru: None,
            uk: None,
        };
        assert_eq!(
            plan_conversion(&no_cyr, EN, "ghbdtn", CyrillicDefault::Ru),
            Err(PlanError::MissingCyrillic)
        );
    }

    #[test]
    fn focus_target_requires_both_foreground_and_focus() {
        let target = FocusTarget::new(10, 20);
        assert!(target.is_same(10, 20));
        assert!(!target.is_same(11, 20));
        assert!(!target.is_same(10, 21));
    }

    #[test]
    fn restore_guard_blocks_changed_sequence() {
        let guard = RestoreGuard::new(42);
        assert!(guard.should_restore(42));
        assert!(!guard.should_restore(43));
    }

    #[test]
    fn copy_poll_waits_for_sequence_and_text() {
        let sequences = [10u32, 11, 11];
        let texts = [None, Some("selected".to_string())];
        let mut sequence_index = 0;
        let mut text_index = 0;
        let mut delays = 0;
        let cancel = AtomicBool::new(false);

        let text = poll_copied_text(
            10,
            3,
            &cancel,
            || {
                delays += 1;
                true
            },
            || {
                let value = sequences[sequence_index.min(sequences.len() - 1)];
                sequence_index += 1;
                value
            },
            || {
                let value = texts[text_index.min(texts.len() - 1)].clone();
                text_index += 1;
                value
            },
        );

        assert_eq!(text, PollOutcome::Text("selected".to_string()));
        assert_eq!(delays, 2);
    }

    #[test]
    fn copy_poll_times_out_without_sequence_change() {
        let mut delays = 0;
        let cancel = AtomicBool::new(false);
        let text = poll_copied_text(
            7,
            4,
            &cancel,
            || {
                delays += 1;
                true
            },
            || 7,
            || Some("stale".to_string()),
        );
        assert_eq!(text, PollOutcome::Timeout);
        assert_eq!(delays, 3);
    }

    #[test]
    fn copy_poll_cancels_between_attempts() {
        let cancel = AtomicBool::new(false);
        let mut delays = 0;
        let text = poll_copied_text(
            10,
            100,
            &cancel,
            || {
                delays += 1;
                cancel.store(true, Ordering::Release);
                true
            },
            || 10,
            || None,
        );
        assert_eq!(text, PollOutcome::Cancelled);
        assert_eq!(delays, 1);
    }

    #[test]
    fn focus_change_after_copy_blocks_clipboard_write() {
        let fake = FakeIo::new();
        *fake
            .focus_script
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            VecDeque::from([true, true, true, true, true, false]);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::FocusChanged)));
        assert_eq!(fake.sets.load(Ordering::Acquire), 0);
        assert!(fake.restores.load(Ordering::Acquire) >= 1);
        assert!(fake.releases.load(Ordering::Acquire) >= 1);
    }

    #[test]
    fn set_text_failure_restores_only_if_sequence_unchanged() {
        let fake = FakeIo::new();
        fake.set_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::ClipboardWrite)));
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
    }

    #[test]
    fn set_text_failure_after_own_clear_restores_snapshot() {
        let fake = FakeIo::new();
        fake.set_ok.store(false, Ordering::Release);
        fake.set_changes_sequence.store(true, Ordering::Release);
        fake.set_change_is_own.store(true, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::ClipboardWrite)));
        assert_eq!(
            fake.restores.load(Ordering::Acquire),
            1,
            "собственное изменение sequence должно разрешать restore"
        );
    }

    #[test]
    fn set_text_failure_does_not_overwrite_foreign_change() {
        let fake = FakeIo::new();
        fake.set_ok.store(false, Ordering::Release);
        fake.set_changes_sequence.store(true, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::ClipboardWrite)));
        assert_eq!(fake.restores.load(Ordering::Acquire), 0);
    }

    #[test]
    fn select_failure_releases_modifiers_and_restores() {
        let fake = FakeIo::new();
        fake.select_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::InputFailed)));
        assert!(fake.releases.load(Ordering::Acquire) >= 1);
        assert!(fake.restores.load(Ordering::Acquire) >= 1);
    }

    #[test]
    fn copy_failure_releases_modifiers_and_restores() {
        let fake = FakeIo::new();
        fake.copy_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::InputFailed)));
        assert!(fake.releases.load(Ordering::Acquire) >= 1);
        assert!(fake.restores.load(Ordering::Acquire) >= 1);
    }

    #[test]
    fn paste_failure_releases_modifiers_and_restores() {
        let fake = FakeIo::new();
        fake.paste_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::PasteFailed)));
        assert!(fake.releases.load(Ordering::Acquire) >= 1);
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
    }

    #[test]
    fn shutdown_cancels_worker_and_restores_snapshot() {
        let fake = Arc::new(FakeIo::new());
        fake.sleep_ms.store(50, Ordering::Release);
        let control = WorkerControl::new();
        let worker_fake = Arc::clone(&fake);
        assert!(control.start(move |cancel| {
            let _ = run_with_io(request(), &*worker_fake, &cancel);
        }));

        let deadline = Instant::now() + Duration::from_secs(1);
        while fake.selects.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(fake.selects.load(Ordering::Acquire) > 0);
        assert!(control.shutdown(Duration::from_secs(1)));
        assert!(fake.restores.load(Ordering::Acquire) >= 1);
        assert!(control.shutdown(Duration::from_millis(10)));
    }

    #[test]
    fn cancel_during_poll_finishes_and_restores() {
        let fake = Arc::new(FakeIo::new());
        *fake.text.lock().unwrap_or_else(PoisonError::into_inner) = None;
        fake.sleep_ms.store(20, Ordering::Release);

        let mut req = request();
        req.timings.poll_attempts = 100;
        req.timings.poll_ms = 200;

        let control = WorkerControl::new();
        let result = Arc::new(Mutex::new(None));
        let worker_result = Arc::clone(&result);
        let worker_fake = Arc::clone(&fake);
        assert!(control.start(move |cancel| {
            let outcome = run_with_io(req, &*worker_fake, &cancel);
            *worker_result.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        }));

        let deadline = Instant::now() + Duration::from_secs(1);
        while fake.copies.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(fake.copies.load(Ordering::Acquire) > 0);

        let started = Instant::now();
        assert!(control.shutdown(Duration::from_millis(500)));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(fake.restores.load(Ordering::Acquire) >= 1);
        assert!(matches!(
            result
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref(),
            Some(Err(CorrectError::Cancelled))
        ));
    }

    #[test]
    fn shutdown_timeout_does_not_join_hung_worker() {
        let control = WorkerControl::new();
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        assert!(control.start(move |_cancel| {
            thread::sleep(Duration::from_millis(150));
            worker_finished.store(true, Ordering::Release);
        }));

        let started = Instant::now();
        assert!(!control.shutdown(Duration::from_millis(20)));
        assert!(started.elapsed() < Duration::from_millis(120));

        let deadline = Instant::now() + Duration::from_secs(1);
        while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::Acquire));
    }

    #[test]
    fn trailing_space_retries_selection_and_converts() {
        let fake = FakeIo::new();
        *fake
            .text_script
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            VecDeque::from([Some(" ".to_string()), Some("ghbdtn ".to_string())]);
        let mut req = request();
        req.timings.selection_retries = 1;
        let cancel = AtomicBool::new(false);

        let result = run_with_io(req, &fake, &cancel);
        assert!(result.is_ok());
        assert_eq!(fake.selects.load(Ordering::Acquire), 2);
        assert_eq!(fake.pastes.load(Ordering::Acquire), 1);
        assert_eq!(fake.notifications.load(Ordering::Acquire), 1);
    }

    #[test]
    fn no_selection_deselects_and_restores_clipboard() {
        let fake = FakeIo::new();
        *fake.text.lock().unwrap_or_else(PoisonError::into_inner) = Some("   ".to_string());
        let mut req = request();
        req.timings.selection_retries = 1;
        let cancel = AtomicBool::new(false);

        let result = run_with_io(req, &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::NoSelection)));
        assert_eq!(fake.deselects.load(Ordering::Acquire), 1);
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
    }

    #[test]
    fn no_change_deselects_and_restores_clipboard() {
        let fake = FakeIo::new();
        *fake.text.lock().unwrap_or_else(PoisonError::into_inner) = Some("ghbdtn".to_string());
        *fake
            .converted
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some("ghbdtn".to_string());
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::NoChange)));
        assert_eq!(fake.deselects.load(Ordering::Acquire), 1);
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
        assert_eq!(fake.sets.load(Ordering::Acquire), 0);
    }

    #[test]
    fn clear_failure_with_nonzero_sequence_still_restores() {
        let fake = FakeIo::new();
        fake.sequence.store(42, Ordering::Release);
        fake.clear_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(matches!(result, Err(CorrectError::NoSelection)));
        assert_eq!(fake.deselects.load(Ordering::Acquire), 1);
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
    }

    #[test]
    fn switch_layout_failure_still_pastes_without_notification() {
        let fake = FakeIo::new();
        fake.switch_ok.store(false, Ordering::Release);
        let cancel = AtomicBool::new(false);

        let result = run_with_io(request(), &fake, &cancel);
        assert!(result.is_ok());
        assert_eq!(fake.pastes.load(Ordering::Acquire), 1);
        assert_eq!(fake.notifications.load(Ordering::Acquire), 0);
        assert_eq!(fake.restores.load(Ordering::Acquire), 1);
    }
}
