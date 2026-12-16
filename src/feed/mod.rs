//! Feed documents → normalised, sanitised entries (docs/design.md §4.3, §5.3).

pub mod discover;
pub mod referrer;
pub mod sanitize;

use crate::store::entries::{NewEntry, Unchanged};
use crate::store::feeds::FeedMeta;
use feed_rs::model;
use std::collections::{HashMap, HashSet};
use std::fmt;
use url::Url;

pub const MAX_ENTRIES: usize = 1000;
/// Larger bodies are not stored as HTML; only the text summary is kept.
pub const MAX_CONTENT_BYTES: usize = 1 << 20;
pub const SUMMARY_CHARS: usize = 500;
pub const TITLE_CHARS: usize = 300;

/// Returned by our feed-rs id generator so we can tell real ids from
/// synthesised ones (the NUL byte cannot occur in XML text).
const GENERATED_ID: &str = "\0nanorss-generated";

/// Query parameters dropped when a link is used as a dedupe key.
const TRACKING_PARAMS: &[&str] =
    &["fbclid", "gclid", "dclid", "msclkid", "mc_cid", "mc_eid", "igshid", "yclid", "_hsenc", "_hsmi"];

#[derive(Debug)]
pub enum ParseError {
    /// DOCTYPE with an internal subset / ENTITY declarations (entity expansion attacks).
    Dtd,
    Invalid(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dtd => f.write_str("document type declarations with entities are not accepted"),
            Self::Invalid(m) => write!(f, "not a valid feed: {m}"),
        }
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug)]
pub struct Parsed {
    pub meta: FeedMeta,
    /// RSS `<ttl>` in seconds.
    pub ttl: Option<i64>,
    pub entries: Vec<NewEntry>,
    /// Entries left as stored: their raw input hashes as the stored row's does (see [`Known`]).
    pub unchanged: Vec<Unchanged>,
}

/// `source_hash` of a feed's stored entries by dedupe key. An entry whose raw input (with the binary version and
/// the feed URL) hashes the same was made from that input by this binary, so it is not converted and sanitised
/// again: it would come out byte for byte as stored.
pub type Known = HashMap<String, [u8; 32]>;

/// Parse RSS 0.9x/1.0/2.0, Atom or JSON Feed. `feed_url` is the final URL
/// of the response and the base for relative links.
pub fn parse(body: &[u8], feed_url: &Url) -> Result<Parsed, ParseError> {
    Ok(convert(document(body, feed_url)?, feed_url, &Known::new(), crate::VERSION))
}

/// [`parse`], freeing the body as soon as it has been read: a large feed's bytes, its parsed form and its sanitised
/// entries are not all in memory at once.
pub fn parse_owned(body: Vec<u8>, feed_url: &Url) -> Result<Parsed, ParseError> {
    parse_owned_with(body, feed_url, &Known::new())
}

/// [`parse_owned`], leaving the entries `known` already holds as they are (in [`Parsed::unchanged`]).
pub fn parse_owned_with(body: Vec<u8>, feed_url: &Url, known: &Known) -> Result<Parsed, ParseError> {
    let feed = document(&body, feed_url)?;
    drop(body);
    Ok(convert(feed, feed_url, known, crate::VERSION))
}

fn document(body: &[u8], feed_url: &Url) -> Result<model::Feed, ParseError> {
    reject_entity_declarations(body)?;
    let parser = feed_rs::parser::Builder::new()
        .base_uri(Some(feed_url.as_str()))
        .id_generator(|_, _, _| GENERATED_ID.to_owned())
        .build();
    // Parse as is first; only a document feed-rs rejects for an empty text
    // element is scrubbed and parsed again, so well-formed feeds never pay
    // for (or are altered by) the scrub.
    match parser.parse(body) {
        Err(
            e @ feed_rs::parser::ParseFeedError::ParseError(feed_rs::parser::ParseErrorKind::MissingContent { .. }),
        ) => match drop_empty_text_constructs(body) {
            std::borrow::Cow::Owned(scrubbed) => parser.parse(&scrubbed[..]),
            // Nothing to scrub: parsing the same bytes again would only fail the same way.
            std::borrow::Cow::Borrowed(_) => Err(e),
        },
        other => other,
    }
    .map_err(|e| ParseError::Invalid(e.to_string()))
}

