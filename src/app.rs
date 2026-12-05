//! Сборка приложения: контроллер, индикатор, хук, message loop и shutdown.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use thiserror::Error;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetMessageW, MSG, PostQuitMessage, TranslateMessage,
};

use crate::config::Config;
use crate::core::corrector::{self, CorrectionRequest, CorrectorTimings};
use crate::core::lang::{Hkl, lang_of};
use crate::core::layouts::collect_layouts;
use crate::core::script::{CyrillicDefault, choose_cyrillic_layout};
use crate::platform::controller::{Command, Controller, ControllerError};
use crate::platform::hook::{self, Hook, HookError};
use crate::platform::indicator::Indicator;
use crate::platform::indicator::render::{GdiPlus, GdiPlusError};
use crate::platform::layout_apply;
use crate::platform::single_instance::{self, Acquire, SingleInstanceError};
use crate::platform::sound;

/// Запускает обычный режим. `0` — штатный выход, `1` — ошибка старта.
pub fn run(config_path: PathBuf) -> i32 {
    match run_inner(&config_path) {
        Ok(()) => 0,
        Err(error) => {
            log::error!("{error}");
            1
        }
    }
}

fn run_inner(config_path: &Path) -> Result<(), AppError> {
    let _guard = match single_instance::acquire()? {
        Acquire::Primary(guard) => guard,
        Acquire::AlreadyRunning => {
            log::warn!("экземпляр уже запущен, отправляю команду reload");
            let _ = single_instance::request_reload();
            return Ok(());
        }
    };

    let config = Config::load_or_default(config_path);
    let gdiplus = GdiPlus::new()?;
    let indicator = Indicator::create(&config)?;
    let controller = Controller::create()?;

    let layouts = collect_layouts();
    hook::set_layouts(&layouts);
    hook::set_enabled(config.enabled);
    let hook = Hook::install(controller.hwnd(), false)?;

    let original_foreground = unsafe { GetForegroundWindow() };
    let original_layout = layout_apply::foreground_layout();

    log::info!("конфиг {}: {}", config_path.display(), config.summary());
    log::info!(
        "раскладки: EN={}, RU={}, UA={}",
        describe_layout(layouts.en),
        describe_layout(layouts.ru),
        describe_layout(layouts.uk)
    );
    log::info!(
        "исходная раскладка: {} @ {}",
        lang_of(original_layout).label(),
        describe_hwnd(original_foreground)
    );

    let default_cyrillic: CyrillicDefault = config.corrector.default_cyrillic.into();
    let default_target = choose_cyrillic_layout(&layouts, Hkl::NONE, "", default_cyrillic);
    log::info!(
        "цель автозамены по умолчанию: {}",
        describe_layout(default_target)
    );

    let mut app = Box::new(App {
        config,
        config_path: config_path.to_path_buf(),
        indicator,
        controller,
        hook: Some(hook),
        original_foreground,
        original_layout,
        corrector_running: Arc::new(AtomicBool::new(false)),
        _gdiplus: gdiplus,
    });

    let context = (&mut *app as *mut App).cast::<c_void>();
    app.controller.set_handler(Some(handle_command), context);
    app.run_loop();
    app.shutdown();
    Ok(())
}

struct App {
    config: Config,
    config_path: PathBuf,
    indicator: Indicator,
    controller: Controller,
    hook: Option<Hook>,
    original_foreground: HWND,
    original_layout: Hkl,
    corrector_running: Arc<AtomicBool>,
    /// Держит GDI+ живым дольше индикатора (поле объявлено последним).
    _gdiplus: GdiPlus,
}

impl App {
    fn run_loop(&mut self) {
        log::info!("message loop запущен");
        let mut message = MSG::default();

        loop {
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 == 0 || result.0 == -1 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }

        log::info!("message loop завершён");
    }

    fn switch_to(&mut self, target: Hkl) {
        if target.is_none() {
            return;
        }

        log::info!("switch: {}", lang_of(target).label());
        if !layout_apply::request_layout(target, None) {
            log::warn!("switch: запрос раскладки не отправлен");
        }
        self.indicator.show(target);
        if self.config.indicator.sound {
            sound::play_click();
        }
    }

    fn start_correction(&mut self, words: usize) {
        if !self.config.corrector.enabled {
            log::info!("corrector: disabled in config");
            return;
        }
        if self
            .corrector_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            log::warn!("corrector: already running");
            return;
        }

        let Some((focus, thread_id)) = corrector::capture_focus() else {
            self.corrector_running.store(false, Ordering::Release);
            log::warn!("corrector: no foreground focus");
            return;
        };

