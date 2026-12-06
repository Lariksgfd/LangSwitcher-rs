//! Динамические карты раскладок `VK+Shift → char` и конвертация текста.
//!
//! Карта строится через `ToUnicodeEx` для реального `HKL`, поэтому верхний
//! регистр и символы конвертируются теми же клавишами, что и в системе
//! (в отличие от параллельных строк в C++-версии). Dead keys (`ToUnicodeEx`
//! вернул `-1`) пропускаются, а для базовых символов есть статический fallback.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::core::lang::{Hkl, Lang, lang_of};

const VK_SPACE: u8 = 0x20;
const VK_OEM_1: u8 = 0xBA; // ; :
const VK_OEM_PLUS: u8 = 0xBB; // = +
const VK_OEM_COMMA: u8 = 0xBC; // , <
const VK_OEM_MINUS: u8 = 0xBD; // - _
const VK_OEM_PERIOD: u8 = 0xBE; // . >
const VK_OEM_2: u8 = 0xBF; // / ?
const VK_OEM_3: u8 = 0xC0; // ` ~
const VK_OEM_4: u8 = 0xDB; // [ {
const VK_OEM_5: u8 = 0xDC; // \ |
const VK_OEM_6: u8 = 0xDD; // ] }
const VK_OEM_7: u8 = 0xDE; // ' "

const ROW_Q: [u8; 12] = [
    0x51, 0x57, 0x45, 0x52, 0x54, 0x59, 0x55, 0x49, 0x4F, 0x50, VK_OEM_4, VK_OEM_6,
];
const ROW_A: [u8; 11] = [
    0x41, 0x53, 0x44, 0x46, 0x47, 0x48, 0x4A, 0x4B, 0x4C, VK_OEM_1, VK_OEM_7,
];
const ROW_Z: [u8; 10] = [
    0x5A,
    0x58,
    0x43,
    0x56,
    0x42,
    0x4E,
    0x4D,
    VK_OEM_COMMA,
    VK_OEM_PERIOD,
    VK_OEM_2,
];

/// Карта одной раскладки в обе стороны.
#[derive(Debug, Clone, Default)]
pub struct LayoutMap {
    forward: HashMap<(u8, bool), char>,
    reverse: HashMap<char, (u8, bool)>,
    lang: Lang,
}

impl LayoutMap {
    fn new(lang: Lang) -> Self {
        Self {
            forward: HashMap::new(),
            reverse: HashMap::new(),
            lang,
        }
    }

    /// Добавляет запись; при повторе клавиши символ перезаписывается.
    fn insert(&mut self, vk: u8, shift: bool, ch: char) {
        self.forward.insert((vk, shift), ch);
        self.reverse.entry(ch).or_insert((vk, shift));
    }

    /// Добавляет запись, только если клавиша и символ ещё не заняты динамической картой.
    fn insert_if_absent(&mut self, vk: u8, shift: bool, ch: char) {
        if self.forward.contains_key(&(vk, shift)) || self.reverse.contains_key(&ch) {
            return;
        }
        self.forward.insert((vk, shift), ch);
        self.reverse.insert(ch, (vk, shift));
    }

    /// Язык раскладки, для которой построена карта.
    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// Количество известных пар `VK+Shift`.
    pub fn len(&self) -> usize {
        self.forward.len()
    }

    /// Перебирает записи `(VK, Shift, char)`.
    pub fn entries(&self) -> impl Iterator<Item = (u8, bool, char)> + '_ {
        self.forward
            .iter()
            .map(|(&(vk, shift), &ch)| (vk, shift, ch))
    }
}

/// Конвертирует текст по одной и той же клавише `VK+Shift` из `source` в `target`.
///
/// Символы, которых нет в исходной карте, остаются без изменений (цифры,
/// неизвестная пунктуация, эмодзи). Каждый символ обрабатывается отдельно,
/// поэтому смешанный текст не ломается.
pub fn convert_text(text: &str, source: &LayoutMap, target: &LayoutMap) -> String {
    let mut result = String::with_capacity(text.len());

    for ch in text.chars() {
        match source.reverse.get(&ch) {
            Some(key) => match target.forward.get(key) {
                Some(&mapped) => result.push(mapped),
                None => result.push(ch),
            },
            None => result.push(ch),
        }
    }

    result
}

