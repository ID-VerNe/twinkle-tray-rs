//! Lightweight, low-memory i18n crate for Twinkle Tray RS.
//!
//! Embeds all 38 bundled Twinkle Tray locale JSON payloads via `include_str!`,
//! while only parsing the active locale and the English (`"en"`) fallback at runtime.

mod locales_data;
mod resolve;
mod win_locale;

use std::collections::HashMap;

pub use locales_data::{LanguageInfo, LANGUAGES};
pub use resolve::resolve_system_language;
pub use win_locale::{detect_windows_language, detect_windows_languages};

/// Look up metadata for a bundled locale code.
pub fn language_info(code: &str) -> Option<&'static LanguageInfo> {
    LANGUAGES.iter().find(|info| info.code == code)
}

/// Return whether the given locale code uses right-to-left layout.
pub fn is_rtl(code: &str) -> bool {
    let base = code.split(['-', '_']).next().unwrap_or(code);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "ar" | "he" | "fa" | "ckb" | "ur"
    )
}

/// Resolve a user setting (`"system"`, empty, or an explicit locale ID) to a bundled locale ID.
pub fn resolve_active_language(setting: &str) -> &'static str {
    let trimmed = setting.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        let detected = detect_windows_languages();
        let refs: Vec<&str> = detected.iter().map(String::as_str).collect();
        return resolve_system_language(&refs);
    }
    if let Some(info) = language_info(trimmed) {
        return info.code;
    }
    resolve_system_language(&[trimmed])
}

/// Loaded localization catalog containing only the active locale and `"en"` fallback.
#[derive(Debug, Clone)]
pub struct Catalog {
    info: &'static LanguageInfo,
    active: HashMap<String, String>,
    fallback: HashMap<String, String>,
}

impl Catalog {
    /// Load a specific bundled locale (falling back to `"en"` for unknown codes or missing keys).
    pub fn load(code: &str) -> Self {
        let resolved = if let Some(info) = language_info(code) {
            info.code
        } else {
            resolve_system_language(&[code])
        };
        let info = language_info(resolved)
            .or_else(|| language_info("en"))
            .expect("en locale must exist");

        let fallback = locales_data::locale_json("en")
            .map(parse_locale_json)
            .unwrap_or_default();

        let active = if info.code == "en" {
            HashMap::new()
        } else {
            locales_data::locale_json(info.code)
                .map(parse_locale_json)
                .unwrap_or_default()
        };

        Self {
            info,
            active,
            fallback,
        }
    }

    /// Load the catalog for a user setting (`"system"` auto-detects from Windows).
    pub fn load_for_setting(setting: &str) -> Self {
        Self::load(resolve_active_language(setting))
    }

    /// Detect the Windows system locale and load its catalog.
    pub fn from_system() -> Self {
        Self::load_for_setting("system")
    }

    /// Bundled locale code (e.g. `"en"`, `"zh_Hans"`, `"zh-Hant"`).
    pub fn code(&self) -> &'static str {
        self.info.code
    }

    /// Native language name from the locale metadata.
    pub fn name(&self) -> &'static str {
        self.info.name
    }

    /// Whether the active locale is right-to-left.
    pub fn is_rtl(&self) -> bool {
        self.info.is_rtl
    }

    /// Number of entries parsed in the active locale map (0 when active is `"en"`).
    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    /// Number of entries parsed in the English fallback map.
    pub fn fallback_len(&self) -> usize {
        self.fallback.len()
    }

    /// Look up a translation string by key (supports flat keys and dotted nested keys).
    /// Falls back to `"en"` when the key is missing or empty, matching `src/Translate.js`.
    pub fn t<'a>(&'a self, key: &str) -> &'a str {
        if let Some(val) = self.active.get(key) {
            if !val.is_empty() {
                return val.as_str();
            }
        }
        if let Some(val) = self.fallback.get(key) {
            if !val.is_empty() {
                return val.as_str();
            }
        }
        ""
    }

    /// Look up a translation string and substitute named placeholders (`{{name}}` and `{name}`).
    pub fn t_fmt(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.t(key).to_string();
        for &(k, v) in args {
            let double = format!("{{{{{k}}}}}");
            if out.contains(&double) {
                out = out.replace(&double, v);
            }
            let single = format!("{{{k}}}");
            if out.contains(&single) {
                out = out.replace(&single, v);
            }
        }
        out
    }

    /// Look up a translation string and substitute 1-indexed positional placeholders (`{{1}}`, `{{2}}`, ...),
    /// matching `Translate.makeTranslation` in `src/Translate.js`.
    pub fn t_args(&self, key: &str, args: &[&str]) -> String {
        let mut out = self.t(key).to_string();
        for (i, val) in args.iter().enumerate() {
            let token = format!("{{{{{}}}}}", i + 1);
            out = out.replacen(&token, val, 1);
        }
        out
    }
}

fn parse_locale_json(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return map;
    };
    if let serde_json::Value::Object(obj) = value {
        flatten_object("", &obj, &mut map);
    }
    map
}

