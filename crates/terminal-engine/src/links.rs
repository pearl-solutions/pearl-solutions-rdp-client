//! Detection of web links in terminal text.
//!
//! Only `http` and `https` URLs are recognized; every other scheme
//! (`file:`, `javascript:`, custom handlers...) is refused so a remote
//! program cannot make a click open something local.

use std::ops::Range;

/// Longest link accepted, in characters.
pub const MAX_URL_CHARS: usize = 2048;

/// Whether `url` is an `http` or `https` URL safe to hand to the system
/// browser: printable ASCII only, a non-empty host, bounded length.
pub fn is_web_url(url: &str) -> bool {
    if url.len() > MAX_URL_CHARS || !url.chars().all(|c| c.is_ascii_graphic()) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    !host.is_empty()
        && !host.starts_with(':')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']' | '%'))
}

fn is_url_char(c: char) -> bool {
    c.is_ascii_graphic() && !matches!(c, '<' | '>' | '"' | '\'' | '`' | '{' | '}' | '|' | '\\' | '^')
}

fn starts_with_scheme(chars: &[char]) -> bool {
    let prefix: String = chars.iter().take(8).collect::<String>().to_ascii_lowercase();
    prefix.starts_with("http://") || prefix.starts_with("https://")
}

/// Range of the web URL that covers `chars[index]`, if any. Trailing
/// punctuation and unbalanced closing brackets are left out.
pub fn url_at(chars: &[char], index: usize) -> Option<Range<usize>> {
    if !is_url_char(*chars.get(index)?) {
        return None;
    }
    let token_start = chars[..index]
        .iter()
        .rposition(|&c| !is_url_char(c))
        .map_or(0, |i| i + 1);
    let token_end = chars[index..]
        .iter()
        .position(|&c| !is_url_char(c))
        .map_or(chars.len(), |i| index + i);
    let start = (token_start..=index)
        .rev()
        .find(|&i| starts_with_scheme(&chars[i..token_end]))?;
    let mut end = token_end;
    while end > start {
        let url = &chars[start..end];
        let count = |c: char| url.iter().filter(|&&x| x == c).count();
        let trim = match url[url.len() - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !trim {
            break;
        }
        end -= 1;
    }
    let url: String = chars[start..end].iter().collect();
    (index < end && is_web_url(&url)).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// URL found under the character at `index` of `text`.
    fn found(text: &str, index: usize) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        url_at(&chars, index).map(|r| chars[r].iter().collect())
    }

    #[test]
    fn plain_urls_are_found_anywhere_in_them() {
        let text = "see https://example.test/a?b=1#c now";
        for i in 4..32 {
            assert_eq!(found(text, i).as_deref(), Some("https://example.test/a?b=1#c"));
        }
        assert_eq!(found(text, 3), None);
        assert_eq!(found(text, 32), None);
        assert_eq!(
            found("HTTP://Example.test", 0).as_deref(),
            Some("HTTP://Example.test")
        );
    }

    #[test]
    fn other_schemes_are_refused() {
        for text in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.test",
            "ssh://example.test",
            "custom-app://open",
            "data:text/html,x",
            "www.example.test",
            "https://",
            "https:///path",
            "http://:80/",
        ] {
            assert_eq!(found(text, 2), None, "{text}");
            assert!(!is_web_url(text), "{text}");
        }
        assert!(!is_web_url("https://example.test/a b"));
        assert!(!is_web_url("https://example.test/\u{7}"));
        assert!(!is_web_url("https://exämple.test"));
        assert!(!is_web_url(&format!(
            "https://example.test/{}",
            "a".repeat(MAX_URL_CHARS)
        )));
        assert!(is_web_url("https://user@example.test:8443/x"));
        assert!(is_web_url("http://[::1]:8080/"));
    }

    #[test]
    fn trailing_punctuation_is_left_out() {
        assert_eq!(
            found("go to https://example.test.", 8).as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            found("https://example.test/x, then", 3).as_deref(),
            Some("https://example.test/x")
        );
        assert_eq!(
            found("https://example.test/?!:;", 3).as_deref(),
            Some("https://example.test/")
        );
        // Pointing at the punctuation itself finds nothing.
        assert_eq!(found("https://example.test.", 20), None);
    }

    #[test]
    fn parentheses_are_balanced() {
        assert_eq!(
            found("(see https://example.test/a)", 6).as_deref(),
            Some("https://example.test/a")
        );
        assert_eq!(
            found("https://en.example.test/Rust_(language)", 3).as_deref(),
            Some("https://en.example.test/Rust_(language)")
        );
        assert_eq!(
            found("[https://example.test/x_(y)].", 3).as_deref(),
            Some("https://example.test/x_(y)")
        );
        assert_eq!(
            found("<https://example.test/>", 3).as_deref(),
            Some("https://example.test/")
        );
        assert_eq!(
            found("\"https://example.test\"", 3).as_deref(),
            Some("https://example.test")
        );
    }

    #[test]
    fn the_url_under_the_pointer_is_chosen() {
        let text = "https://a.test/?u=https://b.test";
        assert_eq!(found(text, 2).as_deref(), Some(text));
        assert_eq!(found(text, 20).as_deref(), Some("https://b.test"));
        assert_eq!(found("", 0), None);
        assert_eq!(found("abc", 10), None);
    }
}
