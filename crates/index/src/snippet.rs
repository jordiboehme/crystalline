//! The snippet window both search backends cut around the first matching term,
//! and the lead a hit without a match shows. One copy, read by the engram search
//! on either backend and by the Reflection's text search.

use crystalline_core::frontmatter::{frontmatter_block, split_frontmatter};
use crystalline_core::parse::parse_heading;

const SNIPPET_MARGIN: usize = 70;
const SNIPPET_LEAD: usize = 200;

pub(crate) fn lead(text: &str) -> String {
    let collapsed = collapse_ws(text);
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= SNIPPET_LEAD {
        chars.into_iter().collect()
    } else {
        let head: String = chars.into_iter().take(SNIPPET_LEAD).collect();
        format!("{head}...")
    }
}

/// The lead of an engram's own text: without the frontmatter a draft row
/// holds, because it holds the whole file, and without a `# ` heading at the
/// top that only repeats the title, which every row shows beside the lead.
/// Text that is nothing but that heading keeps it.
pub(crate) fn engram_lead(content: &str, title: &str) -> String {
    let text = without_frontmatter(content).trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let body = match parse_heading(first) {
        Some((1, heading)) if same_letters(&heading, title) => rest,
        _ => text,
    };
    let kept = [body, text]
        .into_iter()
        .find(|part| !part.trim().is_empty())
        .unwrap_or(content);
    lead(kept)
}

/// `content` after the frontmatter block it starts with. Text between two
/// rules that names no frontmatter key is markdown and stays.
fn without_frontmatter(content: &str) -> &str {
    let Some(parts) = split_frontmatter(content) else {
        return content;
    };
    // `frontmatter_block` takes no comment line, a real frontmatter may.
    let keys: Vec<&str> = parts
        .yaml
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    match frontmatter_block(&keys.join("\n")) {
        Some(_) => parts.body,
        None => content,
    }
}

/// Whether two titles are the same when case and spaces do not count.
fn same_letters(a: &str, b: &str) -> bool {
    let letters = |text: &str| -> String {
        text.split_whitespace()
            .flat_map(str::chars)
            .flat_map(char::to_lowercase)
            .collect()
    };
    letters(a) == letters(b)
}

pub(crate) fn make_snippet(text: &str, terms: &[String]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let pos = terms.iter().filter_map(|t| find_ci(&chars, t)).min();
    let Some(pos) = pos else {
        return lead(text);
    };
    let start = pos.saturating_sub(SNIPPET_MARGIN);
    let end = (pos + SNIPPET_MARGIN * 2).min(chars.len());
    let window: String = chars[start..end].iter().collect();
    let window = collapse_ws(&window);
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(window.trim());
    if end < chars.len() {
        out.push_str("...");
    }
    out
}

/// Where `needle_lower` first starts in `haystack`, as a char index. The
/// haystack is folded with Unicode `to_lowercase`, char by char, the way the
/// callers fold their terms, so a non-ASCII term in another case (`über`
/// against `Über`) is found too. A char that folds to several (`İ`) maps every
/// one of them back to its own position.
fn find_ci(haystack: &[char], needle_lower: &str) -> Option<usize> {
    let needle: Vec<char> = needle_lower.chars().collect();
    let folded: Vec<(char, usize)> = haystack
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.to_lowercase().map(move |l| (l, i)))
        .collect();
    if needle.is_empty() || needle.len() > folded.len() {
        return None;
    }
    (0..=folded.len() - needle.len())
        .find(|&i| (0..needle.len()).all(|j| folded[i + j].0 == needle[j]))
        .map(|i| folded[i].1)
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_centres_on_the_first_term_and_marks_what_it_cut() {
        let text = format!("{} needle {}", "a ".repeat(100), "b ".repeat(100));
        let snippet = make_snippet(&text, &["needle".to_string()]);
        assert!(
            snippet.starts_with("...") && snippet.ends_with("...") && snippet.contains("needle"),
            "{snippet}"
        );
        assert_eq!(
            make_snippet("short text", &["absent".to_string()]),
            lead("short text")
        );
    }
    #[test]
    fn a_non_ascii_term_in_another_case_still_centres_the_window() {
        let text = format!("{} Über den Wolken {}", "a ".repeat(100), "b ".repeat(100));
        let snippet = make_snippet(&text, &["über".to_string()]);
        assert!(
            snippet.starts_with("...") && snippet.contains("Über den Wolken"),
            "{snippet}"
        );
        // A char that folds to two (`İ`) does not shift the window: a
        // position counted in folded chars would start it past the term.
        let text = format!("{}needle {}", "\u{130}".repeat(100), "b ".repeat(100));
        let snippet = make_snippet(&text, &["needle".to_string()]);
        assert!(snippet.contains("needle"), "{snippet}");
    }

    const DRAFT: &str = "---\ntype: engram\ntitle: Night Shift\n# a note\nstatus: stable\n---\n\n# Night Shift\n\nThe crew checks the pumps.\n";

    #[test]
    fn the_lead_starts_after_a_heading_that_is_the_title() {
        for content in [
            "# Night Shift\n\nThe crew checks.",
            "\n\n#  night   SHIFT  ##\r\nThe crew checks.",
        ] {
            assert_eq!(engram_lead(content, "Night Shift"), "The crew checks.");
        }
    }

    #[test]
    fn the_lead_keeps_every_other_heading() {
        for (content, want) in [
            ("# Pumps\n\nText.", "# Pumps Text."),
            ("## Night Shift\n\nText.", "## Night Shift Text."),
            (
                "# Night Shift\n\n# Night Shift\n\nText.",
                "# Night Shift Text.",
            ),
            (
                "Intro.\n\n# Night Shift\n\nText.",
                "Intro. # Night Shift Text.",
            ),
        ] {
            assert_eq!(engram_lead(content, "Night Shift"), want);
        }
    }

    #[test]
    fn the_lead_skips_a_frontmatter_block_with_either_line_ending() {
        let want = "The crew checks the pumps.";
        assert_eq!(engram_lead(DRAFT, "Night Shift"), want);
        assert_eq!(
            engram_lead(&DRAFT.replace('\n', "\r\n"), "Night Shift"),
            want
        );
    }

    #[test]
    fn the_lead_keeps_rules_and_a_block_that_never_ends() {
        for (content, want) in [
            ("One.\n\n---\n\nTwo.", "One. --- Two."),
            ("---\n\nOne.\n\n---\n\nTwo.", "--- One. --- Two."),
            ("---\nNote: one\n---\nTwo.", "--- Note: one --- Two."),
            ("---\ntype: engram\nNo end.", "--- type: engram No end."),
        ] {
            assert_eq!(engram_lead(content, "Night Shift"), want);
        }
    }

    #[test]
    fn the_lead_of_a_file_with_only_a_heading_is_the_heading() {
        assert_eq!(
            engram_lead("# Night Shift\n\n", "Night Shift"),
            "# Night Shift"
        );
        let only = "---\ntype: engram\nstatus: stable\n---\n\n# Night Shift\n";
        assert_eq!(engram_lead(only, "Night Shift"), "# Night Shift");
        assert_eq!(engram_lead("", "Night Shift"), "");
    }

    #[test]
    fn the_lead_cuts_between_characters() {
        let content = format!("# Über\n\n{}", "ä".repeat(300));
        assert_eq!(
            engram_lead(&content, "über"),
            format!("{}...", "ä".repeat(200))
        );
    }
}
