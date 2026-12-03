//! Incremental document sync: the one range that turns the text a server has into the new text.

use crate::types::{Position, Range};

/// `(range in old, replacement)` such that splicing the replacement over the range gives `new`.
/// `None` when the texts are equal. One range covering everything that differs.
pub fn change(old: &str, new: &str) -> Option<(Range, String)> {
    if old == new {
        return None;
    }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) || inside_crlf(a, start) || inside_crlf(b, start) {
        start -= 1;
    }
    let max = a.len().min(b.len()) - start;
    let mut tail = a.iter().rev().zip(b.iter().rev()).take(max).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(a.len() - tail) || !new.is_char_boundary(b.len() - tail) || inside_crlf(a, a.len() - tail) || inside_crlf(b, b.len() - tail) {
        tail -= 1;
    }
    let (old_end, new_end) = (a.len() - tail, b.len() - tail);
    let from = position(old, start);
    let to = position(old, old_end);
    Some((Range { start: from, end: to }, new[start..new_end].to_owned()))
}

/// Between the `\r` and the `\n` of a CRLF there is no LSP position.
fn inside_crlf(t: &[u8], i: usize) -> bool {
    i > 0 && i < t.len() && t[i - 1] == b'\r' && t[i] == b'\n'
}

/// The LSP position of byte offset `at` (lines end at `\n`, `\r\n` or a lone `\r`; columns in UTF-16).
pub fn position(text: &str, at: usize) -> Position {
    let b = text.as_bytes();
    let (mut line, mut line_start) = (0u32, 0usize);
    for i in 0..at {
        if b[i] == b'\n' || (b[i] == b'\r' && b.get(i + 1) != Some(&b'\n')) {
            line += 1;
            line_start = i + 1;
        }
    }
    let character = text[line_start..at].chars().map(char::len_utf16).sum::<usize>() as u32;
    Position { line, character }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offset(text: &str, p: Position) -> usize {
        (0..=text.len()).find(|&i| text.is_char_boundary(i) && !inside_crlf(text.as_bytes(), i) && position(text, i) == p).expect("a real position")
    }

    fn check(old: &str, new: &str) {
        let Some((r, text)) = change(old, new) else {
            assert_eq!(old, new);
            return;
        };
        let (a, b) = (offset(old, r.start), offset(old, r.end));
        let mut applied = old.to_owned();
        applied.replace_range(a..b, &text);
        assert_eq!(applied, new, "{old:?} -> {new:?} via {r:?} {text:?}");
    }

    #[test]
    fn every_pair_of_samples_round_trips() {
        let samples = ["", "a", "ab", "ba", "aaa", "a\nb", "a\n\nb", "a\r\nb", "a\rb", "a\r\n\r\nb", "é", "è", "a😀b", "a😁b", "😀😀", "fn x() {\n    1\n}\n", "fn x() {\n    12\n}\n"];
        for old in samples {
            for new in samples {
                check(old, new);
            }
        }
    }

    #[test]
    fn typing_sends_just_the_typed_text() {
        let (r, text) = change("let a = 1;\nlet b = 2;\n", "let a = 1;\nlet bc = 2;\n").unwrap();
        assert_eq!(text, "c");
        assert_eq!((r.start, r.end), (Position { line: 1, character: 5 }, Position { line: 1, character: 5 }));
        assert!(change("same", "same").is_none());
    }
}