fn flatten_object(
    prefix: &str,
    obj: &serde_json::Map<String, serde_json::Value>,
    out: &mut HashMap<String, String>,
) {
    for (k, v) in obj {
        let full_key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            serde_json::Value::String(s) => {
                out.insert(full_key, s.clone());
            }
            serde_json::Value::Object(nested) => {
                flatten_object(&full_key, nested, out);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_38_locales_parse_cleanly_and_match_metadata() {
        assert_eq!(LANGUAGES.len(), 38);
        for info in LANGUAGES {
            let raw = locales_data::locale_json(info.code)
                .unwrap_or_else(|| panic!("missing json for {}", info.code));
            let parsed = parse_locale_json(raw);
            assert!(
                !parsed.is_empty(),
                "locale {} parsed to empty map",
                info.code
            );
            let lang_name = parsed
                .get("LANGUAGE")
                .unwrap_or_else(|| panic!("locale {} missing LANGUAGE key", info.code));
            assert!(
                !lang_name.is_empty(),
                "locale {} has empty LANGUAGE",
                info.code
            );
            assert_eq!(
                lang_name.as_str(),
                info.name,
                "metadata name mismatch for {}",
                info.code
            );
        }
    }

    #[test]
    fn non_english_locale_names_are_unique_and_not_english_translations() {
        let mut seen = std::collections::HashSet::new();
        let forbidden_english_translations = [
            "english",
            "إنجليزي",
            "ইংরেজি",
            "inglês",
            "ingles",
            "ஆங்கிலம்",
            "englisch",
            "anglais",
            "inglese",
            "inglés",
            "английский",
            "英語",
            "英语",
            "영어",
        ];
        for info in LANGUAGES {
            assert!(
                seen.insert(info.name),
                "duplicate language display name '{}' for {}",
                info.name,
                info.code
            );
            if !info.code.starts_with("en") {
                let lower = info.name.trim().to_lowercase();
                assert!(
                    !forbidden_english_translations.contains(&lower.as_str()),
                    "locale {} has English-translation endonym '{}'",
                    info.code,
                    info.name
                );
            }
        }
        assert_eq!(language_info("ar").unwrap().name, "العربية");
        assert_eq!(language_info("bn").unwrap().name, "বাংলা");
        assert_eq!(language_info("pt-BR").unwrap().name, "Português (Brasil)");
        assert_eq!(language_info("ta").unwrap().name, "தமிழ்");
    }

    #[test]
    fn chinese_script_resolution_matches_original_tests() {
        for tag in [
            "zh",
            "zh-CN",
            "zh-SG",
            "zh-Hans-CN",
            "zh_Hans",
            "zh-Hans-TW",
        ] {
            assert_eq!(resolve_system_language(&[tag, "en-US"]), "zh_Hans", "{tag}");
        }
        for tag in ["zh-TW", "zh-HK", "zh-MO", "zh-Hant-TW", "zh-Hant-CN"] {
            assert_eq!(resolve_system_language(&[tag, "en-US"]), "zh-Hant", "{tag}");
        }
    }

    #[test]
    fn preference_order_region_and_fallback_match_original_tests() {
        assert_eq!(resolve_system_language(&["pt-BR", "en-US"]), "pt-BR");
        assert_eq!(resolve_system_language(&["pt-PT", "pt-BR", "en-US"]), "pt");
        assert_eq!(resolve_system_language(&["en-GB", "en-US"]), "en-GB");
        assert_eq!(
            resolve_system_language(&["invalid!", "xx-YY", "fr-CA", "en-US"]),
            "fr"
        );
        assert_eq!(resolve_system_language(&["zh-HK"]), "zh-Hant");
        assert_eq!(resolve_system_language(&["xx-YY", "xx"]), "en");
        assert_eq!(resolve_system_language(&[]), "en");
    }

    #[test]
    fn every_bundled_locale_resolves_to_itself() {
        for info in LANGUAGES {
            let bcp47 = info.code.replace('_', "-");
            assert_eq!(resolve_system_language(&[&bcp47]), info.code, "{bcp47}");
        }
    }

    #[test]
    fn catalog_lookup_and_english_fallback() {
        let en = Catalog::load("en");
        assert_eq!(en.code(), "en");
        assert!(!en.is_rtl());
        assert_eq!(en.active_len(), 0);
        assert!(en.fallback_len() > 200);
        assert_eq!(en.t("PANEL_TITLE"), "Adjust Brightness");
        assert_eq!(en.t("NONEXISTENT_KEY_XYZ"), "");

        let zh = Catalog::load("zh_Hans");
        assert_eq!(zh.code(), "zh_Hans");
        assert!(!zh.is_rtl());
        assert_ne!(zh.t("PANEL_TITLE"), "");
        // Every English key resolves to a non-empty string via active or fallback.
        for key in en.fallback.keys() {
            if !en.t(key).is_empty() {
                assert!(!zh.t(key).is_empty(), "empty fallback for key {key}");
            }
        }
    }

    #[test]
    fn t_fmt_and_t_args_substitute_placeholders() {
        let mut cat = Catalog::load("en");
        cat.active.insert(
            "TEST_NAMED".to_string(),
            "Monitor {name}: {{pct}}%".to_string(),
        );
        assert_eq!(
            cat.t_fmt("TEST_NAMED", &[("name", "Dell"), ("pct", "75")]),
            "Monitor Dell: 75%"
        );

        let rendered = cat.t_args("SETTINGS_GENERAL_ANALYTICS_DESC", &["Learn more"]);
        assert!(rendered.contains("Learn more"));
        assert!(!rendered.contains("{{1}}"));
    }

    #[test]
    fn rtl_detection_for_known_locales() {
        for code in ["ar", "he", "fa", "ckb"] {
            assert!(is_rtl(code), "{code} should be RTL");
            assert!(Catalog::load(code).is_rtl(), "catalog {code} should be RTL");
        }
        for code in [
            "en", "en-GB", "de", "fr", "ja", "ko", "zh_Hans", "zh-Hant", "ru",
        ] {
            assert!(!is_rtl(code), "{code} should not be RTL");
            assert!(
                !Catalog::load(code).is_rtl(),
                "catalog {code} should not be RTL"
            );
        }
    }

    #[test]
    fn detect_windows_language_returns_non_empty() {
        let detected = detect_windows_language();
        assert!(!detected.is_empty());
        let resolved = resolve_active_language("system");
        assert!(language_info(resolved).is_some());
    }
}