/// `version` (the binary's) is part of every source hash: an upgrade converts every entry once.
fn convert(feed: model::Feed, feed_url: &Url, known: &Known, version: &str) -> Parsed {
    let site_url = pick_link(&feed.links, feed_url);
    let meta = FeedMeta {
        title: feed.title.as_ref().map(|t| text_of(t, TITLE_CHARS)).filter(|t| !t.is_empty()),
        site_url,
        description: feed.description.as_ref().map(|t| text_of(t, SUMMARY_CHARS)).filter(|t| !t.is_empty()),
    };
    let ttl = feed.ttl.map(|minutes| i64::from(minutes) * 60);
    // A key the document repeats is converted in full every time: which copy a stored row came from is unknown.
    let mut repeated = HashSet::new();
    if !known.is_empty() {
        let mut seen = HashSet::new();
        for e in feed.entries.iter().take(MAX_ENTRIES) {
            if let Some(key) = cheap_key(e, &entry_base(e, feed_url))
                && let Some(again) = seen.replace(key)
            {
                repeated.insert(again);
            }
        }
    }
    // Each parsed entry is dropped once it is converted, for the same reason.
    let (mut entries, mut unchanged) = (Vec::new(), Vec::new());
    for e in feed.entries.into_iter().take(MAX_ENTRIES) {
        match entry(&e, feed_url, known, &repeated, version) {
            Converted::New(n) => entries.push(n),
            Converted::Same(u) => unchanged.push(u),
        }
    }
    Parsed { meta, ttl, entries, unchanged }
}

enum Converted {
    New(NewEntry),
    /// Its raw input is the stored row's: nothing was sanitised.
    Same(Unchanged),
}

/// Base for an entry's relative links: its `xml:base` when that is a plain http(s) URL without credentials
/// ([`sanitize::usable_base`]), else the feed URL. A `javascript:` or `data:` base would otherwise become the prefix
/// of every relative link of the entry.
fn entry_base(e: &model::Entry, feed_url: &Url) -> Url {
    e.base
        .as_deref()
        .and_then(|b| feed_url.join(b).ok())
        .filter(sanitize::usable_base)
        .unwrap_or_else(|| feed_url.clone())
}

/// The dedupe key when it needs no sanitised text: the entry's own id, else its normalised link. `None` for
/// entries keyed by a hash of their (sanitised) title.
fn cheap_key(e: &model::Entry, base: &Url) -> Option<String> {
    if !e.id.is_empty() && e.id != GENERATED_ID {
        Some(format!("id:{}", e.id))
    } else {
        pick_link(&e.links, base).and_then(|u| Url::parse(&u).ok()).map(|u| format!("url:{}", normalize_link(&u)))
    }
}

