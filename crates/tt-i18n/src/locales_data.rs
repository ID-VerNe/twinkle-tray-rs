//! Static metadata and embedded JSON payloads for all 38 bundled Twinkle Tray locales.

/// Metadata for a single bundled localization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageInfo {
    /// Original file ID (e.g. `"en"`, `"zh_Hans"`, `"zh-Hant"`, `"pt-BR"`).
    pub code: &'static str,
    /// Native language name from the locale file's `"LANGUAGE"` key.
    pub name: &'static str,
    /// Whether this language is written right-to-left.
    pub is_rtl: bool,
}

/// Static table of all 38 bundled locales.
pub const LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo {
        code: "ar",
        name: "العربية",
        is_rtl: true,
    },
    LanguageInfo {
        code: "az",
        name: "Azərbaycan dili",
        is_rtl: false,
    },
    LanguageInfo {
        code: "bn",
        name: "বাংলা",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ckb",
        name: "کوردی (ناوەندی)",
        is_rtl: true,
    },
    LanguageInfo {
        code: "cs",
        name: "Čeština",
        is_rtl: false,
    },
    LanguageInfo {
        code: "de",
        name: "Deutsch",
        is_rtl: false,
    },
    LanguageInfo {
        code: "el",
        name: "Ελληνικά",
        is_rtl: false,
    },
    LanguageInfo {
        code: "en-GB",
        name: "English (UK)",
        is_rtl: false,
    },
    LanguageInfo {
        code: "en",
        name: "English",
        is_rtl: false,
    },
    LanguageInfo {
        code: "es",
        name: "Español",
        is_rtl: false,
    },
    LanguageInfo {
        code: "fa",
        name: "پارسی",
        is_rtl: true,
    },
    LanguageInfo {
        code: "fi",
        name: "Suomi",
        is_rtl: false,
    },
    LanguageInfo {
        code: "fr",
        name: "Français",
        is_rtl: false,
    },
    LanguageInfo {
        code: "he",
        name: "עברית",
        is_rtl: true,
    },
    LanguageInfo {
        code: "hi",
        name: "हिंदी",
        is_rtl: false,
    },
    LanguageInfo {
        code: "hr",
        name: "Hrvatski",
        is_rtl: false,
    },
    LanguageInfo {
        code: "hu",
        name: "magyar",
        is_rtl: false,
    },
    LanguageInfo {
        code: "id",
        name: "Indonesia",
        is_rtl: false,
    },
    LanguageInfo {
        code: "it",
        name: "Italiano",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ja",
        name: "日本語",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ko",
        name: "한국어",
        is_rtl: false,
    },
    LanguageInfo {
        code: "lt",
        name: "Lietuvių",
        is_rtl: false,
    },
    LanguageInfo {
        code: "nb",
        name: "Norwegian Bokmål",
        is_rtl: false,
    },
    LanguageInfo {
        code: "nl",
        name: "Nederlands",
        is_rtl: false,
    },
    LanguageInfo {
        code: "pl",
        name: "Polski",
        is_rtl: false,
    },
    LanguageInfo {
        code: "pt-BR",
        name: "Português (Brasil)",
        is_rtl: false,
    },
    LanguageInfo {
        code: "pt",
        name: "Português",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ro",
        name: "Română",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ru",
        name: "Russian",
        is_rtl: false,
    },
    LanguageInfo {
        code: "sk",
        name: "Slovenčina",
        is_rtl: false,
    },
    LanguageInfo {
        code: "sv",
        name: "Svenska",
        is_rtl: false,
    },
    LanguageInfo {
        code: "ta",
        name: "தமிழ்",
        is_rtl: false,
    },
    LanguageInfo {
        code: "th",
        name: "ภาษาไทย",
        is_rtl: false,
    },
    LanguageInfo {
        code: "tr",
        name: "Türkçe",
        is_rtl: false,
    },
    LanguageInfo {
        code: "uk",
        name: "Українська",
        is_rtl: false,
    },
    LanguageInfo {
        code: "vi",
        name: "Tiếng Việt",
        is_rtl: false,
    },
    LanguageInfo {
        code: "zh_Hans",
        name: "简体中文",
        is_rtl: false,
    },
    LanguageInfo {
        code: "zh-Hant",
        name: "繁體中文",
        is_rtl: false,
    },
];

/// Return the embedded raw JSON text for a bundled locale code.
pub fn locale_json(code: &str) -> Option<&'static str> {
    match code {
        "ar" => Some(include_str!("../locales/ar.json")),
        "az" => Some(include_str!("../locales/az.json")),
        "bn" => Some(include_str!("../locales/bn.json")),
        "ckb" => Some(include_str!("../locales/ckb.json")),
        "cs" => Some(include_str!("../locales/cs.json")),
        "de" => Some(include_str!("../locales/de.json")),
        "el" => Some(include_str!("../locales/el.json")),
        "en-GB" => Some(include_str!("../locales/en-GB.json")),
        "en" => Some(include_str!("../locales/en.json")),
        "es" => Some(include_str!("../locales/es.json")),
        "fa" => Some(include_str!("../locales/fa.json")),
        "fi" => Some(include_str!("../locales/fi.json")),
        "fr" => Some(include_str!("../locales/fr.json")),
        "he" => Some(include_str!("../locales/he.json")),
        "hi" => Some(include_str!("../locales/hi.json")),
        "hr" => Some(include_str!("../locales/hr.json")),
        "hu" => Some(include_str!("../locales/hu.json")),
        "id" => Some(include_str!("../locales/id.json")),
        "it" => Some(include_str!("../locales/it.json")),
        "ja" => Some(include_str!("../locales/ja.json")),
        "ko" => Some(include_str!("../locales/ko.json")),
        "lt" => Some(include_str!("../locales/lt.json")),
        "nb" => Some(include_str!("../locales/nb.json")),
        "nl" => Some(include_str!("../locales/nl.json")),
        "pl" => Some(include_str!("../locales/pl.json")),
        "pt-BR" => Some(include_str!("../locales/pt-BR.json")),
        "pt" => Some(include_str!("../locales/pt.json")),
        "ro" => Some(include_str!("../locales/ro.json")),
        "ru" => Some(include_str!("../locales/ru.json")),
        "sk" => Some(include_str!("../locales/sk.json")),
        "sv" => Some(include_str!("../locales/sv.json")),
        "ta" => Some(include_str!("../locales/ta.json")),
        "th" => Some(include_str!("../locales/th.json")),
        "tr" => Some(include_str!("../locales/tr.json")),
        "uk" => Some(include_str!("../locales/uk.json")),
        "vi" => Some(include_str!("../locales/vi.json")),
        "zh_Hans" => Some(include_str!("../locales/zh_Hans.json")),
        "zh-Hant" => Some(include_str!("../locales/zh-Hant.json")),
        _ => None,
    }
}
