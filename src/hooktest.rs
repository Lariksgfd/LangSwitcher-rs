//! `--hooktest`: тестовое окно, реальный WH_KEYBOARD_LL, SendInput и watchdog.
//!
//! Запускать только при остановленном старом LangSwitcher.exe: тест
//! действительно шлёт Win+Space и ожидает подавления системного тумблера.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HWND};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_LWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, MSG, PM_REMOVE, PeekMessageW, SW_SHOW,
    SetForegroundWindow, ShowWindow, TranslateMessage, WM_QUIT,
};

use crate::core::lang::{Hkl, Lang, lang_of};
use crate::core::layouts::{LayoutSet, collect_layouts, next_layout_for};
use crate::platform::controller::{Command, Controller};
use crate::platform::hook::{self, Hook};
use crate::platform::layout_apply::{
    apply_layout_blocking, layout_of_window, request_layout, wait_for_workers,
};
use crate::selftest::{create_test_window, destroy_test_window};

const WATCHDOG_SECS: u64 = 90;
const OLD_PID: u32 = 13588;

struct HookTestContext {
    test_hwnd: AtomicIsize,
    apply_enabled: AtomicBool,
    fails: AtomicI32,
    step: AtomicI32,
    done: AtomicBool,
    stop: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PassiveTargets {
    win_space: Option<Hkl>,
    shift_win_space: Option<Hkl>,
}

fn passive_targets(layouts: &LayoutSet, current: Hkl) -> PassiveTargets {
    let win = next_layout_for(layouts, current, false);
    let shift = next_layout_for(layouts, current, true);
    PassiveTargets {
        win_space: (win != current).then_some(win),
        shift_win_space: layouts.uk.is_some().then_some(shift),
    }
}

struct PassiveContext {
    last_target: AtomicIsize,
    target_count: AtomicI32,
    fails: AtomicI32,
    step: AtomicI32,
    done: AtomicBool,
    stop: AtomicBool,
}

impl PassiveContext {
    fn new() -> Self {
        Self {
            last_target: AtomicIsize::new(0),
            target_count: AtomicI32::new(0),
            fails: AtomicI32::new(0),
            step: AtomicI32::new(0),
            done: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }
}

trait PassiveHost {
    fn foreground(&self) -> isize;
    fn layout_of(&self, foreground: isize) -> Hkl;
    fn send_combo(&self, with_shift: bool);
    fn apply_layout(&self, foreground: isize, target: Hkl) -> bool;
}

struct Win32PassiveHost;

impl PassiveHost for Win32PassiveHost {
    fn foreground(&self) -> isize {
        unsafe { GetForegroundWindow() }.0 as isize
    }

    fn layout_of(&self, foreground: isize) -> Hkl {
        layout_of_window(HWND(foreground as *mut c_void))
    }

    fn send_combo(&self, with_shift: bool) {
        send_combo(with_shift);
    }

