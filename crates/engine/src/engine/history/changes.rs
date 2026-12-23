//! How many lines a version added and removed.

use diffy::{DiffOptions, Line};

/// The most lines, of both texts together, that are compared one by one. The
/// comparison costs the lines times the differences, and a reader chooses
/// what is compared.
const MAX_COMPARED: usize = 10_000;

/// The lines `after` adds to `before` and the ones it removes. Between two
/// long texts that differ in too many places everything from the first
/// difference to the last counts as replaced.
pub(super) fn line_counts(before: &str, after: &str) -> (usize, usize) {
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    if old.is_empty() || new.is_empty() || old.len() + new.len() > MAX_COMPARED {
        return (new.len(), old.len());
    }
    let (old, new) = (old.concat(), new.concat());
    let mut options = DiffOptions::new();
    options.set_context_len(0);
    let patch = options.create_patch(&old, &new);
    let lines = || patch.hunks().iter().flat_map(|hunk| hunk.lines());
    (
        lines().filter(|l| matches!(l, Line::Insert(_))).count(),
        lines().filter(|l| matches!(l, Line::Delete(_))).count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_counted_as_added_and_removed() {
        assert_eq!(line_counts("", "a\nb\n"), (2, 0));
        assert_eq!(line_counts("a\nb\n", ""), (0, 2));
        assert_eq!(line_counts("a\nb\n", "a\nb\n"), (0, 0));
        assert_eq!(line_counts("a\nb\nc\n", "a\nx\nc\n"), (1, 1));
        assert_eq!(line_counts("a\nb\nc\nd\ne\n", "a\nx\nc\ny\ny\ne\n"), (3, 2));
        assert_eq!(line_counts("a\na\n", "a\na\na\n"), (1, 0));
    }

    #[test]
    fn two_long_texts_with_nothing_in_common_are_counted_at_once() {
        let text = |c: char| -> String { (0..100_000).map(|n| format!("{c}{n}\n")).collect() };
        let started = std::time::Instant::now();
        assert_eq!(line_counts(&text('a'), &text('b')), (100_000, 100_000));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
