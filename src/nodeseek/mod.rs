//! NodeSeek driver (docs/design.md §6).
//!
//! Two sources: the public RSS feed (`https://rss.nodeseek.com/`, fetched by the normal feed pipeline) and the
//! web front page sorted by post time (`https://www.nodeseek.com/?sortBy=postTime`, scraped here). Web scraping
//! may carry a Cookie so logged-in permission posts (内版) appear and their pages can be fetched.

use crate::feed::{self, sanitize};
use crate::store::entries::NewEntry;
use dom_query::Document;
use reqwest::header::HeaderValue;
use std::collections::HashSet;
use url::Url;

pub const RSS_URL: &str = "https://rss.nodeseek.com/";
pub const WEB_URL: &str = "https://www.nodeseek.com/?sortBy=postTime";
pub const WEB_SITE: &str = "https://www.nodeseek.com/";
/// Longest Cookie accepted from the client, in bytes.
pub const MAX_COOKIE: usize = 8192;
/// Posts whose pages are fetched per web fetch (newest first); the next refresh continues the backlog.
pub const WEB_BATCH: usize = 20;
/// Post pages fetched at the same time in one web batch.
pub const WEB_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Rss,
    Web,
}

impl Mode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rss" => Some(Self::Rss),
            "web" => Some(Self::Web),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Web => "web",
        }
    }

    pub fn url(self) -> &'static str {
        match self {
            Self::Rss => RSS_URL,
            Self::Web => WEB_URL,
        }
    }
}

/// A Cookie header value from the client: trimmed, empty means "none". Printable ASCII only, so no line break
/// can end the header early and every accepted value is a valid header value.
pub fn clean_cookie(raw: &str) -> Result<Option<String>, String> {
    let cookie = raw.trim();
    if cookie.is_empty() {
        return Ok(None);
    }
    if cookie.len() > MAX_COOKIE || !cookie.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(format!("Cookie must be at most {MAX_COOKIE} printable ASCII characters"));
    }
    if HeaderValue::from_str(cookie).is_err() {
        return Err("Cookie is not a valid header value".into());
    }
    Ok(Some(cookie.to_owned()))
}

/// One post listed on the front page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPost {
    pub id: String,
    pub url: String,
    pub title: String,
    pub dedupe_key: String,
}

impl ListedPost {
    /// NodeSeek post IDs are increasing numbers; the web driver uses them to skip older front-page posts.
    pub fn numeric_id(&self) -> Option<i64> {
        self.id.parse().ok()
    }
}

/// Parse the sorted front page's post list, skipping the pinned item. Posts the logged-in user can see
/// (including 内版 with a Cookie) are all in the same list. Post URLs are resolved against the page URL.
pub fn parse_list(html: &str, base: &Url) -> Vec<ListedPost> {
    let doc = Document::from(html);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in doc.select("li.post-list-item").iter() {
        if item.select("use[href=\"#pin\"]").exists() {
            continue;
        }
        let Some(link) = item.select("div.post-title a[href]").first().attr("href") else {
            continue;
        };
        let Some(id) = post_id(&link) else {
            continue;
        };
        let title = feed::truncate(&item.select("div.post-title a[href]").first().text(), feed::TITLE_CHARS);
        if title.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let Some(url) = base.join(&format!("/post-{id}-1")).ok().map(|u| u.to_string()) else {
            continue;
        };
        let dedupe_key = format!("id:{id}");
        out.push(ListedPost { id, url, title, dedupe_key });
    }
    out
}