    fn apply_layout(&self, foreground: isize, target: Hkl) -> bool {
        apply_layout_blocking(target, Some(HWND(foreground as *mut c_void)))
    }
}

/// Захватывает foreground и HKL именно этого HWND, без повторного GetForegroundWindow.
fn capture_original(host: &dyn PassiveHost) -> Option<(isize, Hkl)> {
    let foreground = host.foreground();
    if foreground == 0 {
        return None;
    }
    let layout = host.layout_of(foreground);
    if layout.is_none() {
        return None;
    }
    Some((foreground, layout))
}

fn passive_has_targets(targets: PassiveTargets) -> bool {
    targets.win_space.is_some() || targets.shift_win_space.is_some()
}

/// Восстанавливает HKL только у captured-окна и только если foreground не сменился.
fn restore_original(host: &dyn PassiveHost, captured: isize, original: Hkl) -> bool {
    let foreground = host.foreground();
    if foreground != captured {
        log::warn!(
            "passive restore: foreground изменился, чужое окно {} не трогаю",
            handle_hex(foreground)
        );
        return false;
    }
    host.apply_layout(captured, original)
}

/// `0` — PASS, `1` — FAIL.
pub fn run() -> i32 {
    log::info!("hooktest start");
    let layouts = collect_layouts();
    if layouts.en.is_none() || layouts.ru.is_none() {
        log::error!("hooktest: нужны EN и RU, иначе тест невозможен");
        return 1;
    }

    let test_window = match create_test_window() {
        Ok(window) => window,
        Err(error) => {
            log::error!("hooktest test window: {error}");
            return 1;
        }
    };

    let context = Arc::new(HookTestContext {
        test_hwnd: AtomicIsize::new(test_window.0 as isize),
        apply_enabled: AtomicBool::new(true),
        fails: AtomicI32::new(0),
        step: AtomicI32::new(0),
        done: AtomicBool::new(false),
        stop: AtomicBool::new(false),
    });

    let mut controller = match Controller::create() {
        Ok(controller) => controller,
        Err(error) => {
            log::error!("hooktest controller: {error}");
            destroy_test_window(test_window);
            return 1;
        }
    };
    controller.set_handler(Some(hooktest_command), Arc::as_ptr(&context) as *mut c_void);

    hook::set_layouts(&layouts);
    hook::set_enabled(true);
    let hook = match Hook::install(controller.hwnd(), true) {
        Ok(hook) => hook,
        Err(error) => {
            log::error!("hooktest hook: {error}");
            controller.set_handler(None, ptr::null_mut());
            destroy_test_window(test_window);
            return 1;
        }
    };

    let original = layout_of_window(test_window);
    log::info!(
        "hooktest original layout: {} @ {}; layouts: EN={}, RU={}, UA={}",
        lang_of(original).label(),
        hkl_hex(original),
        layouts.en.is_some(),
        layouts.ru.is_some(),
        layouts.uk.is_some()
    );

    let worker_context = Arc::clone(&context);
    let worker = thread::spawn(move || run_worker(worker_context, layouts, original));

    let started = Instant::now();
    let mut message = MSG::default();
    while !context.done.load(Ordering::Acquire) {
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.0 != 0 {
            if message.message == WM_QUIT {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }

        if started.elapsed() > Duration::from_secs(WATCHDOG_SECS) {
            log::error!(
                "hooktest watchdog timeout {}s, step {}",
                WATCHDOG_SECS,
                context.step.load(Ordering::Acquire)
            );
            context.stop.store(true, Ordering::Release);
            context.fails.fetch_add(1, Ordering::AcqRel);
            break;
        }

        thread::sleep(Duration::from_millis(10));
    }

    if worker.join().is_err() {
        log::error!("hooktest worker panic");
        context.fails.fetch_add(1, Ordering::AcqRel);
    }
    drop(hook);
    wait_for_workers(Duration::from_millis(1000));

    if !original.is_none() {
        let applied = apply_layout_blocking(original, Some(test_window));
        let now = layout_of_window(test_window);
        let restored = now == original;
        log::info!(
            "hooktest restore original: {} (apply={}, got={} @ {}, want={} @ {})",
            if restored { "PASS" } else { "FAIL" },
            applied,
            lang_of(now).label(),
            hkl_hex(now),
            lang_of(original).label(),
            hkl_hex(original)
        );
        if !restored {
            context.fails.fetch_add(1, Ordering::AcqRel);
        }
    }

    let fails = context.fails.load(Ordering::Acquire);
    context.stop.store(true, Ordering::Release);
    controller.set_handler(None, ptr::null_mut());
    destroy_test_window(test_window);

    log::info!(
        "hooktest {} ({fails} fails)",
        if fails == 0 { "PASS" } else { "FAIL" }
    );
    if fails == 0 { 0 } else { 1 }
}

/// `0` — PASS, `1` — FAIL. Тихий режим: без окна, фокуса, индикатора,
/// звука и применения раскладки.
pub fn run_passive() -> i32 {
    log::info!("hooktest passive start: окно, фокус и раскладка не меняются");
    warn_old_instance();

    let layouts = collect_layouts();
    let host = Win32PassiveHost;
    let Some((original_foreground, original)) = capture_original(&host) else {
        log::error!("passive: не удалось захватить foreground/HKL");
        return 1;
    };

    let targets = passive_targets(&layouts, original);
    if !passive_has_targets(targets) {
        log::error!(
            "passive: SKIP/FAIL — ни Win+Space, ни Shift+Win+Space нечего проверять; exit 1"
        );
        return 1;
    }

    log::info!(
        "passive original: {} @ {}; Win+Space -> {}; Shift+Win+Space -> {}",
        lang_of(original).label(),
        hkl_hex(original),
        describe_target(targets.win_space),
        describe_target(targets.shift_win_space)
    );
    if targets.win_space.is_none() {
        log::info!("passive Win+Space: SKIP (нет альтернативы, хук не глотает)");
    }
    if targets.shift_win_space.is_none() {
        log::info!("passive Shift+Win+Space: SKIP (UA не установлена)");
    }

    let context = Arc::new(PassiveContext::new());
    let mut controller = match Controller::create() {
        Ok(controller) => controller,
        Err(error) => {
            log::error!("passive controller: {error}");
            return 1;
        }
    };
    controller.set_handler(Some(passive_command), Arc::as_ptr(&context) as *mut c_void);

    hook::set_layouts(&layouts);
    hook::set_enabled(true);
    let hook = match Hook::install(controller.hwnd(), true) {
        Ok(hook) => hook,
        Err(error) => {
            log::error!("passive hook: {error}");
            controller.set_handler(None, ptr::null_mut());
            return 1;
        }
    };

    let worker_context = Arc::clone(&context);
    let worker = match thread::Builder::new()
        .name("hooktest-passive".to_string())
        .spawn(move || {
            let _done = DoneGuard(&worker_context.done);
            let host = Win32PassiveHost;
            run_passive_steps(
                &worker_context,
                &host,
                original,
                original_foreground,
                targets,
            );
        }) {
        Ok(worker) => worker,
        Err(error) => {
            log::error!("passive worker: {error}");
            drop(hook);
            controller.set_handler(None, ptr::null_mut());
            return 1;
        }
    };

    let started = Instant::now();
    let mut message = MSG::default();
    while !context.done.load(Ordering::Acquire) {
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.0 != 0 {
            if message.message == WM_QUIT {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }

        if started.elapsed() > Duration::from_secs(WATCHDOG_SECS) {
            log::error!(
                "passive watchdog timeout {}s, step {}",
                WATCHDOG_SECS,
                context.step.load(Ordering::Acquire)
            );
            context.stop.store(true, Ordering::Release);
            context.fails.fetch_add(1, Ordering::AcqRel);
            break;
        }

        thread::sleep(Duration::from_millis(10));
    }

    let joined = worker.join();
    drop(hook);
    controller.set_handler(None, ptr::null_mut());

    let mut fails = context.fails.load(Ordering::Acquire);
    if joined.is_err() {
        log::error!("passive worker panic");
        fails += 1;
    }

    let final_foreground = host.foreground();
    if final_foreground != original_foreground {
        log::error!(
            "passive: foreground изменился: want {}, got {}",
            handle_hex(original_foreground),
            handle_hex(final_foreground)
        );
        fails = fails.max(1);
    }

    let final_layout = host.layout_of(original_foreground);
    if final_layout != original {
        log::error!(
            "passive: HKL изменился: want {} @ {}, got {} @ {}",
            lang_of(original).label(),
            hkl_hex(original),
            lang_of(final_layout).label(),
            hkl_hex(final_layout)
        );
        if restore_original(&host, original_foreground, original) {
            log::info!(
                "passive restore: {} @ {} ok",
                lang_of(original).label(),
                hkl_hex(original)
            );
        } else {
            log::warn!("passive restore: не выполнен (foreground сменился или apply не удался)");
        }
        fails = fails.max(1);
    }

    if host.layout_of(original_foreground) != original {
        fails = fails.max(1);
    }

    log::info!(
        "hooktest passive {} ({fails} fails)",
        if fails == 0 { "PASS" } else { "FAIL" }
    );
    if fails == 0 { 0 } else { 1 }
}

fn run_passive_steps(
    context: &PassiveContext,
    host: &dyn PassiveHost,
    original: Hkl,
    original_foreground: isize,
    targets: PassiveTargets,
) {
    if let Some(expected) = targets.win_space {
        passive_step(context, 1);
        if !run_passive_combo(
            context,
            host,
            false,
            expected,
            original,
            original_foreground,
            "Win+Space",
        ) {
            return;
        }
    }

    if let Some(expected) = targets.shift_win_space {
        passive_step(context, 2);
        if !run_passive_combo(
            context,
            host,
            true,
            expected,
            original,
            original_foreground,
            "Shift+Win+Space",
        ) {
            return;
        }
    }

    passive_step(context, 99);
}

fn run_passive_combo(
    context: &PassiveContext,
    host: &dyn PassiveHost,
    with_shift: bool,
    expected: Hkl,
    original: Hkl,
    original_foreground: isize,
    label: &str,
) -> bool {
    if context.stop.load(Ordering::Acquire) {
        return false;
    }

    let pre_foreground = host.foreground();
    if pre_foreground != original_foreground {
        log::error!(
            "passive {label}: foreground сменился до SendInput (want {}, got {}); combo не отправлена",
            handle_hex(original_foreground),
            handle_hex(pre_foreground)
        );
        context.fails.fetch_add(1, Ordering::AcqRel);
        context.stop.store(true, Ordering::Release);
        return false;
    }

    context.last_target.store(0, Ordering::Release);
    context.target_count.store(0, Ordering::Release);
    host.send_combo(with_shift);

    let current_foreground = host.foreground();
    let current = host.layout_of(current_foreground);
    let count = context.target_count.load(Ordering::Acquire);
    let recorded = Hkl::new(context.last_target.load(Ordering::Acquire));

    let target_ok = count == 1 && recorded == expected;
    let layout_ok = current == original;
    let focus_ok = current_foreground == original_foreground;

    log::info!(
        "passive {label}: target={} @ {}, expected={} @ {}, count={count}, hkl={} @ {}, focus={}",
        lang_of(recorded).label(),
        hkl_hex(recorded),
        lang_of(expected).label(),
        hkl_hex(expected),
        lang_of(current).label(),
        hkl_hex(current),
        if focus_ok { "same" } else { "changed" }
    );

    if target_ok && layout_ok && focus_ok {
        log::info!("passive {label}: PASS");
        return true;
    }

    log::error!("passive {label}: FAIL");
    context.fails.fetch_add(1, Ordering::AcqRel);
    context.stop.store(true, Ordering::Release);
    false
}

fn passive_command(context: *mut c_void, command: Command) {
    if context.is_null() {
        return;
    }
    let context = unsafe { &*(context as *const PassiveContext) };

    if let Command::Switch(target) = command {
        context.last_target.store(target.raw(), Ordering::Release);
        context.target_count.fetch_add(1, Ordering::AcqRel);
        log::info!(
            "passive target: {} @ {}",
            lang_of(target).label(),
            hkl_hex(target)
        );
    }
}

fn passive_step(context: &PassiveContext, step: i32) {
    context.step.store(step, Ordering::Release);
    log::info!("passive step {step}");
}

fn warn_old_instance() {
    if old_instance_alive() {
        log::warn!("passive: PID {OLD_PID} жив, возможны два хука; passive продолжает без падения");
    } else {
        log::info!("passive: PID {OLD_PID} не обнаружен");
    }
}

fn old_instance_alive() -> bool {
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, OLD_PID) } {
        Ok(handle) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            true
        }
        Err(_) => unsafe { GetLastError() == ERROR_ACCESS_DENIED },
    }
}

fn describe_target(target: Option<Hkl>) -> String {
    match target {
        Some(target) => format!("{} @ {}", lang_of(target).label(), hkl_hex(target)),
        None => "skip".to_string(),
    }
}

fn hkl_hex(hkl: Hkl) -> String {
    format!("0x{:08X}", hkl.raw() as usize)
}

fn handle_hex(raw: isize) -> String {
    format!("0x{:X}", raw as usize)
}

fn run_worker(context: Arc<HookTestContext>, layouts: LayoutSet, original: Hkl) {
    // В release профиле panic=abort: catch_unwind не перехватит панику.
    // Worker не содержит паникующих путей; DoneGuard закрывает watchdog при
    // обычном выходе (и при unwind в dev-профиле).
    let _done = DoneGuard(&context.done);
    run_steps(&context, &layouts, original);
}

struct DoneGuard<'a>(&'a AtomicBool);

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn run_steps(context: &HookTestContext, layouts: &LayoutSet, original: Hkl) {
    let window = HWND(context.test_hwnd.load(Ordering::Acquire) as *mut c_void);

    step(context, 1);
    if !ensure_foreground(window) {
        fail(context, "не удалось захватить foreground для hooktest");
        return;
    }

    let Some(ru) = layouts.ru else {
        fail(context, "RU не установлен");
        return;
    };
    let Some(en) = layouts.en else {
        fail(context, "EN не установлен");
        return;
    };

    step(context, 2);
    let _ = apply_layout_blocking(ru, Some(window));
    thread::sleep(Duration::from_millis(250));
    if lang_of(layout_of_window(window)) != Lang::Ru {
        fail(context, "подготовка RU не удалась");
        return;
    }

    step(context, 3);
    run_combo(
        context,
        window,
        false,
        ru,
        Lang::En,
        "Win+Space RU->EN",
        true,
    );
    step(context, 4);
    run_combo(
        context,
        window,
        false,
        en,
        Lang::Ru,
        "Win+Space EN->RU",
        true,
    );
    step(context, 5);
    run_combo(
        context,
        window,
        false,
        ru,
        Lang::Ru,
        "swallow: system toggle suppressed",
        false,
    );

    if let Some(uk) = layouts.uk {
        step(context, 6);
        run_combo(
            context,
            window,
            true,
            ru,
            Lang::Uk,
            "Shift+Win+Space RU->UA",
            true,
        );
        step(context, 7);
        run_combo(
            context,
            window,
            false,
            uk,
            Lang::Ru,
            "Win+Space UA->RU",
            true,
        );
    } else {
        log::info!("hooktest UA combos: SKIP (UA not installed)");
    }

    step(context, 8);
    if original.is_none() {
        return;
    }
    let applied = apply_layout_blocking(original, Some(window));
    thread::sleep(Duration::from_millis(200));
    let now = layout_of_window(window);
    let restored = now == original;
    log::info!(
        "hooktest restore: {} (apply={}, got={} @ {}, want={} @ {})",
        if restored { "PASS" } else { "FAIL" },
        applied,
        lang_of(now).label(),
        hkl_hex(now),
        lang_of(original).label(),
        hkl_hex(original)
    );
    if !restored {
        context.fails.fetch_add(1, Ordering::AcqRel);
    }
    step(context, 99);
}

