//! What the programs say, in several languages.
//!
//! Each language is a file in the folder `lang` and a line in [`LANGUAGES`].
//! Whatever a file lacks is shown in English.

use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

use crate::{PairError, Problem, Settings, Status};

/// Code, name in the language itself, and texts.
type Language = (&'static str, &'static str, &'static str);

/// English comes first. The others are sorted by their names.
pub const LANGUAGES: [Language; 12] = [
    ("en", "English", include_str!("../lang/en.txt")),
    ("de", "Deutsch", include_str!("../lang/de.txt")),
    ("es", "Español", include_str!("../lang/es.txt")),
    ("fr", "Français", include_str!("../lang/fr.txt")),
    ("it", "Italiano", include_str!("../lang/it.txt")),
    ("nl", "Nederlands", include_str!("../lang/nl.txt")),
    ("pt", "Português", include_str!("../lang/pt.txt")),
    ("ru", "Русский", include_str!("../lang/ru.txt")),
    ("ja", "日本語", include_str!("../lang/ja.txt")),
    ("ko", "한국어", include_str!("../lang/ko.txt")),
    ("zh-Hans", "简体中文", include_str!("../lang/zh-Hans.txt")),
    ("zh-Hant", "繁體中文", include_str!("../lang/zh-Hant.txt")),
];

fn entry(texts: &'static str, key: &str) -> Option<&'static str> {
    texts.lines().filter_map(|line| line.split_once(" = ")).find(|(k, _)| *k == key).map(|(_, text)| text)
}

/// The language for a name that Windows uses, such as `pt-BR`.
fn language_for(name: &str) -> Option<&'static Language> {
    let mut parts = name.split('-');
    let first = parts.next()?.to_ascii_lowercase();
    let is_traditional =
        || parts.clone().any(|p| ["hant", "tw", "hk", "mo"].contains(&p.to_ascii_lowercase().as_str()));
    let code = match first.as_str() {
        "zh" if !name.to_ascii_lowercase().contains("hans") && is_traditional() => "zh-Hant",
        "zh" => "zh-Hans",
        other => other,
    };
    LANGUAGES.iter().find(|(c, ..)| *c == code)
}

fn languages_of_windows() -> Vec<String> {
    let mut names = [0u16; 512];
    let (mut count, mut len) = (0, names.len() as u32);
    let ok =
        unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names.as_mut_ptr(), &mut len) };
    let names = if ok == 0 { &[][..] } else { &names[..len as usize] };
    names.split(|c| *c == 0).filter(|n| !n.is_empty()).map(String::from_utf16_lossy).collect()
}

/// Texts in one language.
#[derive(Clone, Copy)]
pub struct Texts(&'static Language);

impl Texts {
    /// In the language the user chose, or else in the first one of Windows that
    /// there is.
    pub fn new(settings: &Settings) -> Self {
        let chosen = settings.language().ok().flatten();
        let names = chosen.map_or_else(languages_of_windows, |code| vec![code]);
        Self::for_names(names.iter().map(String::as_str))
    }

    pub fn for_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self(names.into_iter().find_map(language_for).unwrap_or(&LANGUAGES[0]))
    }

    pub fn code(&self) -> &'static str {
        self.0.0
    }

    pub fn get(&self, key: &str) -> &'static str {
        let text = entry(self.0.2, key).or_else(|| entry(LANGUAGES[0].2, key));
        debug_assert!(text.is_some(), "no text for {key}");
        text.unwrap_or_default()
    }

    /// The text with `value` in place of `{}`.
    pub fn with(&self, key: &str, value: &str) -> String {
        self.get(key).replace("{}", value)
    }

    pub fn problem(&self, problem: &Problem) -> String {
        let key = match problem {
            Problem::Starting => "connecting",
            Problem::NothingPaired => "nothing_paired",
            Problem::NotFound => "not_found",
            Problem::Unreachable => "unreachable",
            Problem::Refused => "refused",
            Problem::NoWinFsp => "no_winfsp",
            Problem::NoLetter => "no_letter",
            Problem::Other(why) => return self.with("problem", why),
        };
        self.get(key).into()
    }

    pub fn pair_error(&self, error: &PairError) -> String {
        let why = match error {
            PairError::NotAnSdCard => self.get("not_a_card").into(),
            PairError::TooManyComputers => self.get("too_many_computers").into(),
            PairError::Damaged => self.get("damaged_list").into(),
            PairError::DamagedIdentity => self.get("damaged_key").into(),
            PairError::Local(e) => e.to_string(),
        };
        self.with("pair_failed", &why)
    }

    pub fn status(&self, status: &Status) -> String {
        match status {
            Status::Connected(place) => self.with("connected", place),
            Status::Waiting(problem) => self.problem(problem),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_the_same_texts() {
        let keys = |texts: &'static str| -> Vec<_> {
            texts.lines().map(|line| line.split_once(" = ").expect(line).0).collect()
        };
        for (code, _, texts) in &LANGUAGES {
            assert_eq!(keys(texts), keys(LANGUAGES[0].2), "{code}");
            for key in keys(texts) {
                let (text, english) = (entry(texts, key).unwrap(), entry(LANGUAGES[0].2, key).unwrap());
                assert!(!text.trim().is_empty(), "{code} {key}");
                assert_eq!(text.matches("{}").count(), english.matches("{}").count(), "{code} {key}");
            }
        }
    }

    #[test]
    fn the_language_of_windows_is_found() {
        let code = |names: &[&str]| Texts::for_names(names.iter().copied()).code();
        assert_eq!(code(&["ja-JP", "en-US"]), "ja");
        assert_eq!(code(&["pt-BR"]), "pt");
        assert_eq!(code(&["zh-CN"]), "zh-Hans");
        assert_eq!(code(&["zh-Hans-HK"]), "zh-Hans");
        assert_eq!(code(&["zh-TW"]), "zh-Hant");
        assert_eq!(code(&["zh-Hant"]), "zh-Hant");
        // The next one the user can read is better than English.
        assert_eq!(code(&["cy-GB", "fr-FR"]), "fr");
        assert_eq!(code(&["cy-GB"]), "en");
        assert_eq!(code(&[]), "en");
        for (c, ..) in &LANGUAGES {
            assert_eq!(code(&[c]), *c);
        }
        assert!(!languages_of_windows().is_empty());
    }
}
