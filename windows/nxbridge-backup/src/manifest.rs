//! Describes a backup, as text that people can read as well.

use std::fmt::Write as _;

use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Digest, Environment, SaveKind as Kind};
use sha2::{Digest as _, Sha256};

use crate::names::is_stored;

const FIRST_LINE: &str = "NX Bridge backup 1";

const KINDS: [(&str, Kind); 5] = [
    ("account", Kind::Account),
    ("device", Kind::Device),
    ("bcat", Kind::Bcat),
    ("cache", Kind::Cache),
    ("cache-on-sd", Kind::CacheOnSd),
];

pub fn kind_word(kind: Kind) -> &'static str {
    KINDS.iter().find(|(_, k)| *k == kind).expect("all kinds are listed").0
}

pub fn kind_of(word: &str) -> Option<Kind> {
    KINDS.iter().find(|(w, _)| *w == word).map(|(_, kind)| *kind)
}

pub fn environment_words(environment: Environment) -> String {
    match environment {
        Environment::SysMmc => "sysmmc".into(),
        Environment::EmuMmc(None) => "emummc unknown".into(),
        Environment::EmuMmc(Some(id)) => format!("emummc {id:016x}"),
    }
}

pub fn environment_of(words: &str) -> Option<Environment> {
    match words {
        "sysmmc" => Some(Environment::SysMmc),
        "emummc unknown" => Some(Environment::EmuMmc(None)),
        other => {
            let id = other.strip_prefix("emummc ").filter(|id| id.len() == 16)?;
            Some(Environment::EmuMmc(Some(u64::from_str_radix(id, 16).ok()?)))
        }
    }
}

