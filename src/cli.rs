//! Разбор командной строки и вывод в консоль родительского процесса.

use std::ffi::OsStr;
use std::fmt;

use windows::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType, WriteFile};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE, WriteConsoleW,
};

pub const BINARY_NAME: &str = "LangSwitcher";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Действие, запрошенное аргументами командной строки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Run,
    Version,
    Help,
    DumpMaps,
    Quit,
    Reload,
    Install,
    Uninstall,
    Selftest,
    HookTest,
    HookTestPassive,
    CorrectTest,
}

/// Неизвестный аргумент командной строки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    arg: String,
}

impl CliError {
    pub fn arg(&self) -> &str {
        &self.arg
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "неизвестный аргумент: {}", self.arg)
    }
}

impl std::error::Error for CliError {}

/// Разбирает аргументы процесса; первый элемент (путь к exe) пропускается.
pub fn parse_args<I, S>(args: I) -> Result<Action, CliError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut args = args.into_iter();
    let _program = args.next();

    let Some(arg) = args.next() else {
        return Ok(Action::Run);
    };

    let value = arg.as_ref().to_string_lossy();
    let action = match value.to_ascii_lowercase().as_str() {
        "--version" | "-v" => Action::Version,
        "--help" | "-h" | "/?" => Action::Help,
        "--dump-maps" => Action::DumpMaps,
        "--quit" => Action::Quit,
        "--reload" => Action::Reload,
        "--install" => Action::Install,
        "--uninstall" => Action::Uninstall,
        "--selftest" => Action::Selftest,
        "--hooktest" => match args.next() {
            None => Action::HookTest,
            Some(extra) => {
                let extra_value = extra.as_ref().to_string_lossy();
                if extra_value.eq_ignore_ascii_case("--passive") {
                    Action::HookTestPassive
                } else {
                    return Err(CliError {
                        arg: extra_value.into_owned(),
                    });
                }
            }
        },
        "--correcttest" => Action::CorrectTest,
        _ => {
            return Err(CliError {
                arg: value.into_owned(),
            });
        }
    };

    if let Some(extra) = args.next() {
        return Err(CliError {
            arg: extra.as_ref().to_string_lossy().into_owned(),
        });
    }

    Ok(action)
}

/// Разбирает реальную командную строку процесса.
pub fn parse_process_args() -> Result<Action, CliError> {
    parse_args(std::env::args_os())
}

/// Текст справки.
pub fn usage() -> String {
    format!(
        "{BINARY_NAME} {VERSION} — переключатель раскладки Win+Space.\n\n\
         Использование:\n  \
         {BINARY_NAME}               запустить в фоне\n  \
         {BINARY_NAME} --version     показать версию\n  \
         {BINARY_NAME} --help        показать справку\n  \
         {BINARY_NAME} --quit        остановить работающий экземпляр\n  \
         {BINARY_NAME} --reload      перечитать конфиг\n  \
         {BINARY_NAME} --install     добавить в автозагрузку HKCU\\Run\n  \
         {BINARY_NAME} --uninstall   убрать из автозагрузки\n  \
         {BINARY_NAME} --dump-maps   выгрузить карты раскладок в лог\n  \
         {BINARY_NAME} --selftest    проверить индикатор и раскладки без хука\n  \
         {BINARY_NAME} --hooktest    интеграционный тест хука (видимое окно)\n  \
         {BINARY_NAME} --hooktest --passive  тихий тест без окна, фокуса и смены раскладки\n  \
         {BINARY_NAME} --correcttest тест автозамены с edit-контролом и буфером"
    )
}