fn entry(e: &model::Entry, feed_url: &Url, known: &Known, repeated: &HashSet<String>, version: &str) -> Converted {
    let base = entry_base(e, feed_url);
    let url = pick_link(&e.links, &base);
    let published_at = e.published.as_ref().or(e.updated.as_ref()).map(|t| t.timestamp().as_second());
    let updated_at = e.updated.as_ref().map(|t| t.timestamp().as_second());

    // (raw, is_html)
    let body = e.content.as_ref().and_then(|c| {
        let raw = c.body.as_deref().filter(|b| !b.trim().is_empty())?;
        Some((raw, c.content_type.to_string().contains("html")))
    });
    let summary = e.summary.as_ref().filter(|s| !s.content.trim().is_empty());
    let author = e.authors.iter().find_map(|p| p.name.as_deref()).map(str::trim).filter(|a| !a.is_empty());

    let enclosures: Vec<serde_json::Value> = e
        .media
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|c| {
            let u = c.url.clone().filter(|u| matches!(u.scheme(), "http" | "https")).map(without_credentials)?;
            Some(serde_json::json!({
                "url": u.as_str(),
                "type": c.content_type.as_ref().map(|t| t.to_string()),
                "length": c.size,
            }))
        })
        .collect();
    let enclosures = (!enclosures.is_empty()).then(|| serde_json::Value::Array(enclosures).to_string());

    // Everything the rest of this function reads, before any of it is sanitised.
    let mut source = Source::new();
    source.part(version.as_bytes());
    source.part(feed_url.as_str().as_bytes());
    source.part(base.as_str().as_bytes());
    source.part(e.id.as_bytes());
    source.opt(url.as_deref().map(str::as_bytes));
    source.opt(published_at.map(i64::to_le_bytes).as_ref().map(|b| &b[..]));
    source.opt(updated_at.map(i64::to_le_bytes).as_ref().map(|b| &b[..]));
    source.opt(author.map(str::as_bytes));
    source.opt(enclosures.as_deref().map(str::as_bytes));
    source.text(body);
    source.text(summary.map(|s| (s.content.as_str(), is_html(s))));
    source.text(e.title.as_ref().map(|t| (t.content.as_str(), is_html(t))));
    let source_hash = source.finish();

    let key = cheap_key(e, &base);
    if let Some(key) = key.as_ref().filter(|k| !repeated.contains(*k))
        && known.get(key) == Some(&source_hash)
    {
        return Converted::Same(Unchanged { dedupe_key: key.clone(), published_at, source_hash });
    }

    let render = |raw: &str, html: bool| if html { sanitize::html(raw, &base) } else { sanitize::text_to_html(raw) };
    let content_html = match (body, summary) {
        (Some((raw, html)), _) if raw.len() <= MAX_CONTENT_BYTES => Some(render(raw, html)),
        (Some(_), _) => None,
        (None, Some(s)) if s.content.len() <= MAX_CONTENT_BYTES => Some(render(&s.content, is_html(s))),
        (None, _) => None,
    }
    .filter(|h| !h.trim().is_empty());
    let summary_text = summary
        .map(|s| text_of(s, SUMMARY_CHARS))
        .or_else(|| {
            body.map(|(raw, html)| if html { sanitize::text(raw, SUMMARY_CHARS) } else { truncate(raw, SUMMARY_CHARS) })
        })
        .filter(|s| !s.is_empty());

    let title = e
        .title
        .as_ref()
        .map(|t| text_of(t, TITLE_CHARS))
        .filter(|t| !t.is_empty())
        .or_else(|| summary_text.as_ref().map(|s| s.chars().take(80).collect()))
        .or_else(|| url.clone())
        .unwrap_or_else(|| "(untitled)".to_owned());

    let dedupe_key = key.unwrap_or_else(|| {
        format!("hash:{}", crate::hex(&sha256(&[title.as_bytes(), published_at.unwrap_or(0).to_string().as_bytes()])))
    });

    let mut e = NewEntry {
        dedupe_key,
        url,
        title,
        author: author.map(String::from),
        content_html,
        summary_text,
        enclosures,
        content_hash: [0; 32],
        source_hash: Some(source_hash),
        published_at,
        updated_at,
    };
    e.content_hash = content_hash(&e);
    Converted::New(e)
}

/// SHA-256 of an entry's raw input. Every part is length-prefixed and every optional part tagged, so no two
/// different inputs share an encoding.
struct Source(ring::digest::Context);

impl Source {
    fn new() -> Self {
        Self(ring::digest::Context::new(&ring::digest::SHA256))
    }

    fn part(&mut self, p: &[u8]) {
        self.0.update(&(p.len() as u64).to_le_bytes());
        self.0.update(p);
    }

    fn opt(&mut self, p: Option<&[u8]>) {
        match p {
            None => self.0.update(&[0]),
            Some(p) => {
                self.0.update(&[1]);
                self.part(p);
            }
        }
    }

    /// Text and whether it is HTML.
    fn text(&mut self, t: Option<(&str, bool)>) {
        match t {
            None => self.0.update(&[0]),
            Some((text, html)) => {
                self.0.update(&[if html { 2 } else { 1 }]);
                self.part(text.as_bytes());
            }
        }
    }

    fn finish(self) -> [u8; 32] {
        self.0.finish().as_ref().try_into().expect("SHA-256 is 32 bytes")
    }
}