/// `/post-1133762-1` → `1133762`.
fn post_id(href: &str) -> Option<String> {
    let path = Url::parse("https://www.nodeseek.com/").ok()?.join(href).ok()?.path().to_owned();
    let first = path.trim_start_matches('/').split('/').next()?;
    let rest = first.strip_prefix("post-")?;
    let id = rest.split('-').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// A post page as a stored entry: title, author, sanitised body and summary, publish time when present.
pub fn parse_post_entry(html: &str, url: &Url, id: &str, fallback_title: &str) -> Result<NewEntry, String> {
    let doc = Document::from(html);
    let title_sel = doc.select(".post-title .post-title-link");
    let title = if title_sel.exists() {
        feed::truncate(&title_sel.first().text(), feed::TITLE_CHARS)
    } else {
        let page_title = doc.select("title").first().text();
        let t = feed::truncate(&page_title, feed::TITLE_CHARS);
        if t.is_empty() { feed::truncate(fallback_title, feed::TITLE_CHARS) } else { t }
    };
    let content = doc.select(".nsk-post article.post-content");
    let article = if content.exists() { content.first() } else { doc.select("article.post-content").first() };
    if !article.exists() {
        return Err("main post content not found".into());
    }
    let raw_html = article.inner_html().to_string();
    if raw_html.trim().is_empty() {
        return Err("main post content is empty".into());
    }
    let author = doc.select(".nsk-post .author-name").first().text().to_string().trim().to_owned();
    let author = if author.is_empty() {
        let fallback = doc.select(".content-item .author-name").first().text().to_string().trim().to_owned();
        (!fallback.is_empty()).then_some(fallback)
    } else {
        Some(author)
    };
    let time = doc.select(".nsk-post .date-created time").first();
    let time = if time.exists() { time } else { doc.select(".content-item .date-created time").first() };
    let published_at = time
        .attr("datetime")
        .as_deref()
        .and_then(parse_time)
        .or_else(|| time.attr("title").as_deref().and_then(parse_local_time));

    let content_html = (raw_html.len() <= feed::MAX_CONTENT_BYTES)
        .then(|| sanitize::html(&raw_html, url))
        .filter(|h| !h.trim().is_empty());
    let summary_text = Some(sanitize::text(&raw_html, feed::SUMMARY_CHARS)).filter(|s| !s.is_empty());
    let title = if title.is_empty() { "(untitled)".to_owned() } else { title };
    let mut entry = NewEntry {
        dedupe_key: format!("id:{id}"),
        url: Some(url.to_string()),
        title,
        author,
        content_html,
        summary_text,
        enclosures: None,
        content_hash: [0; 32],
        source_hash: None,
        published_at,
        updated_at: None,
    };
    entry.content_hash = feed::content_hash(&entry);
    Ok(entry)
}

/// `2026-12-16T05:59:10.000Z` → Unix seconds.
fn parse_time(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    let head = raw.get(..19)?;
    parse_utc(head)
}

/// `2026-12-16 13:59:10` (NodeSeek's title attribute) → Unix seconds, treated as UTC.
fn parse_local_time(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    let head = raw.get(..19)?;
    if head.as_bytes().get(10) == Some(&b' ') {
        let mut s = head.to_owned();
        s.replace_range(10..11, "T");
        parse_utc(&s)
    } else {
        None
    }
}

fn parse_utc(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse().ok()).flatten()
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_use_the_fixed_sources_and_sorted_web_front_page() {
        assert_eq!(Mode::parse("RSS"), Some(Mode::Rss));
        assert_eq!(Mode::parse(" web "), Some(Mode::Web));
        assert_eq!(Mode::parse("other"), None);
        assert_eq!(Mode::Rss.url(), "https://rss.nodeseek.com/");
        assert_eq!(Mode::Web.url(), "https://www.nodeseek.com/?sortBy=postTime");
    }

    #[test]
    fn cookie_is_trimmed_and_checked() {
        assert_eq!(clean_cookie("").unwrap(), None);
        assert_eq!(clean_cookie("  a=1; b=2  ").unwrap().as_deref(), Some("a=1; b=2"));
        for bad in ["a\r\nX: 1", "a\nb", "a\0b", "caf\u{e9}", &"x".repeat(MAX_COOKIE + 1)] {
            assert!(clean_cookie(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn list_skips_pinned_and_keeps_post_ids() {
        let html = r##"
          <li class="post-list-item"><div class="post-title"><a href="/post-832584-1">Pinned</a>
            <span title="置顶"><svg><use href="#pin"></use></svg></span></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-1133762-1"> Latest one </a></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-1133761-1">Second</a></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-1133761-1">Duplicate</a></div></li>
        "##;
        let list = parse_list(html, &Url::parse("https://www.nodeseek.com/?sortBy=postTime").unwrap());
        assert_eq!(
            list,
            vec![
                ListedPost {
                    id: "1133762".into(),
                    url: "https://www.nodeseek.com/post-1133762-1".into(),
                    title: "Latest one".into(),
                    dedupe_key: "id:1133762".into(),
                },
                ListedPost {
                    id: "1133761".into(),
                    url: "https://www.nodeseek.com/post-1133761-1".into(),
                    title: "Second".into(),
                    dedupe_key: "id:1133761".into(),
                },
            ]
        );
    }

    #[test]
    fn post_page_becomes_a_sanitised_entry() {
        let html = r#"
          <div class="nsk-post">
            <div class="post-title"><h1><a class="post-title-link">Hello NodeSeek</a></h1></div>
            <div class="content-item">
              <a class="author-name">alice</a>
              <span class="date-created"><time datetime="2026-12-16T05:59:10.000Z"></time></span>
              <article class="post-content"><p>Body <script>alert(1)</script><a href="/more">more</a></p></article>
            </div>
          </div>
          <div class="comments"><article class="post-content"><p>Comment</p></article></div>
        "#;
        let url = Url::parse("https://www.nodeseek.com/post-1133740-1").unwrap();
        let e = parse_post_entry(html, &url, "1133740", "fallback").unwrap();
        assert_eq!(e.dedupe_key, "id:1133740");
        assert_eq!(e.title, "Hello NodeSeek");
        assert_eq!(e.author.as_deref(), Some("alice"));
        assert_eq!(e.published_at, Some(1_797_400_750));
        let content = e.content_html.unwrap();
        assert!(content.contains("Body") && !content.contains("script") && !content.contains("Comment"), "{content}");
        assert_eq!(e.summary_text.as_deref(), Some("Body more"));
    }
}