        let current = layout_apply::layout_of_window(HWND(focus.foreground() as *mut c_void));
        let request = CorrectionRequest {
            words: words.clamp(1, 50),
            focus,
            thread_id,
            current,
            layouts: collect_layouts(),
            default_cyrillic: self.config.corrector.default_cyrillic.into(),
            timings: CorrectorTimings::from(&self.config.corrector),
        };
        let running = Arc::clone(&self.corrector_running);

        let spawned = thread::Builder::new()
            .name("corrector".to_string())
            .spawn(move || {
                struct RunningGuard(Arc<AtomicBool>);
                impl Drop for RunningGuard {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }

                let _guard = RunningGuard(running);
                match corrector::run(request) {
                    Ok(()) => log::info!("corrector: ok"),
                    Err(error) => log::warn!("corrector: {error}"),
                }
            });

        if let Err(error) = spawned {
            self.corrector_running.store(false, Ordering::Release);
            log::warn!("corrector: worker spawn failed: {error}");
        }
    }

    fn reload_config(&mut self) {
        let config = Config::load_or_default(&self.config_path);
        self.indicator.set_config(&config);

        let layouts = collect_layouts();
        hook::set_layouts(&layouts);
        hook::set_enabled(config.enabled);

        log::info!(
            "конфиг перезагружен: {}; раскладки: EN={}, RU={}, UA={}",
            config.summary(),
            describe_layout(layouts.en),
            describe_layout(layouts.ru),
            describe_layout(layouts.uk)
        );
        self.config = config;
    }

    fn quit(&mut self) {
        log::info!("получена команда выхода");
        unsafe { PostQuitMessage(0) };
    }

    fn shutdown(&mut self) {
        log::info!("shutdown: снятие хука и восстановление раскладки");
        self.hook.take();
        self.indicator.hide_now();
        layout_apply::wait_for_workers(Duration::from_millis(1000));
        self.restore_original_layout();
        self.controller.set_handler(None, ptr::null_mut());
    }

    fn restore_original_layout(&mut self) {
        let foreground = unsafe { GetForegroundWindow() };
        if self.original_layout.is_none() || self.original_foreground.is_invalid() {
            log::info!("restore: исходная раскладка неизвестна, пропуск");
            return;
        }
        if foreground != self.original_foreground {
            log::info!("restore: foreground изменился, пропуск");
            return;
        }

        let current = layout_apply::layout_of_window(foreground);
        if current == self.original_layout {
            log::info!(
                "restore: раскладка уже исходная ({} @ {})",
                lang_of(self.original_layout).label(),
                hkl_hex(self.original_layout)
            );
            return;
        }

        log::info!(
            "restore: {} @ {} (сейчас {} @ {})",
            lang_of(self.original_layout).label(),
            hkl_hex(self.original_layout),
            lang_of(current).label(),
            hkl_hex(current)
        );
        if layout_apply::apply_layout_blocking(self.original_layout, Some(foreground)) {
            log::info!(
                "restore: {} @ {} ok",
                lang_of(self.original_layout).label(),
                hkl_hex(self.original_layout)
            );
        } else {
            log::warn!("restore: не удалось вернуть раскладку");
        }
    }
}

fn handle_command(context: *mut c_void, command: Command) {
    if context.is_null() {
        return;
    }
    let app = unsafe { &mut *context.cast::<App>() };
    match command {
        Command::Switch(target) => app.switch_to(target),
        Command::Hide => app.indicator.hide(),
        Command::Correct { words } => app.start_correction(words),
        Command::ReloadConfig => app.reload_config(),
        Command::Quit => app.quit(),
    }
}

fn describe_layout(layout: Option<Hkl>) -> String {
    match layout {
        Some(layout) => format!("{}@0x{:X}", lang_of(layout).label(), layout.raw()),
        None => "нет".to_string(),
    }
}

fn hkl_hex(layout: Hkl) -> String {
    format!("0x{:08X}", layout.raw() as usize)
}

fn describe_hwnd(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        "нет".to_string()
    } else {
        format!("0x{:X}", hwnd.0 as usize)
    }
}

/// Ошибка запуска приложения.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("singleton: {0}")]
    Instance(#[from] SingleInstanceError),
    #[error("GDI+: {0}")]
    GdiPlus(#[from] GdiPlusError),
    #[error("индикатор: {0}")]
    Indicator(#[from] crate::platform::indicator::IndicatorError),
    #[error("контроллер: {0}")]
    Controller(#[from] ControllerError),
    #[error("хук: {0}")]
    Hook(#[from] HookError),
}