/// Hash over the fields whose change makes an entry "updated": every field an update writes, so a change to any of
/// them (an author fixed, a new `updated` date) is stored.
pub fn content_hash(e: &NewEntry) -> [u8; 32] {
    let opt = |v: Option<&str>| match v {
        None => Vec::from([0u8]),
        Some(s) => [&[1u8][..], s.as_bytes()].concat(),
    };
    let updated = e.updated_at.map(|t| t.to_le_bytes());
    sha256(&[
        e.title.as_bytes(),
        e.url.as_deref().unwrap_or_default().as_bytes(),
        e.content_html.as_deref().unwrap_or_default().as_bytes(),
        e.summary_text.as_deref().unwrap_or_default().as_bytes(),
        e.enclosures.as_deref().unwrap_or_default().as_bytes(),
        &opt(e.author.as_deref()),
        updated.as_ref().map_or(&[][..], |b| &b[..]),
    ])
}

/// Preferred human-facing link (`alternate` or no rel), resolved against
/// `base`, http(s) only.
fn pick_link(links: &[model::Link], base: &Url) -> Option<String> {
    let resolve = |l: &model::Link| {
        base.join(&l.href).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(without_credentials)
    };
    links
        .iter()
        .filter(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
        .find_map(resolve)
        .or_else(|| links.iter().find_map(resolve))
        .map(String::from)
}

/// `u` without a user name or password. feed-rs resolves links against `xml:base` itself, so one carrying
/// credentials would otherwise end up in stored (and published) entry links.
fn without_credentials(mut u: Url) -> Url {
    if !u.username().is_empty() || u.password().is_some() {
        // Only URLs that cannot be a base refuse these, and http(s) URLs always can.
        let _ = u.set_username("");
        let _ = u.set_password(None);
    }
    u
}

fn is_html(t: &model::Text) -> bool {
    t.content_type.to_string().contains("html")
}

fn text_of(t: &model::Text, max: usize) -> String {
    if is_html(t) {
        sanitize::text(&t.content, max)
    } else {
        // Plain text may still contain markup-looking characters; it is
        // stored as text and escaped by whoever renders it.
        truncate(&t.content, max)
    }
}

/// Collapse whitespace and cut to `max` chars with an ellipsis. Stops reading `text`, and copying it, once it has
/// more than `max`: one 15 MiB word is not copied whole to keep 300 characters of it.
pub fn truncate(text: &str, max: usize) -> String {
    let mut collapsed = String::new();
    let mut chars = 0;
    'words: for word in text.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
            chars += 1;
            if chars > max {
                break;
            }
        }
        for c in word.chars() {
            collapsed.push(c);
            chars += 1;
            if chars > max {
                break 'words;
            }
        }
    }
    if chars > max {
        let mut s: String = collapsed.chars().take(max.saturating_sub(1)).collect();
        s.truncate(s.trim_end().len());
        s.push('…');
        s
    } else {
        collapsed
    }
}

/// Lower-case scheme/host (done by `Url`), no fragment, tracking parameters
/// removed, remaining query parameters sorted.
pub fn normalize_link(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    if u.query().is_some() {
        let mut pairs: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                !k.starts_with("utm_") && !TRACKING_PARAMS.contains(&k.as_str())
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        pairs.sort();
        if pairs.is_empty() {
            u.set_query(None);
        } else {
            u.query_pairs_mut().clear().extend_pairs(pairs);
        }
    }
    u.into()
}

/// Refuse documents that declare entities (billion laughs, XXE). A plain
/// `<!DOCTYPE rss PUBLIC ...>` without an internal subset is accepted.
///
/// Declarations can only live in the prolog, so the whole prolog is walked
/// (XML declaration, comments, processing instructions, whitespace) up to the
/// root element, however long it is; the body after it is never scanned.
/// feed-rs does not expand custom entities either; this is defence in depth.
fn reject_entity_declarations(body: &[u8]) -> Result<(), ParseError> {
    let mut rest = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    loop {
        rest = &rest[rest.iter().take_while(|b| b.is_ascii_whitespace()).count()..];
        if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case(b"<!doctype") {
            let end = rest.iter().position(|&b| b == b'>').unwrap_or(rest.len());
            if rest[..end].contains(&b'[') {
                return Err(ParseError::Dtd);
            }
            rest = &rest[(end + 1).min(rest.len())..];
        } else if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"<!entity") {
            return Err(ParseError::Dtd);
        } else if let Some(len) =
            skip_non_element(rest).filter(|_| rest.starts_with(b"<!--") || rest.starts_with(b"<?"))
        {
            rest = &rest[len..];
        } else {
            return Ok(());
        }
    }
}

