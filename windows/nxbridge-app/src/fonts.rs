//! Fonts of Windows. Those for Chinese, Japanese and Korean are large, so they
//! are loaded only when there is text that needs them.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{FontData, FontDefinitions, FontFamily};

const LATIN: &str = "segoeui.ttf";
const JAPANESE: &str = "YuGothM.ttc";
const KOREAN: &str = "malgun.ttf";
const SIMPLIFIED: &str = "msyh.ttc";
const TRADITIONAL: &str = "msjh.ttc";

/// The files needed to show `text`, the most fitting first. The same character
/// looks different in some languages, so that of the user goes first.
pub fn files_for(language: &str, text: &str) -> Vec<&'static str> {
    let has =
        |ranges: &[(char, char)]| text.chars().any(|c| ranges.iter().any(|(a, b)| (*a..=*b).contains(&c)));
    let own = match language {
        "ja" => Some(JAPANESE),
        "ko" => Some(KOREAN),
        "zh-Hans" => Some(SIMPLIFIED),
        "zh-Hant" => Some(TRADITIONAL),
        _ => None,
    };
    let mut files = vec![LATIN];
    files.extend(own);
    let han = has(&[('\u{3400}', '\u{9fff}'), ('\u{f900}', '\u{faff}')]);
    let kana = has(&[('\u{3000}', '\u{30ff}'), ('\u{ff00}', '\u{ffef}')]);
    let hangul = has(&[('\u{1100}', '\u{11ff}'), ('\u{3130}', '\u{318f}'), ('\u{ac00}', '\u{d7af}')]);
    for (needed, file) in [(han || kana, JAPANESE), (han, SIMPLIFIED), (hangul, KOREAN)] {
        if needed && !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

pub fn load(files: &[&'static str]) -> FontDefinitions {
    let folder =
        std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from).join("Fonts");
    let mut fonts = FontDefinitions::empty();
    for file in files {
        // One that is missing must not hide the text the others can show.
        if let Ok(data) = std::fs::read(folder.join(file)) {
            fonts.font_data.insert((*file).into(), Arc::new(FontData::from_owned(data)));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push((*file).into());
            }
        }
    }
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_fonts_are_loaded_only_if_needed() {
        assert_eq!(files_for("en", "Living room, Küche, Игры"), [LATIN]);
        assert_eq!(files_for("en", "居間"), [LATIN, JAPANESE, SIMPLIFIED]);
        assert_eq!(files_for("en", "거실"), [LATIN, KOREAN]);
        assert_eq!(files_for("ja", "リビング"), [LATIN, JAPANESE]);
        assert_eq!(files_for("zh-Hant", ""), [LATIN, TRADITIONAL]);
        assert_eq!(files_for("zh-Hans", "客厅"), [LATIN, SIMPLIFIED, JAPANESE]);
    }

    #[test]
    fn windows_has_a_font_for_every_language() {
        for (code, ..) in &nxbridge::LANGUAGES {
            assert!(!load(&files_for(code, "")).font_data.is_empty(), "{code}");
        }
    }
}
