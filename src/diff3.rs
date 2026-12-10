use std::ops::Range;

use similar::algorithms::{Capture, Replace, diff_slices};
use similar::{Algorithm, DiffTag};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Current,
    Proposed,
}

#[derive(Clone, Copy)]
enum Direction {
    FromBase,
    ToBase,
}

struct Hunk<'a> {
    base: Range<usize>,
    replacement: &'a [&'a str],
    side: Side,
}

/// Merges changes to the base, or returns the conflict regions with diff3 markers.
pub fn merge(base: &str, current: &str, proposed: &str) -> Result<String, String> {
    if current == base || current == proposed {
        return Ok(proposed.to_owned());
    }
    if proposed == base {
        return Ok(current.to_owned());
    }

    let base_lines: Vec<_> = base.split_inclusive('\n').collect();
    let current_lines: Vec<_> = current.split_inclusive('\n').collect();
    let proposed_lines: Vec<_> = proposed.split_inclusive('\n').collect();
    let hunks = sorted_hunks(
        &base_lines,
        &current_lines,
        &proposed_lines,
        Direction::FromBase,
    );
    let result = merge_hunks(&base_lines, &hunks);
    let Err(conflicts) = result else {
        return result;
    };

    // The opposite alignment can reveal a shared insertion hidden inside a replacement.
    let alternate = sorted_hunks(
        &base_lines,
        &current_lines,
        &proposed_lines,
        Direction::ToBase,
    );
    let shared_insertion = alternate.windows(2).any(|pair| {
        let first = &pair[0];
        let second = &pair[1];
        first.base.is_empty()
            && first.base == second.base
            && first.side != second.side
            && first.replacement == second.replacement
    });
    if shared_insertion
        && let Ok(merged) = merge_hunks(&base_lines, &alternate)
        && (merged == current || merged == proposed)
    {
        return Ok(merged);
    }
    Err(conflicts)
}

fn sorted_hunks<'a>(
    base: &[&str],
    current: &'a [&'a str],
    proposed: &'a [&'a str],
    direction: Direction,
) -> Vec<Hunk<'a>> {
    let mut hunks: Vec<_> = changes(base, current, Side::Current, direction)
        .chain(changes(base, proposed, Side::Proposed, direction))
        .collect();
    // At the same boundary an insertion comes before a replacement starting there.
    hunks.sort_unstable_by_key(|hunk| (hunk.base.start, hunk.base.end));
    hunks
}

fn merge_hunks(base: &[&str], mut remaining: &[Hunk<'_>]) -> Result<String, String> {
    let mut merged = String::new();
    let mut conflicts = String::new();
    let mut cursor = 0;
    while let Some(first) = remaining.first() {
        let start = first.base.start;
        let mut end = first.base.end;
        let mut count = 1;
        // Group touching edits because repeated lines can shift where a diff places an edit.
        for next in &remaining[1..] {
            if next.base.start > end {
                break;
            }
            end = end.max(next.base.end);
            count += 1;
        }
        let (region, rest) = remaining.split_at(count);
        remaining = rest;

        merged.extend(base[cursor..start].iter().copied());
        cursor = end;
        let original = base[start..end].concat();
        let current = render(base, start..end, region, Side::Current);
        let proposed = render(base, start..end, region, Side::Proposed);
        if current == original || current == proposed {
            merged.push_str(&proposed);
        } else if proposed == original {
            merged.push_str(&current);
        } else {
            conflict_section(&mut conflicts, "<<<<<<< current target\n", &current);
            conflict_section(&mut conflicts, "||||||| base\n", &original);
            conflict_section(&mut conflicts, "=======\n", &proposed);
            conflicts.push_str(">>>>>>> proposal\n");
        }
    }
    if conflicts.is_empty() {
        merged.extend(base[cursor..].iter().copied());
        Ok(merged)
    } else {
        Err(conflicts)
    }
}

fn changes<'a>(
    base: &[&str],
    changed: &'a [&'a str],
    side: Side,
    direction: Direction,
) -> impl Iterator<Item = Hunk<'a>> {
    // similar 2.7's Compact hook can misplace changes around repeated lines.
    let mut capture = Replace::new(Capture::new());
    let (old, new) = match direction {
        Direction::FromBase => (base, changed),
        Direction::ToBase => (changed, base),
    };
    diff_slices(Algorithm::Myers, &mut capture, old, new).unwrap();
    capture
        .into_inner()
        .into_ops()
        .into_iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .map(move |op| {
            let (_, old, new) = op.as_tag_tuple();
            let (base, replacement) = match direction {
                Direction::FromBase => (old, new),
                Direction::ToBase => (new, old),
            };
            Hunk {
                base,
                replacement: &changed[replacement],
                side,
            }
        })
}

