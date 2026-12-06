//! Снимок и восстановление буфера обмена без потери форматов.

use std::ffi::c_void;
use std::slice;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Graphics::Gdi::{
    CopyEnhMetaFileW, DeleteEnhMetaFile, DeleteObject, HENHMETAFILE, HGDIOBJ,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_ENHMETAFILE, CF_HDROP, CF_METAFILEPICT, CF_PALETTE, CF_TEXT,
    CF_UNICODETEXT,
};
use windows::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_BITMAP, IMAGE_FLAGS};
use windows::core::{PCWSTR, w};

const FMT_TEXT: u32 = CF_TEXT.0 as u32;
const FMT_BITMAP: u32 = CF_BITMAP.0 as u32;
const FMT_DIB: u32 = CF_DIB.0 as u32;
const FMT_UNICODETEXT: u32 = CF_UNICODETEXT.0 as u32;
const FMT_ENHMETAFILE: u32 = CF_ENHMETAFILE.0 as u32;
const FMT_HDROP: u32 = CF_HDROP.0 as u32;
const FMT_DIBV5: u32 = CF_DIBV5.0 as u32;
const FMT_PALETTE: u32 = CF_PALETTE.0 as u32;
const FMT_METAFILEPICT: u32 = CF_METAFILEPICT.0 as u32;

pub const FORMAT_DIB: u32 = FMT_DIB;
pub const FORMAT_UNICODETEXT: u32 = FMT_UNICODETEXT;

/// Результат записи текста: важно, изменили ли sequence мы сами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetTextOutcome {
    Success,
    Failed { sequence_changed_by_us: bool },
}

/// Как снимать формат буфера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Text,
    Bitmap,
    Metafile,
    Global,
    Ignored,
}

const IGNORED_FORMAT_NAMES: &[&str] = &[
    "EnterpriseDataProtectionId",
    "ExcludeClipboardContentFromMonitorProcessing",
    "CanIncludeInClipboardHistory",
    "CanUploadClipboardContentToCloud",
    "Clipboard Viewer Ignore",
    "DataObjectAttributes",
    "DataObjectAttributesRequiringElevation",
    "Ole Private Data",
];

/// Системные маркерные форматы Windows, которые не несут переносимых данных.
pub fn is_ignored_format_name(name: &str) -> bool {
    IGNORED_FORMAT_NAMES
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

/// Словарь известных форматов; custom считается HGLOBAL и проверяется по GlobalSize.
pub fn snapshot_kind(format: u32) -> SnapshotKind {
    match format {
        FMT_TEXT | FMT_UNICODETEXT => SnapshotKind::Text,
        FMT_BITMAP => SnapshotKind::Bitmap,
        FMT_ENHMETAFILE => SnapshotKind::Metafile,
        FMT_DIB | FMT_DIBV5 | FMT_HDROP => SnapshotKind::Global,
        FMT_PALETTE | FMT_METAFILEPICT => SnapshotKind::Ignored,
        _ => SnapshotKind::Global,
    }
}

pub fn format_name(format: u32) -> String {
    match format {
        FMT_TEXT => return "CF_TEXT".to_string(),
        FMT_BITMAP => return "CF_BITMAP".to_string(),
        FMT_DIB => return "CF_DIB".to_string(),
        FMT_UNICODETEXT => return "CF_UNICODETEXT".to_string(),
        FMT_ENHMETAFILE => return "CF_ENHMETAFILE".to_string(),
        FMT_HDROP => return "CF_HDROP".to_string(),
        FMT_DIBV5 => return "CF_DIBV5".to_string(),
        FMT_PALETTE => return "CF_PALETTE".to_string(),
        _ => {}
    }

    let mut buffer = [0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(format, &mut buffer) };
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        format!("#{format}")
    }
}

#[derive(Clone, Copy)]
enum SnapshotData {
    Global(isize),
    Bitmap(isize),
    Metafile(isize),
}

struct SnapshotEntry {
    format: u32,
    kind: SnapshotKind,
    data: SnapshotData,
    owned: bool,
}

impl SnapshotEntry {
    fn handle(&self) -> HANDLE {
        match self.data {
            SnapshotData::Global(raw) | SnapshotData::Bitmap(raw) | SnapshotData::Metafile(raw) => {
                HANDLE(raw as *mut c_void)
            }
        }
    }
}

