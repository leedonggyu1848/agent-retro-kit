use std::ops::Range;

use similar::{Algorithm, DiffTag, capture_diff_slices};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Current,
    Proposed,
}

struct Hunk<'a> {
    base: Range<usize>,
    replacement: &'a [&'a str],
    side: Side,
}

impl Hunk<'_> {
    fn overlap_end(&self) -> usize {
        // An append overlaps an edit that removes the newline it needs at EOF.
        self.base.end
            + usize::from(
                self.replacement
                    .last()
                    .is_some_and(|line| !line.ends_with('\n')),
            )
    }
}

/// Merges changes to the base, or returns the conflict regions with diff3 markers.
pub fn merge(base: &str, current: &str, proposed: &str) -> Result<String, String> {
    if current == base || current == proposed {
        return Ok(proposed.to_owned());
    }
    if proposed == base {
        return Ok(current.to_owned());
    }

    let base: Vec<_> = base.split_inclusive('\n').collect();
    let current: Vec<_> = current.split_inclusive('\n').collect();
    let proposed: Vec<_> = proposed.split_inclusive('\n').collect();
    let mut hunks: Vec<_> = changes(&base, &current, Side::Current)
        .chain(changes(&base, &proposed, Side::Proposed))
        .collect();
    // At the same boundary an insertion comes before a replacement starting there.
    hunks.sort_unstable_by_key(|hunk| (hunk.base.start, hunk.base.end));

    let mut merged = String::new();
    let mut conflicts = String::new();
    let mut cursor = 0;
    let mut remaining = hunks.as_slice();
    while let Some(first) = remaining.first() {
        let start = first.base.start;
        let mut end = first.base.end;
        let mut overlap_end = first.overlap_end();
        let mut count = 1;
        // Grow the region through every overlap, including insertions at the same point.
        for next in &remaining[1..] {
            let same_insertion = end == start && next.base == (start..start);
            if next.base.start >= overlap_end && !same_insertion {
                break;
            }
            end = end.max(next.base.end);
            overlap_end = overlap_end.max(next.overlap_end());
            count += 1;
        }
        let (region, rest) = remaining.split_at(count);
        remaining = rest;

        merged.extend(base[cursor..start].iter().copied());
        cursor = end;
        let original = base[start..end].concat();
        let current = render(&base, start..end, region, Side::Current);
        let proposed = render(&base, start..end, region, Side::Proposed);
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
) -> impl Iterator<Item = Hunk<'a>> {
    capture_diff_slices(Algorithm::Myers, base, changed)
        .into_iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .map(move |op| Hunk {
            base: op.old_range(),
            replacement: &changed[op.new_range()],
            side,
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
    fn merges_non_overlapping_edits() {
        assert_eq!(merge("a\nb\nc\n", "A\nb\nc\n", "a\nB\n").unwrap(), "A\nB\n");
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
            merge("a\nb\nc\nd\ne\n", "a\nd\ne\n", "a\nx\nb\nc\nD\ne\n").unwrap(),
            "a\nx\nD\ne\n"
        );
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
        assert_eq!(
            merge("middle\n", "MIDDLE\n", "start\nmiddle\nend\n").unwrap(),
            "start\nMIDDLE\nend\n"
        );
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
        assert_eq!(merge("a\nb\n", "A\nb\n", "a\nb").unwrap(), "A\nb");
        assert_eq!(merge("a\nb", "a\nb\n", "A\nb").unwrap(), "A\nb\n");
        assert_eq!(
            merge("a\r\nb\r\n", "A\r\nb\r\n", "a\r\nb").unwrap(),
            "A\r\nb"
        );
        assert_eq!(
            merge("a\nb\n", "a\nb", "a\nb\nc\n").unwrap_err(),
            "<<<<<<< current target\nb\n\\ No newline at end of file\n\
             ||||||| base\nb\n=======\nb\nc\n>>>>>>> proposal\n"
        );
    }
}
