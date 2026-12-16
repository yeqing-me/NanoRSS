//! The `User-Agent` of outbound requests (docs/design.md §5.4).
//!
//! Built in: `NanoRSS/<version> (+<project page>)`, the usual form for a
//! feed reader (product token, then where to read about it). The user can
//! replace it globally and per feed, for sites that refuse the default.

/// Longest value accepted from the user, in bytes.
pub const MAX_LEN: usize = 512;

const HOMEPAGE: &str = "https://github.com/DejavuMoe/NanoRSS";

/// What is sent when nothing else is configured.
pub fn default() -> String {
    format!("NanoRSS/{} (+{HOMEPAGE})", crate::VERSION)
}

/// A browser-compatible but still honest form for sites that refuse a bare product token (NodeSeek's
/// Cloudflare rule accepts `Mozilla/5.0 (compatible; ...)` and challenges Chrome/Firefox claims on our TLS stack).
pub fn compatible() -> String {
    format!("Mozilla/5.0 (compatible; NanoRSS/{})", crate::VERSION)
}

/// A value typed by the user, trimmed. `Ok(None)`: empty, which means "not
/// set". Only printable ASCII is accepted: no line break can end the header
/// early, and every accepted value is a valid header value.
pub fn clean(raw: &str) -> Result<Option<String>, String> {
    let ua = raw.trim_matches(|c: char| c.is_whitespace());
    if ua.is_empty() {
        return Ok(None);
    }
    if ua.len() > MAX_LEN || !ua.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(format!("User-Agent must be at most {MAX_LEN} printable ASCII characters"));
    }
    Ok(Some(ua.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn default_names_the_product_and_its_page() {
        let ua = default();
        assert!(ua.starts_with(&format!("NanoRSS/{} (+https://", crate::VERSION)), "{ua}");
        assert!(ua.ends_with(')'), "{ua}");
        assert_eq!(clean(&ua).unwrap().as_deref(), Some(ua.as_str()));
    }

    #[test]
    fn empty_means_unset_and_bad_values_are_refused() {
        assert_eq!(clean("").unwrap(), None);
        assert_eq!(clean(" \t\r\n").unwrap(), None);
        assert_eq!(clean("  Mozilla/5.0 (X11)  ").unwrap().as_deref(), Some("Mozilla/5.0 (X11)"));
        for bad in ["a\r\nX-Injected: 1", "a\nb", "a\tb", "a\0b", "caf\u{e9}", "\u{7f}", &"x".repeat(MAX_LEN + 1)] {
            assert!(clean(bad).is_err(), "{bad:?}");
        }
        assert!(clean(&"x".repeat(MAX_LEN)).is_ok());
    }

    proptest::proptest! {
        /// Whatever is typed: an accepted value is a header value with no control character, is at most
        /// `MAX_LEN` long, and cleaning it again changes nothing.
        #[test]
        fn accepted_values_are_safe_header_values(raw in r"\PC{0,40}|[ -~\r\n\t\x00\x7f\u{80}-\u{ff}]{0,600}") {
            if let Ok(Some(ua)) = clean(&raw) {
                proptest::prop_assert!(ua.len() <= MAX_LEN);
                proptest::prop_assert!(ua.bytes().all(|b| (0x20..=0x7e).contains(&b)), "{:?}", ua);
                let value = HeaderValue::from_str(&ua);
                proptest::prop_assert!(value.is_ok(), "{:?}", ua);
                proptest::prop_assert_eq!(clean(&ua), Ok(Some(ua.clone())));
            }
        }
    }
}
