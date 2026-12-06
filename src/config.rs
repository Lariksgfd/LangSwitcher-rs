//! TOML-конфиг приложения: serde-структуры, дефолты, загрузка и валидация.

use std::fs;
use std::path::{Path, PathBuf};

use log::LevelFilter;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::script::CyrillicDefault;

/// Ошибка чтения или разбора конфига.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("не удалось прочитать конфиг {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("не удалось разобрать конфиг {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

/// Корневой конфиг. Неизвестные поля игнорируются, отсутствующие берут дефолты.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub excluded_processes: Vec<String>,
    pub indicator: IndicatorConfig,
    pub corrector: CorrectorConfig,
    pub tray: TrayConfig,
    pub logging: LoggingConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            excluded_processes: Vec::new(),
            indicator: IndicatorConfig::default(),
            corrector: CorrectorConfig::default(),
            tray: TrayConfig::default(),
            logging: LoggingConfig::default(),
        }
    }
}

impl Config {
    /// Путь по умолчанию: `%APPDATA%\LangSwitcher\config.toml`.
    pub fn default_path() -> PathBuf {
        app_data_dir().join("config.toml")
    }

    /// Читает и валидирует конфиг. Отсутствие файла — ошибка [`ConfigError::Io`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate();
        Ok(config)
    }

    /// Загружает конфиг, а при отсутствии/ошибке возвращает дефолты (с записью в лог).
    pub fn load_or_default(path: &Path) -> Self {
        match Self::load(path) {
            Ok(config) => config,
            Err(ConfigError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                log::info!(
                    "конфиг не найден, используются значения по умолчанию: {}",
                    path.display()
                );
                Self::default()
            }
            Err(error) => {
                log::warn!("{error}; используются значения по умолчанию");
                Self::default()
            }
        }
    }

    /// Приводит значения в безопасные диапазоны, не возвращая ошибок.
    pub fn validate(&mut self) {
        self.indicator.opacity = self.indicator.opacity.clamp(30, 255);
        self.indicator.min_visible_ms = self.indicator.min_visible_ms.clamp(0, 5000);
        self.indicator.hide_delay_ms = self.indicator.hide_delay_ms.clamp(0, 5000);
        self.indicator.volume = self.indicator.volume.clamp(0, 100);

        let accent = self.indicator.accent.trim();
        let accent_valid = accent.len() == 7
            && accent.starts_with('#')
            && accent[1..].chars().all(|ch| ch.is_ascii_hexdigit());
        if accent_valid {
            self.indicator.accent = accent.to_string();
        } else {
            self.indicator.accent.clear();
        }

        self.corrector.words_short = self.corrector.words_short.clamp(1, 50);
        self.corrector.words_long = self
            .corrector
            .words_long
            .clamp(self.corrector.words_short, 200);
        self.corrector.selection_retries = self.corrector.selection_retries.clamp(0, 10);
        self.corrector.poll_attempts = self.corrector.poll_attempts.clamp(1, 100);
        self.corrector.poll_ms = self.corrector.poll_ms.clamp(5, 200);
        const MAX_POLL_TOTAL_MS: i64 = 3000;
        if self.corrector.poll_ms > 0 {
            let max_attempts = (MAX_POLL_TOTAL_MS / self.corrector.poll_ms).max(1);
            self.corrector.poll_attempts = self.corrector.poll_attempts.min(max_attempts);
        }
        self.corrector.selection_delay_ms = self.corrector.selection_delay_ms.clamp(5, 500);
        self.corrector.key_delay_ms = self.corrector.key_delay_ms.clamp(0, 200);
        self.corrector.paste_delay_ms = self.corrector.paste_delay_ms.clamp(50, 2000);

        // Один и тот же VK не может обслуживать две разные длины: оставляем
        // короткий хоткей, длинный отключаем, чтобы не было двойного срабатывания.
        if self.corrector.hotkey_short == self.corrector.hotkey_long
            && self.corrector.hotkey_short != HotkeyKey::Disabled
        {
            self.corrector.hotkey_long = HotkeyKey::Disabled;
        }

        self.logging.max_bytes = self
            .logging
            .max_bytes
            .clamp(MIN_LOG_BYTES as i64, MAX_LOG_BYTES as i64);
        self.logging.max_files = self.logging.max_files.clamp(1, 20);

        self.excluded_processes
            .retain(|name| !name.trim().is_empty());
        for name in &mut self.excluded_processes {
            *name = name.trim().to_ascii_lowercase();
        }
        self.excluded_processes.sort();
        self.excluded_processes.dedup();
    }

    /// Безопасная однострочная сводка для лога (без пользовательских данных).
    pub fn summary(&self) -> String {
        format!(
            "enabled={} exclusions={} indicator(monitor={:?}, theme={:?}, accent={}, opacity={}, \
             min_visible_ms={}, hide_delay_ms={}, language_code={:?}, sound={}, volume={}) \
             corrector(enabled={}, default_cyrillic={:?}, hotkeys={:?}/{:?}, words={}/{}) \
             tray={} logging(level={:?}, max_bytes={}, max_files={})",
            self.enabled,
            self.excluded_processes.len(),
            self.indicator.monitor,
            self.indicator.theme,
            if self.indicator.accent.is_empty() {
                "system"
            } else {
                &self.indicator.accent
            },
            self.indicator.opacity,
            self.indicator.min_visible_ms,
            self.indicator.hide_delay_ms,
            self.indicator.language_code,
            self.indicator.sound,
            self.indicator.volume,
            self.corrector.enabled,
            self.corrector.default_cyrillic,
            self.corrector.hotkey_short,
            self.corrector.hotkey_long,
            self.corrector.words_short,
            self.corrector.words_long,
            self.tray.enabled,
            self.logging.level,
            self.logging.max_bytes,
            self.logging.max_files
        )
    }
}

