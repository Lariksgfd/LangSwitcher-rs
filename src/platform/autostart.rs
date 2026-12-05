//! Автозагрузка через `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use std::path::Path;

use thiserror::Error;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("LangSwitcher");
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// Ошибка установки или удаления автозагрузки.
#[derive(Debug, Error)]
pub enum AutostartError {
    #[error("не удалось получить путь exe: {0}")]
    CurrentExe(#[from] std::io::Error),
    #[error("не удалось открыть ключ автозагрузки: код {0}")]
    Open(u32),
    #[error("не удалось записать автозагрузку: код {0}")]
    Write(u32),
    #[error("не удалось удалить автозагрузку: код {0}")]
    Delete(u32),
}

/// Прописывает текущий exe в автозагрузку (путь в кавычках, как в C++-версии).
pub fn install() -> Result<(), AutostartError> {
    let exe = std::env::current_exe()?;
    let quoted = quote_path(&exe);
    let key = open_run_key()?;

    let mut data: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(
            data.as_mut_ptr().cast::<u8>(),
            data.len() * std::mem::size_of::<u16>(),
        )
    };
    let status = unsafe { RegSetValueExW(key, VALUE_NAME, None, REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(key);
    }

    if status != ERROR_SUCCESS {
        return Err(AutostartError::Write(status.0));
    }

    log::info!("автозагрузка установлена: {quoted}");
    Ok(())
}

/// Удаляет значение автозагрузки; отсутствующее значение считается успехом.
pub fn uninstall() -> Result<(), AutostartError> {
    let key = open_run_key()?;
    let status = unsafe { RegDeleteValueW(key, VALUE_NAME) };
    unsafe {
        let _ = RegCloseKey(key);
    }

    if status != ERROR_SUCCESS && status.0 != ERROR_FILE_NOT_FOUND {
        return Err(AutostartError::Delete(status.0));
    }

    log::info!("автозагрузка удалена");
    Ok(())
}

/// Проверяет наличие значения автозагрузки (для меню трея).
pub fn is_installed() -> bool {
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE_NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    };
    status == ERROR_SUCCESS
}

/// Переключает автозагрузку; возвращает новое состояние (`true` — включена).
pub fn toggle() -> Result<bool, AutostartError> {
    if is_installed() {
        uninstall()?;
        Ok(false)
    } else {
        install()?;
        Ok(true)
    }
}

fn open_run_key() -> Result<HKEY, AutostartError> {
    let mut key = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_SET_VALUE, &mut key) };
    if status != ERROR_SUCCESS {
        return Err(AutostartError::Open(status.0));
    }
    Ok(key)
}

fn quote_path(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy())
}

/// Путь, который попадёт в реестр. Вынесен для проверки без записи в реестр.
#[cfg(test)]
fn command_line_for(exe: &Path) -> String {
    quote_path(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn quotes_path_with_spaces() {
        let path = PathBuf::from(r"C:\Program Files\LangSwitcher\LangSwitcher.exe");
        assert_eq!(
            command_line_for(&path),
            r#""C:\Program Files\LangSwitcher\LangSwitcher.exe""#
        );
    }

    #[test]
    fn quotes_path_without_spaces() {
        assert_eq!(
            command_line_for(Path::new(r"C:\Tools\LangSwitcher.exe")),
            r#""C:\Tools\LangSwitcher.exe""#
        );
    }
}
