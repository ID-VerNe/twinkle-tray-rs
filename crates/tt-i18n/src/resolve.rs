//! System language resolution matching `src/electron.js` and `tests/system-language.test.cjs`.

use crate::locales_data::LANGUAGES;

/// Resolve the best bundled locale ID from an ordered list of BCP-47 candidate tags.
///
/// Matching order per candidate (mirrors Twinkle Tray's `getSystemLanguage()`):
/// 1. Exact match against bundled IDs (normalizing `_` to `-`, case-insensitive).
/// 2. Script-maximized match (`zh-Hans` / `zh-Hant` inference for Chinese tags).
/// 3. Language-region match (`pt-BR`, `en-GB`, etc.).
/// 4. Base language subtag match (`fr-CA` -> `fr`, `pt-PT` -> `pt`, etc.).
///
/// Falls back to `"en"` when no candidate matches.
pub fn resolve_system_language(candidates: &[&str]) -> &'static str {
    for &raw in candidates {
        if let Some(id) = match_single_tag(raw) {
            return id;
        }
    }
    "en"
}

fn find_exact(normalized: &str) -> Option<&'static str> {
    LANGUAGES.iter().find_map(|info| {
        let candidate = info.code.replace('_', "-");
        if candidate.eq_ignore_ascii_case(normalized) {
            Some(info.code)
        } else {
            None
        }
    })
}

fn is_valid_tag(tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    tag.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn match_single_tag(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if !is_valid_tag(trimmed) {
        return None;
    }

    let normalized = trimmed.replace('_', "-");
    let parts: Vec<String> = normalized
        .split('-')
        .filter(|p| !p.is_empty())
        .map(|p| p.to_ascii_lowercase())
        .collect();

    let language = parts.first()?.as_str();
    if language.len() < 2 || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }

    let mut script: Option<&str> = None;
    let mut region: Option<&str> = None;
    for part in parts.iter().skip(1) {
        if script.is_none() && part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            script = Some(part.as_str());
        } else if region.is_none()
            && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(part.as_str());
        }
    }

    // 1. Exact base tag match (e.g. "zh-Hans", "zh-Hant", "pt-BR", "en-GB").
    if let Some(id) = find_exact(&normalized) {
        return Some(id);
    }

    // 2. Script match / inference (mirrors Intl.Locale.prototype.maximize().script for Chinese).
    if language == "zh" {
        let inferred_script = match script {
            Some("hans") => "hans",
            Some("hant") => "hant",
            _ => match region {
                Some("tw" | "hk" | "mo") => "hant",
                _ => "hans",
            },
        };
        let target = format!("zh-{inferred_script}");
        if let Some(id) = find_exact(&target) {
            return Some(id);
        }
    } else if let Some(s) = script {
        let target = format!("{language}-{s}");
        if let Some(id) = find_exact(&target) {
            return Some(id);
        }
    }

    // 3. Language-region match (e.g. "pt-BR" from "pt-Latn-BR").
    if let Some(r) = region {
        let target = format!("{language}-{r}");
        if let Some(id) = find_exact(&target) {
            return Some(id);
        }
    }

    // 4. Base language subtag match (e.g. "fr-CA" -> "fr", "pt-PT" -> "pt").
    find_exact(language)
}
