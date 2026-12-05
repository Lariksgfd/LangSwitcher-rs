#![windows_subsystem = "windows"]

mod cli;
mod config;
mod core;
mod logging;

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

use config::Config;
use core::lang::{Hkl, lang_of};
use core::layouts::{collect_layouts, next_layout_for};
use core::script::CyrillicDefault;

fn main() {
    let _ = logging::init(log::LevelFilter::Info);
    log::info!("{} {} запускается", cli::BINARY_NAME, cli::VERSION);

    let action = match cli::parse_process_args() {
        Ok(action) => action,
        Err(error) => {
            log::error!("неизвестный аргумент: {}", error.arg());
            if cli::attach_console() {
                cli::print_line(&error.to_string());
                cli::print_line(&cli::usage());
            }
            std::process::exit(2);
        }
    };

    match action {
        cli::Action::Version => {
            let version = format!("{} {}", cli::BINARY_NAME, cli::VERSION);
            log::info!("запрошена версия: {version}");
            if cli::attach_console() {
                cli::print_line(&version);
            }
        }
        cli::Action::Help => {
            log::info!("запрошена справка");
            if cli::attach_console() {
                cli::print_line(&cli::usage());
            }
        }
        cli::Action::DumpMaps => {
            log::info!("запрошен дамп карт раскладок");
            core::convert::dump_maps_to_log();
            log::info!("дамп карт раскладок завершён");
        }
        cli::Action::Run => {
            startup_diagnostics();
            run_message_loop();
        }
    }
}

/// Логирует раскладки и конфиг на старте. Пользовательский текст не пишется.
fn startup_diagnostics() {
    let config_path = Config::default_path();
    let config = Config::load_or_default(&config_path);
    log::info!("конфиг {}: {}", config_path.display(), config.summary());

    let layouts = collect_layouts();
    log::info!(
        "раскладки: EN={}, RU={}, UA={}",
        describe_layout(layouts.en),
        describe_layout(layouts.ru),
        describe_layout(layouts.uk)
    );

    let from_en = layouts.en.unwrap_or(Hkl::NONE);
    let from_ru = layouts.ru.unwrap_or(Hkl::NONE);
    let from_ua = layouts.uk.unwrap_or(Hkl::NONE);
    log::info!(
        "Win+Space: EN->{}, RU->{}, UA->{}",
        lang_of(next_layout_for(&layouts, from_en, false)).label(),
        lang_of(next_layout_for(&layouts, from_ru, false)).label(),
        lang_of(next_layout_for(&layouts, from_ua, false)).label()
    );

    let default_cyrillic: CyrillicDefault = config.corrector.default_cyrillic.into();
    let target = core::script::choose_cyrillic_layout(&layouts, Hkl::NONE, "", default_cyrillic);
    log::info!("цель автозамены по умолчанию: {}", describe_layout(target));
}

/// Формат `LABEL@0xHANDLE` для логов.
fn describe_layout(hkl: Option<Hkl>) -> String {
    match hkl {
        Some(hkl) => format!("{}@0x{:X}", lang_of(hkl).label(), hkl.raw()),
        None => "нет".to_string(),
    }
}

/// Пустой цикл сообщений: окно индикатора и хук подключаются на Этапе 2.
fn run_message_loop() {
    log::info!("message loop запущен");
    let mut message = MSG::default();

    unsafe {
        loop {
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 == 0 || result.0 == -1 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    log::info!("message loop завершён");
}