fn render(base: &[&str], range: Range<usize>, hunks: &[Hunk<'_>], side: Side) -> String {
    let mut text = String::new();
    let mut cursor = range.start;
    for hunk in hunks.iter().filter(|hunk| hunk.side == side) {
        text.extend(base[cursor..hunk.base.start].iter().copied());
        text.extend(hunk.replacement.iter().copied());
        cursor = hunk.base.end;
    }
    text.extend(base[cursor..range.end].iter().copied());
    text
}

fn conflict_section(output: &mut String, marker: &str, text: &str) {
    output.push_str(marker);
    output.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        output.push_str("\n\\ No newline at end of file\n");
    }
}

#[cfg(test)]
mod tests {
    use super::merge;

    #[test]
    fn keeps_inserted_lines_in_order_before_an_unchanged_anchor() {
        let base = "HEAD\nc\nb\nANCHOR\n";
        let current = "HEAD\nb\nb\nz\nANCHOR\n";
        let proposed = "HEAD\nc\nb\nANCHOR\nEND\n";
        assert_eq!(
            merge(base, current, proposed).unwrap(),
            format!("{current}END\n")
        );
    }

    #[test]
    fn keeps_hunk_ranges_in_order_around_repeated_lines() {
        let base = "HEAD\nc\nc\na\nb\nANCHOR\n";
        let current = "HEAD\na\na\ny\nb\nANCHOR\n";
        let proposed = "HEAD\nc\nc\na\nb\nANCHOR\nEND\n";
        assert_eq!(
            merge(base, current, proposed).unwrap(),
            format!("{current}END\n")
        );
    }

    #[test]
    fn append_after_an_unchanged_anchor_preserves_every_prior_edit() {
        let mut prefixes = vec![String::new()];
        for _ in 0..3 {
            prefixes = prefixes
                .iter()
                .flat_map(|prefix| ["", "a\n", "b\n", "c\n"].map(|line| format!("{prefix}{line}")))
                .collect();
        }
        for prefix in &prefixes {
            let base = format!("HEAD\n{prefix}ANCHOR\n");
            let proposed = format!("{base}END\n");
            for current_prefix in &prefixes {
                let current = format!("HEAD\n{current_prefix}ANCHOR\n");
                assert_eq!(
                    merge(&base, &current, &proposed).unwrap(),
                    format!("{current}END\n")
                );
            }
        }
    }

    #[test]
    fn shared_insertion_touching_a_replacement_is_applied_once() {
        assert_eq!(
            merge("a\na\nd\n", "z\na\na\nd\n", "z\na\ny\nd\n").unwrap(),
            "z\na\ny\nd\n"
        );
        assert_eq!(
            merge("a\na\nd\n", "z\na\ny\nd\n", "z\na\na\nd\n").unwrap(),
            "z\na\ny\nd\n"
        );
    }

    #[test]
    fn deletion_of_a_repeated_line_keeps_the_other_copy() {
        assert_eq!(
            merge("c\nd\nd\nb\nc\n", "z\nc\nd\nb\nc\n", "c\nd\nb\nb\ny\nc").unwrap(),
            "z\nc\nd\nb\nb\ny\nc"
        );
    }