/// Каталог данных приложения: `%APPDATA%\LangSwitcher`.
pub fn app_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("LangSwitcher")
}

/// Настройки индикатора.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndicatorConfig {
    pub monitor: MonitorMode,
    pub theme: ThemeMode,
    pub accent: String,
    /// Широкий тип, чтобы `999` не ломал парсинг всего конфига; clamp в
    /// [`Config::validate`].
    pub opacity: i64,
    pub min_visible_ms: i64,
    pub hide_delay_ms: i64,
    pub language_code: LanguageCode,
    pub sound: bool,
    /// Громкость клика в процентах (0–100); `PlaySoundW` не умеет громкость,
    /// поэтому WAV масштабируется программно.
    pub volume: i64,
}

impl IndicatorConfig {
    pub fn opacity_u8(&self) -> u8 {
        self.opacity.clamp(30, 255) as u8
    }

    pub fn min_visible_ms_u32(&self) -> u32 {
        self.min_visible_ms.clamp(0, 5000) as u32
    }

    pub fn hide_delay_ms_u32(&self) -> u32 {
        self.hide_delay_ms.clamp(0, 5000) as u32
    }

    pub fn volume_u8(&self) -> u8 {
        self.volume.clamp(0, 100) as u8
    }
}

impl Default for IndicatorConfig {
    fn default() -> Self {
        Self {
            monitor: MonitorMode::Foreground,
            theme: ThemeMode::Auto,
            accent: String::new(),
            opacity: 245,
            min_visible_ms: 80,
            hide_delay_ms: 150,
            language_code: LanguageCode::Ua,
            sound: true,
            volume: 100,
        }
    }
}

/// Настройки автозамены.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorrectorConfig {
    pub enabled: bool,
    pub default_cyrillic: CyrillicLayout,
    pub words_short: i64,
    pub words_long: i64,
    pub selection_retries: i64,
    pub poll_attempts: i64,
    pub poll_ms: i64,
    pub selection_delay_ms: i64,
    pub key_delay_ms: i64,
    pub paste_delay_ms: i64,
    pub hotkey_short: HotkeyKey,
    pub hotkey_long: HotkeyKey,
}

impl CorrectorConfig {
    pub fn words_short_usize(&self) -> usize {
        self.words_short.clamp(1, 50) as usize
    }

    pub fn words_long_usize(&self) -> usize {
        self.words_long.clamp(1, 200) as usize
    }
}

impl Default for CorrectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_cyrillic: CyrillicLayout::Ru,
            words_short: 1,
            words_long: 10,
            selection_retries: 3,
            poll_attempts: 15,
            poll_ms: 20,
            selection_delay_ms: 40,
            key_delay_ms: 10,
            paste_delay_ms: 250,
            hotkey_short: HotkeyKey::Pause,
            hotkey_long: HotkeyKey::ScrollLock,
        }
    }
}

/// Настройки трея.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayConfig {
    pub enabled: bool,
}

/// Минимальный размер файла лога до ротации (64 КиБ).
pub const MIN_LOG_BYTES: u64 = 64 * 1024;
/// Максимальный размер файла лога до ротации (128 МиБ).
pub const MAX_LOG_BYTES: u64 = 128 * 1024 * 1024;

/// Настройки логов.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub level: LogLevel,
    /// Порог ротации одного файла; `max_files` — общее число файлов,
    /// включая активный (`LangSwitcher.log`).
    pub max_bytes: i64,
    pub max_files: i64,
}

