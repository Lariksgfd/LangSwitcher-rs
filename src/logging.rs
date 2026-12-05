//! Файловый логгер приложения с ротацией по размеру и panic hook.
//!
//! Пишет в `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log` (каталог
//! создаётся при инициализации). Ротация: `LangSwitcher.1.log`,
//! `LangSwitcher.2.log` и т.д.; `max_files` — общее число файлов, включая
//! активный. Пользовательский текст сюда попадать не должен: только длины,
//! имена языков, коды ошибок и служебные события.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::time::Instant;

use log::{LevelFilter, Log, Metadata, Record};

/// Параметры инициализации логгера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub level: LevelFilter,
    pub max_bytes: u64,
    pub max_files: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            level: LevelFilter::Info,
            max_bytes: 1024 * 1024,
            max_files: 3,
        }
    }
}

struct LogState {
    /// `None` только на время ротации: handle закрывается, чтобы Windows
    /// разрешил переименование активного файла.
    file: Option<File>,
    size: u64,
}

struct FileLogger {
    state: Mutex<Option<LogState>>,
    path: PathBuf,
    start: Instant,
}

static LEVEL: AtomicUsize = AtomicUsize::new(3); // LevelFilter::Info
static MAX_BYTES: AtomicU64 = AtomicU64::new(1024 * 1024);
static MAX_FILES: AtomicUsize = AtomicUsize::new(3);

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= current_level()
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

        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };

        let max_bytes = MAX_BYTES.load(Ordering::Relaxed);
        let max_files = MAX_FILES.load(Ordering::Relaxed);
        if should_rotate(state.size, line.len(), max_bytes) {
            state.file = None;
            if rotate(&self.path, max_files).is_ok() {
                state.size = 0;
            }
            if let Ok(file) = open_append(&self.path) {
                state.file = Some(file);
            }
        }

        if state.file.is_none()
            && let Ok(file) = open_append(&self.path)
        {
            state.file = Some(file);
        }
        if let Some(file) = state.file.as_mut()
            && file.write_all(line.as_bytes()).is_ok()
        {
            state.size = state.size.saturating_add(line.len() as u64);
            let _ = file.flush();
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(state) = guard.as_mut()
            && let Some(file) = state.file.as_mut()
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
pub fn init(options: Options) -> Result<PathBuf, std::io::Error> {
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = open_append(&path)?;
    let size = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let logger = FileLogger {
        state: Mutex::new(Some(LogState {
            file: Some(file),
            size,
        })),
        path,
        start: Instant::now(),
    };

    log::set_boxed_logger(Box::new(logger))
        .map_err(|_| std::io::Error::other("logger already initialized"))?;
    set_level(options.level);
    MAX_BYTES.store(options.max_bytes.max(1), Ordering::Relaxed);
    MAX_FILES.store(options.max_files.max(1), Ordering::Relaxed);
    install_panic_hook();
    Ok(log_file_path())
}

/// Меняет уровень логирования на лету (`--reload`).
pub fn set_level(level: LevelFilter) {
    LEVEL.store(level_to_usize(level), Ordering::Relaxed);
    log::set_max_level(level);
}

/// Меняет параметры ротации на лету (`--reload`).
pub fn set_rotation(max_bytes: u64, max_files: usize) {
    MAX_BYTES.store(max_bytes.max(1), Ordering::Relaxed);
    MAX_FILES.store(max_files.max(1), Ordering::Relaxed);
}

/// Нужно ли ротировать файл перед записью строки.
pub fn should_rotate(size: u64, incoming: usize, max_bytes: u64) -> bool {
    size > 0 && size.saturating_add(incoming as u64) > max_bytes.max(1)
}

/// Путь архивного файла: `LangSwitcher.log` + `1` → `LangSwitcher.1.log`.
pub fn rotated_path(path: &Path, index: usize) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("LangSwitcher");
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or("log");
    path.with_file_name(format!("{stem}.{index}.{extension}"))
}