impl Drop for SnapshotEntry {
    fn drop(&mut self) {
        if !self.owned {
            return;
        }
        match self.data {
            SnapshotData::Global(raw) => unsafe {
                let _ = GlobalFree(Some(HGLOBAL(raw as *mut c_void)));
            },
            SnapshotData::Bitmap(raw) => unsafe {
                let _ = DeleteObject(HGDIOBJ(raw as *mut c_void));
            },
            SnapshotData::Metafile(raw) => unsafe {
                let _ = DeleteEnhMetaFile(Some(HENHMETAFILE(raw as *mut c_void)));
            },
        }
    }
}

/// Снимок текущего буфера. `None` — снимать нечего/не удалось, буфер трогать нельзя.
pub struct ClipboardSnapshot {
    entries: Vec<SnapshotEntry>,
    degraded: bool,
}

impl ClipboardSnapshot {
    pub fn is_degraded(&self) -> bool {
        self.degraded
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

pub fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn has_format(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

pub fn text() -> Option<String> {
    if !open_clipboard() {
        log::warn!("clipboard: open failed");
        return None;
    }
    let result = read_unicode().or_else(read_ansi);
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// Снимок всех доступных форматов. При неполном снимке остаётся text-only.
pub fn snapshot() -> Option<ClipboardSnapshot> {
    if !open_clipboard() {
        log::warn!("clipboard: open failed for snapshot");
        return None;
    }

    let mut entries = Vec::new();
    let mut incomplete = false;
    let mut text_captured = false;
    let mut format = 0u32;

    loop {
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }

        let kind = snapshot_kind(format);
        if kind == SnapshotKind::Ignored {
            continue;
        }
        if format >= 0xC000 && is_ignored_format_name(&format_name(format)) {
            continue;
        }

        let handle = match unsafe { GetClipboardData(format) } {
            Ok(handle) if !handle.is_invalid() => handle,
            Ok(_) => {
                if format >= 0xC000 {
                    log::debug!("clipboard: {} has null data (marker)", format_name(format));
                } else {
                    log::warn!("clipboard: {} has null data", format_name(format));
                    incomplete = true;
                }
                continue;
            }
            Err(error) => {
                if format >= 0xC000 && error.code().0 == 0 {
                    log::debug!(
                        "clipboard: {} has empty marker data: {error}",
                        format_name(format)
                    );
                } else {
                    log::warn!("clipboard: {} read failed: {error}", format_name(format));
                    incomplete = true;
                }
                continue;
            }
        };

        let data = match kind {
            SnapshotKind::Text | SnapshotKind::Global => global_bytes(handle)
                .and_then(|bytes| global_from_bytes(&bytes))
                .map(|handle| SnapshotData::Global(handle.0 as isize)),
            SnapshotKind::Bitmap => copy_bitmap(handle),
            SnapshotKind::Metafile => copy_metafile(handle),
            SnapshotKind::Ignored => None,
        };

        match data {
            Some(data) => {
                if kind == SnapshotKind::Text {
                    text_captured = true;
                }
                entries.push(SnapshotEntry {
                    format,
                    kind,
                    data,
                    owned: true,
                });
            }
            None => {
                log::warn!("clipboard: {} snapshot failed", format_name(format));
                incomplete = true;
            }
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }

    if incomplete {
        if !text_captured {
            log::warn!("clipboard: incomplete snapshot without text; abort");
            return None;
        }
        entries.retain(|entry| entry.kind == SnapshotKind::Text);
        log::warn!(
            "clipboard: snapshot degraded to text-only ({} entries)",
            entries.len()
        );
        return Some(ClipboardSnapshot {
            entries,
            degraded: true,
        });
    }

    Some(ClipboardSnapshot {
        entries,
        degraded: false,
    })
}

/// Восстанавливает снимок. Возвращает `false`, если какой-то формат не записался.
pub fn restore(mut snapshot: ClipboardSnapshot) -> bool {
    if !open_clipboard() {
        log::warn!("clipboard: open failed for restore");
        return false;
    }
    if let Err(error) = unsafe { EmptyClipboard() } {
        log::warn!("clipboard: EmptyClipboard failed: {error}");
        unsafe {
            let _ = CloseClipboard();
        }
        return false;
    }

    snapshot.entries.sort_by_key(|entry| {
        if entry.kind == SnapshotKind::Text {
            0
        } else {
            1
        }
    });

    let mut ok = true;
    for entry in &mut snapshot.entries {
        match unsafe { SetClipboardData(entry.format, Some(entry.handle())) } {
            Ok(_) => entry.owned = false,
            Err(error) => {
                log::warn!(
                    "clipboard: restore {} failed: {error}",
                    format_name(entry.format)
                );
                ok = false;
            }
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

pub fn clear() -> bool {
    if !open_clipboard() {
        return false;
    }
    let ok = unsafe { EmptyClipboard() }.is_ok();
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

pub fn set_text(text: &str) -> SetTextOutcome {
    if !open_clipboard() {
        return SetTextOutcome::Failed {
            sequence_changed_by_us: false,
        };
    }
    if unsafe { EmptyClipboard() }.is_err() {
        unsafe {
            let _ = CloseClipboard();
        }
        return SetTextOutcome::Failed {
            sequence_changed_by_us: false,
        };
    }

    let mut data = text.encode_utf16().collect::<Vec<u16>>();
    data.push(0);
    let bytes = unsafe {
        slice::from_raw_parts(
            data.as_ptr().cast::<u8>(),
            data.len() * std::mem::size_of::<u16>(),
        )
    };
    let ok = set_global_data(FMT_UNICODETEXT, bytes);
    if ok {
        mark_transient_clipboard();
    }
    unsafe {
        let _ = CloseClipboard();
    }
    if ok {
        SetTextOutcome::Success
    } else {
        SetTextOutcome::Failed {
            sequence_changed_by_us: true,
        }
    }
}

/// Заполняет буфер текстом и CF_DIB. Используется `--correcttest`.
pub fn replace_with_text_and_dib(text: &str, dib: &[u8]) -> bool {
    if !open_clipboard() {
        return false;
    }
    if unsafe { EmptyClipboard() }.is_err() {
        unsafe {
            let _ = CloseClipboard();
        }
        return false;
    }

    let mut wide = text.encode_utf16().collect::<Vec<u16>>();
    wide.push(0);
    let wide_bytes = unsafe {
        slice::from_raw_parts(
            wide.as_ptr().cast::<u8>(),
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let text_ok = set_global_data(FMT_UNICODETEXT, wide_bytes);
    let dib_ok = set_global_data(FMT_DIB, dib);
    unsafe {
        let _ = CloseClipboard();
    }
    text_ok && dib_ok
}

fn transient_format_ids() -> &'static [u32] {
    static IDS: OnceLock<Vec<u32>> = OnceLock::new();
    IDS.get_or_init(|| {
        [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("CanIncludeInClipboardHistory"),
            w!("CanUploadClipboardContentToCloud"),
        ]
        .into_iter()
        .filter_map(|name| {
            let id = unsafe { RegisterClipboardFormatW(name) };
            (id != 0).then_some(id)
        })
        .collect()
    })
}

fn mark_transient_clipboard() {
    let zero = 0u32.to_le_bytes();
    for &id in transient_format_ids() {
        let _ = set_global_data(id, &zero);
    }
}

fn open_clipboard() -> bool {
    for attempt in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        if attempt + 1 < 5 {
            thread::sleep(Duration::from_millis(10));
        }
    }
    false
}

fn set_global_data(format: u32, bytes: &[u8]) -> bool {
    let Some(handle) = global_from_bytes(bytes) else {
        return false;
    };
    match unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) } {
        Ok(_) => true,
        Err(error) => {
            log::warn!("clipboard: set {} failed: {error}", format_name(format));
            unsafe {
                let _ = GlobalFree(Some(handle));
            }
            false
        }
    }
}

fn global_bytes(handle: HANDLE) -> Option<Vec<u8>> {
    let global = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(global) };
    if size == 0 {
        return None;
    }
    let pointer = unsafe { GlobalLock(global) };
    if pointer.is_null() {
        return None;
    }
    let bytes = unsafe { slice::from_raw_parts(pointer.cast::<u8>(), size).to_vec() };
    unsafe {
        let _ = GlobalUnlock(global);
    }
    Some(bytes)
}

fn global_from_bytes(bytes: &[u8]) -> Option<HGLOBAL> {
    if bytes.is_empty() {
        return None;
    }
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.ok()?;
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        unsafe {
            let _ = GlobalFree(Some(handle));
        }
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(handle);
    }
    Some(handle)
}

fn copy_bitmap(handle: HANDLE) -> Option<SnapshotData> {
    let copied = unsafe { CopyImage(handle, IMAGE_BITMAP, 0, 0, IMAGE_FLAGS(0)) }.ok()?;
    if copied.is_invalid() {
        return None;
    }
    Some(SnapshotData::Bitmap(copied.0 as isize))
}

fn copy_metafile(handle: HANDLE) -> Option<SnapshotData> {
    let copied = unsafe { CopyEnhMetaFileW(HENHMETAFILE(handle.0), PCWSTR::null()) };
    if copied.0.is_null() {
        return None;
    }
    Some(SnapshotData::Metafile(copied.0 as isize))
}

fn read_unicode() -> Option<String> {
    let handle = unsafe { GetClipboardData(FMT_UNICODETEXT) }.ok()?;
    let bytes = global_bytes(handle)?;
    let mut wide = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let value = u16::from_le_bytes([pair[0], pair[1]]);
        if value == 0 {
            break;
        }
        wide.push(value);
    }
    Some(String::from_utf16_lossy(&wide))
}

fn read_ansi() -> Option<String> {
    let handle = unsafe { GetClipboardData(FMT_TEXT) }.ok()?;
    let bytes = global_bytes(handle)?;
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    if end == 0 {
        return None;
    }
    let source = &bytes[..end];
    let len =
        unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), source, None) };
    if len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            source,
            Some(&mut wide),
        )
    };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_format_dictionary_maps_known_formats() {
        assert_eq!(snapshot_kind(FMT_UNICODETEXT), SnapshotKind::Text);
        assert_eq!(snapshot_kind(FMT_TEXT), SnapshotKind::Text);
        assert_eq!(snapshot_kind(FMT_BITMAP), SnapshotKind::Bitmap);
        assert_eq!(snapshot_kind(FMT_ENHMETAFILE), SnapshotKind::Metafile);
        assert_eq!(snapshot_kind(FMT_DIB), SnapshotKind::Global);
        assert_eq!(snapshot_kind(FMT_HDROP), SnapshotKind::Global);
        assert_eq!(snapshot_kind(0xC000), SnapshotKind::Global);
        assert_eq!(snapshot_kind(FMT_PALETTE), SnapshotKind::Ignored);
        assert_eq!(snapshot_kind(FMT_METAFILEPICT), SnapshotKind::Ignored);
    }

    #[test]
    fn standard_format_names_are_stable() {
        assert_eq!(format_name(FMT_UNICODETEXT), "CF_UNICODETEXT");
        assert_eq!(format_name(FMT_BITMAP), "CF_BITMAP");
        assert_eq!(format_name(FMT_DIB), "CF_DIB");
    }

    #[test]
    fn ignored_format_names_are_matched_case_insensitively() {
        assert!(is_ignored_format_name("EnterpriseDataProtectionId"));
        assert!(is_ignored_format_name("enterprisedataprotectionid"));
        assert!(is_ignored_format_name(
            "EXCLUDECLIPBOARDCONTENTFROMMONITORPROCESSING"
        ));
        assert!(is_ignored_format_name("CanIncludeInClipboardHistory"));
        assert!(is_ignored_format_name("canuploadclipboardcontenttocloud"));
        assert!(is_ignored_format_name("Clipboard Viewer Ignore"));
        assert!(is_ignored_format_name("DataObjectAttributes"));
        assert!(is_ignored_format_name(
            "dataobjectattributesrequiringelevation"
        ));
        assert!(is_ignored_format_name("Ole Private Data"));

        assert!(!is_ignored_format_name("HTML Format"));
        assert!(!is_ignored_format_name("PNG"));
        assert!(!is_ignored_format_name("Rich Text Format"));
        assert!(!is_ignored_format_name(""));
    }

    #[test]
    fn transient_markers_register_and_are_ignored_in_snapshots() {
        let ids = transient_format_ids();
        assert_eq!(ids.len(), 3);
        for &id in ids {
            assert!(id >= 0xC000);
            assert!(is_ignored_format_name(&format_name(id)));
        }
        assert_eq!(0u32.to_le_bytes(), [0, 0, 0, 0]);
    }
}
