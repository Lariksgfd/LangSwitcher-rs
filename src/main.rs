#![windows_subsystem = "windows"]

mod app;
mod cli;
mod config;
mod core;
mod correcttest;
mod hooktest;
mod logging;
mod platform;
mod selftest;
mod test_focus;

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use config::Config;

fn main() {
    // Уровень и ротация лога нужны до инициализации логгера, поэтому конфиг
    // читается молча; ошибку разбора позже запишет уже живой логгер.
    let early_logging = Config::load(&Config::default_path())
        .map(|config| config.logging)
        .unwrap_or_default();
    let _ = logging::init(logging::Options {
        level: early_logging.level.into(),
        max_bytes: early_logging.max_bytes_u64(),
        max_files: early_logging.max_files_usize(),
    });
    log::info!("{} {} запускается", cli::BINARY_NAME, cli::VERSION);

    let action = match cli::parse_process_args() {
        Ok(action) => action,
        Err(error) => {
            log::error!("неизвестный аргумент: {}", error.arg());
            cli::print_line(&error.to_string());
            cli::print_line(&cli::usage());
            std::process::exit(2);
        }
    };

    // Диагностика должна писать карты/шаги независимо от logging.level из
    // конфига. Меняем только текущий уровень, файл на диске не трогаем.
    if let Some(level) = forced_log_level(action) {
        logging::set_level(level);
    }

    let code = match action {
        cli::Action::Version => {
            let version = format!("{} {}", cli::BINARY_NAME, cli::VERSION);
            log::info!("запрошена версия: {version}");
            cli::print_line(&version);
            0
        }
        cli::Action::Help => {
            log::info!("запрошена справка");
            cli::print_line(&cli::usage());
            0
        }
        cli::Action::DumpMaps => {
            log::info!("запрошен дамп карт раскладок");
            core::convert::dump_maps_to_log();
            log::info!("дамп карт раскладок завершён");
            0
        }
        cli::Action::Quit => {
            log::info!("запрошена остановка работающего экземпляра");
            let ok = platform::single_instance::request_quit();
            if !ok {
                cli::print_line("LangSwitcher не запущен");
            }
            if ok { 0 } else { 1 }
        }
        cli::Action::Reload => {
            log::info!("запрошена перезагрузка конфига");
            let ok = platform::single_instance::request_reload();
            if !ok {
                cli::print_line("LangSwitcher не запущен");
            }
            if ok { 0 } else { 1 }
        }
        cli::Action::Install => match platform::autostart::install() {
            Ok(()) => {
                cli::print_line("автозагрузка установлена");
                0
            }
            Err(error) => {
                log::error!("{error}");
                cli::print_line(&error.to_string());
                1
            }
        },
        cli::Action::Uninstall => match platform::autostart::uninstall() {
            Ok(()) => {
                cli::print_line("автозагрузка удалена");
                0
            }
            Err(error) => {
                log::error!("{error}");
                cli::print_line(&error.to_string());
                1
            }
        },
        cli::Action::Selftest => {
            enable_dpi_awareness();
            let code = selftest::run();
            cli::print_line(if code == 0 {
                "selftest PASS"
            } else {
                "selftest FAIL"
            });
            code
        }
        cli::Action::HookTest => {
            enable_dpi_awareness();
            let code = hooktest::run();
            cli::print_line(if code == 0 {
                "hooktest PASS"
            } else {
                "hooktest FAIL"
            });
            code
        }
        cli::Action::HookTestPassive => {
            let code = hooktest::run_passive();
            cli::print_line(if code == 0 {
                "hooktest passive PASS"
            } else {
                "hooktest passive FAIL"
            });
            code
        }
        cli::Action::CorrectTest => {
            enable_dpi_awareness();
            let code = correcttest::run();
            cli::print_line(if code == 0 {
                "correcttest PASS"
            } else {
                "correcttest FAIL"
            });
            code
        }
        cli::Action::Run => {
            enable_dpi_awareness();
            app::run(Config::default_path())
        }
    };

    std::process::exit(code);
}

fn enable_dpi_awareness() {
    if let Err(error) =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
    {
        log::debug!("DPI awareness уже установлен или недоступен: {error}");
    }
}

/// Команды диагностики игнорируют `logging.level = "warn"`, иначе
/// `--dump-maps`/`--selftest` дают пустой лог.
fn forced_log_level(action: cli::Action) -> Option<log::LevelFilter> {
    match action {
        cli::Action::DumpMaps | cli::Action::Selftest => Some(log::LevelFilter::Info),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_force_info_regardless_of_config_level() {
        assert_eq!(
            forced_log_level(cli::Action::DumpMaps),
            Some(log::LevelFilter::Info)
        );
        assert_eq!(
            forced_log_level(cli::Action::Selftest),
            Some(log::LevelFilter::Info)
        );
        assert_eq!(forced_log_level(cli::Action::Run), None);
        assert_eq!(forced_log_level(cli::Action::Version), None);
        assert_eq!(forced_log_level(cli::Action::Quit), None);
    }
}
