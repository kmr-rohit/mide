//! Git conflict markers in a file's text.

use std::ops::Range;

/// One conflicted region, in line numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The whole block, from the `<<<<<<<` line through the `>>>>>>>` line.
    pub lines: Range<usize>,
    /// "Current change": the lines between `<<<<<<<` and `=======` (or the `|||||||` base).
    pub current: Range<usize>,
    /// "Incoming change": the lines between `=======` and `>>>>>>>`.
    pub incoming: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    Current,
    Incoming,
    Both,
}

fn is_marker(line: &str, c: char) -> bool {
    let mut chars = line.chars();
    (0..7).all(|_| chars.next() == Some(c)) && chars.next().is_none_or(|n| n == ' ' || n == '\r')
}

/// Every complete conflict block, in order. Unfinished blocks are ignored.
pub fn find<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Conflict> {
    let mut out = Vec::new();
    let (mut start, mut base, mut middle) = (None, None, None);
    for (i, line) in lines.enumerate() {
        if is_marker(line, '<') {
            (start, base, middle) = (Some(i), None, None);
        } else if start.is_some() && middle.is_none() && is_marker(line, '|') {
            base = Some(i);
        } else if start.is_some() && middle.is_none() && is_marker(line, '=') {
            middle = Some(i);
        } else if let (Some(s), Some(m)) = (start, middle) {
            if is_marker(line, '>') {
                out.push(Conflict { lines: s..i + 1, current: s + 1..base.unwrap_or(m), incoming: m + 1..i });
                (start, base, middle) = (None, None, None);
            }
        }
    }
    out
}

/// The text (with line endings) that replaces the whole block; `lines` are the file's lines
/// split inclusively.
pub fn resolution(lines: &[&str], c: &Conflict, keep: Keep) -> String {
    let take = |r: &Range<usize>| lines[r.clone()].concat();
    match keep {
        Keep::Current => take(&c.current),
        Keep::Incoming => take(&c.incoming),
        Keep::Both => take(&c.current) + &take(&c.incoming),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "a\n<<<<<<< HEAD\nours\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\nz\n<<<<<<< HEAD\n=======\nonly\n>>>>>>> x\n<<<<<<< unfinished\n";

    #[test]
    fn blocks_are_found_with_or_without_a_base_section() {
        let found = find(TEXT.lines());
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], Conflict { lines: 1..8, current: 2..3, incoming: 6..7 });
        assert_eq!(found[1].current, 10..10);
        assert!(find("=======\n>>>>>>> x\n<<<<<<<<<< not a marker".lines()).is_empty());
    }

    #[test]
    fn each_choice_gives_the_replacement_text() {
        let lines: Vec<&str> = TEXT.split_inclusive('\n').collect();
        let c = &find(TEXT.lines())[0];
        assert_eq!(resolution(&lines, c, Keep::Current), "ours\n");
        assert_eq!(resolution(&lines, c, Keep::Incoming), "theirs\n");
        assert_eq!(resolution(&lines, c, Keep::Both), "ours\ntheirs\n");
    }
}