/// Сдвигает архивы и переносит активный файл в `.1`.
pub fn rotate(path: &Path, max_files: usize) -> std::io::Result<()> {
    if max_files <= 1 {
        return remove_if_exists(path);
    }

    remove_if_exists(&rotated_path(path, max_files - 1))?;
    for index in (1..max_files - 1).rev() {
        rename_if_exists(&rotated_path(path, index), &rotated_path(path, index + 1))?;
    }
    rename_if_exists(path, &rotated_path(path, 1))?;
    Ok(())
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn rename_if_exists(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn current_level() -> LevelFilter {
    usize_to_level(LEVEL.load(Ordering::Relaxed))
}

fn level_to_usize(level: LevelFilter) -> usize {
    match level {
        LevelFilter::Off => 0,
        LevelFilter::Error => 1,
        LevelFilter::Warn => 2,
        LevelFilter::Info => 3,
        LevelFilter::Debug => 4,
        LevelFilter::Trace => 5,
    }
}

fn usize_to_level(value: usize) -> LevelFilter {
    match value {
        0 => LevelFilter::Off,
        1 => LevelFilter::Error,
        2 => LevelFilter::Warn,
        3 => LevelFilter::Info,
        4 => LevelFilter::Debug,
        5 => LevelFilter::Trace,
        _ => LevelFilter::Info,
    }
}

fn install_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let location = info
                .location()
                .map(|location| format!("{}:{}", location.file(), location.line()))
                .unwrap_or_else(|| "unknown".to_string());
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic payload");
            log::error!("panic at {location}: {message}");
            log::logger().flush();
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lang_switcher_log_test_{}_{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn log_path_points_into_lang_switcher_logs() {
        let path = log_file_path();
        assert_eq!(path.file_name().unwrap(), "LangSwitcher.log");
        assert!(path.ends_with("LangSwitcher/logs/LangSwitcher.log"));
    }

    #[test]
    fn rotation_threshold_is_strict_and_skips_empty_file() {
        assert!(!should_rotate(0, 100, 100));
        assert!(should_rotate(1, 100, 100));
        assert!(!should_rotate(50, 50, 100));
        assert!(should_rotate(50, 51, 100));
        assert!(should_rotate(100, 100, 0), "нулевой лимит трактуется как 1");
    }

    #[test]
    fn rotated_names_keep_extension() {
        let path = Path::new("LangSwitcher.log");
        assert_eq!(rotated_path(path, 1), PathBuf::from("LangSwitcher.1.log"));
        assert_eq!(rotated_path(path, 3), PathBuf::from("LangSwitcher.3.log"));
    }

    #[test]
    fn rotation_shifts_files_and_drops_oldest() {
        let dir = temp_dir("shift");
        let active = dir.join("LangSwitcher.log");
        fs::write(&active, "active").unwrap();
        fs::write(dir.join("LangSwitcher.1.log"), "one").unwrap();
        fs::write(dir.join("LangSwitcher.2.log"), "two").unwrap();

        rotate(&active, 3).unwrap();

        assert!(!active.exists());
        assert_eq!(
            fs::read_to_string(dir.join("LangSwitcher.1.log")).unwrap(),
            "active"
        );
        assert_eq!(
            fs::read_to_string(dir.join("LangSwitcher.2.log")).unwrap(),
            "one"
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rotation_with_single_file_removes_active() {
        let dir = temp_dir("single");
        let active = dir.join("LangSwitcher.log");
        fs::write(&active, "active").unwrap();
        rotate(&active, 1).unwrap();
        assert!(!active.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rotation_without_active_file_is_ok() {
        let dir = temp_dir("missing");
        rotate(&dir.join("LangSwitcher.log"), 3).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn level_round_trips_through_atomic_storage() {
        for level in [
            LevelFilter::Off,
            LevelFilter::Error,
            LevelFilter::Warn,
            LevelFilter::Info,
            LevelFilter::Debug,
            LevelFilter::Trace,
        ] {
            assert_eq!(usize_to_level(level_to_usize(level)), level);
        }
    }
}