fn is_old_emummc(words: &str) -> bool {
    let number = words.strip_prefix("emummc ").unwrap_or_default();
    number.len() == 8 && number.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Tells a save apart from all others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Save {
    /// The console, known by the key it was paired with.
    pub console: Fingerprint,
    pub environment: Environment,
    pub title: u64,
    pub kind: Kind,
    /// The user's id on the console, or 0 if the save belongs to all of them.
    pub user: u128,
    /// Tells several caches of a title apart, otherwise 0.
    pub index: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// Where it is in the save, starting with `/`.
    pub path: String,
    /// Where it is in the backup, below the folder with the files.
    pub stored: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub stored: String,
    pub len: u64,
    pub sha256: Digest,
}

/// What a backup contains.
///
/// It does not say that a save is fit to be restored: that all files arrived as
/// they were read does not prove that the game had finished writing them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub save: Save,
    /// When the backup was made, in seconds since 1970.
    pub created: u64,
    /// Whether it is known that it was made without being asked for. Only those
    /// are ever deleted without being asked for.
    pub is_automatic: bool,
    /// The console's number for this version of the save. It was the same before
    /// and after reading. `None` if the console did not tell it.
    pub revision: Option<u64>,
    /// Those that contain others come first.
    pub folders: Vec<Folder>,
    pub files: Vec<File>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

/// Reads digits as they were written, without signs or other lengths.
fn from_hex(text: &str) -> Option<[u8; 32]> {
    let is_hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    if text.len() != 64 || !text.bytes().all(is_hex) {
        return None;
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Makes a path fit into one field of a line.
fn escape(path: &str) -> String {
    path.chars().fold(String::new(), |mut text, c| {
        match c {
            '\0'..='\x1f' | '\x7f' | '%' => drop(write!(text, "%{:02x}", c as u32)),
            _ => text.push(c),
        }
        text
    })
}

fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut path = String::from(parts.next()?);
    for part in parts {
        let code = u8::from_str_radix(part.get(..2)?, 16).ok()?;
        path.push(code.is_ascii().then_some(code.into())?);
        path += &part[2..];
    }
    Some(path)
}

/// Whether a path from a manifest stays inside the folder with the files.
fn is_inside(stored: &str) -> bool {
    stored.split('/').all(is_stored)
}

impl Manifest {
    /// Number of bytes in all files.
    pub fn len(&self) -> u64 {
        self.files.iter().map(|f| f.len).fold(0, u64::saturating_add)
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty()
    }

    pub fn write(&self) -> String {
        let save = &self.save;
        let environment = environment_words(save.environment);
        let kind = kind_word(save.kind);
        let revision = self.revision.map_or("unknown".into(), |r| format!("{r:016x}"));
        let made = if self.is_automatic { "automatically" } else { "by-user" };
        let mut text = format!(
            "{FIRST_LINE}\nconsole {}\nenvironment {environment}\ntitle {:016x}\nkind {kind}\n\
             user {:032x}\nindex {}\ncreated {}\nmade {made}\nrevision {revision}\n\
             consistency unverified\n",
            hex(&save.console.0),
            save.title,
            save.user,
            save.index,
            self.created,
        );
        for f in &self.folders {
            let _ = writeln!(text, "folder\t{}\t{}", escape(&f.stored), escape(&f.path));
        }
        for f in &self.files {
            let (stored, path) = (escape(&f.stored), escape(&f.path));
            let _ = writeln!(text, "file\t{}\t{}\t{stored}\t{path}", f.len, hex(&f.sha256));
        }
        let digest = Sha256::digest(&text);
        let _ = writeln!(text, "sha256 {}", hex(&digest));
        text
    }

    /// Returns `None` if the text is damaged in any way.
    ///
    /// Earlier versions did not write how the backup was made. The first ones also
    /// had a number of eight digits for an emuMMC, which could be the same for
    /// different ones, so it counts as unknown. Their files are never rewritten.
    pub fn read(text: &str) -> Option<Self> {
        let end = text.strip_suffix('\n')?.rfind('\n')? + 1;
        let (content, last) = text.split_at(end);
        if from_hex(last.strip_suffix('\n')?.strip_prefix("sha256 ")?)?
            != Digest::from(Sha256::digest(content))
        {
            return None;
        }
        let mut lines = content.lines();
        if lines.next()? != FIRST_LINE {
            return None;
        }
        let has_origin = content.lines().nth(8).is_some_and(|line| line.starts_with("made "));
        let mut field = |name: &str| lines.next()?.strip_prefix(name)?.strip_prefix(' ');
        let console = Fingerprint(from_hex(field("console")?)?);
        let environment = match field("environment")? {
            words if !has_origin && is_old_emummc(words) => Environment::EmuMmc(None),
            words => environment_of(words)?,
        };
        let title = u64::from_str_radix(field("title")?, 16).ok()?;
        let kind = kind_of(field("kind")?)?;
        let user = u128::from_str_radix(field("user")?, 16).ok()?;
        let index = field("index")?.parse().ok()?;
        let created = field("created")?.parse().ok()?;
        let is_automatic = has_origin
            && match field("made")? {
                "automatically" => true,
                "by-user" => false,
                _ => return None,
            };
        let revision = match field("revision")? {
            "unknown" => None,
            number => Some(u64::from_str_radix(number, 16).ok()?),
        };
        if field("consistency")? != "unverified" {
            return None;
        }
        let save = Save { console, environment, title, kind, user, index };
        let mut manifest =
            Self { save, created, is_automatic, revision, folders: Vec::new(), files: Vec::new() };
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            let (stored, path) = match fields[..] {
                ["folder", stored, path] | ["file", _, _, stored, path] => {
                    (unescape(stored)?, unescape(path)?)
                }
                _ => return None,
            };
            if !is_inside(&stored) {
                return None;
            }
            match fields[..] {
                ["file", len, sha256, ..] => {
                    let (len, sha256) = (len.parse().ok()?, from_hex(sha256)?);
                    manifest.files.push(File { path, stored, len, sha256 });
                }
                _ => manifest.folders.push(Folder { path, stored }),
            }
        }
        Some(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Manifest {
        let save = Save {
            console: Fingerprint([0xa5; 32]),
            environment: Environment::EmuMmc(Some(0x1234)),
            title: 0x0100_0000_0001_0000,
            kind: Kind::Account,
            user: 7 << 100,
            index: 0,
        };
        Manifest {
            save,
            created: 1_700_000_000,
            is_automatic: false,
            revision: Some(u64::MAX),
            folders: vec![Folder { path: "/a\tb".into(), stored: "%1".into() }],
            files: vec![File {
                path: "/a\tb/100%\nセーブ".into(),
                stored: "%1/セーブ x".into(),
                len: 5,
                sha256: [9; 32],
            }],
        }
    }

    #[test]
    fn everything_is_read_as_it_was_written() {
        let mut m = example();
        assert_eq!(Manifest::read(&m.write()), Some(m.clone()));
        for (_, kind) in KINDS {
            m.save.kind = kind;
            assert_eq!(Manifest::read(&m.write()), Some(m.clone()));
        }
        m.save.environment = Environment::EmuMmc(None);
        assert_eq!(Manifest::read(&m.write()), Some(m.clone()));
        m.save.environment = Environment::SysMmc;
        m.is_automatic = true;
        m.revision = None;
        m.folders.clear();
        m.files.clear();
        assert_eq!(Manifest::read(&m.write()), Some(m));
    }

    #[test]
    fn any_damage_is_noticed() {
        let text = example().write();
        for i in (0..text.len()).filter(|i| text.is_char_boundary(*i)) {
            assert_eq!(Manifest::read(&text[..i]), None, "cut at {i}");
            let mut bytes = text.clone().into_bytes();
            bytes[i] ^= 1;
            if let Ok(changed) = String::from_utf8(bytes) {
                assert_eq!(Manifest::read(&changed), None, "changed at {i}");
            }
        }
        assert_eq!(Manifest::read(&(text + "\n")), None);
    }

    /// The checksum does not protect from those who can write one.
    #[test]
    fn paths_that_lead_outside_are_refused() {
        for stored in ["../x", "a/../../x", "/x", "C:/x", "a\\..\\x", "", "a//b", "nul", "x:y"] {
            let mut m = example();
            m.files[0].stored = stored.into();
            assert_eq!(Manifest::read(&m.write()), None, "{stored}");
        }
    }
}
