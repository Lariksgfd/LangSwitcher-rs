//! Анализ текста: латиница/кириллица, направление конвертации и выбор RU/UK.

use crate::core::lang::{Hkl, Lang, lang_of};
use crate::core::layouts::LayoutSet;

/// Количество латинских и кириллических букв в тексте.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScriptCounts {
    pub latin: usize,
    pub cyrillic: usize,
}

/// Направление автозамены: в кириллицу или в латиницу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetScript {
    Latin,
    Cyrillic,
}

/// Предпочитаемая кириллическая раскладка, если по тексту нельзя выбрать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CyrillicDefault {
    #[default]
    Ru,
    Uk,
}

/// Латинская буква (только ASCII, как в C++-версии).
fn is_latin_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic()
}

/// Кириллическая буква, включая украинские `і/ї/є/ґ` и `ё`.
fn is_cyrillic_letter(ch: char) -> bool {
    matches!(
        ch,
        'А'..='я' | 'Ё' | 'ё' | 'І' | 'і' | 'Ї' | 'ї' | 'Є' | 'є' | 'Ґ' | 'ґ'
    )
}

/// Считает буквы обоих алфавитов.
pub fn count_scripts(text: &str) -> ScriptCounts {
    let mut counts = ScriptCounts::default();
    for ch in text.chars() {
        if is_latin_letter(ch) {
            counts.latin += 1;
        } else if is_cyrillic_letter(ch) {
            counts.cyrillic += 1;
        }
    }
    counts
}

/// Направление конвертации: при равенстве (и при нуле букв) — в кириллицу,
/// как `toRu = enCount >= cyrCount` в C++-версии.
pub fn target_script(text: &str) -> TargetScript {
    let counts = count_scripts(text);
    if counts.latin >= counts.cyrillic {
        TargetScript::Cyrillic
    } else {
        TargetScript::Latin
    }
}

/// `true`, если в тексте есть украинские буквы `і/ї/є/ґ` (любой регистр).
fn contains_ukrainian_specific(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, 'І' | 'і' | 'Ї' | 'ї' | 'Є' | 'є' | 'Ґ' | 'ґ'))
}

/// Выбирает кириллическую раскладку: украинский текст или текущая UK → UK,
/// иначе — предпочтение из конфига, с откатом на установленную альтернативу.
pub fn choose_cyrillic_layout(
    layouts: &LayoutSet,
    current: Hkl,
    text: &str,
    default: CyrillicDefault,
) -> Option<Hkl> {
    let prefer_uk = contains_ukrainian_specific(text) || lang_of(current) == Lang::Uk;
    if prefer_uk {
        return layouts.uk.or(layouts.ru);
    }

    match default {
        CyrillicDefault::Ru => layouts.ru.or(layouts.uk),
        CyrillicDefault::Uk => layouts.uk.or(layouts.ru),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: Hkl = Hkl::new(0x0409);
    const RU: Hkl = Hkl::new(0x0419);
    const UK: Hkl = Hkl::new(0x0422);

    fn full_set() -> LayoutSet {
        LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: Some(UK),
        }
    }

    #[test]
    fn counts_latin_and_cyrillic_letters() {
        let counts = count_scripts("ghbdtn привет");
        assert_eq!(
            counts,
            ScriptCounts {
                latin: 6,
                cyrillic: 6
            }
        );
    }

    #[test]
    fn counts_ukrainian_specific_letters() {
        let counts = count_scripts("їієґЇІЄҐ");
        assert_eq!(counts.cyrillic, 8);
        assert_eq!(counts.latin, 0);
    }

    #[test]
    fn ignores_digits_and_punctuation() {
        assert_eq!(
            count_scripts("123 !@# ..."),
            ScriptCounts {
                latin: 0,
                cyrillic: 0
            }
        );
    }

    #[test]
    fn more_latin_means_cyrillic_target() {
        assert_eq!(target_script("ghbdtn"), TargetScript::Cyrillic);
        assert_eq!(target_script("ghbdtn ghbdtn"), TargetScript::Cyrillic);
    }

    #[test]
    fn more_cyrillic_means_latin_target() {
        assert_eq!(target_script("привет"), TargetScript::Latin);
        assert_eq!(target_script("привет привет"), TargetScript::Latin);
    }

    #[test]
    fn equal_counts_prefer_cyrillic() {
        assert_eq!(target_script("ghbdtn привет"), TargetScript::Cyrillic);
        assert_eq!(target_script(""), TargetScript::Cyrillic);
        assert_eq!(target_script("123"), TargetScript::Cyrillic);
    }

    #[test]
    fn detects_ukrainian_specific_letters() {
        assert!(contains_ukrainian_specific("привіт"));
        assert!(contains_ukrainian_specific("Ґанок"));
        assert!(contains_ukrainian_specific("Їжак"));
        assert!(!contains_ukrainian_specific("привет"));
        assert!(!contains_ukrainian_specific("ghbdtn"));
    }

    #[test]
    fn chooses_ru_for_plain_cyrillic_by_default() {
        assert_eq!(
            choose_cyrillic_layout(&full_set(), EN, "ghbdtn", CyrillicDefault::Ru),
            Some(RU)
        );
    }

    #[test]
    fn chooses_uk_for_ukrainian_specific_text() {
        assert_eq!(
            choose_cyrillic_layout(&full_set(), EN, "ghbdtn їжа", CyrillicDefault::Ru),
            Some(UK)
        );
    }

    #[test]
    fn current_ukrainian_layout_wins() {
        assert_eq!(
            choose_cyrillic_layout(&full_set(), UK, "ghbdtn", CyrillicDefault::Ru),
            Some(UK)
        );
    }

    #[test]
    fn honors_ukrainian_default_when_available() {
        assert_eq!(
            choose_cyrillic_layout(&full_set(), EN, "ghbdtn", CyrillicDefault::Uk),
            Some(UK)
        );
    }

    #[test]
    fn falls_back_when_preferred_layout_missing() {
        let only_ru = LayoutSet {
            en: Some(EN),
            ru: Some(RU),
            uk: None,
        };
        assert_eq!(
            choose_cyrillic_layout(&only_ru, EN, "їжа", CyrillicDefault::Ru),
            Some(RU)
        );

        let only_uk = LayoutSet {
            en: Some(EN),
            ru: None,
            uk: Some(UK),
        };
        assert_eq!(
            choose_cyrillic_layout(&only_uk, EN, "ghbdtn", CyrillicDefault::Ru),
            Some(UK)
        );
    }

    #[test]
    fn no_cyrillic_layouts_means_none() {
        let only_en = LayoutSet {
            en: Some(EN),
            ru: None,
            uk: None,
        };
        assert_eq!(
            choose_cyrillic_layout(&only_en, EN, "ghbdtn", CyrillicDefault::Ru),
            None
        );
    }
}
