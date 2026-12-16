//! The Referer whitelist for images (docs/design.md §5.5): hosts whose images may send the page origin as
//! Referer instead of none. Stored HTML is not changed; the attribute is rewritten when the content is rendered.

use std::borrow::Cow;
use url::Url;

/// Normalise a host name from the whitelist: trimmed, one trailing dot dropped, ASCII lower case. Only plain
/// host names and IPv4 addresses (letters, digits, `-` and `.`, labels 1–63 bytes) are accepted.
pub fn clean_host(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let raw = raw.strip_suffix('.').unwrap_or(raw);
    if raw.is_empty() || raw.len() > 253 {
        return None;
    }
    for label in raw.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        let bytes = label.as_bytes();
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return None;
        }
        if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
            return None;
        }
    }
    Some(raw.to_ascii_lowercase())
}

/// Validate a list from the API: every entry must be a host name; lower-cased and duplicates dropped.
pub fn clean_list(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let host = clean_host(item).ok_or_else(|| format!("entry {} is not a host name", i + 1))?;
        if !out.contains(&host) {
            out.push(host);
        }
    }
    Ok(out)
}

/// The stored list, read leniently: entries that are no longer valid are dropped instead of breaking settings.
pub fn load_list(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        if let Some(host) = clean_host(item)
            && !out.contains(&host)
        {
            out.push(host);
        }
    }
    out
}

/// Whether `host` is `entry` itself or a subdomain of it (`img.example.com` matches `example.com`).
fn matches_host(host: &str, entry: &str) -> bool {
    host == entry
        || host.len() > entry.len()
            && host.as_bytes().get(host.len() - entry.len() - 1) == Some(&b'.')
            && host.ends_with(entry)
}

/// Rewrite `referrerpolicy="no-referrer"` to `"origin"` on images whose host is in `whitelist`.
///
/// The input is sanitised HTML (docs/design.md §5.5); only attribute values inside `<img>` tags are touched.
/// With an empty whitelist the input is returned borrowed and untouched.
pub fn apply<'a>(html: &'a str, whitelist: &[String]) -> Cow<'a, str> {
    if whitelist.is_empty() || !html.contains('<') {
        return Cow::Borrowed(html);
    }
    let bytes = html.as_bytes();
    let mut out = String::new();
    let mut copied = 0usize;
    let mut changed = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = html[i..].find('<') else { break };
        let start = i + rel;
        let next = bytes.get(start + 1).copied();
        if !next.is_some_and(|b| b.is_ascii_alphabetic() || b == b'/' || b == b'!' || b == b'?') {
            i = start + 1;
            continue;
        }
        let mut j = start + 1;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => break,
                None => {}
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let tag_end =
            bytes[start + 1..j].iter().position(|b| b.is_ascii_whitespace() || *b == b'/').map_or(j, |p| start + 1 + p);
        if html[start + 1..tag_end].eq_ignore_ascii_case("img")
            && let Some((value_start, value_end)) = img_policy_span(html, tag_end, j, whitelist)
        {
            out.push_str(&html[copied..value_start]);
            out.push_str("origin");
            copied = value_end;
            changed = true;
        }
        i = j + 1;
    }
    if !changed {
        return Cow::Borrowed(html);
    }
    out.push_str(&html[copied..]);
    Cow::Owned(out)
}

/// The span of the `referrerpolicy` attribute value to replace inside one `<img>` tag (`tag_end..end`), if the
/// tag has a whitelisted `src` and currently says `no-referrer`.
fn img_policy_span(html: &str, tag_end: usize, end: usize, whitelist: &[String]) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let mut src: Option<(usize, usize)> = None;
    let mut policy: Option<(usize, usize)> = None;
    let mut i = tag_end;
    while i < end {
        while i < end && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= end {
            break;
        }
        let before = i;
        let name_start = i;
        while i < end && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' && bytes[i] != b'>' {
            i += 1;
        }
        let name = &html[name_start..i];
        while i < end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < end && bytes[i] == b'=' {
            i += 1;
            while i < end && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let (value_start, value_end);
            if i < end && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                value_start = i;
                while i < end && bytes[i] != quote {
                    i += 1;
                }
                value_end = i;
                if i < end {
                    i += 1;
                }
            } else {
                value_start = i;
                while i < end && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value_end = i;
            }
            if name.eq_ignore_ascii_case("src") {
                src = Some((value_start, value_end));
            } else if name.eq_ignore_ascii_case("referrerpolicy") {
                policy = Some((value_start, value_end));
            }
        }
        if i == before {
            i += 1;
        }
    }
    let (src_start, src_end) = src?;
    let (policy_start, policy_end) = policy?;
    if &html[policy_start..policy_end] != "no-referrer" {
        return None;
    }
    let host = src_host(&html[src_start..src_end])?;
    whitelist.iter().any(|entry| matches_host(&host, entry)).then_some((policy_start, policy_end))
}

