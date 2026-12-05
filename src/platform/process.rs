//! Сопоставление foreground-процесса со списком исключений.
//!
//! Сравнивается только basename exe (без пути), без учёта ASCII-регистра.
//! Поддерживаются простые маски `*` и `?`: `game.exe`, `game*.exe`, `*.exe`.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

/// Возвращает basename пути Windows (`C:\Games\game.exe` → `game.exe`).
pub fn basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Совпадает ли basename процесса с маской исключения.
///
/// Маска — именно имя exe, а не путь: `C:\Games\game.exe` не совпадёт,
/// чтобы случайно не исключить все процессы.
pub fn matches(pattern: &str, exe_name: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    glob_match(pattern.as_bytes(), exe_name.as_bytes())
}

/// `true`, если basename совпал хотя бы с одной маской.
pub fn any_match(patterns: &[String], exe_name: &str) -> bool {
    patterns.iter().any(|pattern| matches(pattern, exe_name))
}

/// Последнее решение по foreground-процессу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheEntry {
    pub hwnd: isize,
    pub pid: u32,
    pub excluded: bool,
}

/// Что делать с кэшем при новом событии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheDecision {
    Reuse(bool),
    Resolve,
}

/// Переиспользует решение для того же окна/процесса, иначе требует
/// перечитать имя exe. PID без HWND не считается валидным.
pub fn cache_decision(cache: Option<CacheEntry>, hwnd: isize, pid: u32) -> CacheDecision {
    match cache {
        Some(entry) if entry.hwnd == hwnd => CacheDecision::Reuse(entry.excluded),
        Some(entry) if pid != 0 && entry.pid == pid => CacheDecision::Reuse(entry.excluded),
        _ => CacheDecision::Resolve,
    }
}

/// Имя exe для PID. `OpenProcess` может не сработать для elevated-процесса.
pub fn exe_name_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }

    let handle: HANDLE =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 512];
    let mut len = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if result.is_err() || len == 0 {
        return None;
    }

    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    Some(basename(&path).to_string())
}

/// Сравнение байта с ASCII case-folding; не-ASCII сравнивается точно.
fn eq_byte(pattern: u8, value: u8) -> bool {
    pattern == value || pattern.eq_ignore_ascii_case(&value)
}

/// Итеративный glob-матчер с поддержкой `*` и `?`.
fn glob_match(pattern: &[u8], name: &[u8]) -> bool {
    let mut pattern_index = 0usize;
    let mut name_index = 0usize;
    let mut star_index: Option<usize> = None;
    let mut star_name_index = 0usize;

    while name_index < name.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == b'?' || eq_byte(pattern[pattern_index], name[name_index]))
        {
            pattern_index += 1;
            name_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star_index = Some(pattern_index);
            pattern_index += 1;
            star_name_index = name_index;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_name_index += 1;
            name_index = star_name_index;
        } else {
            return false;
        }
    }

    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_windows_basename() {
        assert_eq!(basename(r"C:\Games\game.exe"), "game.exe");
        assert_eq!(basename("C:/Tools/tool.EXE"), "tool.EXE");
        assert_eq!(basename("game.exe"), "game.exe");
        assert_eq!(basename(r"C:\Games\"), "");
    }

    #[test]
    fn exact_match_ignores_case() {
        assert!(matches("taskmgr.exe", "Taskmgr.EXE"));
        assert!(matches("TASKMGR.EXE", "taskmgr.exe"));
        assert!(!matches("taskmgr.exe", "taskmgr64.exe"));
        assert!(!matches("", "taskmgr.exe"));
    }

    #[test]
    fn wildcard_patterns_work() {
        assert!(matches("*.exe", "game.exe"));
        assert!(matches("game*.exe", "game.exe"));
        assert!(matches("game*.exe", "game2.exe"));
        assert!(!matches("game*.exe", "game2.bin"));
        assert!(matches("game?.exe", "game1.exe"));
        assert!(!matches("game?.exe", "game12.exe"));
        assert!(matches("*", "anything"));
        assert!(matches("*game*", "my_game_launcher.exe"));
    }

    #[test]
    fn path_pattern_is_not_silently_broadened() {
        assert!(!matches(r"C:\Games\game.exe", "game.exe"));
        assert!(!matches(r"C:\Games\*.exe", "game.exe"));
    }

    #[test]
    fn cache_reuses_same_window_and_pid() {
        let entry = CacheEntry {
            hwnd: 0x10,
            pid: 100,
            excluded: true,
        };
        assert_eq!(
            cache_decision(Some(entry), 0x10, 100),
            CacheDecision::Reuse(true)
        );
        // Другое окно того же процесса — имя exe не изменилось.
        assert_eq!(
            cache_decision(Some(entry), 0x20, 100),
            CacheDecision::Reuse(true)
        );
        // Новый PID — перечитать процесс.
        assert_eq!(
            cache_decision(Some(entry), 0x20, 200),
            CacheDecision::Resolve
        );
        assert_eq!(cache_decision(None, 0x10, 100), CacheDecision::Resolve);
        assert_eq!(
            cache_decision(
                Some(CacheEntry {
                    hwnd: 0x10,
                    pid: 0,
                    excluded: false,
                }),
                0x20,
                0
            ),
            CacheDecision::Resolve
        );
    }

    #[test]
    fn any_match_finds_any_pattern() {
        let patterns = vec![
            "taskmgr.exe".to_string(),
            "game*.exe".to_string(),
            "*.bin".to_string(),
        ];
        assert!(any_match(&patterns, "GAME2.EXE"));
        assert!(any_match(&patterns, "tool.bin"));
        assert!(!any_match(&patterns, "notepad.exe"));
        assert!(!any_match(&[], "notepad.exe"));
    }
}