    #[test]
    fn merges_non_overlapping_edits() {
        assert_eq!(
            merge("a\nb\nc\nd\n", "A\nb\nc\nd\n", "a\nb\nC\n").unwrap(),
            "A\nb\nC\n"
        );
    }

    #[test]
    fn conflicts_when_different_edits_touch() {
        assert_eq!(
            merge("a\nb\n", "A\nb\n", "a\nB\n").unwrap_err(),
            "<<<<<<< current target\nA\nb\n||||||| base\na\nb\n=======\na\nB\n>>>>>>> proposal\n"
        );
    }

    #[test]
    fn an_alternate_alignment_without_a_shared_insertion_keeps_the_conflict() {
        assert!(merge("b\nc\n", "z\nc\nb\n", "b\n").is_err());
    }

    #[test]
    fn applies_identical_edits_once() {
        assert_eq!(
            merge("a\nb\nc\n", "A\nb\nC\n", "A\nb\nc\n").unwrap(),
            "A\nb\nC\n"
        );
        assert_eq!(
            merge("a\nb\n", "start\na\nB\n", "start\na\nb\n").unwrap(),
            "start\na\nB\n"
        );
    }

    #[test]
    fn reports_all_conflicts_without_unchanged_lines() {
        assert_eq!(
            merge("a\nb\nc\n", "A\nb\nC\n", "1\nb\n3\n").unwrap_err(),
            "<<<<<<< current target\nA\n||||||| base\na\n=======\n1\n>>>>>>> proposal\n\
             <<<<<<< current target\nC\n||||||| base\nc\n=======\n3\n>>>>>>> proposal\n"
        );
    }

    #[test]
    fn groups_overlaps_across_multiple_hunks() {
        assert_eq!(
            merge("a\nb\nc\nd\ne\n", "a\ne\n", "a\nB\nc\nD\ne\n").unwrap_err(),
            "<<<<<<< current target\n||||||| base\nb\nc\nd\n=======\nB\nc\nD\n>>>>>>> proposal\n"
        );
    }

    #[test]
    fn merges_insertions_at_start_and_end() {
        assert_eq!(
            merge("middle\n", "start\nmiddle\n", "middle\nend\n").unwrap(),
            "start\nmiddle\nend\n"
        );
        assert!(merge("middle\n", "MIDDLE\n", "start\nmiddle\nend\n").is_err());
        assert!(merge("middle\n", "one\nmiddle\n", "two\nmiddle\n").is_err());
    }

    #[test]
    fn handles_empty_files() {
        assert_eq!(merge("", "", "").unwrap(), "");
        assert_eq!(merge("", "new\n", "").unwrap(), "new\n");
        assert_eq!(merge("old\n", "", "").unwrap(), "");
        assert!(merge("old\n", "", "new\n").is_err());
        assert!(merge("", "one\n", "two\n").is_err());
    }

    #[test]
    fn preserves_trailing_newline_changes() {
        assert_eq!(
            merge("a\nb\nc\n", "A\nb\nc\n", "a\nb\nc").unwrap(),
            "A\nb\nc"
        );
        assert_eq!(
            merge("a\nb\nc", "a\nb\nc\n", "A\nb\nc").unwrap(),
            "A\nb\nc\n"
        );
        assert_eq!(
            merge("a\r\nb\r\nc\r\n", "A\r\nb\r\nc\r\n", "a\r\nb\r\nc").unwrap(),
            "A\r\nb\r\nc"
        );
        assert_eq!(
            merge("a\nb\n", "a\nb", "a\nb\nc\n").unwrap_err(),
            "<<<<<<< current target\nb\n\\ No newline at end of file\n\
             ||||||| base\nb\n=======\nb\nc\n>>>>>>> proposal\n"
        );
    }
}