fn run_combo(
    context: &HookTestContext,
    window: HWND,
    with_shift: bool,
    start: Hkl,
    expected: Lang,
    label: &str,
    apply: bool,
) {
    for attempt in 1..=3 {
        if context.stop.load(Ordering::Acquire) {
            return;
        }
        if !ensure_foreground(window) {
            fail(context, &format!("{label}: foreground недоступен"));
            return;
        }

        context.apply_enabled.store(apply, Ordering::Release);
        let _ = apply_layout_blocking(start, Some(window));
        thread::sleep(Duration::from_millis(150));
        if lang_of(layout_of_window(window)) != lang_of(start) {
            log::warn!("{label}: подготовка не удалась, попытка {attempt}");
            continue;
        }

        send_combo(with_shift);
        thread::sleep(Duration::from_millis(450));
        let got = lang_of(layout_of_window(window));
        if got == expected {
            log::info!("{label}: PASS");
            context.apply_enabled.store(true, Ordering::Release);
            return;
        }

        log::warn!(
            "{label}: FAIL, попытка {attempt}, got={} want={}",
            got.label(),
            expected.label()
        );
        thread::sleep(Duration::from_millis(200));
    }

    context.apply_enabled.store(true, Ordering::Release);
    fail(context, &format!("{label}: не прошёл"));
}

