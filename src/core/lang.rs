//! Языковые примитивы: обёртка над `HKL` и определение языка раскладки.

use std::fmt;
use std::hash::Hash;

/// Обёртка над Win32 `HKL`, чтобы чистая логика не зависела от сырых указателей.
///
/// Внутри хранится значение handle как `isize`; в Win32 преобразуется обратно
/// через [`Hkl::to_win32`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Hkl(isize);

impl Hkl {
    /// Нулевой/неизвестный handle.
    pub const NONE: Self = Self(0);

    /// Создаёт обёртку из сырого значения.
    pub const fn new(raw: isize) -> Self {
        Self(raw)
    }

    /// Сырое значение handle.
    pub const fn raw(self) -> isize {
        self.0
    }

    /// `true`, если handle нулевой.
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Language id из младшего слова handle (`LOWORD(hkl)`).
    pub const fn lang_id(self) -> u16 {
        self.0 as u16
    }

    /// Primary language id из младшего слова handle (`LOWORD(hkl) & 0x3FF`).
    pub const fn primary_lang_id(self) -> u16 {
        self.lang_id() & 0x03ff
    }

    /// Преобразует Win32 `HKL` в чистую обёртку.
    #[cfg(windows)]
    pub fn from_win32(hkl: windows::Win32::UI::Input::KeyboardAndMouse::HKL) -> Self {
        Self(hkl.0 as isize)
    }

    /// Преобразует чистую обёртку в Win32 `HKL`.
    #[cfg(windows)]
    pub fn to_win32(self) -> windows::Win32::UI::Input::KeyboardAndMouse::HKL {
        windows::Win32::UI::Input::KeyboardAndMouse::HKL(self.0 as *mut core::ffi::c_void)
    }
}

impl fmt::Debug for Hkl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hkl(0x{:X})", self.0)
    }
}

impl From<isize> for Hkl {
    fn from(raw: isize) -> Self {
        Self::new(raw)
    }
}

/// Язык раскладки. `Other` — всё, что не EN/RU/UK (включая нулевой handle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Lang {
    En,
    Ru,
    Uk,
    #[default]
    Other,
}

impl Lang {
    /// Короткая метка для логов и индикатора: `EN`, `RU`, `UA`, `OTHER`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::En => "EN",
            Self::Ru => "RU",
            Self::Uk => "UA",
            Self::Other => "OTHER",
        }
    }
}

/// `LANG_ENGLISH`.
pub const LANG_ENGLISH: u16 = 0x09;
/// `LANG_RUSSIAN`.
pub const LANG_RUSSIAN: u16 = 0x19;
/// `LANG_UKRAINIAN`.
pub const LANG_UKRAINIAN: u16 = 0x22;

/// Определяет язык по `HKL` так же, как `LangOf` в C++-версии.
pub fn lang_of(hkl: Hkl) -> Lang {
    match hkl.primary_lang_id() {
        LANG_ENGLISH => Lang::En,
        LANG_RUSSIAN => Lang::Ru,
        LANG_UKRAINIAN => Lang::Uk,
        _ => Lang::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hkl_with_lang(lang_id: u16) -> Hkl {
        // Старшие биты handle для проверки, что читается именно LOWORD.
        Hkl::new(0x1234_0000 | lang_id as isize)
    }

    #[test]
    fn recognizes_english_layout() {
        assert_eq!(lang_of(hkl_with_lang(0x0409)), Lang::En);
    }

    #[test]
    fn recognizes_russian_layout() {
        assert_eq!(lang_of(hkl_with_lang(0x0419)), Lang::Ru);
    }

    #[test]
    fn recognizes_ukrainian_layout() {
        assert_eq!(lang_of(hkl_with_lang(0x0422)), Lang::Uk);
    }

    #[test]
    fn german_layout_is_other() {
        assert_eq!(lang_of(hkl_with_lang(0x0407)), Lang::Other);
    }

    #[test]
    fn null_layout_is_other() {
        assert_eq!(lang_of(Hkl::NONE), Lang::Other);
    }

    #[test]
    fn primary_lang_id_reads_low_word() {
        assert_eq!(hkl_with_lang(0x0409).primary_lang_id(), 0x09);
        assert_eq!(hkl_with_lang(0x0419).primary_lang_id(), 0x19);
        assert_eq!(hkl_with_lang(0x0422).primary_lang_id(), 0x22);
        assert_eq!(Hkl::new(-1).primary_lang_id(), 0x03FF);
    }

    #[test]
    fn labels_are_stable() {
        assert_eq!(Lang::En.label(), "EN");
        assert_eq!(Lang::Ru.label(), "RU");
        assert_eq!(Lang::Uk.label(), "UA");
        assert_eq!(Lang::Other.label(), "OTHER");
    }

    #[test]
    fn debug_prints_hex_handle() {
        assert_eq!(format!("{:?}", Hkl::new(0x0419)), "Hkl(0x419)");
    }
}
