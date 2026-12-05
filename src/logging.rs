//! Файловый логгер приложения.
//!
//! Пишет в `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log` (каталог создаётся
//! при инициализации). Пользовательский текст сюда попадать не должен: только
//! длины, имена языков, коды ошибок и служебные события.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use log::{LevelFilter, Log, Metadata, Record};

struct FileLogger {
    file: Mutex<Option<File>>,
    start: Instant,
    level: LevelFilter,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }

        let elapsed = self.start.elapsed().as_secs_f64();
        let line = format!(
            "[{elapsed:9.3}] {:<5} {}: {}\n",
            record.level(),
            record.target(),
            record.args()
        );

        if let Ok(mut guard) = self.file.lock()
            && let Some(file) = guard.as_mut()
        {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.file.lock()
            && let Some(file) = guard.as_mut()
        {
            let _ = file.flush();
        }
    }
}

/// Каталог логов: `%LOCALAPPDATA%\LangSwitcher\logs`.
pub fn log_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("LangSwitcher").join("logs")
}

/// Полный путь к файлу лога.
pub fn log_file_path() -> PathBuf {
    log_dir().join("LangSwitcher.log")
}

/// Устанавливает глобальный файловый логгер и возвращает путь к логу.
pub fn init(level: LevelFilter) -> Result<PathBuf, std::io::Error> {
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let logger = FileLogger {
        file: Mutex::new(Some(file)),
        start: Instant::now(),
        level,
    };

    log::set_boxed_logger(Box::new(logger))
        .map_err(|_| std::io::Error::other("logger already initialized"))?;
    log::set_max_level(level);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_path_points_into_lang_switcher_logs() {
        let path = log_file_path();
        assert_eq!(path.file_name().unwrap(), "LangSwitcher.log");
        assert!(path.ends_with("LangSwitcher/logs/LangSwitcher.log"));
    }
}
