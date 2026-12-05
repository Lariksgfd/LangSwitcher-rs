//! Разбор командной строки и вывод в консоль родительского процесса.

use std::ffi::OsStr;
use std::fmt;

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
         {BINARY_NAME}              запустить в фоне\n  \
         {BINARY_NAME} --version    показать версию\n  \
         {BINARY_NAME} --help       показать справку\n  \
         {BINARY_NAME} --dump-maps  выгрузить карты раскладок в лог"
    )
}

/// Подключается к консоли родительского процесса. `false` — консоли нет.
pub fn attach_console() -> bool {
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
}

/// Печатает строку в stdout, если он доступен (GUI-подсистема своей консоли не имеет).
pub fn print_line(text: &str) {
    let Ok(handle) = (unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }) else {
        return;
    };
    if handle.is_invalid() {
        return;
    }

    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    buffer.push(u16::from(b'\n'));
    let mut written = 0u32;
    unsafe {
        let _ = WriteConsoleW(handle, &buffer, Some(&mut written), None);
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
    }
}
