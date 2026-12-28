//! Names that Windows can store.

use std::collections::HashSet;

/// Names of devices, which cannot be files whatever their extension is.
const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|d| {
        let number = stem.strip_prefix(d).unwrap_or_default();
        number.chars().count() == 1 && number.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
    });
    numbered || DEVICES.contains(&stem.as_str())
}

/// Whether Windows stores the name as it is, inside the folder it is joined to.
/// Leaves out what [`Names`] makes up.
pub fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('%')
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        && name.encode_utf16().count() <= 255
        && !is_device(name)
}

/// Whether the name is one that [`Names`] can give.
pub fn is_stored(name: &str) -> bool {
    is_plain(name)
        || name.strip_prefix('%').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Gives the names of one folder on the console names on this computer.
#[derive(Default)]
pub struct Names {
    used: HashSet<String>,
    made_up: u32,
}

impl Names {
    /// Keeps the name if possible. Otherwise, or if it differs from another one
    /// only in case, it becomes a number.
    pub fn give(&mut self, name: &str) -> String {
        if is_plain(name) && self.used.insert(name.to_uppercase()) {
            return name.into();
        }
        self.made_up += 1;
        format!("%{}", self.made_up)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_harmless_names_are_kept() {
        for name in ["save.dat", "セーブ", ".hidden", "a b", "CONSOLE", "COM", "COM10", "x%1", " x"] {
            assert!(is_plain(name), "{name:?}");
        }
        let long = "x".repeat(256);
        for name in [
            "", ".", "..", "a.", "a ", "a:b", "a/b", "a\\b", "a\nb", "a\0", "a?", "%1", "nul", "NUL.txt",
            "Con .x", "com1", "LPT9.dat", "COM²", &long,
        ] {
            assert!(!is_plain(name), "{name:?}");
        }
        assert!(is_stored("%12") && is_stored("a"));
        assert!(!is_stored("%") && !is_stored("%1a") && !is_stored("..") && !is_stored("%1\\a"));
    }

    #[test]
    fn names_never_meet() {
        let mut names = Names::default();
        let given: Vec<_> = ["a", "A", "%1", "É", "é", "a:"].map(|n| names.give(n)).into();
        assert_eq!(given, ["a", "%1", "%2", "É", "%3", "%4"]);
    }
}