fn ensure_foreground(window: HWND) -> bool {
    if unsafe { GetForegroundWindow() } == window {
        return true;
    }

    for _ in 0..5 {
        unsafe {
            let _ = ShowWindow(window, SW_SHOW);
            let _ = SetForegroundWindow(window);
        }
        thread::sleep(Duration::from_millis(150));
        if unsafe { GetForegroundWindow() } == window {
            return true;
        }
    }

    false
}

fn send_combo(with_shift: bool) {
    if with_shift {
        send_key(VK_SHIFT, false);
    }
    send_key(VK_LWIN, false);
    thread::sleep(Duration::from_millis(80));

    send_key(VK_SPACE, false);
    thread::sleep(Duration::from_millis(200));
    send_key(VK_SPACE, true);
    thread::sleep(Duration::from_millis(150));

    send_key(VK_LWIN, true);
    if with_shift {
        send_key(VK_SHIFT, true);
    }
    thread::sleep(Duration::from_millis(450));
}

fn send_key(key: VIRTUAL_KEY, up: bool) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

fn hooktest_command(context: *mut c_void, command: Command) {
    if context.is_null() {
        return;
    }
    let context = unsafe { &*(context as *const HookTestContext) };
    if let Command::Switch(target) = command
        && context.apply_enabled.load(Ordering::Acquire)
    {
        let window = HWND(context.test_hwnd.load(Ordering::Acquire) as *mut c_void);
        let _ = request_layout(target, Some(window));
    }
}

