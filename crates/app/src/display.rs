//! Which part of which buffer line each screen row shows.
//!
//! Folding hides lines; soft wrap gives a line several rows. Without either, row `i` is line `i`.
//! Folds only store the hidden ranges, so they cost nothing on huge files; wrapping builds a row
//! list and is therefore limited to [`MAX_WRAP_LINES`].

/// Soft wrap is not applied to files with more lines than this.
pub const MAX_WRAP_LINES: usize = 20_000;

/// One screen row: chars `start..end` of `line` (`end == usize::MAX`: to the end of the line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seg {
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub enum Map {
    /// Whole lines, minus the hidden ranges (inclusive, sorted, not overlapping).
    Lines { lines: usize, hidden: Vec<(usize, usize)> },
    Wrapped(Vec<Seg>),
}

impl Default for Map {
    fn default() -> Self {
        Map::Lines { lines: 1, hidden: Vec::new() }
    }
}

impl Map {
    /// `folds` are (header line, last hidden line), in any order; nested and overlapping ones merge.
    /// `wrap` is the width in columns, when wrapping.
    pub fn build(lines: usize, folds: &[(usize, usize)], wrap: Option<usize>, mut text: impl FnMut(usize) -> String) -> Map {
        let mut hidden: Vec<(usize, usize)> =
            folds.iter().filter(|(h, last)| *last > *h && *h + 1 < lines).map(|&(h, last)| (h + 1, last.min(lines - 1))).collect();
        hidden.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(hidden.len());
        for (a, b) in hidden {
            match merged.last_mut() {
                Some(m) if a <= m.1 + 1 => m.1 = m.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        match wrap {
            Some(width) if lines <= MAX_WRAP_LINES => {
                let mut rows = Vec::with_capacity(lines);
                let mut line = 0;
                let mut next = merged.iter().peekable();
                while line < lines {
                    if let Some(&&(a, b)) = next.peek() {
                        if line == a {
                            line = b + 1;
                            next.next();
                            continue;
                        }
                    }
                    let starts = wrap_points(&text(line), width);
                    for (i, &start) in starts.iter().enumerate() {
                        rows.push(Seg { line, start, end: starts.get(i + 1).copied().unwrap_or(usize::MAX) });
                    }
                    line += 1;
                }
                Map::Wrapped(rows)
            }
            _ => Map::Lines { lines, hidden: merged },
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Map::Lines { lines, hidden } => lines - hidden.iter().map(|(a, b)| b - a + 1).sum::<usize>(),
            Map::Wrapped(rows) => rows.len(),
        }
    }

    /// Row `i` (clamped to the last row).
    pub fn seg(&self, i: usize) -> Seg {
        let i = i.min(self.len().saturating_sub(1));
        match self {
            Map::Lines { hidden, .. } => {
                let mut line = i;
                for &(a, b) in hidden {
                    if line < a {
                        break;
                    }
                    line += b - a + 1;
                }
                Seg { line, start: 0, end: usize::MAX }
            }
            Map::Wrapped(rows) => rows[i],
        }
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        match self {
            Map::Lines { hidden, .. } => hidden.iter().any(|&(a, b)| a <= line && line <= b),
            Map::Wrapped(rows) => rows.binary_search_by_key(&line, |s| s.line).is_err(),
        }
    }

    /// The row showing column `col` of `line`; a hidden line gives the row of the fold's header.
    pub fn row_of(&self, line: usize, col: usize) -> usize {
        match self {
            Map::Lines { hidden, .. } => {
                let mut before = 0;
                for &(a, b) in hidden {
                    if line < a {
                        break;
                    }
                    if line <= b {
                        return a - 1 - before;
                    }
                    before += b - a + 1;
                }
                (line - before).min(self.len().saturating_sub(1))
            }
            Map::Wrapped(rows) => rows.partition_point(|s| (s.line, s.start) <= (line, col)).saturating_sub(1),
        }
    }
}

/// Display columns of a char at column `col` (tabs advance to the next stop).
fn advance(c: char, col: usize, tab: usize) -> usize {
    if c == '\t' {
        tab - col % tab
    } else {
        1
    }
}

/// Char offsets where each wrapped row of `text` starts (always beginning with 0), breaking after
/// the last space that fits, or mid-word when a word is longer than the row.
pub fn wrap_points(text: &str, width: usize) -> Vec<usize> {
    let width = width.max(8);
    let chars: Vec<char> = text.chars().collect();
    let mut starts = vec![0];
    let (mut row_start, mut col, mut i, mut space) = (0, 0, 0, None);
    while i < chars.len() {
        let w = advance(chars[i], col, 4);
        if col + w > width && i > row_start {
            let at = space.filter(|&s| s > row_start).unwrap_or(i);
            starts.push(at);
            (row_start, i, col, space) = (at, at, 0, None);
            continue;
        }
        col += w;
        i += 1;
        if chars[i - 1] == ' ' || chars[i - 1] == '\t' {
            space = Some(i);
        }
    }
    starts
}

/// The last line of the indented block that `header` opens, or `None` if the next line with text is
/// not indented deeper. `indent` is `None` for blank lines; trailing blank lines stay visible.
pub fn fold_end(lines: usize, header: usize, mut indent: impl FnMut(usize) -> Option<usize>) -> Option<usize> {
    let base = indent(header)?;
    let mut last = None;
    for i in header + 1..lines {
        match indent(i) {
            Some(n) if n > base => last = Some(i),
            Some(_) => break,
            None => {}
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(m: &Map) -> Vec<(usize, usize)> {
        (0..m.len()).map(|i| (m.seg(i).line, m.seg(i).start)).collect()
    }

    #[test]
    fn folds_hide_lines_and_map_both_ways() {
        let m = Map::build(10, &[(1, 3), (6, 8), (2, 3)], None, |_| String::new());
        assert_eq!(rows(&m).iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1, 4, 5, 6, 9]);
        assert_eq!((m.row_of(4, 0), m.row_of(9, 0)), (2, 5));
        assert_eq!(m.row_of(3, 0), 1, "a hidden line shows as its header");
        assert!(m.is_hidden(7) && !m.is_hidden(6));
        let plain = Map::build(1_000_000, &[], None, |_| unreachable!("unwrapped maps never read text"));
        assert_eq!((plain.len(), plain.row_of(999_999, 5)), (1_000_000, 999_999));
    }

    #[test]
    fn wrapping_breaks_at_spaces_and_splits_long_words() {
        assert_eq!(wrap_points("", 10), [0]);
        assert_eq!(wrap_points("hello brave new world", 10), [0, 6, 16]);
        assert_eq!(wrap_points(&"x".repeat(25), 10), [0, 10, 20]);
        assert_eq!(wrap_points("\t\t\tab", 10), [0, 2], "tabs take four columns");
    }

    #[test]
    fn a_wrapped_map_finds_the_row_of_a_column_and_skips_folds() {
        let text = ["short", "aaaa bbbb cccc dddd", "hidden", "end"];
        let m = Map::build(4, &[(1, 2)], Some(10), |i| text[i].to_owned());
        assert_eq!(rows(&m), [(0, 0), (1, 0), (1, 10), (3, 0)]);
        assert_eq!((m.row_of(1, 9), m.row_of(1, 10), m.row_of(1, 19)), (1, 2, 2));
        assert!(m.is_hidden(2) && !m.is_hidden(3));
    }

    #[test]
    fn fold_blocks_follow_indentation_across_blank_lines() {
        let src = ["fn a() {", "    x", "", "    y", "}", "", "z"];
        let indent = |i: usize| (!src[i].trim().is_empty()).then(|| src[i].len() - src[i].trim_start().len());
        assert_eq!(fold_end(src.len(), 0, indent), Some(3));
        assert_eq!(fold_end(src.len(), 1, indent), None);
        assert_eq!(fold_end(src.len(), 2, indent), None, "a blank line opens nothing");
        assert_eq!(fold_end(src.len(), 4, indent), None);
    }
}
