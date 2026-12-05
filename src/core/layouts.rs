//! Набор установленных раскладок и правило выбора следующей (порт `layout_logic.h`).

use crate::core::lang::{Hkl, Lang, lang_of};

/// Раскладки EN/RU/UK, установленные в системе. Хранится первая найденная.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayoutSet {
    pub en: Option<Hkl>,
    pub ru: Option<Hkl>,
    pub uk: Option<Hkl>,
}

impl LayoutSet {
    /// Собирает набор из списка `HKL`, сохраняя первый найденный язык каждого типа.
    pub fn from_list(list: impl IntoIterator<Item = Hkl>) -> Self {
        let mut set = Self::default();

        for hkl in list {
            if hkl.is_none() {
                continue;
            }
            match lang_of(hkl) {
                Lang::En if set.en.is_none() => set.en = Some(hkl),
                Lang::Ru if set.ru.is_none() => set.ru = Some(hkl),
                Lang::Uk if set.uk.is_none() => set.uk = Some(hkl),
                _ => {}
            }
        }

        set
    }
}

/// Правило C++-версии: shift → UK; UK/неизвестный → RU; RU → EN; EN → RU.
///
/// Отсутствующие раскладки не выбираются: возвращается `current`.
pub fn next_layout_for(set: &LayoutSet, current: Hkl, shift: bool) -> Hkl {
    if shift {
        return set.uk.unwrap_or(current);
    }

    match lang_of(current) {
        Lang::Uk | Lang::Other => set.ru.or(set.en).unwrap_or(current),
        Lang::Ru => set.en.unwrap_or(current),
        Lang::En => set.ru.unwrap_or(current),
    }
}

/// Читает все системные раскладки (до 64 штук) в порядке системы.
#[cfg(windows)]
pub fn collect_all_layouts() -> Vec<Hkl> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, HKL};

    let mut raw = [HKL(std::ptr::null_mut()); 64];
    let count = unsafe { GetKeyboardLayoutList(Some(&mut raw)) };
    if count <= 0 {
        return Vec::new();
    }

    raw[..count as usize]
        .iter()
        .map(|hkl| Hkl::from_win32(*hkl))
        .filter(|hkl| !hkl.is_none())
        .collect()
}

/// Читает системный список раскладок и собирает [`LayoutSet`].
#[cfg(windows)]
pub fn collect_layouts() -> LayoutSet {
    LayoutSet::from_list(collect_all_layouts())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: Hkl = Hkl::new(0x0409);
    const RU: Hkl = Hkl::new(0x0419);
    const UK: Hkl = Hkl::new(0x0422);
    const DE: Hkl = Hkl::new(0x0407);

    fn full_set() -> LayoutSet {
        LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: Some(UK),
        }
    }

    #[test]
    fn collects_first_layout_of_each_language() {
        let set = LayoutSet::from_list([DE, EN, RU, UK, EN, RU, UK]);
        assert_eq!(
            set,
            LayoutSet {
                en: Some(EN),
                ru: Some(RU),
                uk: Some(UK)
            }
        );
    }

    #[test]
    fn skips_null_and_other_layouts() {
        let set = LayoutSet::from_list([Hkl::NONE, DE]);
        assert_eq!(set, LayoutSet::default());
    }

    #[test]
    fn ru_goes_to_en() {
        assert_eq!(next_layout_for(&full_set(), RU, false), EN);
    }

    #[test]
    fn en_goes_to_ru() {
        assert_eq!(next_layout_for(&full_set(), EN, false), RU);
    }

    #[test]
    fn uk_goes_to_ru() {
        assert_eq!(next_layout_for(&full_set(), UK, false), RU);
    }

    #[test]
    fn other_goes_to_ru() {
        assert_eq!(next_layout_for(&full_set(), DE, false), RU);
        assert_eq!(next_layout_for(&full_set(), Hkl::NONE, false), RU);
    }

    #[test]
    fn shift_goes_to_uk() {
        assert_eq!(next_layout_for(&full_set(), RU, true), UK);
        assert_eq!(next_layout_for(&full_set(), EN, true), UK);
        assert_eq!(next_layout_for(&full_set(), UK, true), UK);
    }

    #[test]
    fn missing_uk_keeps_current_on_shift() {
        let set = LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: None,
        };
        assert_eq!(next_layout_for(&set, RU, true), RU);
        assert_eq!(next_layout_for(&set, EN, true), EN);
    }

    #[test]
    fn missing_ru_falls_back_to_en() {
        let set = LayoutSet {
            en: Some(EN),
            ru: None,
            uk: Some(UK),
        };
        assert_eq!(next_layout_for(&set, UK, false), EN);
        assert_eq!(next_layout_for(&set, DE, false), EN);
        assert_eq!(next_layout_for(&set, EN, false), EN);
    }

    #[test]
    fn no_layouts_keeps_current() {
        let set = LayoutSet::default();
        assert_eq!(next_layout_for(&set, RU, false), RU);
        assert_eq!(next_layout_for(&set, EN, false), EN);
        assert_eq!(next_layout_for(&set, Hkl::NONE, false), Hkl::NONE);
        assert_eq!(next_layout_for(&set, UK, true), UK);
    }

    #[cfg(windows)]
    #[test]
    fn system_layout_list_contains_no_nulls() {
        let set = collect_layouts();
        for hkl in [set.en, set.ru, set.uk].into_iter().flatten() {
            assert!(!hkl.is_none());
        }
    }
}
