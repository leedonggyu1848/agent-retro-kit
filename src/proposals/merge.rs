use std::collections::HashSet;
use std::ops::Range;

struct Edit<'a> {
    base: Range<usize>,
    replacement: &'a [&'a str],
}

/// Match every line present on both sides in order. If their order or multiplicity
/// differs, choosing which copy moved, survived or disappeared would be a guess.
fn edits<'a>(base: &[&str], version: &'a [&str]) -> Option<Vec<Edit<'a>>> {
    let base_lines: HashSet<_> = base.iter().copied().collect();
    let version_lines: HashSet<_> = version.iter().copied().collect();
    let mut common_base = base
        .iter()
        .enumerate()
        .filter(|(_, line)| version_lines.contains(**line));
    let mut common_version = version
        .iter()
        .enumerate()
        .filter(|(_, line)| base_lines.contains(**line));
    let mut changes = Vec::new();
    let (mut old, mut new) = (0, 0);
    loop {
        let (old_end, new_end) = match (common_base.next(), common_version.next()) {
            (Some((i, a)), Some((j, b))) if a == b => (i, j),
            (None, None) => (base.len(), version.len()),
            _ => return None,
        };
        if old < old_end || new < new_end {
            changes.push(Edit {
                base: old..old_end,
                replacement: &version[new..new_end],
            });
        }
        if old_end == base.len() {
            return Some(changes);
        }
        old = old_end + 1;
        new = new_end + 1;
    }
}

/// Combine disjoint edits in base coordinates, retaining the original line terminators.
pub(super) fn disjoint_merge(base: &str, current: &str, proposed: &str) -> Option<String> {
    fn lines(text: &str) -> Vec<&str> {
        text.split_inclusive('\n').collect()
    }
    let base = lines(base);
    let current = lines(current);
    let proposed = lines(proposed);
    let mut changes = edits(&base, &current)?;
    changes.extend(edits(&base, &proposed)?);
    changes.sort_unstable_by_key(|edit| (edit.base.start, edit.base.end));

    for pair in changes.windows(2) {
        let left = &pair[0].base;
        let right = &pair[1].base;
        // Adjacent replacements have distinct base lines. An insertion at the
        // boundary of another edit has no intervening line to establish its position.
        if left.end > right.start
            || (left.end == right.start && (left.is_empty() || right.is_empty()))
        {
            return None;
        }
    }

    let mut result = String::new();
    let mut end = 0;
    for edit in changes {
        result.extend(base[end..edit.base.start].iter().copied());
        result.extend(edit.replacement.iter().copied());
        end = edit.base.end;
    }
    result.extend(base[end..].iter().copied());
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::disjoint_merge;

    #[test]
    fn combines_line_edits_in_either_order() {
        for (base, left, right, expected) in [
            ("a\r\nb\r\nc", "A\r\nb\r\nc", "a\r\nB\r\nc", "A\r\nB\r\nc"),
            ("a\nb\n", "a\nb", "A\nb\n", "A\nb"),
            ("a\nb\nc\n", "a\nc\n", "a\nb\nC\n", "a\nC\n"),
            (
                "a\nb\n",
                "start\na\nb\n",
                "a\nb\nend\n",
                "start\na\nb\nend\n",
            ),
            (
                "a\nb\nc\nd\n",
                "A\nb\nc\nD\n",
                "a\nb\nnew\nc\nd\n",
                "A\nb\nnew\nc\nD\n",
            ),
        ] {
            assert_eq!(disjoint_merge(base, left, right).as_deref(), Some(expected));
            assert_eq!(disjoint_merge(base, right, left).as_deref(), Some(expected));
        }
    }

    #[test]
    fn refuses_overlapping_or_ambiguous_changes_in_either_order() {
        for (base, left, right) in [
            ("a\nb\n", "a\n1\nb\n", "a\n2\nb\n"),    // same insertion point
            ("a\nb\n", "a\n", "a\nB\n"),             // deletion and replacement
            ("a\nb\n", "a\nB\n", "a\nB\n"),          // already applied while pending
            ("a\nb\n", "a\nb", "a\nb\nnew\n"),       // insertion at changed EOF
            ("x\nx\ny\n", "x\ny\n", "x\nx\nY\n"),    // ambiguous deletion
            ("a\nb\nc\n", "b\na\nc\n", "a\nb\nC\n"), // reordered common lines
        ] {
            assert!(disjoint_merge(base, left, right).is_none());
            assert!(disjoint_merge(base, right, left).is_none());
        }
    }
}
