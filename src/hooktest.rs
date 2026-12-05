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

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_LWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, MSG, PM_REMOVE, PeekMessageW, SW_SHOW,
    SetForegroundWindow, ShowWindow, TranslateMessage, WM_QUIT,
};

use crate::core::lang::{Hkl, Lang, lang_of};
use crate::core::layouts::{LayoutSet, collect_layouts};
use crate::platform::controller::{Command, Controller};
use crate::platform::hook::{self, Hook};
use crate::platform::layout_apply::{
    apply_layout_blocking, layout_of_window, request_layout, wait_for_workers,
};
use crate::selftest::{create_test_window, destroy_test_window};

const WATCHDOG_SECS: u64 = 90;

struct HookTestContext {
    test_hwnd: AtomicIsize,
    apply_enabled: AtomicBool,
    fails: AtomicI32,
    step: AtomicI32,
    done: AtomicBool,
    stop: AtomicBool,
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
        "hooktest original layout: {}; layouts: EN={}, RU={}, UA={}",
        lang_of(original).label(),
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
        let _ = apply_layout_blocking(original, Some(test_window));
        log::info!("hooktest restore original: {}", lang_of(original).label());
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

fn run_worker(context: Arc<HookTestContext>, layouts: LayoutSet, original: Hkl) {
    // В release профиле panic=abort: catch_unwind не перехватит панику.
    // Worker не содержит паникующих путей; DoneGuard закрывает watchdog при
    // обычном выходе (и при unwind в dev-профиле).
    let _done = DoneGuard(&context);
    run_steps(&context, &layouts, original);
}

struct DoneGuard<'a>(&'a HookTestContext);

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Release);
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
    let _ = apply_layout_blocking(original, Some(window));
    thread::sleep(Duration::from_millis(200));
    let restored = lang_of(layout_of_window(window)) == lang_of(original);
    log::info!(
        "hooktest restore: {}",
        if restored { "PASS" } else { "FAIL" }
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
