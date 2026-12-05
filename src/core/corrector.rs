//! Автозамена: чистые решения и worker, который выделяет/копирует/конвертирует/вставляет.

use std::thread;
use std::time::Duration;

use thiserror::Error;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
};

use crate::config::CorrectorConfig;
use crate::core::convert::{build_layout_map_isolated, convert_text};
use crate::core::lang::{Hkl, lang_of};
use crate::core::layouts::LayoutSet;
use crate::core::script::{CyrillicDefault, TargetScript, choose_cyrillic_layout, target_script};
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
            selection_retries: config.selection_retries,
            poll_attempts: config.poll_attempts,
            poll_ms: config.poll_ms,
            selection_delay_ms: config.selection_delay_ms,
            key_delay_ms: config.key_delay_ms,
            paste_delay_ms: config.paste_delay_ms,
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

/// Опрос буфера по sequence number с ограниченным числом попыток.
///
/// Текст читается только после смены sequence, поэтому старый буфер не
/// принимается за результат копирования.
pub fn poll_copied_text<S, T, D>(
    initial_sequence: u32,
    attempts: u32,
    mut delay: D,
    mut sequence: S,
    mut text: T,
) -> Option<String>
where
    S: FnMut() -> u32,
    T: FnMut() -> Option<String>,
    D: FnMut(),
{
    let attempts = attempts.max(1);
    for attempt in 0..attempts {
        if sequence() != initial_sequence
            && let Some(text) = text()
            && !text.is_empty()
        {
            return Some(text);
        }
        if attempt + 1 < attempts {
            delay();
        }
    }
    None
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
}

#[derive(Debug, Error)]
pub enum CorrectError {
    #[error("фокус сменился")]
    FocusChanged,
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
    #[error("раскладка не применилась")]
    LayoutApply,
    #[error("вставка не отправлена")]
    PasteFailed,
}

/// Полный сценарий автозамены. Выполняется в отдельном worker-потоке.
#[cfg(windows)]
pub fn run(request: CorrectionRequest) -> Result<(), CorrectError> {
    log::info!(
        "corrector: start words={} current={} focus={}",
        request.words,
        lang_of(request.current).label(),
        request.focus.foreground()
    );

    check_focus(&request)?;
    input::release_modifiers();
    sleep(request.timings.key_delay_ms);

    let mut snapshot = Some(clipboard::snapshot().ok_or_else(|| {
        log::warn!("corrector: snapshot failed; clipboard не тронут");
        CorrectError::SnapshotFailed
    })?);
    if snapshot.as_ref().is_some_and(|s| s.is_degraded()) {
        log::warn!("corrector: snapshot degraded to text-only");
    }
    if let Some(snapshot) = snapshot.as_ref() {
        log::info!("corrector: snapshot formats={}", snapshot.len());
    }

    let mut copy_sequence = 0u32;
    let text = match copy_selection(&request, &mut copy_sequence) {
        Ok(text) => text,
        Err(error) => {
            restore_if_unchanged(snapshot.take(), RestoreGuard::new(copy_sequence));
            return Err(error);
        }
    };
    log::info!("corrector: copied chars={}", text.chars().count());

    if !focus_is_same(&request) {
        restore_if_unchanged(snapshot.take(), RestoreGuard::new(copy_sequence));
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
            restore_if_unchanged(snapshot.take(), RestoreGuard::new(copy_sequence));
            return Err(error.into());
        }
    };
    log::info!(
        "corrector: plan {:?} source={} target={}",
        plan.direction,
        lang_of(plan.source).label(),
        lang_of(plan.target).label()
    );

    let source_map = build_layout_map_isolated(plan.source);
    let target_map = build_layout_map_isolated(plan.target);
    let converted = convert_text(&text, &source_map, &target_map);
    log::info!(
        "corrector: converted chars={} (source={})",
        converted.chars().count(),
        text.chars().count()
    );
    if converted.is_empty() || converted == text {
        restore_if_unchanged(snapshot.take(), RestoreGuard::new(copy_sequence));
        return Err(CorrectError::NoChange);
    }

    if !clipboard::set_text(&converted) {
        log::warn!("corrector: clipboard write failed; restore snapshot");
        if let Some(snapshot) = snapshot.take()
            && !clipboard::restore(snapshot)
        {
            log::warn!("corrector: snapshot restore failed");
        }
        return Err(CorrectError::ClipboardWrite);
    }
    let guard = RestoreGuard::new(clipboard::sequence_number());

    if !focus_is_same(&request) {
        restore_if_unchanged(snapshot.take(), guard);
        return Err(CorrectError::FocusChanged);
    }
    if !layout_apply::apply_layout_blocking(
        plan.target,
        Some(HWND(request.focus.foreground() as *mut core::ffi::c_void)),
    ) {
        restore_if_unchanged(snapshot.take(), guard);
        return Err(CorrectError::LayoutApply);
    }
    if !focus_is_same(&request) {
        restore_if_unchanged(snapshot.take(), guard);
        return Err(CorrectError::FocusChanged);
    }
    if !input::paste() {
        restore_if_unchanged(snapshot.take(), guard);
        return Err(CorrectError::PasteFailed);
    }
    sleep(request.timings.paste_delay_ms);

    restore_if_unchanged(snapshot.take(), guard);
    log::info!("corrector: done");
    Ok(())
}

