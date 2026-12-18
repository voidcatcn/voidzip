//! Embedded translations and language metadata for VoidZip.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The ten highest-use world languages supported by the desktop UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "hi")]
    Hi,
    #[serde(rename = "es")]
    Es,
    #[serde(rename = "ar")]
    Ar,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "bn")]
    Bn,
    #[serde(rename = "pt-BR")]
    PtBr,
    #[serde(rename = "ru")]
    Ru,
    #[serde(rename = "ur")]
    Ur,
}

impl Language {
    pub const ALL: [Self; 10] = [
        Self::ZhCn,
        Self::En,
        Self::Hi,
        Self::Es,
        Self::Ar,
        Self::Fr,
        Self::Bn,
        Self::PtBr,
        Self::Ru,
        Self::Ur,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
            Self::Hi => "hi",
            Self::Es => "es",
            Self::Ar => "ar",
            Self::Fr => "fr",
            Self::Bn => "bn",
            Self::PtBr => "pt-BR",
            Self::Ru => "ru",
            Self::Ur => "ur",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::En => "English",
            Self::Hi => "हिन्दी",
            Self::Es => "Español",
            Self::Ar => "العربية",
            Self::Fr => "Français",
            Self::Bn => "বাংলা",
            Self::PtBr => "Português (Brasil)",
            Self::Ru => "Русский",
            Self::Ur => "اردو",
        }
    }

    pub const fn english_name(self) -> &'static str {
        match self {
            Self::ZhCn => "Chinese (Simplified)",
            Self::En => "English",
            Self::Hi => "Hindi",
            Self::Es => "Spanish",
            Self::Ar => "Arabic",
            Self::Fr => "French",
            Self::Bn => "Bengali",
            Self::PtBr => "Portuguese (Brazil)",
            Self::Ru => "Russian",
            Self::Ur => "Urdu",
        }
    }

    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Ar | Self::Ur)
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        let normalized = tag.trim().to_ascii_lowercase().replace('_', "-");
        let primary = normalized.split('-').next().unwrap_or_default();
        match primary {
            "zh" => Some(Self::ZhCn),
            "en" => Some(Self::En),
            "hi" => Some(Self::Hi),
            "es" => Some(Self::Es),
            "ar" => Some(Self::Ar),
            "fr" => Some(Self::Fr),
            "bn" => Some(Self::Bn),
            "pt" => Some(Self::PtBr),
            "ru" => Some(Self::Ru),
            "ur" => Some(Self::Ur),
            _ => None,
        }
    }

    /// Resolve the initial language from an explicit override or the OS locale.
    pub fn detect_system() -> Self {
        if let Some(language) = std::env::var("VOIDZIP_LANG")
            .ok()
            .as_deref()
            .and_then(Self::from_tag)
        {
            return language;
        }
        if let Some(tag) = os_locale_tag()
            && let Some(language) = Self::from_tag(&tag)
        {
            return language;
        }
        Self::En
    }
}

#[cfg(target_os = "windows")]
fn os_locale_tag() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey("Control Panel\\International").ok()?;
    key.get_value::<String, _>("LocaleName").ok()
}

#[cfg(not(target_os = "windows"))]
fn os_locale_tag() -> Option<String> {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

type Catalog = HashMap<String, String>;

macro_rules! catalog_cell {
    ($name:ident) => {
        static $name: OnceLock<Catalog> = OnceLock::new();
    };
}

catalog_cell!(CATALOG_EN);
catalog_cell!(CATALOG_HI);
catalog_cell!(CATALOG_ES);
catalog_cell!(CATALOG_AR);
catalog_cell!(CATALOG_FR);
catalog_cell!(CATALOG_BN);
catalog_cell!(CATALOG_PT_BR);
catalog_cell!(CATALOG_RU);
catalog_cell!(CATALOG_UR);

fn parse_catalog(raw: &str, language: Language) -> Catalog {
    serde_json::from_str(raw)
        .unwrap_or_else(|error| panic!("invalid {:?} translation catalog: {error}", language))
}

fn catalog(language: Language) -> Option<&'static Catalog> {
    let cell = match language {
        Language::ZhCn => return None,
        Language::En => &CATALOG_EN,
        Language::Hi => &CATALOG_HI,
        Language::Es => &CATALOG_ES,
        Language::Ar => &CATALOG_AR,
        Language::Fr => &CATALOG_FR,
        Language::Bn => &CATALOG_BN,
        Language::PtBr => &CATALOG_PT_BR,
        Language::Ru => &CATALOG_RU,
        Language::Ur => &CATALOG_UR,
    };
    Some(cell.get_or_init(|| match language {
        Language::En => parse_catalog(include_str!("../locales/en.json"), language),
        Language::Hi => parse_catalog(include_str!("../locales/hi.json"), language),
        Language::Es => parse_catalog(include_str!("../locales/es.json"), language),
        Language::Ar => parse_catalog(include_str!("../locales/ar.json"), language),
        Language::Fr => parse_catalog(include_str!("../locales/fr.json"), language),
        Language::Bn => parse_catalog(include_str!("../locales/bn.json"), language),
        Language::PtBr => parse_catalog(include_str!("../locales/pt-BR.json"), language),
        Language::Ru => parse_catalog(include_str!("../locales/ru.json"), language),
        Language::Ur => parse_catalog(include_str!("../locales/ur.json"), language),
        Language::ZhCn => unreachable!("zh-CN uses source message ids directly"),
    }))
}