fn step(context: &HookTestContext, step: i32) {
    context.step.store(step, Ordering::Release);
    log::info!("hooktest step {step}");
}

fn fail(context: &HookTestContext, message: &str) {
    log::error!("{message}");
    context.fails.fetch_add(1, Ordering::AcqRel);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};

    const EN: Hkl = Hkl::new(0x0409_0409);
    const RU: Hkl = Hkl::new(0x0419_0419);
    const UK: Hkl = Hkl::new(0x0422_0422);
    const DE: Hkl = Hkl::new(0x0407_0407);
    const FG_A: isize = 0x1001;
    const FG_B: isize = 0x2002;

    struct FakePassiveHost {
        foregrounds: Mutex<Vec<isize>>,
        layouts: HashMap<isize, Hkl>,
        sends: AtomicI32,
        applies: Mutex<Vec<(isize, Hkl)>>,
    }

    impl FakePassiveHost {
        fn new(foregrounds: Vec<isize>, layouts: &[(isize, Hkl)]) -> Self {
            Self {
                foregrounds: Mutex::new(foregrounds),
                layouts: layouts.iter().copied().collect(),
                sends: AtomicI32::new(0),
                applies: Mutex::new(Vec::new()),
            }
        }

        fn send_count(&self) -> i32 {
            self.sends.load(Ordering::Acquire)
        }

        fn apply_calls(&self) -> Vec<(isize, Hkl)> {
            self.applies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl PassiveHost for FakePassiveHost {
        fn foreground(&self) -> isize {
            let mut values = self
                .foregrounds
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if values.len() > 1 {
                values.remove(0)
            } else {
                values.first().copied().unwrap_or(0)
            }
        }

        fn layout_of(&self, foreground: isize) -> Hkl {
            self.layouts.get(&foreground).copied().unwrap_or(Hkl::NONE)
        }

        fn send_combo(&self, _with_shift: bool) {
            self.sends.fetch_add(1, Ordering::AcqRel);
        }

        fn apply_layout(&self, foreground: isize, target: Hkl) -> bool {
            self.applies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((foreground, target));
            true
        }
    }

    fn full_set() -> LayoutSet {
        LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: Some(UK),
        }
    }

    #[test]
    fn passive_targets_follow_core_rules() {
        assert_eq!(
            passive_targets(&full_set(), RU),
            PassiveTargets {
                win_space: Some(EN),
                shift_win_space: Some(UK),
            }
        );
        assert_eq!(
            passive_targets(&full_set(), EN),
            PassiveTargets {
                win_space: Some(RU),
                shift_win_space: Some(UK),
            }
        );
        assert_eq!(
            passive_targets(&full_set(), UK),
            PassiveTargets {
                win_space: Some(RU),
                shift_win_space: Some(UK),
            }
        );
        assert_eq!(
            passive_targets(&full_set(), DE),
            PassiveTargets {
                win_space: Some(RU),
                shift_win_space: Some(UK),
            }
        );
    }

    #[test]
    fn passive_targets_skip_missing_layouts() {
        let no_uk = LayoutSet {
            uk: None,
            ..full_set()
        };
        assert_eq!(passive_targets(&no_uk, RU).shift_win_space, None);

        let only_ru = LayoutSet {
            en: None,
            ru: Some(RU),
            uk: None,
        };
        assert_eq!(passive_targets(&only_ru, RU).win_space, None);
    }

    #[test]
    fn passive_command_only_records_switch_target() {
        let context = PassiveContext::new();
        let pointer = (&context as *const PassiveContext)
            .cast_mut()
            .cast::<c_void>();

        passive_command(pointer, Command::Switch(Hkl::new(0x0409_0409)));
        assert_eq!(context.last_target.load(Ordering::Acquire), 0x0409_0409);
        assert_eq!(context.target_count.load(Ordering::Acquire), 1);

        passive_command(pointer, Command::Hide);
        passive_command(pointer, Command::ReloadConfig);
        passive_command(pointer, Command::Quit);

        assert_eq!(context.last_target.load(Ordering::Acquire), 0x0409_0409);
        assert_eq!(context.target_count.load(Ordering::Acquire), 1);
    }

    #[test]
    fn passive_original_uses_captured_foreground_hkl() {
        let host = FakePassiveHost::new(vec![FG_A, FG_B], &[(FG_A, RU), (FG_B, EN)]);

        let (captured, original) = capture_original(&host).unwrap();
        assert_eq!(captured, FG_A);
        assert_eq!(
            original, RU,
            "HKL должен читаться у captured HWND, а не у повторно взятого foreground"
        );
    }

    #[test]
    fn passive_blocks_combo_when_focus_changes_before_send() {
        let context = PassiveContext::new();
        let host = FakePassiveHost::new(vec![FG_B], &[(FG_A, RU), (FG_B, EN)]);

        let ok = run_passive_combo(&context, &host, false, EN, RU, FG_A, "test");
        assert!(!ok);
        assert_eq!(host.send_count(), 0, "SendInput не должен вызываться");
        assert_eq!(context.fails.load(Ordering::Acquire), 1);
        assert!(context.stop.load(Ordering::Acquire));
    }

    #[test]
    fn passive_restore_guard_skips_foreign_foreground() {
        let host = FakePassiveHost::new(vec![FG_B], &[(FG_A, RU), (FG_B, EN)]);

        let restored = restore_original(&host, FG_A, RU);
        assert!(!restored);
        assert!(
            host.apply_calls().is_empty(),
            "restore не должен трогать чужое foreground-окно"
        );
    }

    #[test]
    fn passive_restore_targets_captured_hwnd() {
        let host = FakePassiveHost::new(vec![FG_A], &[(FG_A, RU)]);

        let restored = restore_original(&host, FG_A, RU);
        assert!(restored);
        assert_eq!(host.apply_calls(), vec![(FG_A, RU)]);
    }

    #[test]
    fn passive_without_targets_is_not_runnable() {
        let empty = LayoutSet::default();
        let no_targets = passive_targets(&empty, EN);
        assert_eq!(
            no_targets,
            PassiveTargets {
                win_space: None,
                shift_win_space: None,
            }
        );
        assert!(!passive_has_targets(no_targets));

        assert!(passive_has_targets(passive_targets(&full_set(), RU)));
    }
}
