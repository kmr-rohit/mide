//! The completion menu's logic: which items match what has been typed, and which one is picked.
//! Drawing and key handling live in the editor.

use mide_lsp::CompletionItem;

/// Rows shown at once.
pub const VISIBLE: usize = 8;
const MAX_SHOWN: usize = 200;

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Should typing, ending in `before_caret` (the line up to the caret), ask for completions?
/// After a member access or path separator, or inside an identifier.
pub fn should_trigger(before_caret: &str) -> bool {
    if before_caret.ends_with("::") || before_caret.ends_with("->") {
        return true;
    }
    if let Some(rest) = before_caret.strip_suffix('.') {
        // "1." is a number being typed and ".." a range.
        return rest.chars().next_back().is_some_and(|c| (is_word(c) && !trailing_number(rest)) || matches!(c, ')' | ']' | '?' | '"'));
    }
    let word: String = before_caret.chars().rev().take_while(|&c| is_word(c)).collect();
    word.chars().next_back().is_some_and(|first| !first.is_numeric())
}

fn trailing_number(s: &str) -> bool {
    s.chars().rev().take_while(|&c| is_word(c)).last().is_some_and(char::is_numeric)
}

/// How well `label` matches `typed`: lower is better, `None` is no match.
fn rank(label: &str, typed: &str) -> Option<u8> {
    if typed.is_empty() || label.starts_with(typed) {
        return Some(0);
    }
    let (l, t) = (label.to_lowercase(), typed.to_lowercase());
    if l.starts_with(&t) {
        return Some(1);
    }
    // Same first letter, the rest in order: "gbd" finds "get_by_id".
    let mut chars = l.chars();
    let mut wanted = t.chars();
    let first = wanted.next()?;
    if chars.next()? != first {
        return None;
    }
    wanted.all(|w| chars.any(|c| c == w)).then_some(2)
}

/// Indices of the items to show for `typed`, best first.
pub fn filter(items: &[CompletionItem], typed: &str) -> Vec<usize> {
    let mut found: Vec<(u8, &str, &str, usize)> =
        items.iter().enumerate().filter_map(|(i, it)| Some((rank(&it.label, typed)?, it.sort_key.as_str(), it.label.as_str(), i))).collect();
    found.sort();
    found.into_iter().take(MAX_SHOWN).map(|f| f.3).collect()
}

#[derive(Debug, Clone)]
pub struct Menu {
    items: Vec<CompletionItem>,
    shown: Vec<usize>,
    pub selected: usize,
    pub top: usize,
    /// Char offset where the word being completed begins.
    pub start: usize,
}

impl Menu {
    /// `None` when there is nothing worth showing.
    pub fn new(items: Vec<CompletionItem>, start: usize, typed: &str) -> Option<Menu> {
        let mut m = Menu { items, shown: Vec::new(), selected: 0, top: 0, start };
        m.refilter(typed).then_some(m)
    }

    /// Narrow to `typed`. False when the menu should close.
    pub fn refilter(&mut self, typed: &str) -> bool {
        self.shown = filter(&self.items, typed);
        self.selected = 0;
        self.top = 0;
        // A single item that is already fully typed offers nothing.
        !(self.shown.is_empty() || (self.shown.len() == 1 && self.items[self.shown[0]].insert_text == typed))
    }

    pub fn step(&mut self, down: bool) {
        let n = self.shown.len();
        self.selected = if down { (self.selected + 1) % n } else { (self.selected + n - 1) % n };
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + VISIBLE {
            self.top = self.selected + 1 - VISIBLE;
        }
    }

    pub fn current(&self) -> &CompletionItem {
        &self.items[self.shown[self.selected]]
    }

    /// The rows on screen: (is selected, item).
    pub fn visible(&self) -> impl Iterator<Item = (bool, &CompletionItem)> {
        self.shown.iter().enumerate().skip(self.top).take(VISIBLE).map(|(i, &ix)| (i == self.selected, &self.items[ix]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, sort: &str) -> CompletionItem {
        CompletionItem { label: label.into(), kind: None, detail: None, insert_text: label.into(), replace: None, sort_key: sort.into() }
    }

    fn labels(m: &Menu) -> Vec<&str> {
        m.visible().map(|(_, i)| i.label.as_str()).collect()
    }

    #[test]
    fn triggers_in_words_and_after_access_but_not_in_numbers_or_space() {
        for yes in ["fo", "self.", "Vec::", "p->", "foo().", "a[0].", "x1.", "let ab"] {
            assert!(should_trigger(yes), "{yes:?}");
        }
        for no in ["", " ", "x = ", "12", "x = 3.", "0..", "(", "a:", "- "] {
            assert!(!should_trigger(no), "{no:?}");
        }
    }

    #[test]
    fn prefix_matches_come_first_then_the_servers_order() {
        let items = vec![item("get_by_id", "1"), item("Gamma", "0"), item("gbd", "9"), item("gb_second", "2"), item("nothing", "0")];
        let m = Menu::new(items, 0, "gb").unwrap();
        assert_eq!(labels(&m), ["gb_second", "gbd", "get_by_id"]);
        assert!(Menu::new(vec![item("abc", "0")], 0, "zz").is_none());
    }

    #[test]
    fn a_fully_typed_only_candidate_closes_the_menu() {
        assert!(Menu::new(vec![item("done", "0")], 0, "done").is_none());
        assert!(Menu::new(vec![item("done", "0")], 0, "do").is_some());
    }

    #[test]
    fn selection_wraps_and_scrolls() {
        let items: Vec<_> = (0..20).map(|i| item(&format!("x{i:02}"), &format!("{i:02}"))).collect();
        let mut m = Menu::new(items, 0, "x").unwrap();
        m.step(false);
        assert_eq!((m.current().label.as_str(), m.top), ("x19", 20 - VISIBLE));
        m.step(true);
        assert_eq!((m.current().label.as_str(), m.top), ("x00", 0));
        for _ in 0..VISIBLE {
            m.step(true);
        }
        assert_eq!(m.top, 1);
        assert!(m.refilter("x1"));
        assert_eq!(m.selected, 0);
    }
}