#[cfg(windows)]
fn copy_selection(request: &CorrectionRequest, sequence: &mut u32) -> Result<String, CorrectError> {
    check_focus(request)?;
    input::select_left(request.words);
    sleep(request.timings.selection_delay_ms);

    for attempt in 0..=request.timings.selection_retries {
        if attempt > 0 {
            check_focus(request)?;
            input::select_left(1);
            sleep(request.timings.selection_delay_ms);
        }
        if let Some(text) = copy_now(request, sequence)? {
            return Ok(text);
        }
    }

    Err(CorrectError::NoSelection)
}

#[cfg(windows)]
fn copy_now(
    request: &CorrectionRequest,
    sequence: &mut u32,
) -> Result<Option<String>, CorrectError> {
    check_focus(request)?;
    if !clipboard::clear() {
        log::warn!("corrector: clipboard clear failed");
        return Ok(None);
    }

    let after_clear = clipboard::sequence_number();
    input::copy();
    let text = poll_copied_text(
        after_clear,
        request.timings.poll_attempts,
        || sleep(request.timings.poll_ms),
        clipboard::sequence_number,
        clipboard::text,
    );
    *sequence = clipboard::sequence_number();
    check_focus(request)?;
    Ok(text)
}

#[cfg(windows)]
fn check_focus(request: &CorrectionRequest) -> Result<(), CorrectError> {
    if focus_is_same(request) {
        Ok(())
    } else {
        log::warn!("corrector: focus changed");
        Err(CorrectError::FocusChanged)
    }
}

#[cfg(windows)]
fn focus_is_same(request: &CorrectionRequest) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() {
        return false;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(request.thread_id, &mut info) }.is_err() {
        return false;
    }
    request
        .focus
        .is_same(foreground.0 as isize, info.hwndFocus.0 as isize)
}

#[cfg(windows)]
fn restore_if_unchanged(snapshot: Option<clipboard::ClipboardSnapshot>, guard: RestoreGuard) {
    let Some(snapshot) = snapshot else {
        return;
    };
    if !guard.should_restore(clipboard::sequence_number()) {
        log::warn!("corrector: clipboard sequence changed; restore skipped");
        return;
    }
    if !clipboard::restore(snapshot) {
        log::warn!("corrector: clipboard restore incomplete");
    }
}

#[cfg(windows)]
fn sleep(ms: u64) {
    if ms > 0 {
        thread::sleep(Duration::from_millis(ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let text = poll_copied_text(
            10,
            3,
            || delays += 1,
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

        assert_eq!(text.as_deref(), Some("selected"));
        assert_eq!(delays, 2);
    }

    #[test]
    fn copy_poll_times_out_without_sequence_change() {
        let mut delays = 0;
        let text = poll_copied_text(7, 4, || delays += 1, || 7, || Some("stale".to_string()));
        assert_eq!(text, None);
        assert_eq!(delays, 3);
    }
}
