//! The state of all consoles as text, one line for each.

use nxbridge_core::tls::Fingerprint;

use crate::{Overview, Problem, Status};

const PROBLEMS: [(&str, Problem); 7] = [
    ("starting", Problem::Starting),
    ("nothing-paired", Problem::NothingPaired),
    ("not-found", Problem::NotFound),
    ("unreachable", Problem::Unreachable),
    ("refused", Problem::Refused),
    ("no-winfsp", Problem::NoWinFsp),
    ("no-letter", Problem::NoLetter),
];

fn words_of(problem: &Problem) -> String {
    match PROBLEMS.iter().find(|(_, p)| p == problem) {
        Some((word, _)) => (*word).into(),
        None => {
            let Problem::Other(why) = problem else { unreachable!("all others are listed") };
            format!("other {}", why.replace(['\r', '\n'], " "))
        }
    }
}

fn problem_of(words: &str) -> Problem {
    let known = PROBLEMS.iter().find(|(word, _)| *word == words);
    known.map_or_else(
        || Problem::Other(words.strip_prefix("other ").unwrap_or(words).into()),
        |(_, problem)| problem.clone(),
    )
}

pub fn fingerprint_of(hex: &str) -> Option<Fingerprint> {
    let mut bytes = [0; 32];
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(Fingerprint(bytes))
}

pub fn write(overview: &Overview) -> String {
    let mut text = String::new();
    if let Some(problem) = &overview.problem {
        text += &format!("- {}\n", words_of(problem));
    }
    for (console, status) in &overview.consoles {
        text += &match status {
            Status::Connected(place) => format!("{console:?} connected {place}\n"),
            Status::Waiting(problem) => format!("{console:?} {}\n", words_of(problem)),
        };
    }
    text
}

/// Skips lines that make no sense.
pub fn read(text: &str) -> Overview {
    let mut overview = Overview::default();
    for (who, words) in text.lines().filter_map(|line| line.split_once(' ')) {
        if who == "-" {
            overview.problem = Some(problem_of(words));
        } else if let Some(console) = fingerprint_of(who) {
            let status = match words.strip_prefix("connected ") {
                Some(place) => Status::Connected(place.into()),
                None => Status::Waiting(problem_of(words)),
            };
            overview.consoles.push((console, status));
        }
    }
    overview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_read_as_it_was_written() {
        let mut overview = Overview { problem: Some(Problem::Other("a b".into())), consoles: Vec::new() };
        overview.consoles.push((Fingerprint([0xa5; 32]), Status::Connected("N:".into())));
        for (i, (_, problem)) in PROBLEMS.iter().enumerate() {
            overview.consoles.push((Fingerprint([i as u8; 32]), Status::Waiting(problem.clone())));
        }
        assert_eq!(read(&write(&overview)), overview);
        assert_eq!(read(&write(&Overview::default())), Overview::default());
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let long = "\u{e9}".repeat(32);
        assert_eq!(read(&format!("\n \nabc connected N:\n{long} connected N:\n-")), Overview::default());
    }
}
