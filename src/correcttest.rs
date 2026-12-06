//! `--correcttest`: edit-контрол, реальный corrector worker и проверка буфера.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
    ES_AUTOVSCROLL, ES_MULTILINE, GetWindowTextW, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE,
    PeekMessageW, RegisterClassW, SC_KEYMENU, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT, WM_SYSCOMMAND, WNDCLASSW, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::config::Config;
use crate::core::corrector::{self, CorrectError, CorrectionRequest, CorrectorTimings};
use crate::core::lang::Hkl;
use crate::core::layouts::collect_layouts;
use crate::platform::{clipboard, layout_apply};
use crate::test_focus;

const TEST_CLASS: PCWSTR = w!("LangSwitcherCorrectTestTarget");
const TEST_TITLE: PCWSTR = w!("LangSwitcher correcttest");
const EM_SETSEL: u32 = 0x00B1;
const CLIP_MARKER: &str = "LangSwitcher correcttest clipboard";

struct Scenario {
    name: &'static str,
    layout: Hkl,
    text: &'static str,
    expected: &'static str,
    words: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScenarioResult {
    Pass,
    Fail,
    Hung,
}

enum WaitOutcome {
    Finished(Option<Result<(), CorrectError>>),
    Hung,
}

/// `0` — PASS, `1` — FAIL. Тест инвазивный: меняет фокус и буфер.
pub fn run() -> i32 {
    log::info!("correcttest start");
    let layouts = collect_layouts();
    let (Some(en), Some(ru)) = (layouts.en, layouts.ru) else {
        log::error!("correcttest: нужны EN и RU, иначе тест невозможен");
        return 1;
    };

    let original = match clipboard::snapshot() {
        Some(snapshot) => snapshot,
        None => {
            log::error!("correcttest: не удалось снять исходный буфер; abort");
            return 1;
        }
    };

    let window = match TestWindow::create() {
        Ok(window) => window,
        Err(error) => {
            log::error!("correcttest: test window: {error}");
            return 1;
        }
    };
    if !window.focus_edit() {
        log::error!("correcttest: не удалось активировать тестовое окно/edit");
        window.destroy();
        let _ = clipboard::restore(original);
        return 1;
    }

    let config = Config::default();
    let timings = CorrectorTimings::from(&config.corrector);
    let dib = test_dib();
    let mut scenarios = vec![
        Scenario {
            name: "lower EN->RU",
            layout: en,
            text: "ghbdtn",
            expected: "привет",
            words: 1,
        },
        Scenario {
            name: "upper EN->RU",
            layout: en,
            text: "GHBDTN",
            expected: "ПРИВЕТ",
            words: 1,
        },
        Scenario {
            name: "symbols EN->RU",
            layout: en,
            text: "~@#&",
            expected: "Ё\"№?",
            words: 1,
        },
    ];
    if let Some(uk) = layouts.uk {
        scenarios.push(Scenario {
            name: "UA EN->UA",
            layout: uk,
            text: "ghbdsn",
            expected: "привіт",
            words: 1,
        });
    } else {
        log::info!("correcttest UA EN->UA: SKIP (UA not installed)");
    }
    scenarios.push(Scenario {
        name: "RU->EN",
        layout: ru,
        text: "привет",
        expected: "ghbdtn",
        words: 1,
    });

    let mut fails = 0u32;
    let mut aborted = false;
    for scenario in &scenarios {
        match run_scenario(&window, scenario, &dib, timings) {
            ScenarioResult::Pass => {}
            ScenarioResult::Fail => fails += 1,
            ScenarioResult::Hung => {
                fails += 1;
                aborted = true;
                break;
            }
        }
    }

    if !aborted {
        match run_focus_cancel(&window, &dib, timings, en) {
            ScenarioResult::Pass => {}
            ScenarioResult::Fail => fails += 1,
            ScenarioResult::Hung => {
                fails += 1;
                aborted = true;
            }
        }
    }

    window.destroy();
    if aborted {
        log::error!(
            "correcttest: corrector worker не завершился; исходный буфер не восстанавливаю"
        );
    } else if !clipboard::restore(original) {
        log::warn!("correcttest: исходный буфер восстановлен не полностью");
        fails += 1;
    }

    log::info!(
        "correcttest {} ({fails} fails)",
        if fails == 0 { "PASS" } else { "FAIL" }
    );
    if fails == 0 { 0 } else { 1 }
}

fn run_scenario(
    window: &TestWindow,
    scenario: &Scenario,
    dib: &[u8],
    timings: CorrectorTimings,
) -> ScenarioResult {
    if !window.focus_edit() {
        log::error!(
            "correcttest {}: не удалось активировать тестовое окно/edit",
            scenario.name
        );
        return ScenarioResult::Fail;
    }
    if !window.set_layout(scenario.layout) {
        log::error!("correcttest {}: layout apply failed", scenario.name);
        return ScenarioResult::Fail;
    }
    window.set_text(scenario.text);
    window.caret_end();
    pump_messages();
    if window.text() != scenario.text {
        log::error!(
            "correcttest {}: не удалось установить текст edit",
            scenario.name
        );
        return ScenarioResult::Fail;
    }
    if !window.focus_edit() {
        log::error!(
            "correcttest {}: edit потерял фокус перед corrector",
            scenario.name
        );
        return ScenarioResult::Fail;
    }

    if !clipboard::replace_with_text_and_dib(CLIP_MARKER, dib) {
        log::error!("correcttest {}: clipboard seed failed", scenario.name);
        return ScenarioResult::Fail;
    }

    let Some((focus, thread_id)) = corrector::capture_focus() else {
        log::error!("correcttest {}: focus capture failed", scenario.name);
        return ScenarioResult::Fail;
    };
    let request = CorrectionRequest {
        words: scenario.words,
        focus,
        thread_id,
        current: layout_apply::layout_of_window(window.parent),
        layouts: collect_layouts(),
        default_cyrillic: crate::core::script::CyrillicDefault::Ru,
        timings,
        notify_hwnd: None,
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker = thread::spawn(move || corrector::run_cancellable(request, worker_cancel));
    let outcome = wait_worker(
        worker,
        cancel,
        Duration::from_secs(20),
        Duration::from_secs(2),
    );
    let result = match outcome {
        WaitOutcome::Hung => {
            log::error!("correcttest {}: worker hung", scenario.name);
            return ScenarioResult::Hung;
        }
        WaitOutcome::Finished(result) => result,
    };
    if let Some(Err(error)) = &result {
        log::warn!("correcttest {}: corrector: {error}", scenario.name);
    }

    let actual = window.text();
    let text_ok = actual == scenario.expected;
    if !text_ok {
        log::warn!(
            "correcttest {}: mismatch unchanged={} actual={:?} expected={:?}",
            scenario.name,
            actual == scenario.text,
            actual,
            scenario.expected
        );
    }
    let clipboard_text_ok = clipboard::text().as_deref() == Some(CLIP_MARKER);
    let clipboard_formats_ok = clipboard::has_format(clipboard::FORMAT_UNICODETEXT)
        && clipboard::has_format(clipboard::FORMAT_DIB);
    let run_ok = matches!(result, Some(Ok(())));
    let pass = run_ok && text_ok && clipboard_text_ok && clipboard_formats_ok;

    log::info!(
        "correcttest {}: {} (run={}, text={}, chars={}, clip_text={}, formats={})",
        scenario.name,
        if pass { "PASS" } else { "FAIL" },
        run_ok,
        text_ok,
        actual.chars().count(),
        clipboard_text_ok,
        clipboard_formats_ok
    );
    if pass {
        ScenarioResult::Pass
    } else {
        ScenarioResult::Fail
    }
}

fn run_focus_cancel(
    window: &TestWindow,
    dib: &[u8],
    timings: CorrectorTimings,
    en: Hkl,
) -> ScenarioResult {
    if !window.focus_edit() {
        log::error!("correcttest focus-cancel: не удалось активировать тестовое окно/edit");
        return ScenarioResult::Fail;
    }
    if !window.set_layout(en) {
        log::error!("correcttest focus-cancel: layout apply failed");
        return ScenarioResult::Fail;
    }
    window.set_text("ghbdtn");
    window.caret_end();
    if !window.focus_edit() {
        log::error!("correcttest focus-cancel: edit потерял фокус перед corrector");
        return ScenarioResult::Fail;
    }

    if !clipboard::replace_with_text_and_dib(CLIP_MARKER, dib) {
        log::error!("correcttest focus-cancel: clipboard seed failed");
        return ScenarioResult::Fail;
    }

    let Some((focus, thread_id)) = corrector::capture_focus() else {
        log::error!("correcttest focus-cancel: focus capture failed");
        return ScenarioResult::Fail;
    };
    let request = CorrectionRequest {
        words: 1,
        focus,
        thread_id,
        current: layout_apply::layout_of_window(window.parent),
        layouts: collect_layouts(),
        default_cyrillic: crate::core::script::CyrillicDefault::Ru,
        timings,
        notify_hwnd: None,
    };

    if !window.focus_parent() {
        log::error!("correcttest focus-cancel: не удалось перевести фокус с edit");
        return ScenarioResult::Fail;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker = thread::spawn(move || corrector::run_cancellable(request, worker_cancel));
    let outcome = wait_worker(
        worker,
        cancel,
        Duration::from_secs(10),
        Duration::from_secs(2),
    );
    let result = match outcome {
        WaitOutcome::Hung => {
            log::error!("correcttest focus-cancel: worker hung");
            let _ = window.focus_edit();
            return ScenarioResult::Hung;
        }
        WaitOutcome::Finished(result) => result,
    };

    let cancelled = matches!(result, Some(Err(CorrectError::FocusChanged)));
    let text_ok = window.text() == "ghbdtn";
    let clipboard_ok = clipboard::text().as_deref() == Some(CLIP_MARKER)
        && clipboard::has_format(clipboard::FORMAT_DIB);
    let pass = cancelled && text_ok && clipboard_ok;

    log::info!(
        "correcttest focus-cancel: {} (cancelled={}, text={}, clipboard={})",
        if pass { "PASS" } else { "FAIL" },
        cancelled,
        text_ok,
        clipboard_ok
    );
    let _ = window.focus_edit();
    if pass {
        ScenarioResult::Pass
    } else {
        ScenarioResult::Fail
    }
}

fn wait_worker(
    handle: thread::JoinHandle<Result<(), CorrectError>>,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
    hard_timeout: Duration,
) -> WaitOutcome {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() {
        pump_messages();
        if Instant::now() >= deadline {
            log::warn!("correcttest: corrector worker timeout; cancel");
            cancel.store(true, Ordering::Release);
            let hard_deadline = Instant::now() + hard_timeout;
            while !handle.is_finished() {
                pump_messages();
                if Instant::now() >= hard_deadline {
                    log::error!("correcttest: worker hung; не восстанавливаю буфер вслепую");
                    // One-shot CLI: JoinHandle detach-ится (без join), процесс
                    // завершится ОС. Буфер поверх живого worker не restore.
                    return WaitOutcome::Hung;
                }
                thread::sleep(Duration::from_millis(10));
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    pump_messages();
    WaitOutcome::Finished(handle.join().ok())
}

struct TestWindow {
    parent: HWND,
    edit: HWND,
}

impl TestWindow {
    fn create() -> Result<Self, windows::core::Error> {
        let instance = unsafe { GetModuleHandleW(None) }?;
        let hinstance = HINSTANCE(instance.0);
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();

        let window_class = WNDCLASSW {
            lpfnWndProc: Some(test_proc),
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: TEST_CLASS,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&window_class);
        }

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                TEST_CLASS,
                TEST_TITLE,
                WS_OVERLAPPEDWINDOW,
                80,
                80,
                640,
                300,
                None,
                None,
                Some(hinstance),
                None,
            )
        }?;

        let style = WS_CHILD
            | WS_VISIBLE
            | WS_VSCROLL
            | WS_TABSTOP
            | WINDOW_STYLE(ES_MULTILINE as u32)
            | WINDOW_STYLE(ES_AUTOVSCROLL as u32)
            | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let edit = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                PCWSTR::null(),
                style,
                10,
                10,
                600,
                240,
                Some(parent),
                None,
                Some(hinstance),
                None,
            )
        }?;

        unsafe {
            let _ = ShowWindow(parent, SW_SHOW);
        }
        let _ = test_focus::activate_window(parent, Some(edit), Duration::from_secs(3));
        pump_messages();
        thread::sleep(Duration::from_millis(100));
        Ok(Self { parent, edit })
    }

    fn destroy(self) {
        unsafe {
            let _ = DestroyWindow(self.parent);
        }
    }

    fn focus_edit(&self) -> bool {
        let focused = test_focus::activate_test_window(self.parent, self.edit);
        pump_messages();
        thread::sleep(Duration::from_millis(50));
        focused
    }

    fn focus_parent(&self) -> bool {
        let foreground =
            test_focus::activate_window(self.parent, Some(self.parent), Duration::from_secs(3));
        pump_messages();
        thread::sleep(Duration::from_millis(50));
        foreground && test_focus::focused_window(self.parent) != Some(self.edit)
    }

    fn set_layout(&self, layout: Hkl) -> bool {
        layout_apply::apply_layout_blocking(layout, Some(self.parent))
    }

    fn set_text(&self, text: &str) {
        let mut wide = text.encode_utf16().collect::<Vec<u16>>();
        wide.push(0);
        unsafe {
            let _ = SetWindowTextW(self.edit, PCWSTR(wide.as_ptr()));
        }
    }

    fn caret_end(&self) {
        let len = self.text().encode_utf16().count();
        unsafe {
            let _ = SendMessageW(
                self.edit,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
        }
    }

    fn text(&self) -> String {
        let mut buffer = [0u16; 2048];
        let len = unsafe { GetWindowTextW(self.edit, &mut buffer) };
        String::from_utf16_lossy(&buffer[..len.max(0) as usize])
    }
}

fn pump_messages() {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.0 != 0 {
        if message.message == WM_QUIT {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn test_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_SYSCOMMAND && (wparam.0 & 0xFFF0) == SC_KEYMENU as usize {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn test_dib() -> Vec<u8> {
    let width = 2u32;
    let height = 2u32;
    let row = ((width * 3 + 3) & !3) as usize;
    let image_size = row * height as usize;
    let mut data = vec![0u8; 40 + image_size];
    data[0..4].copy_from_slice(&40u32.to_le_bytes());
    data[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    data[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    data[12..14].copy_from_slice(&1u16.to_le_bytes());
    data[14..16].copy_from_slice(&24u16.to_le_bytes());
    data[20..24].copy_from_slice(&(image_size as u32).to_le_bytes());
    data[40..].fill(0x7F);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_timeout_hard_limit_does_not_join_live_worker() {
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            worker_finished.store(true, Ordering::Release);
            Err(CorrectError::Cancelled)
        });
        let cancel = Arc::new(AtomicBool::new(false));

        let started = Instant::now();
        let outcome = wait_worker(
            worker,
            cancel,
            Duration::from_millis(10),
            Duration::from_millis(30),
        );
        let elapsed = started.elapsed();
        assert!(matches!(outcome, WaitOutcome::Hung));
        assert!(
            elapsed < Duration::from_millis(150),
            "wait_worker не должен ждать зависший поток: {elapsed:?}"
        );

        let deadline = Instant::now() + Duration::from_secs(1);
        while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(finished.load(Ordering::Acquire));
    }
}
