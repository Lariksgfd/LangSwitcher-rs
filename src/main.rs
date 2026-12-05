#![windows_subsystem = "windows"]

mod cli;
mod logging;

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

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
        cli::Action::Run => run_message_loop(),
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