/// Строит карту раскладки через `ToUnicodeEx`; при ошибках добавляет fallback.
#[cfg(windows)]
pub fn build_layout_map(hkl: Hkl) -> LayoutMap {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VK_TO_VSC, MapVirtualKeyW, ToUnicodeEx,
    };

    let lang = lang_of(hkl);
    let mut map = LayoutMap::new(lang);
    let win_hkl = hkl.to_win32();
    let mut key_state = [0u8; 256];

    for vk in 0x20u32..=0xDF {
        // Numpad (0x60..=0x6F) и Win-клавиши не участвуют в конвертации.
        // Numpad-операторы `* + - . /` дают те же символы, что основной ряд,
        // но идут раньше по VK и перебивали бы reverse-карту (`.` → `,`
        // вместо `ю`). Поэтому исключаем весь numpad-диапазон.
        if (0x60..=0x6F).contains(&vk) || vk == 0x5B || vk == 0x5C {
            continue;
        }

        for shift in [false, true] {
            key_state.fill(0);
            if shift {
                key_state[0x10] = 0x80; // VK_SHIFT
            }

            let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
            let mut buffer = [0u16; 8];
            let count = unsafe { ToUnicodeEx(vk, scan, &key_state, &mut buffer, 0, Some(win_hkl)) };
            if count == -1 {
                // Dead key: символ не добавляем и сбрасываем состояние, чтобы
                // он не склеился со следующей клавишей карты.
                flush_dead_key(win_hkl);
                continue;
            }
            if count <= 0 {
                continue;
            }

            for &wide in &buffer[..count as usize] {
                if let Some(ch) = char::from_u32(u32::from(wide))
                    && !ch.is_control()
                {
                    map.insert(vk as u8, shift, ch);
                }
            }
        }
    }

    for (vk, shift, ch) in fallback_entries(lang) {
        map.insert_if_absent(vk, shift, ch);
    }

    map
}

/// Сбрасывает «залипшую» dead key, вдавив пробел в той же раскладке.
#[cfg(windows)]
fn flush_dead_key(win_hkl: windows::Win32::UI::Input::KeyboardAndMouse::HKL) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VK_TO_VSC, MapVirtualKeyW, ToUnicodeEx,
    };

    let state = [0u8; 256];
    let mut buffer = [0u16; 8];
    let scan = unsafe { MapVirtualKeyW(u32::from(VK_SPACE), MAPVK_VK_TO_VSC) };
    unsafe {
        ToUnicodeEx(
            u32::from(VK_SPACE),
            scan,
            &state,
            &mut buffer,
            0,
            Some(win_hkl),
        );
    }
}

static LAYOUT_MAP_CACHE: OnceLock<Mutex<HashMap<isize, LayoutMap>>> = OnceLock::new();

fn layout_map_cache() -> &'static Mutex<HashMap<isize, LayoutMap>> {
    LAYOUT_MAP_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Строит карту в отдельном потоке: состояние dead keys не влияет на UI-поток.
#[cfg(windows)]
pub fn build_layout_map_isolated(hkl: Hkl) -> LayoutMap {
    let lang = lang_of(hkl);
    std::thread::spawn(move || build_layout_map(hkl))
        .join()
        .unwrap_or_else(|_| LayoutMap::new(lang))
}

/// Возвращает карту раскладки из кэша или строит её изолированно при промахе.
#[cfg(windows)]
pub fn build_layout_map_cached(hkl: Hkl) -> LayoutMap {
    let key = hkl.raw();
    if let Some(cached) = layout_map_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return cached;
    }

    let map = build_layout_map_isolated(hkl);
    let mut cache = layout_map_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.entry(key).or_insert(map).clone()
}

