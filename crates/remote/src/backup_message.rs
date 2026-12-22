//! The message of a backup commit: its first line, and below it who edited
//! each page the commit changes. The history of a page reads the names back
//! from there.
//!
//! Everyone who can read the repository reads the message, so a caller hands
//! over names made for showing, never a login or an address. What is written
//! here is text and no proof: whoever can push to the branch can write any
//! name.

use std::collections::{BTreeMap, BTreeSet};

/// The name of an editor nobody can name.
pub const SOMEONE: &str = "Someone";

/// The line the names follow.
const HEADING: &str = "Edited by:";

/// Between a page's path and its names.
const SEPARATOR: &str = ": ";

/// The longest message, in bytes. GitHub takes longer ones, but sends each
/// message whole with every list of commits, and a first backup can name
/// hundreds of pages.
const MAX_BYTES: usize = 32 * 1024;

/// `name` as it stands on a line: one run of text that cannot end the line,
/// start another name or read as a page's path. Line breaks, control
/// characters, commas and the invisible characters that turn or hide text
/// become spaces, and a word loses the colon at its end, which would look
/// like the end of a path. A name with nothing left is [`SOMEONE`].
pub fn clean_name(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| match c {
            ',' => ' ',
            c if c.is_control() || breaks_line(c) || is_invisible(c) => ' ',
            c => c,
        })
        .collect();
    let words: Vec<&str> = spaced
        .split_whitespace()
        .map(|word| word.trim_end_matches(':'))
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        SOMEONE.to_string()
    } else {
        words.join(" ")
    }
}

/// `subject`, and below it one line for each page (by its path in the
/// repository) with who edited it. Only the subject when there is nobody to
/// name.
///
/// A path with a line break is left out, because its rest would be a line of
/// its own. So is each line that would make the message longer than
/// 32 KiB; such a page then shows no name for this commit.
pub fn compose(subject: &str, editors: &BTreeMap<String, Vec<String>>) -> String {
    let mut message = format!("{subject}\n\n{HEADING}");
    let bare = message.len();
    for (path, names) in editors {
        if names.is_empty() || path.chars().any(breaks_line) {
            continue;
        }
        let names: BTreeSet<String> = names.iter().map(|name| clean_name(name)).collect();
        let names: Vec<String> = names.into_iter().collect();
        let line = format!("\n{path}{SEPARATOR}{}", names.join(", "));
        if message.len() + line.len() <= MAX_BYTES {
            message.push_str(&line);
        }
    }
    if message.len() == bare {
        return subject.to_string();
    }
    message
}

