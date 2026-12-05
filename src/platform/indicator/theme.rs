//! Тема, акцент и подписи языков для индикатора.

use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS};
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME2};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::{PCWSTR, w};

use crate::config::{LanguageCode, ThemeMode};
use crate::core::lang::{Hkl, Lang, lang_of};

const DEFAULT_ACCENT: COLORREF = COLORREF(0x00D4_7800); // RGB(0, 120, 212)

/// Цвета индикатора в формате GDI `COLORREF` (0x00BBGGRR).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub light: bool,
    pub bg: COLORREF,
    pub frame: COLORREF,
    pub text: COLORREF,
    pub accent: COLORREF,
}

impl Theme {
    /// Читает тему и акцент из реестра; `accent_override` (`#RRGGBB`) важнее.
    pub fn load(mode: ThemeMode, accent_override: &str) -> Self {
        let light = match mode {
            ThemeMode::Auto => {
                read_dword(
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    w!("AppsUseLightTheme"),
                )
                .unwrap_or(1)
                    != 0
            }
            ThemeMode::Light => true,
            ThemeMode::Dark => false,
        };

        let accent = parse_hex_color(accent_override)
            .or_else(|| {
                read_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"))
                    .filter(|&value| value != 0)
                    .map(accent_from_abgr)
            })
            .unwrap_or(DEFAULT_ACCENT);

        Self::from_parts(light, accent)
    }

    /// Собирает палитру без обращения к системе (для тестов и фолбэка).
    pub fn from_parts(light: bool, accent: COLORREF) -> Self {
        if light {
            Self {
                light,
                bg: COLORREF(0x00F2_F2F2),
                frame: COLORREF(0x00C8_C8C8),
                text: COLORREF(0x001E_1E1E),
                accent,
            }
        } else {
            Self {
                light,
                bg: COLORREF(0x0020_2020),
                frame: COLORREF(0x0046_4646),
                text: COLORREF(0x00E6_E6E6),
                accent,
            }
        }
    }

    /// Акцент в формате GDI+ ARGB.
    pub fn accent_argb(self) -> u32 {
        let value = self.accent.0;
        let r = value & 0xFF;
        let g = (value >> 8) & 0xFF;
        let b = (value >> 16) & 0xFF;
        0xFF00_0000 | (r << 16) | (g << 8) | b
    }
}

/// Разбирает `#RRGGBB`.
pub fn parse_hex_color(text: &str) -> Option<COLORREF> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let r = (value >> 16) & 0xFF;
    let g = (value >> 8) & 0xFF;
    let b = value & 0xFF;
    Some(COLORREF(r | (g << 8) | (b << 16)))
}

/// `AccentColor` хранится как 0xAABBGGRR; возвращает `COLORREF`.
pub fn accent_from_abgr(value: u32) -> COLORREF {
    let r = value & 0xFF;
    let g = (value >> 8) & 0xFF;
    let b = (value >> 16) & 0xFF;
    COLORREF(r | (g << 8) | (b << 16))
}

/// Подпись языка на индикаторе: EN/RU, UA (или UK по конфигу), иначе ISO.
pub fn language_code(hkl: Hkl, mode: LanguageCode) -> String {
    match lang_of(hkl) {
        Lang::En => "EN".to_string(),
        Lang::Ru => "RU".to_string(),
        Lang::Uk => match mode {
            LanguageCode::Ua => "UA".to_string(),
            LanguageCode::Uk => "UK".to_string(),
        },
        Lang::Other => locale_code(hkl).unwrap_or_else(|| "??".to_string()),
    }
}

fn locale_code(hkl: Hkl) -> Option<String> {
    let mut buffer = [0u16; 16];
    let len = unsafe {
        GetLocaleInfoW(
            u32::from(hkl.lang_id()),
            LOCALE_SISO639LANGNAME2,
            Some(&mut buffer),
        )
    };
    if len <= 1 {
        return None;
    }

    let code: String = buffer[..(len as usize - 1)]
        .iter()
        .map(|&wide| char::from_u32(u32::from(wide)).unwrap_or('?'))
        .collect();
    let upper = code.trim().to_ascii_uppercase();
    (!upper.is_empty()).then_some(upper)
}

fn read_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_color() {
        assert_eq!(parse_hex_color("#00A0FF"), Some(COLORREF(0x00FF_A000)));
        assert_eq!(parse_hex_color("#FFFFFF"), Some(COLORREF(0x00FF_FFFF)));
        assert_eq!(parse_hex_color("00A0FF"), None);
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("#GGGGGG"), None);
    }

    #[test]
    fn converts_abgr_accent_to_colorref() {
        assert_eq!(accent_from_abgr(0xFFD4_7800), COLORREF(0x00D4_7800));
        assert_eq!(accent_from_abgr(0xFF00_0000), COLORREF(0x0000_0000));
        assert_eq!(accent_from_abgr(0xFFFF_FFFF), COLORREF(0x00FF_FFFF));
    }

    #[test]
    fn accent_argb_is_opaque() {
        let theme = Theme::from_parts(false, COLORREF(0x00D4_7800));
        assert_eq!(theme.accent_argb(), 0xFF00_78D4);
    }

    #[test]
    fn light_and_dark_palettes_are_distinct() {
        let light = Theme::from_parts(true, DEFAULT_ACCENT);
        let dark = Theme::from_parts(false, DEFAULT_ACCENT);
        assert!(light.light);
        assert!(!dark.light);
        assert_ne!(light.bg, dark.bg);
        assert_ne!(light.text, dark.text);
    }

    #[test]
    fn language_codes_follow_config() {
        let en = Hkl::new(0x0409_0409);
        let ru = Hkl::new(0x0419_0419);
        let uk = Hkl::new(0x0422_0422);
        assert_eq!(language_code(en, LanguageCode::Ua), "EN");
        assert_eq!(language_code(ru, LanguageCode::Ua), "RU");
        assert_eq!(language_code(uk, LanguageCode::Ua), "UA");
        assert_eq!(language_code(uk, LanguageCode::Uk), "UK");
    }

    #[test]
    fn other_locale_uses_three_letter_iso_code() {
        let de = Hkl::new(0x0407_0407);
        assert_eq!(language_code(de, LanguageCode::Ua), "DEU");
    }
}