/// Очищает кэш карт раскладок.
pub fn clear_layout_map_cache() {
    layout_map_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// Строки диагностики карт EN/RU/UA и контрольных конвертаций
/// (без пользовательского текста).
#[cfg(windows)]
pub fn dump_maps_lines() -> Vec<String> {
    use crate::core::layouts::collect_layouts;
    use crate::core::script;

    let layouts = collect_layouts();
    let en_map = layouts.en.map(build_layout_map_isolated);
    let ru_map = layouts.ru.map(build_layout_map_isolated);
    let uk_map = layouts.uk.map(build_layout_map_isolated);

    let mut lines = Vec::new();
    let maps = [
        ("EN", en_map.as_ref()),
        ("RU", ru_map.as_ref()),
        ("UA", uk_map.as_ref()),
    ];
    for (name, map) in maps {
        let Some(map) = map else {
            lines.push(format!("dump maps: {name} не установлена"));
            continue;
        };

        let text: String = map.entries().map(|(_, _, ch)| ch).collect();
        let counts = script::count_scripts(&text);
        lines.push(format!(
            "dump maps: {} ({}) entries={} latin={} cyrillic={} target={:?}",
            name,
            map.lang().label(),
            map.len(),
            counts.latin,
            counts.cyrillic,
            script::target_script(&text)
        ));

        let mut entries: Vec<_> = map.entries().collect();
        entries.sort_unstable_by_key(|(vk, shift, _)| (*vk, *shift));
        for (vk, shift, ch) in entries {
            lines.push(format!(
                "dump {name} vk=0x{vk:02X} shift={} char=U+{:04X} '{ch}'",
                u8::from(shift),
                u32::from(ch)
            ));
        }
    }

    if let (Some(en), Some(ru)) = (&en_map, &ru_map) {
        lines.push(format!(
            "check EN->RU: 'ghbdtn' -> '{}', 'GHBDTN' -> '{}', '~@#&' -> '{}'",
            convert_text("ghbdtn", en, ru),
            convert_text("GHBDTN", en, ru),
            convert_text("~@#&", en, ru)
        ));
    }
    if let (Some(en), Some(uk)) = (&en_map, &uk_map) {
        lines.push(format!(
            "check EN->UA: \"]s'\" -> '{}'",
            convert_text("]s'", en, uk)
        ));
    }
    lines
}

/// Пишет строки [`dump_maps_lines`] в лог на уровне Info.
#[cfg(windows)]
pub fn dump_maps_to_log() {
    for line in dump_maps_lines() {
        log::info!("{line}");
    }
}

/// Fallback-записи базовых символов для EN/RU/UK.
fn fallback_entries(lang: Lang) -> Vec<(u8, bool, char)> {
    let mut entries = Vec::new();
    entries.push((VK_SPACE, false, ' '));

    if lang == Lang::Other {
        return entries;
    }

    let digit_vks = [0x31u8, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x30];
    let digits = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'];
    let shifted = if lang == Lang::En {
        "!@#$%^&*()"
    } else {
        "!\"№;%:?*()"
    };
    for ((vk, digit), shifted_char) in digit_vks.iter().zip(digits).zip(shifted.chars()) {
        entries.push((*vk, false, digit));
        entries.push((*vk, true, shifted_char));
    }

    entries.push((VK_OEM_MINUS, false, '-'));
    entries.push((VK_OEM_MINUS, true, '_'));
    entries.push((VK_OEM_PLUS, false, '='));
    entries.push((VK_OEM_PLUS, true, '+'));

    match lang {
        Lang::En => {
            entries.push((VK_OEM_3, false, '`'));
            entries.push((VK_OEM_3, true, '~'));
            entries.push((VK_OEM_5, false, '\\'));
            entries.push((VK_OEM_5, true, '|'));
            entries.push((VK_OEM_1, false, ';'));
            entries.push((VK_OEM_1, true, ':'));
            entries.push((VK_OEM_7, false, '\''));
            entries.push((VK_OEM_7, true, '"'));
            entries.push((VK_OEM_COMMA, false, ','));
            entries.push((VK_OEM_COMMA, true, '<'));
            entries.push((VK_OEM_PERIOD, false, '.'));
            entries.push((VK_OEM_PERIOD, true, '>'));
            entries.push((VK_OEM_2, false, '/'));
            entries.push((VK_OEM_2, true, '?'));
            add_rows(&mut entries, &ROW_Q, "qwertyuiop[]", "QWERTYUIOP{}");
            add_rows(&mut entries, &ROW_A, "asdfghjkl;'", "ASDFGHJKL:\"");
            add_rows(&mut entries, &ROW_Z, "zxcvbnm,./", "ZXCVBNM<>?");
        }
        Lang::Ru => {
            entries.push((VK_OEM_3, false, 'ё'));
            entries.push((VK_OEM_3, true, 'Ё'));
            entries.push((VK_OEM_5, false, '\\'));
            entries.push((VK_OEM_5, true, '/'));
            entries.push((VK_OEM_1, false, 'ж'));
            entries.push((VK_OEM_1, true, 'Ж'));
            entries.push((VK_OEM_7, false, 'э'));
            entries.push((VK_OEM_7, true, 'Э'));
            entries.push((VK_OEM_COMMA, false, 'б'));
            entries.push((VK_OEM_COMMA, true, 'Б'));
            entries.push((VK_OEM_PERIOD, false, 'ю'));
            entries.push((VK_OEM_PERIOD, true, 'Ю'));
            entries.push((VK_OEM_2, false, '.'));
            entries.push((VK_OEM_2, true, ','));
            add_rows(&mut entries, &ROW_Q, "йцукенгшщзхъ", "ЙЦУКЕНГШЩЗХЪ");
            add_rows(&mut entries, &ROW_A, "фывапролджэ", "ФЫВАПРОЛДЖЭ");
            add_rows(&mut entries, &ROW_Z, "ячсмитьбю.", "ЯЧСМИТЬБЮ,");
        }
        Lang::Uk => {
            // В украинской раскладке апостроф — на клавише слева от «1».
            entries.push((VK_OEM_3, false, '\''));
            entries.push((VK_OEM_3, true, '~'));
            entries.push((VK_OEM_5, false, '\\'));
            entries.push((VK_OEM_5, true, '/'));
            entries.push((VK_OEM_1, false, 'ж'));
            entries.push((VK_OEM_1, true, 'Ж'));
            entries.push((VK_OEM_7, false, 'є'));
            entries.push((VK_OEM_7, true, 'Є'));
            entries.push((VK_OEM_COMMA, false, 'б'));
            entries.push((VK_OEM_COMMA, true, 'Б'));
            entries.push((VK_OEM_PERIOD, false, 'ю'));
            entries.push((VK_OEM_PERIOD, true, 'Ю'));
            entries.push((VK_OEM_2, false, '.'));
            entries.push((VK_OEM_2, true, ','));
            add_rows(&mut entries, &ROW_Q, "йцукенгшщзхї", "ЙЦУКЕНГШЩЗХЇ");
            add_rows(&mut entries, &ROW_A, "фівапролджє", "ФІВАПРОЛДЖЄ");
            add_rows(&mut entries, &ROW_Z, "ячсмитьбю.", "ЯЧСМИТЬБЮ,");
        }
        Lang::Other => {}
    }

    entries
}

/// Добавляет пары `(VK, shift=false/true, lower/upper)` для трёх рядов клавиш.
fn add_rows(entries: &mut Vec<(u8, bool, char)>, vks: &[u8], lower: &str, upper: &str) {
    debug_assert_eq!(vks.len(), lower.chars().count());
    debug_assert_eq!(vks.len(), upper.chars().count());

    for ((vk, lo), up) in vks.iter().zip(lower.chars()).zip(upper.chars()) {
        entries.push((*vk, false, lo));
        entries.push((*vk, true, up));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_from_fallback(lang: Lang) -> LayoutMap {
        let mut map = LayoutMap::new(lang);
        for (vk, shift, ch) in fallback_entries(lang) {
            map.insert(vk, shift, ch);
        }
        map
    }

    #[cfg(windows)]
    #[test]
    fn dump_maps_produces_info_lines() {
        let lines = dump_maps_lines();
        assert!(!lines.is_empty());
        assert!(
            lines.iter().any(|line| line.starts_with("dump maps:")),
            "дамп должен содержать заголовки карт"
        );
        assert!(lines.iter().any(|line| line.starts_with("check EN->RU:")));
    }

    #[test]
    fn uppercase_latin_becomes_uppercase_cyrillic() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("GHBDTN", &en, &ru), "ПРИВЕТ");
    }

    #[test]
    fn lowercase_latin_becomes_lowercase_cyrillic() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("ghbdtn", &en, &ru), "привет");
    }

    #[test]
    fn shifted_symbols_convert_by_same_key() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("~@#&", &en, &ru), "Ё\"№?");
    }

    #[test]
    fn punctuation_converts_by_main_row_not_numpad() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        let uk = map_from_fallback(Lang::Uk);

        assert_eq!(convert_text(".", &en, &ru), "ю");
        assert_eq!(convert_text("/", &en, &ru), ".");
        assert_eq!(convert_text(",", &ru, &en), "?");
        assert_eq!(convert_text("/", &ru, &en), "|");

        assert_eq!(convert_text(".", &en, &uk), "ю");
        assert_eq!(convert_text("/", &en, &uk), ".");
        assert_eq!(convert_text(",", &uk, &en), "?");
        assert_eq!(convert_text("/", &uk, &en), "|");
    }

    #[test]
    fn russian_converts_back_to_latin() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("привет", &ru, &en), "ghbdtn");
        assert_eq!(convert_text("ПРИВЕТ", &ru, &en), "GHBDTN");
        assert_eq!(convert_text("Ё\"№?", &ru, &en), "~@#&");
    }

    #[test]
    fn ukrainian_specific_symbols_convert_by_same_key() {
        let en = map_from_fallback(Lang::En);
        let uk = map_from_fallback(Lang::Uk);
        assert_eq!(convert_text("]", &en, &uk), "ї");
        assert_eq!(convert_text("s", &en, &uk), "і");
        assert_eq!(convert_text("'", &en, &uk), "є");
        assert_eq!(convert_text("їіє", &uk, &en), "]s'");
    }

    #[test]
    fn digits_stay_unchanged() {
        let en = map_from_fallback(Lang::En);
        for target in [Lang::Ru, Lang::Uk] {
            let target = map_from_fallback(target);
            assert_eq!(convert_text("1234567890", &en, &target), "1234567890");
        }
    }

    #[test]
    fn unknown_characters_stay_unchanged() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("€😀—", &en, &ru), "€😀—");
        assert_eq!(convert_text("€😀", &ru, &en), "€😀");
    }

    #[test]
    fn empty_string_stays_empty() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("", &en, &ru), "");
    }

    #[test]
    fn mixed_text_converts_per_character() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("GHBDTN 123!", &en, &ru), "ПРИВЕТ 123!");
        assert_eq!(convert_text("ghbdtn 123", &en, &ru), "привет 123");
    }

    #[test]
    fn conversion_keeps_cyrillic_when_going_to_cyrillic() {
        let en = map_from_fallback(Lang::En);
        let ru = map_from_fallback(Lang::Ru);
        assert_eq!(convert_text("ghbdtn ПРИВЕТ", &en, &ru), "привет ПРИВЕТ");
    }

    #[test]
    fn fallback_maps_skip_numpad() {
        for lang in [Lang::En, Lang::Ru, Lang::Uk] {
            let map = map_from_fallback(lang);
            assert!(
                map.entries().all(|(vk, _, _)| !(0x60..=0x6F).contains(&vk)),
                "numpad VK leaked into {lang:?} map"
            );
        }
    }

    #[test]
    fn fallback_maps_cover_language_specific_letters() {
        assert_eq!(
            map_from_fallback(Lang::Ru)
                .entries()
                .find(|&(vk, shift, _)| vk == VK_OEM_7 && !shift),
            Some((VK_OEM_7, false, 'э'))
        );
        assert_eq!(
            map_from_fallback(Lang::Uk)
                .entries()
                .find(|&(vk, shift, _)| vk == VK_OEM_6 && !shift),
            Some((VK_OEM_6, false, 'ї'))
        );
        assert_eq!(
            map_from_fallback(Lang::Uk)
                .entries()
                .find(|&(vk, shift, _)| vk == 0x53 && !shift),
            Some((0x53, false, 'і'))
        );
    }

    #[cfg(windows)]
    #[test]
    fn real_maps_skip_numpad_range() {
        let layouts = crate::core::layouts::collect_layouts();
        let maps = [
            layouts.en.map(build_layout_map_isolated),
            layouts.ru.map(build_layout_map_isolated),
            layouts.uk.map(build_layout_map_isolated),
        ];
        for map in maps.into_iter().flatten() {
            assert!(
                map.entries().all(|(vk, _, _)| !(0x60..=0x6F).contains(&vk)),
                "numpad VK leaked into real {} map",
                map.lang().label()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn real_layouts_match_reference_cases() {
        let layouts = crate::core::layouts::collect_layouts();
        let (Some(en_hkl), Some(ru_hkl)) = (layouts.en, layouts.ru) else {
            eprintln!("skip: EN/RU layout not installed");
            return;
        };

        let en = build_layout_map_isolated(en_hkl);
        let ru = build_layout_map_isolated(ru_hkl);

        assert_eq!(convert_text("ghbdtn", &en, &ru), "привет");
        assert_eq!(convert_text("GHBDTN", &en, &ru), "ПРИВЕТ");
        assert_eq!(convert_text("~@#&", &en, &ru), "Ё\"№?");
        assert_eq!(convert_text(".", &en, &ru), "ю");
        assert_eq!(convert_text("/", &en, &ru), ".");
        assert_eq!(convert_text("привет", &ru, &en), "ghbdtn");
        assert_eq!(convert_text("ПРИВЕТ", &ru, &en), "GHBDTN");
        assert_eq!(convert_text("Ё\"№?", &ru, &en), "~@#&");
        assert_eq!(convert_text(",", &ru, &en), "?");
        assert_eq!(convert_text("/", &ru, &en), "|");
        assert_eq!(convert_text("1234567890", &en, &ru), "1234567890");
    }

    #[cfg(windows)]
    #[test]
    fn real_ukrainian_layout_matches_reference_cases() {
        let layouts = crate::core::layouts::collect_layouts();
        let (Some(en_hkl), Some(uk_hkl)) = (layouts.en, layouts.uk) else {
            eprintln!("skip: EN/UA layout not installed");
            return;
        };

        let en = build_layout_map_isolated(en_hkl);
        let uk = build_layout_map_isolated(uk_hkl);

        assert_eq!(convert_text("]", &en, &uk), "ї");
        assert_eq!(convert_text("s", &en, &uk), "і");
        assert_eq!(convert_text("'", &en, &uk), "є");
        assert_eq!(convert_text(".", &en, &uk), "ю");
        assert_eq!(convert_text("/", &en, &uk), ".");
        assert_eq!(convert_text("їіє", &uk, &en), "]s'");
        assert_eq!(convert_text(",", &uk, &en), "?");
        assert_eq!(convert_text("/", &uk, &en), "|");
    }

    #[cfg(windows)]
    #[test]
    fn cached_layout_map_hits_cache_and_clears() {
        let layouts = crate::core::layouts::collect_layouts();
        let Some(hkl) = layouts.en.or(layouts.ru).or(layouts.uk) else {
            eprintln!("skip: no EN/RU/UA layout installed");
            return;
        };

        clear_layout_map_cache();
        assert!(
            !layout_map_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&hkl.raw())
        );

        let first = build_layout_map_cached(hkl);
        assert!(
            layout_map_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&hkl.raw())
        );

        let second = build_layout_map_cached(hkl);
        assert_eq!(first.lang(), second.lang());
        assert_eq!(first.len(), second.len());

        clear_layout_map_cache();
        assert!(
            layout_map_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
    }
}