fn src_host(raw: &str) -> Option<String> {
    let decoded = decode_attr(raw);
    let url = Url::parse(&decoded).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Decode the HTML entities an attribute value can carry (the sanitizer escapes `&`, `"` and `<`), enough to
/// read a URL. Unknown entities are kept as they are.
fn decode_attr(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return Cow::Owned(out);
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some('\u{a0}'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(c) = decoded {
            out.push(c);
            rest = &tail[semi + 1..];
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_normalised_and_invalid_entries_refused() {
        assert_eq!(clean_host("  Img.Example.COM. ").as_deref(), Some("img.example.com"));
        assert_eq!(clean_host("127.0.0.1").as_deref(), Some("127.0.0.1"));
        for bad in [
            "",
            " ",
            ".",
            "-bad.test",
            "bad-.test",
            "a..b",
            "http://x.test",
            "x.test:80",
            "x test",
            "a/b",
            &"x".repeat(254),
            &format!("{}.com", "a".repeat(64)),
        ] {
            assert_eq!(clean_host(bad), None, "{bad:?}");
        }
        assert_eq!(
            clean_list(&["A.test".into(), " a.test ".into(), "b.test.".into()]).unwrap(),
            vec!["a.test".to_string(), "b.test".to_string()]
        );
        assert!(clean_list(&["".into()]).is_err());
        assert_eq!(load_list(&["A.test".into(), "not a host".into(), "a.test".into()]), vec!["a.test".to_string()]);
    }

    #[test]
    fn only_whitelisted_image_hosts_send_the_origin() {
        let html = r#"<p><img src="https://img.example.com/a.png?x=1&amp;y=2" alt="a" loading="lazy" referrerpolicy="no-referrer"> <img src="https://other.test/b.png" alt="b" loading="lazy" referrerpolicy="no-referrer"></p>"#;
        let whitelist = vec!["example.com".to_string()];
        let out = apply(html, &whitelist);
        assert_eq!(
            out,
            r#"<p><img src="https://img.example.com/a.png?x=1&amp;y=2" alt="a" loading="lazy" referrerpolicy="origin"> <img src="https://other.test/b.png" alt="b" loading="lazy" referrerpolicy="no-referrer"></p>"#
        );
        // a suffix that is not a label boundary does not match
        let near = r#"<img src="https://notexample.com/a.png" referrerpolicy="no-referrer">"#;
        assert!(matches!(apply(near, &whitelist), Cow::Borrowed(_)));
        // already rewritten (or no whitelist): untouched
        assert!(matches!(apply(&out, &whitelist), Cow::Borrowed(_)));
        assert!(matches!(apply(html, &[]), Cow::Borrowed(_)));
    }

    #[test]
    fn text_and_other_elements_are_left_alone() {
        let html = r#"<p>&lt;img src="https://img.example.com/a.png" referrerpolicy="no-referrer"&gt;</p><source src="https://img.example.com/a.png"><a href="https://img.example.com/a.png">x</a><img src="https://img.example.com/a.png" referrerpolicy="origin">"#;
        assert!(matches!(apply(html, &["example.com".into()]), Cow::Borrowed(_)));
    }

    #[test]
    fn escaped_quotes_in_src_do_not_confuse_the_scanner() {
        // The sanitizer escapes `"` as `&quot;`; the tag ends only after the real `>`.
        let html =
            r#"<img alt="a &gt; b" src="https://img.example.com/a.png?x=&quot;1&quot;" referrerpolicy="no-referrer">"#;
        let out = apply(html, &["example.com".into()]);
        assert!(out.contains(r#"referrerpolicy="origin""#), "{out}");
    }
}