/// Atom text constructs that feed-rs rejects when empty ("missing text").
const TEXT_CONSTRUCTS: &[&[u8]] = &[b"content", b"summary", b"title", b"subtitle", b"rights"];

/// Remove empty Atom text constructs (`<content></content>`, `<summary/>`,
/// whitespace, comments or empty CDATA only) so feed-rs does not reject the
/// whole document; GitHub's tags feeds, for one, always carry an empty
/// `<content>`. Only unprefixed or `atom:` elements are touched (never
/// `media:content`), an element with a `src` attribute (out-of-line content)
/// is kept, and comments, CDATA and processing instructions are skipped.
/// JSON Feed passes through unchanged.
///
/// Runs in linear time: the cursor only moves forward past every construct
/// it inspects, so hostile input cannot make it rescan the body.
fn drop_empty_text_constructs(body: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    use std::borrow::Cow;
    let text = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    if text.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        return Cow::Borrowed(body);
    }
    let mut drops: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while let Some(off) = body[i..].iter().position(|&b| b == b'<') {
        let start = i + off;
        let rest = &body[start..];
        if let Some(len) = skip_non_element(rest) {
            i = start + len;
            continue;
        }
        let name_len = rest[1..]
            .iter()
            .position(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.')))
            .unwrap_or(rest.len() - 1);
        let name = &rest[1..1 + name_len];
        let local = name.strip_prefix(b"atom:").unwrap_or(name);
        if name.is_empty() || !TEXT_CONSTRUCTS.contains(&local) {
            i = start + 1 + name_len;
            continue;
        }
        // Find the end of the start tag, honouring quoted attribute values.
        let mut quote = None;
        let Some(gt) = rest.iter().enumerate().skip(1 + name_len).find_map(|(k, &b)| {
            match (quote, b) {
                (None, b'"' | b'\'') => quote = Some(b),
                (Some(q), _) if b == q => quote = None,
                (None, b'>') => return Some(k),
                _ => {}
            }
            None
        }) else {
            break;
        };
        i = start + gt + 1;
        let attrs = &rest[1 + name_len..gt];
        let self_closing = attrs.ends_with(b"/");
        let attrs = attributes(attrs);
        if attrs.iter().any(|(k, _)| *k == b"src") {
            continue;
        }
        if !self_closing && attrs.iter().any(|(k, v)| *k == b"type" && v.trim_ascii() == b"xhtml") {
            // XHTML content is markup of its own: a `<summary>` or `<title>` in it is not an Atom construct. Step
            // over the whole element.
            i = start + gt + 1 + element_end(&rest[gt + 1..], name);
            continue;
        }
        if self_closing {
            drops.push((start, i));
            continue;
        }
        let blank = blank_prefix(&rest[gt + 1..]);
        let close = &rest[gt + 1 + blank..];
        if close.starts_with(b"</") && close[2..].starts_with(name) {
            let tail = &close[2 + name.len()..];
            let tws = tail.iter().take_while(|b| b.is_ascii_whitespace()).count();
            if tail.get(tws) == Some(&b'>') {
                i = start + gt + 1 + blank + 2 + name.len() + tws + 1;
                drops.push((start, i));
            }
        }
    }
    if drops.is_empty() {
        return Cow::Borrowed(body);
    }
    let mut out = Vec::with_capacity(body.len());
    let mut last = 0;
    for (s, e) in drops {
        out.extend_from_slice(&body[last..s]);
        last = e;
    }
    out.extend_from_slice(&body[last..]);
    Cow::Owned(out)
}