/// Печатает строку в stdout, если он доступен (GUI-подсистема своей консоли не имеет).
///
/// Для консоли используется `WriteConsoleW` (UTF-16), для перенаправленного
/// stdout/пайпа — `WriteFile` с UTF-8. `AttachConsole` вызывается только для
/// консольного handle, чтобы не потерять файл при `--version > file`.
pub fn print_line(text: &str) {
    let handle = match unsafe { GetStdHandle(STD_OUTPUT_HANDLE) } {
        Ok(handle) if !handle.is_invalid() => handle,
        _ => {
            if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
                return;
            }
            match unsafe { GetStdHandle(STD_OUTPUT_HANDLE) } {
                Ok(handle) if !handle.is_invalid() => handle,
                _ => return,
            }
        }
    };

    if unsafe { GetFileType(handle) } == FILE_TYPE_CHAR {
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        let mut buffer: Vec<u16> = text.encode_utf16().collect();
        buffer.push(u16::from(b'\n'));
        let mut written = 0u32;
        if unsafe { WriteConsoleW(handle, &buffer, Some(&mut written), None) }.is_ok()
            && written > 0
        {
            return;
        }
    }

    let mut utf8 = text.as_bytes().to_vec();
    utf8.push(b'\n');
    let mut written = 0u32;
    unsafe {
        let _ = WriteFile(handle, Some(&utf8), Some(&mut written), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_means_run() {
        assert_eq!(parse_args(["LangSwitcher.exe"]).unwrap(), Action::Run);
    }

    #[test]
    fn version_flag_is_recognized() {
        assert_eq!(
            parse_args(["LangSwitcher.exe", "--version"]).unwrap(),
            Action::Version
        );
    }

    #[test]
    fn short_version_flag_is_recognized() {
        assert_eq!(
            parse_args(["LangSwitcher.exe", "-v"]).unwrap(),
            Action::Version
        );
    }

    #[test]
    fn help_flags_are_recognized() {
        for flag in ["--help", "-h", "/?"] {
            assert_eq!(
                parse_args(["LangSwitcher.exe", flag]).unwrap(),
                Action::Help
            );
        }
    }

    #[test]
    fn flags_are_case_insensitive() {
        assert_eq!(
            parse_args(["LangSwitcher.exe", "--VERSION"]).unwrap(),
            Action::Version
        );
    }

    #[test]
    fn unknown_argument_is_rejected() {
        let error = parse_args(["LangSwitcher.exe", "--wat"]).unwrap_err();
        assert_eq!(error.arg(), "--wat");
        assert!(error.to_string().contains("--wat"));
    }

    #[test]
    fn dump_maps_flag_is_recognized() {
        assert_eq!(
            parse_args(["LangSwitcher.exe", "--dump-maps"]).unwrap(),
            Action::DumpMaps
        );
    }

    #[test]
    fn infrastructure_flags_are_recognized() {
        let cases = [
            ("--quit", Action::Quit),
            ("--reload", Action::Reload),
            ("--install", Action::Install),
            ("--uninstall", Action::Uninstall),
            ("--selftest", Action::Selftest),
            ("--hooktest", Action::HookTest),
            ("--correcttest", Action::CorrectTest),
        ];
        for (flag, wanted) in cases {
            assert_eq!(parse_args(["LangSwitcher.exe", flag]).unwrap(), wanted);
        }
    }

    #[test]
    fn hooktest_passive_is_recognized() {
        assert_eq!(
            parse_args(["LangSwitcher.exe", "--hooktest", "--passive"]).unwrap(),
            Action::HookTestPassive
        );
        assert_eq!(
            parse_args(["LangSwitcher.exe", "--HOOKTEST", "--PASSIVE"]).unwrap(),
            Action::HookTestPassive
        );
    }

    #[test]
    fn hooktest_rejects_unknown_second_argument() {
        let error = parse_args(["LangSwitcher.exe", "--hooktest", "--wat"]).unwrap_err();
        assert_eq!(error.arg(), "--wat");
    }

    #[test]
    fn hooktest_passive_rejects_third_argument() {
        let error =
            parse_args(["LangSwitcher.exe", "--hooktest", "--passive", "--version"]).unwrap_err();
        assert_eq!(error.arg(), "--version");
    }

    #[test]
    fn extra_argument_is_rejected() {
        let error = parse_args(["LangSwitcher.exe", "--version", "--help"]).unwrap_err();
        assert_eq!(error.arg(), "--help");
    }

    #[test]
    fn usage_mentions_name_and_version() {
        let text = usage();
        assert!(text.contains(BINARY_NAME));
        assert!(text.contains(VERSION));
        assert!(text.contains("--version"));
        assert!(text.contains("--help"));
        assert!(text.contains("--quit"));
        assert!(text.contains("--reload"));
        assert!(text.contains("--install"));
        assert!(text.contains("--selftest"));
        assert!(text.contains("--hooktest"));
        assert!(text.contains("--passive"));
        assert!(text.contains("--correcttest"));
    }
}
