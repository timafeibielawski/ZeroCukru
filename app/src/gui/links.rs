//! Links in chat text: finds web addresses (and `[text](url)`), and says
//! which are safe to open (only http and https).

/// A run of message text; `url` is set when it is a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub url: Option<String>,
}

/// Endings that are punctuation around a link, not part of it.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', '\'', '"', '>', ']', '}'];
/// Top-level domains accepted on bare addresses like `youtube.com/x`.
const TLDS: &[&str] = &[
    "com", "org", "net", "io", "gg", "tv", "me", "app", "dev", "ru", "pl", "de", "uk", "co", "be",
    "ly", "to", "fm", "xyz", "info", "eu", "fr", "nl", "es", "it", "us", "ca", "au", "jp", "se",
    "no", "fi", "cz", "ua", "by", "kz",
];

/// The address to open for `s`, only if it is an http or https one (a bare
/// `www.` or domain gets `https://`). Never `file:`, `javascript:` and the
/// like.
pub fn safe_url(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return (s.len() > 8 && !s.contains(char::is_whitespace)).then(|| s.to_string());
    }
    if s.contains("://") || lower.contains("script:") {
        return None;
    }
    looks_like_domain(s).then(|| format!("https://{s}"))
}

fn looks_like_domain(s: &str) -> bool {
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    if !parts
        .iter()
        .all(|p| p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        return false;
    }
    let tld = parts[parts.len() - 1].to_ascii_lowercase();
    s.to_ascii_lowercase().starts_with("www.") && parts.len() >= 3 || TLDS.contains(&tld.as_str())
}

/// One whitespace-free word: (leading junk, link, trailing junk).
fn split_word(word: &str) -> (&str, &str, &str) {
    let start = word
        .find(|c: char| !matches!(c, '(' | '<' | '[' | '{' | '"' | '\''))
        .unwrap_or(word.len());
    let mut end = word.len();
    loop {
        let core = &word[start..end];
        let Some(last) = core.chars().last() else {
            break;
        };
        let unbalanced_paren = last == ')' && core.matches('(').count() < core.matches(')').count();
        if TRAILING.contains(&last) || unbalanced_paren {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    (
        &word[..start],
        &word[start..end.max(start)],
        &word[end.max(start)..],
    )
}

/// Splits `text` into plain and link pieces, in order.
pub fn pieces(text: &str) -> Vec<Piece> {
    let mut out: Vec<Piece> = vec![];
    let push = |out: &mut Vec<Piece>, t: &str, url: Option<String>| {
        if t.is_empty() {
            return;
        }
        if url.is_none()
            && let Some(last) = out.last_mut()
            && last.url.is_none()
        {
            last.text.push_str(t);
            return;
        }
        out.push(Piece {
            text: t.to_string(),
            url,
        });
    };
    let mut rest = text;
    while !rest.is_empty() {
        // [label](http...) first.
        if let Some(r) = rest.strip_prefix('[')
            && let Some(close) = r.find("](")
            && !r[..close].contains(['[', '\n'])
            && !r[..close].is_empty()
            && let Some(end) = r[close + 2..].find(')')
        {
            let url = &r[close + 2..close + 2 + end];
            let lower = url.to_ascii_lowercase();
            if (lower.starts_with("http://") || lower.starts_with("https://"))
                && let Some(u) = safe_url(url)
            {
                push(&mut out, &r[..close], Some(u));
                rest = &r[close + 2 + end + 1..];
                continue;
            }
        }
        // Next word (or run of spaces).
        let ws = rest.starts_with(char::is_whitespace);
        let n = rest
            .find(|c: char| c.is_whitespace() != ws)
            .unwrap_or(rest.len());
        // A `[` inside a word may start a markdown link: stop before it.
        let n = if ws {
            n
        } else {
            // Skip the first character whole: it may be more than one byte.
            let first = rest.chars().next().map_or(0, char::len_utf8);
            rest[first..].find('[').map_or(n, |i| (i + first).min(n))
        };
        let word = &rest[..n];
        rest = &rest[n..];
        if ws {
            push(&mut out, word, None);
            continue;
        }
        let (pre, core, post) = split_word(word);
        match safe_url(core) {
            Some(u) if !core.is_empty() => {
                push(&mut out, pre, None);
                push(&mut out, core, Some(u));
                push(&mut out, post, None);
            }
            _ => push(&mut out, word, None),
        }
    }
    out
}

/// The link at character `index` of the displayed text, if any.
pub fn url_at(pieces: &[Piece], index: usize) -> Option<&str> {
    let mut at = 0;
    for p in pieces {
        let n = p.text.chars().count();
        if index < at + n {
            return p.url.as_deref();
        }
        at += n;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(t: &str) -> Vec<String> {
        pieces(t).into_iter().filter_map(|p| p.url).collect()
    }

    #[test]
    fn finds_http_www_and_bare_domains() {
        assert_eq!(
            links("see https://example.com/a?b=1 ok"),
            ["https://example.com/a?b=1"]
        );
        assert_eq!(
            links("go to www.example.org now"),
            ["https://www.example.org"]
        );
        assert_eq!(
            links("youtube.com/watch?v=abc"),
            ["https://youtube.com/watch?v=abc"]
        );
        assert_eq!(links("HTTP://Example.com"), ["HTTP://Example.com"]);
    }

    #[test]
    fn leaves_trailing_punctuation_out() {
        let p = pieces("Look: (https://example.com/x), really? https://a.io/b.");
        let urls: Vec<_> = p.iter().filter_map(|p| p.url.as_deref()).collect();
        assert_eq!(urls, ["https://example.com/x", "https://a.io/b"]);
        let text: String = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            text,
            "Look: (https://example.com/x), really? https://a.io/b."
        );
    }

    #[test]
    fn handles_text_that_is_not_ascii() {
        assert_eq!(
            links("привет https://example.com/x ок"),
            ["https://example.com/x"]
        );
        assert_eq!(links("бы[ссылка](https://a.io)"), ["https://a.io"]);
        assert!(links("ёжик 🙂 ютуб.рф www.").is_empty());
        let t = "Это тест — без ссылок 🙂";
        let text: String = pieces(t).iter().map(|p| p.text.as_str()).collect();
        assert_eq!(text, t);
    }

    #[test]
    fn keeps_balanced_parentheses_in_a_link() {
        assert_eq!(
            links("https://en.wikipedia.org/wiki/Rust_(language)"),
            ["https://en.wikipedia.org/wiki/Rust_(language)"]
        );
    }

    #[test]
    fn plain_words_and_files_are_not_links() {
        assert!(links("hello world, notes.txt and v1.2.3 or e.g. this").is_empty());
        assert!(links("file:///C:/secret and javascript:alert(1)").is_empty());
        assert!(links("ftp://host/file").is_empty());
        assert_eq!(safe_url("javascript:alert(1)"), None);
        assert_eq!(safe_url("file:///x"), None);
    }

    #[test]
    fn markdown_links_show_their_label() {
        let p = pieces("read [the docs](https://example.com/docs) first");
        assert_eq!(p.len(), 3);
        assert_eq!(p[1].text, "the docs");
        assert_eq!(p[1].url.as_deref(), Some("https://example.com/docs"));
        // Only http(s) targets turn into links.
        assert!(links("[x](javascript:alert(1))").is_empty());
    }

    #[test]
    fn finds_the_link_under_a_character() {
        let p = pieces("a https://x.io/y b");
        assert_eq!(url_at(&p, 0), None);
        assert_eq!(url_at(&p, 4), Some("https://x.io/y"));
        assert_eq!(url_at(&p, 17), None);
    }
}