/// Return the translation for a source message id. Missing translations fall
/// back through English and finally the Chinese source text.
pub fn t(language: Language, key: &'static str) -> &'static str {
    if language == Language::ZhCn {
        return key;
    }
    if let Some(value) = catalog(language).and_then(|catalog| catalog.get(key)) {
        return value.as_str();
    }
    if language != Language::En
        && let Some(value) = catalog(Language::En).and_then(|catalog| catalog.get(key))
    {
        return value.as_str();
    }
    key
}

/// Format a translated message by replacing `{name}` placeholders.
pub fn format(language: Language, key: &'static str, args: &[(&str, String)]) -> String {
    let mut text = t(language, key).to_owned();
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

thread_local! {
    static ACTIVE_LANGUAGE: Cell<Language> = const { Cell::new(Language::ZhCn) };
}

pub fn set_active(language: Language) {
    ACTIVE_LANGUAGE.with(|active| active.set(language));
}

pub fn active() -> Language {
    ACTIVE_LANGUAGE.with(Cell::get)
}

#[macro_export]
macro_rules! tr {
    ($key:literal) => {
        $crate::i18n::t($crate::i18n::active(), $key)
    };
}

#[macro_export]
macro_rules! trf {
    ($key:literal $(, $name:ident = $value:expr)* $(,)?) => {{
        let mut __text = $crate::i18n::t($crate::i18n::active(), $key).to_owned();
        $(
            __text = __text.replace(
                concat!("{", stringify!($name), "}"),
                &($value).to_string(),
            );
        )*
        __text
    }};
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn placeholders(text: &str) -> HashSet<&str> {
        let mut result = HashSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            let Some(end) = rest.find('}') else {
                break;
            };
            result.insert(&rest[..end]);
            rest = &rest[end + 1..];
        }
        result
    }

    #[test]
    fn language_tags_and_rtl_flags_are_stable() {
        for language in Language::ALL {
            assert_eq!(Language::from_tag(language.code()), Some(language));
        }
        assert_eq!(Language::from_tag("zh-TW"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("pt_PT"), Some(Language::PtBr));
        assert_eq!(Language::from_tag("de-DE"), None);
        assert!(Language::Ar.is_rtl());
        assert!(Language::Ur.is_rtl());
        assert!(!Language::En.is_rtl());
    }

    #[test]
    fn every_catalog_has_identical_keys_and_placeholders() {
        let english = catalog(Language::En).expect("English catalog");
        assert!(!english.is_empty());
        for language in Language::ALL {
            if language == Language::ZhCn {
                continue;
            }
            let entries = catalog(language).expect("translation catalog");
            assert_eq!(
                entries.len(),
                english.len(),
                "{language:?} has a different number of messages"
            );
            for (key, source) in english {
                let translated = entries
                    .get(key)
                    .unwrap_or_else(|| panic!("{language:?} is missing translation for {key}"));
                assert!(!translated.trim().is_empty(), "empty translation for {key}");
                assert_eq!(
                    placeholders(key),
                    placeholders(translated),
                    "{language:?} placeholder mismatch for {key}"
                );
                assert!(
                    placeholders(source) == placeholders(translated),
                    "{language:?} translation drifted from English placeholders for {key}"
                );
            }
        }
    }
}