impl LoggingConfig {
    pub fn max_bytes_u64(&self) -> u64 {
        self.max_bytes
            .clamp(MIN_LOG_BYTES as i64, MAX_LOG_BYTES as i64) as u64
    }

    pub fn max_files_usize(&self) -> usize {
        self.max_files.clamp(1, 20) as usize
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            max_bytes: 1024 * 1024,
            max_files: 3,
        }
    }
}

/// Монитор для индикатора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MonitorMode {
    #[default]
    Foreground,
    Cursor,
}

/// Тема индикатора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

/// Код языка на индикаторе: `UA` по умолчанию, `UK`/`iso` для ISO-совместимости.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageCode {
    #[default]
    Ua,
    #[serde(alias = "iso")]
    Uk,
}

/// Предпочтительная кириллическая раскладка в конфиге.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CyrillicLayout {
    #[default]
    Ru,
    #[serde(alias = "ua")]
    Uk,
}

impl From<CyrillicLayout> for CyrillicDefault {
    fn from(value: CyrillicLayout) -> Self {
        match value {
            CyrillicLayout::Ru => Self::Ru,
            CyrillicLayout::Uk => Self::Uk,
        }
    }
}

/// Клавиша хоткея автозамены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyKey {
    #[default]
    Pause,
    ScrollLock,
    Disabled,
}

