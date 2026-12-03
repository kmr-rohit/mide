//! Finding a clickable URL or file reference in a line of terminal output.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Url(String),
    /// A path as printed, with the 1-based line and column if it named them.
    File { path: String, line: Option<usize>, column: Option<usize> },
}

fn is_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '\0')
}

/// The link covering column `col` of a line given as one char per column.
pub fn link_at(line: &[char], col: usize) -> Option<Link> {
    if col >= line.len() || is_break(line[col]) {
        return None;
    }
    let start = line[..col].iter().rposition(|&c| is_break(c)).map_or(0, |i| i + 1);
    let end = line[col..].iter().position(|&c| is_break(c)).map_or(line.len(), |i| col + i);
    let token: String = line[start..end].iter().collect();
    parse(token.trim_end_matches(['.', ':', '!', '?']))
}

fn parse(token: &str) -> Option<Link> {
    if let Some(i) = token.find("https://").or_else(|| token.find("http://")) {
        let url = &token[i..];
        return (url.len() > url.find("//").unwrap_or(0) + 2).then(|| Link::Url(url.to_owned()));
    }
    // path[:line[:column]], also rustc's "--> src/main.rs:3:5". In "--file=src/x" the path is after "=".
    let token = token.rsplit('=').next()?;
    let mut parts = token.split(':');
    let path = parts.next()?;
    let line = parts.next().and_then(|p| p.parse().ok());
    let column = line.and_then(|_: usize| parts.next()).and_then(|p| p.parse().ok());
    let extension = path.rsplit('/').next()?.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty() && ext.len() <= 8 && ext.chars().all(char::is_alphanumeric));
    let looks_like_path = (path.contains('/') && path.chars().any(char::is_alphanumeric)) || extension;
    looks_like_path.then(|| Link::File { path: path.to_owned(), line, column })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: &str, needle: &str) -> Option<Link> {
        let col = line[..line.find(needle).expect("needle")].chars().count();
        link_at(&line.chars().collect::<Vec<_>>(), col)
    }

    fn file(path: &str, line: Option<usize>, column: Option<usize>) -> Option<Link> {
        Some(Link::File { path: path.into(), line, column })
    }

    #[test]
    fn urls_lose_their_surroundings() {
        assert_eq!(at("see https://a.dev/x?q=1.", "a.dev"), Some(Link::Url("https://a.dev/x?q=1".into())));
        assert_eq!(at("(http://localhost:3000/)", "local"), Some(Link::Url("http://localhost:3000/".into())));
    }

    #[test]
    fn compiler_and_tool_output_gives_files_with_positions() {
        assert_eq!(at("  --> crates/app/src/main.rs:12:5", "main"), file("crates/app/src/main.rs", Some(12), Some(5)));
        assert_eq!(at("panicked at src/lib.rs:7: boom", "lib"), file("src/lib.rs", Some(7), None));
        assert_eq!(at("modified:   Cargo.toml", "Cargo"), file("Cargo.toml", None, None));
        assert_eq!(at("File \"/tmp/a b.py\", line 3", "/tmp"), file("/tmp/a", None, None));
    }

    #[test]
    fn an_option_value_is_the_path() {
        assert_eq!(at("--config=etc/app.toml", "app"), file("etc/app.toml", None, None));
    }

    #[test]
    fn ordinary_words_are_not_links() {
        for (line, needle) in [("hello world", "world"), ("version 1.", "1"), ("a // b", "//"), ("  ", " ")] {
            assert_eq!(at(line, needle), None, "{line:?}");
        }
        assert_eq!(link_at(&[], 3), None);
    }
}