/// `(name, value)` of the attributes in the inside of a start tag (after its name), quoted values honoured: an
/// `src=` inside another attribute's value is not an attribute.
fn attributes(s: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    let skip_ws = |i: &mut usize| {
        while s.get(*i).is_some_and(|b| b.is_ascii_whitespace() || *b == b'/') {
            *i += 1;
        }
    };
    loop {
        skip_ws(&mut i);
        let start = i;
        while s.get(i).is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b'=' | b'/')) {
            i += 1;
        }
        if i == start {
            return out;
        }
        let name = &s[start..i];
        while s.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let mut value: &[u8] = &[];
        if s.get(i) == Some(&b'=') {
            i += 1;
            while s.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            match s.get(i) {
                Some(&q @ (b'"' | b'\'')) => {
                    let end = s[i + 1..].iter().position(|&b| b == q).map_or(s.len(), |p| i + 1 + p);
                    value = &s[i + 1..end];
                    i = (end + 1).min(s.len());
                }
                _ => {
                    let end = s[i..].iter().position(u8::is_ascii_whitespace).map_or(s.len(), |p| i + p);
                    value = &s[i..end];
                    i = end;
                }
            }
        }
        out.push((name, value));
    }
}

/// Length up to and including the end tag `</name>` that closes an element whose content is `s`, counting nested
/// elements of the same name; comments and CDATA are skipped. The rest of the input if it is never closed.
fn element_end(s: &[u8], name: &[u8]) -> usize {
    let mut depth = 1usize;
    let mut i = 0;
    while let Some(off) = s[i..].iter().position(|&b| b == b'<') {
        let at = i + off;
        let rest = &s[at..];
        if let Some(len) = skip_non_element(rest) {
            i = at + len;
            continue;
        }
        let (close, name_at) = if rest.get(1) == Some(&b'/') { (true, 2) } else { (false, 1) };
        let after = &rest[name_at..];
        let matches = after.starts_with(name)
            && after.get(name.len()).is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'));
        if !matches {
            i = at + 1;
            continue;
        }
        // Only a tag of this name is read to its end, so the scan stays linear.
        let gt = rest.iter().position(|&b| b == b'>').map_or(rest.len(), |p| p + 1);
        if close {
            depth -= 1;
            if depth == 0 {
                return at + gt;
            }
        } else if !rest[..gt].ends_with(b"/>") {
            depth += 1;
        }
        i = at + gt;
    }
    s.len()
}

/// Length of the comment, CDATA section, processing instruction or
/// declaration `rest` starts with (to the end of input if unterminated).
fn skip_non_element(rest: &[u8]) -> Option<usize> {
    let (open, close) = [(&b"<!--"[..], &b"-->"[..]), (b"<![CDATA[", b"]]>"), (b"<?", b"?>"), (b"<!", b">")]
        .into_iter()
        .find(|(open, _)| rest.starts_with(open))?;
    Some(find(&rest[open.len()..], close).map_or(rest.len(), |p| open.len() + p + close.len()))
}

/// Length of the leading run of whitespace, comments and whitespace-only
/// CDATA sections: content feed-rs reads as empty text.
fn blank_prefix(s: &[u8]) -> usize {
    let mut n = 0;
    loop {
        let rest = &s[n..];
        let ws = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        if ws > 0 {
            n += ws;
            continue;
        }
        let (open, close): (&[u8], &[u8]) = if rest.starts_with(b"<!--") {
            (b"<!--", b"-->")
        } else if rest.starts_with(b"<![CDATA[") {
            (b"<![CDATA[", b"]]>")
        } else {
            return n;
        };
        let Some(p) = find(&rest[open.len()..], close) else { return n };
        let inner = &rest[open.len()..open.len() + p];
        if open == b"<![CDATA[" && !inner.iter().all(u8::is_ascii_whitespace) {
            return n;
        }
        n += open.len() + p + close.len();
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// SHA-256 over the parts, each prefixed with its length (u64, little endian). Streamed: no part is copied.
fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for p in parts {
        ctx.update(&(p.len() as u64).to_le_bytes());
        ctx.update(p);
    }
    ctx.finish().as_ref().try_into().expect("SHA-256 is 32 bytes")
}

#[cfg(test)]
mod tests;