/// Уровень логирования.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl From<LogLevel> for LevelFilter {
    fn from(value: LogLevel) -> Self {
        match value {
            LogLevel::Error => Self::Error,
            LogLevel::Warn => Self::Warn,
            LogLevel::Info => Self::Info,
            LogLevel::Debug => Self::Debug,
            LogLevel::Trace => Self::Trace,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lang_switcher_test_{}_{name}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn defaults_match_plan() {
        let config = Config::default();
        assert!(config.enabled);
        assert_eq!(config.indicator.monitor, MonitorMode::Foreground);
        assert_eq!(config.indicator.opacity, 245);
        assert_eq!(config.indicator.min_visible_ms, 80);
        assert_eq!(config.indicator.hide_delay_ms, 150);
        assert_eq!(config.indicator.language_code, LanguageCode::Ua);
        assert!(config.indicator.sound);
        assert_eq!(config.corrector.default_cyrillic, CyrillicLayout::Ru);
        assert_eq!(config.corrector.words_short, 1);
        assert_eq!(config.corrector.words_long, 10);
        assert_eq!(config.corrector.selection_retries, 3);
        assert_eq!(config.corrector.poll_attempts, 15);
        assert_eq!(config.corrector.poll_ms, 20);
        assert_eq!(config.corrector.selection_delay_ms, 40);
        assert_eq!(config.corrector.key_delay_ms, 10);
        assert_eq!(config.corrector.paste_delay_ms, 250);
        assert_eq!(config.corrector.hotkey_short, HotkeyKey::Pause);
        assert_eq!(config.corrector.hotkey_long, HotkeyKey::ScrollLock);
        assert_eq!(config.indicator.volume, 100);
        assert!(!config.tray.enabled);
        assert_eq!(config.logging.max_bytes, 1024 * 1024);
        assert_eq!(config.logging.max_files, 3);
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let config: Config = toml::from_str("enabled = false").unwrap();
        assert!(!config.enabled);
        assert_eq!(config.indicator.opacity, 245);
        assert_eq!(config.corrector.words_long, 10);
    }

    #[test]
    fn unknown_fields_do_not_break_loading() {
        let config: Config = toml::from_str(
            r#"
            enabled = true
            future_option = "ignored"

            [indicator]
            opacity = 200
            future_flag = 42
            "#,
        )
        .unwrap();
        assert!(config.enabled);
        assert_eq!(config.indicator.opacity, 200);
    }

    #[test]
    fn iso_alias_selects_ukrainian_iso_code() {
        let config: Config = toml::from_str("[indicator]\nlanguage_code = \"iso\"").unwrap();
        assert_eq!(config.indicator.language_code, LanguageCode::Uk);
    }

    #[test]
    fn default_cyrillic_ua_alias_parses_as_uk() {
        let config: Config = toml::from_str("[corrector]\ndefault_cyrillic = \"ua\"").unwrap();
        assert_eq!(config.corrector.default_cyrillic, CyrillicLayout::Uk);
    }

    #[test]
    fn invalid_enum_value_is_a_parse_error() {
        let result: Result<Config, _> = toml::from_str("[indicator]\nmonitor = \"desktop\"");
        assert!(result.is_err());
    }

    #[test]
    fn full_config_parses() {
        let config: Config = toml::from_str(
            r##"
            enabled = false
            excluded_processes = ["Taskmgr.exe", "game.exe"]

            [indicator]
            monitor = "cursor"
            theme = "dark"
            accent = "#112233"
            opacity = 200
            min_visible_ms = 100
            hide_delay_ms = 200
            language_code = "uk"
            sound = false
            volume = 55

            [corrector]
            enabled = false
            default_cyrillic = "uk"
            words_short = 2
            words_long = 7
            hotkey_short = "scroll_lock"
            hotkey_long = "disabled"

            [tray]
            enabled = true

            [logging]
            level = "debug"
            max_bytes = 65536
            max_files = 3
            "##,
        )
        .unwrap();

        assert!(!config.enabled);
        assert_eq!(config.excluded_processes.len(), 2);
        assert_eq!(config.indicator.monitor, MonitorMode::Cursor);
        assert_eq!(config.indicator.theme, ThemeMode::Dark);
        assert_eq!(config.indicator.accent, "#112233");
        assert_eq!(config.indicator.language_code, LanguageCode::Uk);
        assert_eq!(config.indicator.volume, 55);
        assert_eq!(config.corrector.default_cyrillic, CyrillicLayout::Uk);
        assert_eq!(config.corrector.words_short, 2);
        assert_eq!(config.corrector.hotkey_short, HotkeyKey::ScrollLock);
        assert_eq!(config.corrector.hotkey_long, HotkeyKey::Disabled);
        assert!(config.tray.enabled);
        assert_eq!(config.logging.level, LogLevel::Debug);
        assert_eq!(config.logging.max_bytes, 65536);
    }

    #[test]
    fn validate_clamps_values() {
        let mut config = Config::default();
        config.indicator.opacity = 0;
        config.indicator.min_visible_ms = 99_999;
        config.indicator.hide_delay_ms = 99_999;
        config.corrector.words_short = 0;
        config.corrector.words_long = 999_999;
        config.corrector.selection_retries = 999;
        config.corrector.poll_attempts = 0;
        config.corrector.poll_ms = 0;
        config.corrector.selection_delay_ms = 0;
        config.corrector.key_delay_ms = 999;
        config.corrector.paste_delay_ms = 0;
        config.indicator.volume = 255;
        config.logging.max_bytes = 0;
        config.logging.max_files = 0;

        config.validate();

        assert_eq!(config.indicator.opacity, 30);
        assert_eq!(config.indicator.min_visible_ms, 5000);
        assert_eq!(config.indicator.hide_delay_ms, 5000);
        assert_eq!(config.corrector.words_short, 1);
        assert_eq!(config.corrector.words_long, 200);
        assert_eq!(config.corrector.selection_retries, 10);
        assert_eq!(config.corrector.poll_attempts, 1);
        assert_eq!(config.corrector.poll_ms, 5);
        assert_eq!(config.corrector.selection_delay_ms, 5);
        assert_eq!(config.corrector.key_delay_ms, 200);
        assert_eq!(config.corrector.paste_delay_ms, 50);
        assert_eq!(config.indicator.volume, 100);
        assert_eq!(config.logging.max_bytes, MIN_LOG_BYTES as i64);
        assert_eq!(config.logging.max_files, 1);
    }

    #[test]
    fn validate_disables_duplicate_long_hotkey() {
        let mut config = Config::default();
        config.corrector.hotkey_short = HotkeyKey::ScrollLock;
        config.corrector.hotkey_long = HotkeyKey::ScrollLock;
        config.validate();
        assert_eq!(config.corrector.hotkey_short, HotkeyKey::ScrollLock);
        assert_eq!(config.corrector.hotkey_long, HotkeyKey::Disabled);

        let mut both_disabled = Config::default();
        both_disabled.corrector.hotkey_short = HotkeyKey::Disabled;
        both_disabled.corrector.hotkey_long = HotkeyKey::Disabled;
        both_disabled.validate();
        assert_eq!(both_disabled.corrector.hotkey_short, HotkeyKey::Disabled);
        assert_eq!(both_disabled.corrector.hotkey_long, HotkeyKey::Disabled);
    }

    #[test]
    fn log_level_maps_to_filter() {
        assert_eq!(LevelFilter::from(LogLevel::Error), LevelFilter::Error);
        assert_eq!(LevelFilter::from(LogLevel::Warn), LevelFilter::Warn);
        assert_eq!(LevelFilter::from(LogLevel::Info), LevelFilter::Info);
        assert_eq!(LevelFilter::from(LogLevel::Debug), LevelFilter::Debug);
        assert_eq!(LevelFilter::from(LogLevel::Trace), LevelFilter::Trace);
    }

    #[test]
    fn overflow_values_clamp_without_dropping_other_fields() {
        let mut config: Config = toml::from_str(
            r#"
            enabled = false
            excluded_processes = ["game.exe"]

            [indicator]
            opacity = 999
            volume = 999
            min_visible_ms = 99999999999
            hide_delay_ms = -5

            [corrector]
            words_short = 100
            words_long = 100
            selection_retries = 99999999999

            [tray]
            enabled = true

            [logging]
            max_bytes = 9999999999999
            max_files = 999
            "#,
        )
        .unwrap();
        config.validate();

        assert!(!config.enabled);
        assert_eq!(config.excluded_processes, vec!["game.exe".to_string()]);
        assert!(config.tray.enabled);
        assert_eq!(config.indicator.opacity, 255);
        assert_eq!(config.indicator.volume, 100);
        assert_eq!(config.indicator.min_visible_ms, 5000);
        assert_eq!(config.indicator.hide_delay_ms, 0);
        assert_eq!(config.corrector.words_short, 50);
        assert_eq!(config.corrector.words_long, 100);
        assert_eq!(config.corrector.selection_retries, 10);
        assert_eq!(config.logging.max_bytes, MAX_LOG_BYTES as i64);
        assert_eq!(config.logging.max_files, 20);
    }

    #[test]
    fn words_long_allows_more_than_fifty() {
        let mut config = Config::default();
        config.corrector.words_long = 100;
        config.validate();
        assert_eq!(config.corrector.words_long, 100);
        assert_eq!(config.corrector.words_long_usize(), 100);
    }

    #[test]
    fn validate_caps_poll_total() {
        let mut config = Config::default();
        config.corrector.poll_attempts = 100;
        config.corrector.poll_ms = 200;
        config.validate();
        assert_eq!(config.corrector.poll_attempts, 15);
        assert!(config.corrector.poll_attempts as u64 * config.corrector.poll_ms as u64 <= 3000);
    }

    #[test]
    fn validate_keeps_valid_accent_and_drops_invalid() {
        let mut config = Config::default();

        config.indicator.accent = "#a1B2c3".to_string();
        config.validate();
        assert_eq!(config.indicator.accent, "#a1B2c3");

        config.indicator.accent = "blue".to_string();
        config.validate();
        assert!(config.indicator.accent.is_empty());

        config.indicator.accent = "#12345".to_string();
        config.validate();
        assert!(config.indicator.accent.is_empty());

        config.indicator.accent = " #ffffff ".to_string();
        config.validate();
        assert_eq!(config.indicator.accent, "#ffffff");
    }

    #[test]
    fn validate_normalizes_exclusions() {
        let mut config = Config {
            excluded_processes: vec![
                "  Taskmgr.EXE ".to_string(),
                "   ".to_string(),
                "game.exe".to_string(),
            ],
            ..Config::default()
        };

        config.validate();

        assert_eq!(
            config.excluded_processes,
            vec!["game.exe".to_string(), "taskmgr.exe".to_string()]
        );

        let mut duplicates = Config {
            excluded_processes: vec![
                "Game.exe".to_string(),
                "game.EXE".to_string(),
                "*.exe".to_string(),
            ],
            ..Config::default()
        };
        duplicates.validate();
        assert_eq!(
            duplicates.excluded_processes,
            vec!["*.exe".to_string(), "game.exe".to_string()]
        );
    }

    #[test]
    fn load_reads_file_and_validates() {
        let path = temp_config_path("load");
        fs::write(
            &path,
            "enabled = true\n[indicator]\nopacity = 0\naccent = \"nope\"\n",
        )
        .unwrap();

        let config = Config::load(&path).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(config.indicator.opacity, 30);
        assert!(config.indicator.accent.is_empty());
    }

    #[test]
    fn load_missing_file_reports_not_found() {
        let path = temp_config_path("missing");
        let error = Config::load(&path).unwrap_err();
        match error {
            ConfigError::Io { source, .. } => {
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn load_or_default_returns_defaults_for_missing_file() {
        let path = temp_config_path("fallback");
        let config = Config::load_or_default(&path);
        assert_eq!(config, Config::default());
    }

    #[test]
    fn default_path_is_under_lang_switcher() {
        let path = Config::default_path();
        assert_eq!(path.file_name().unwrap(), "config.toml");
        assert!(path.ends_with("LangSwitcher/config.toml"));
    }

    #[test]
    fn config_round_trips_through_toml() {
        let config = Config::default();
        let text = toml::to_string(&config).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed, config);
    }
}
