//! Zero-Rust-edit localization engine backed by `assets/locales/*.json` (embedded by `build.rs`).

use std::collections::HashMap;

include!(concat!(env!("OUT_DIR"), "/generated_locales.rs"));

/// Metadata describing one available locale embedded at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleInfo {
    pub code: String,
    pub name: String,
}

struct LoadedLocale {
    info: LocaleInfo,
    strings: HashMap<String, String>,
}

/// Active locale catalog with automatic English (`en`) fallback and `{placeholder}` formatting.
pub struct I18n {
    setting: String,
    active_code: String,
    locales: Vec<LoadedLocale>,
}

impl Default for I18n {
    fn default() -> Self {
        Self::new("auto")
    }
}

impl I18n {
    /// Loads all `build.rs`-embedded locales and selects the initial language (`"auto"` or code).
    #[must_use]
    pub fn new(setting: &str) -> Self {
        let mut locales = Vec::with_capacity(EMBEDDED_LOCALES.len());
        for &(stem, raw_json) in EMBEDDED_LOCALES {
            if let Ok(parsed) = parse_locale_json(stem, raw_json) {
                locales.push(parsed);
            } else {
                eprintln!("Warning: failed parsing embedded locale '{stem}.json'");
            }
        }
        let mut i18n = Self {
            setting: String::new(),
            active_code: "en".to_owned(),
            locales,
        };
        i18n.set_language(setting);
        i18n
    }

    /// Updates the configured language (`"auto"` or a locale code such as `"ko"`, `"ja"`, `"zh-CN"`).
    pub fn set_language(&mut self, setting: &str) {
        let trimmed = setting.trim();
        let norm = if trimmed.is_empty() { "auto" } else { trimmed };
        self.setting = norm.to_owned();

        let desired = if norm.eq_ignore_ascii_case("auto") {
            detect_os_language()
        } else {
            norm
        };
        self.active_code = self
            .resolve_supported_code(desired)
            .unwrap_or_else(|| "en".to_owned());
    }

    fn resolve_supported_code(&self, desired: &str) -> Option<String> {
        if let Some(exact) = self
            .locales
            .iter()
            .find(|l| l.info.code.eq_ignore_ascii_case(desired))
        {
            return Some(exact.info.code.clone());
        }
        let primary = desired.split(['-', '_']).next().unwrap_or(desired);
        self.locales
            .iter()
            .find(|l| {
                l.info
                    .code
                    .split(['-', '_'])
                    .next()
                    .is_some_and(|p| p.eq_ignore_ascii_case(primary))
            })
            .map(|l| l.info.code.clone())
    }

    /// Returns the resolved active locale code (never `"auto"`).
    #[must_use]
    pub fn active_code(&self) -> &str {
        &self.active_code
    }

    /// Returns the persisted user setting (`"auto"` or explicit locale code).
    #[must_use]
    pub fn setting_code(&self) -> &str {
        &self.setting
    }

    /// Lists all compiled-in locales in display order (`en` first, then sorted).
    #[must_use]
    pub fn available_locales(&self) -> Vec<LocaleInfo> {
        self.locales.iter().map(|l| l.info.clone()).collect()
    }

    /// Looks up `key` in the active locale, falling back to `en` and finally `key` itself.
    #[must_use]
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        if let Some(loc) = self
            .locales
            .iter()
            .find(|l| l.info.code == self.active_code)
        {
            if let Some(val) = loc.strings.get(key) {
                return val.as_str();
            }
        }
        if self.active_code != "en" {
            if let Some(en) = self.locales.iter().find(|l| l.info.code == "en") {
                if let Some(val) = en.strings.get(key) {
                    return val.as_str();
                }
            }
        }
        key
    }

    /// Formats a localized string by replacing `{name}` placeholders.
    #[must_use]
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.t(key).to_owned();
        for &(name, value) in args {
            let token = format!("{{{name}}}");
            out = out.replace(&token, value);
        }
        out
    }
}