/// The names [`compose`] wrote for the page at `repo_path`; empty when
/// `message` has no line for it.
pub fn editors_of(message: &str, repo_path: &str) -> Vec<String> {
    message
        .lines()
        .skip_while(|line| *line != HEADING)
        .skip(1)
        // A path can hold the separator and a name cannot, so the last one
        // ends the path.
        .filter_map(|line| line.rsplit_once(SEPARATOR))
        .find(|(path, _)| *path == repo_path)
        .map(|(_, names)| names.split(", ").map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether a reader of the message may start a new line at `c`.
fn breaks_line(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether `c` prints as nothing: the soft hyphen, the zero-width characters,
/// the direction marks and overrides and the like. They can hide a name or
/// show it backwards.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{61C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editors(rows: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        rows.iter()
            .map(|(path, names)| {
                let names = names.iter().map(|n| n.to_string()).collect();
                (path.to_string(), names)
            })
            .collect()
    }

    #[test]
    fn one_line_per_page_below_the_subject() {
        let message = compose(
            "Back up the Reflection of eng",
            &editors(&[
                ("reflections/b.md", &["Jordi", "Anna", "Jordi"]),
                ("reflections/a.md", &["claude-code/2.0"]),
            ]),
        );
        assert_eq!(
            message,
            "Back up the Reflection of eng\n\nEdited by:\nreflections/a.md: claude-code/2.0\nreflections/b.md: Anna, Jordi"
        );
        assert_eq!(editors_of(&message, "reflections/b.md"), ["Anna", "Jordi"]);
        assert_eq!(
            editors_of(&message, "reflections/a.md"),
            ["claude-code/2.0"]
        );
        assert!(editors_of(&message, "reflections/c.md").is_empty());
        assert!(editors_of(&message, "a.md").is_empty());
    }

    #[test]
    fn without_editors_there_is_only_the_subject() {
        assert_eq!(compose("Back up", &BTreeMap::new()), "Back up");
        assert_eq!(compose("Back up", &editors(&[("a.md", &[])])), "Back up");
        assert!(editors_of("Back up", "a.md").is_empty());
        assert!(editors_of("", "a.md").is_empty());
    }

    #[test]
    fn a_hostile_name_stays_one_name_on_its_line() {
        for (raw, shown) in [
            ("Eve\nreflections/b.md: Anna", "Eve reflections/b.md Anna"),
            ("Eve\r\nCo-authored-by: x", "Eve Co-authored-by x"),
            ("Eve\u{2028}b.md: Anna", "Eve b.md Anna"),
            ("Eve\u{2029}\u{85}\u{0b}\u{0c}x", "Eve x"),
            ("Eve, Anna", "Eve Anna"),
            ("\u{202e}annA\u{202c}", "annA"),
            ("a:: b :", "a b"),
            ("Bob: the builder", "Bob the builder"),
            (" \t ", SOMEONE),
            ("\u{200b}\u{feff}", SOMEONE),
            (",", SOMEONE),
            ("", SOMEONE),
        ] {
            assert_eq!(clean_name(raw), shown, "{raw:?}");
            let message = compose(
                "Back up",
                &editors(&[("reflections/a.md", &[raw]), ("reflections/b.md", &["Bo"])]),
            );
            assert_eq!(message.lines().count(), 5, "{message}");
            assert_eq!(editors_of(&message, "reflections/a.md"), [shown]);
            assert_eq!(editors_of(&message, "reflections/b.md"), ["Bo"]);
        }
    }

    #[test]
    fn a_path_that_holds_the_separator_matches_only_its_own_line() {
        let message = compose(
            "Back up",
            &editors(&[
                ("reflections/a", &["Anna"]),
                ("reflections/a: b.md", &["Bo"]),
                ("reflections/a: b.md: c.md", &["Cy: the third"]),
            ]),
        );
        assert_eq!(editors_of(&message, "reflections/a"), ["Anna"]);
        assert_eq!(editors_of(&message, "reflections/a: b.md"), ["Bo"]);
        assert_eq!(
            editors_of(&message, "reflections/a: b.md: c.md"),
            ["Cy the third"]
        );
        let only_the_longer = compose("Back up", &editors(&[("a.md: b.md", &["Bo"])]));
        assert!(editors_of(&only_the_longer, "a.md").is_empty());
    }

    #[test]
    fn a_path_with_a_line_break_is_left_out() {
        for path in ["a\nb.md", "a\rb.md", "a\u{2028}b.md", "a\u{85}b.md"] {
            let message = compose("Back up", &editors(&[(path, &["Eve"]), ("c.md", &["Cy"])]));
            assert_eq!(message, "Back up\n\nEdited by:\nc.md: Cy");
            assert_eq!(compose("Back up", &editors(&[(path, &["Eve"])])), "Back up");
        }
    }

    #[test]
    fn only_a_line_below_the_heading_names_an_editor() {
        assert!(editors_of("a.md: Eve\n\nEdited by:\nb.md: Bo", "a.md").is_empty());
        assert!(editors_of("Back up\n\na.md: Eve", "a.md").is_empty());
    }

    #[test]
    fn a_long_message_leaves_out_whole_lines() {
        let many: BTreeMap<String, Vec<String>> = (0..5000)
            .map(|n| (format!("reflections/{n:04}.md"), vec!["Anna".to_string()]))
            .collect();
        let message = compose("Back up", &many);
        assert!(message.len() <= MAX_BYTES, "{}", message.len());
        assert!(message.len() > MAX_BYTES - 100, "{}", message.len());
        assert!(message.lines().skip(3).all(|l| l.ends_with(".md: Anna")));
        assert_eq!(editors_of(&message, "reflections/0000.md"), ["Anna"]);
        assert!(editors_of(&message, "reflections/4999.md").is_empty());
    }
}
