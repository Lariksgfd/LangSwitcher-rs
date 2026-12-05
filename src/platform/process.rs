//! Сопоставление foreground-процесса со списком исключений.
//!
//! Сравнивается только basename exe (без пути), без учёта ASCII-регистра.
//! Поддерживаются простые маски `*` и `?`: `game.exe`, `game*.exe`, `*.exe`.

use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

/// Имя exe, которым пользуются автозагрузка и старые версии.
pub const LANG_SWITCHER_EXE: &str = "LangSwitcher.exe";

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

/// Полный путь exe для PID. `OpenProcess` может не сработать для
/// elevated-процесса. Вызывается только из UI-потока, не из LL-хука.
pub fn exe_path_for_pid(pid: u32) -> Option<String> {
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

    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// Basename exe для PID.
pub fn exe_name_for_pid(pid: u32) -> Option<String> {
    exe_path_for_pid(pid).map(|path| basename(&path).to_string())
}

/// Найденный процесс для диагностики старого экземпляра.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub exe_name: String,
    pub path: Option<String>,
}

/// Оставляет только другие процессы с тем же именем exe (без учёта регистра).
pub fn select_instances(
    entries: &[ProcessEntry],
    exe_name: &str,
    own_pid: u32,
) -> Vec<ProcessEntry> {
    entries
        .iter()
        .filter(|entry| entry.pid != own_pid && entry.exe_name.eq_ignore_ascii_case(exe_name))
        .cloned()
        .collect()
}

/// Ищет другие процессы `exe_name` через Toolhelp-снимок. Возвращает
/// реальные PID и полные пути; свой PID исключается.
pub fn find_instances(
    exe_name: &str,
    own_pid: u32,
) -> Result<Vec<ProcessEntry>, windows::core::Error> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?;

    let mut candidates = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            let name_len = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
            candidates.push(ProcessEntry {
                pid: entry.th32ProcessID,
                exe_name: name,
                path: None,
            });

            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snapshot);
    }

    let mut selected = select_instances(&candidates, exe_name, own_pid);
    for entry in &mut selected {
        entry.path = exe_path_for_pid(entry.pid);
    }
    Ok(selected)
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
    fn selects_old_instance_by_name_and_excludes_own_pid() {
        let entries = vec![
            ProcessEntry {
                pid: 10,
                exe_name: "LangSwitcher.exe".to_string(),
                path: Some(r"C:\old\LangSwitcher.exe".to_string()),
            },
            ProcessEntry {
                pid: 99,
                exe_name: "langswitcher.EXE".to_string(),
                path: Some(r"C:\self\LangSwitcher.exe".to_string()),
            },
            ProcessEntry {
                pid: 12,
                exe_name: "LANGSWITCHER.EXE".to_string(),
                path: None,
            },
            ProcessEntry {
                pid: 13,
                exe_name: "other.exe".to_string(),
                path: None,
            },
        ];

        let selected = select_instances(&entries, LANG_SWITCHER_EXE, 99);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].pid, 10);
        assert_eq!(selected[1].pid, 12);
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