fn parse_locale_json(stem: &str, raw_json: &str) -> Result<LoadedLocale, String> {
    let root: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("Invalid JSON in {stem}: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| format!("Locale {stem} must be a JSON object"))?;
    let meta = obj
        .get("_meta")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| format!("Locale {stem} missing _meta object"))?;
    let code = meta
        .get("code")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Locale {stem} missing _meta.code"))?
        .to_owned();
    let name = meta
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Locale {stem} missing _meta.name"))?
        .to_owned();

    let mut strings = HashMap::new();
    for (k, v) in obj {
        if k == "_meta" {
            continue;
        }
        if let Some(s) = v.as_str() {
            strings.insert(k.clone(), s.to_owned());
        } else {
            return Err(format!("Locale {stem} key '{k}' must be a string"));
        }
    }
    Ok(LoadedLocale {
        info: LocaleInfo { code, name },
        strings,
    })
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Detects the current Windows UI language primary LangID and maps it to a locale code.
#[must_use]
pub fn detect_os_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: `GetUserDefaultUILanguage` takes no arguments and returns a LANGID scalar.
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        match lang_id & 0x03FF {
            0x12 => "ko",
            0x11 => "ja",
            0x04 => "zh-CN",
            0x0A => "es",
            _ => "en",
        }
    }
    #[cfg(not(windows))]
    {
        "en"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            if let Some(close) = after.find('}') {
                let token = &after[..close];
                if !token.is_empty() {
                    out.insert(token.to_owned());
                }
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
        out
    }

    #[test]
    fn all_embedded_locales_parse_and_match_en_schema() {
        assert!(
            EMBEDDED_LOCALES.len() >= 5,
            "expected at least 5 embedded locales"
        );
        let mut parsed: Vec<LoadedLocale> = Vec::new();
        for &(stem, raw) in EMBEDDED_LOCALES {
            let loc = parse_locale_json(stem, raw).unwrap();
            assert_eq!(loc.info.code, stem, "_meta.code must match filename stem");
            assert!(!loc.info.name.is_empty());
            parsed.push(loc);
        }
        let en = parsed.iter().find(|l| l.info.code == "en").unwrap();
        let en_keys: BTreeSet<&String> = en.strings.keys().collect();

        for loc in &parsed {
            let keys: BTreeSet<&String> = loc.strings.keys().collect();
            assert_eq!(
                keys, en_keys,
                "locale '{}' key set differs from en.json",
                loc.info.code
            );
            for (k, en_val) in &en.strings {
                let loc_val = loc.strings.get(k).unwrap();
                assert_eq!(
                    extract_placeholders(loc_val),
                    extract_placeholders(en_val),
                    "placeholder mismatch in '{}' for key '{k}'",
                    loc.info.code
                );
            }
        }
    }

    #[test]
    fn partial_locale_falls_back_to_english() {
        let en = parse_locale_json(
            "en",
            r#"{"_meta":{"code":"en","name":"English"},"a":"Hello","b":"World"}"#,
        )
        .unwrap();
        let fr = parse_locale_json(
            "fr",
            r#"{"_meta":{"code":"fr","name":"Français"},"a":"Bonjour"}"#,
        )
        .unwrap();
        let i18n = I18n {
            setting: "fr".to_owned(),
            active_code: "fr".to_owned(),
            locales: vec![en, fr],
        };
        assert_eq!(i18n.t("a"), "Bonjour");
        assert_eq!(i18n.t("b"), "World");
        assert_eq!(i18n.t("missing.key"), "missing.key");
        assert_eq!(i18n.tf("a", &[]), "Bonjour");
    }

    #[test]
    fn resolves_language_codes_and_placeholders() {
        let i18n = I18n::new("ja");
        assert_eq!(i18n.active_code(), "ja");
        assert_eq!(i18n.t("nav.network"), "ネットワーク");
        assert_eq!(
            i18n.tf("tray.tooltip", &[("count", "3")]),
            "Tinbox — 3 件稼働中"
        );
        let fallback = I18n::new("xx-UNKNOWN");
        assert_eq!(fallback.active_code(), "en");
    }
}
