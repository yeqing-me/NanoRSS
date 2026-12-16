//! Public collection pages under `/p/` (docs/design.md §7). No session
//! middleware, no cookies: everything here is anonymous and read-only.

use super::AppState;
use super::auth::ClientIp;
use crate::public::{self, Lang, View};
use crate::store::collections::{self, Collection, PublicEntry, PublicFeed, ShowContent};
use crate::store::settings::Settings;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Requests per minute and client address.
const PER_MINUTE: f64 = 120.0;
/// Most buckets kept, whatever the traffic: one per client address up to here, then one shared by every other.
const MAX_BUCKETS: usize = 10_000;
/// Least time between two sweeps of a full map: a flood of new addresses never costs a sweep per request.
const PRUNE_EVERY: Duration = Duration::from_secs(1);

const CACHE: &str = "public, max-age=60, stale-while-revalidate=300";

/// Tokens left and when they were counted.
type Bucket = (f64, Instant);

/// In-memory token bucket per client address, in at most [`MAX_BUCKETS`] buckets.
#[derive(Default)]
pub struct Limiter {
    state: Mutex<Buckets>,
}

#[derive(Default)]
struct Buckets {
    by_ip: HashMap<Option<IpAddr>, Bucket>,
    /// Shared by the addresses that found the map full: they are limited together until it has room again.
    overflow: Option<Bucket>,
    pruned_at: Option<Instant>,
}

impl Limiter {
    /// `Err(seconds)` when `ip` has to wait.
    fn take(&self, ip: Option<IpAddr>, now: Instant) -> Result<(), u64> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Buckets { by_ip, overflow, pruned_at } = &mut *state;
        if by_ip.len() >= MAX_BUCKETS
            && !by_ip.contains_key(&ip)
            && pruned_at.is_none_or(|at| now.duration_since(at) >= PRUNE_EVERY)
        {
            // Full buckets carry no state worth keeping.
            by_ip.retain(|_, (tokens, at)| *tokens + now.duration_since(*at).as_secs_f64() * RATE < PER_MINUTE);
            *pruned_at = Some(now);
        }
        let bucket = if by_ip.len() < MAX_BUCKETS || by_ip.contains_key(&ip) {
            by_ip.entry(ip).or_insert((PER_MINUTE, now))
        } else {
            overflow.get_or_insert((PER_MINUTE, now))
        };
        spend(bucket, now)
    }
}

/// Tokens per second.
const RATE: f64 = PER_MINUTE / 60.0;

/// Refill `bucket` up to `now`, then take one token from it.
fn spend((tokens, at): &mut Bucket, now: Instant) -> Result<(), u64> {
    *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * RATE).min(PER_MINUTE);
    *at = now;
    if *tokens >= 1.0 {
        *tokens -= 1.0;
        Ok(())
    } else {
        Err(((1.0 - *tokens) / RATE).ceil() as u64)
    }
}

/// A collection with the entries or member feeds a response needs.
type Loaded = (Collection, Vec<PublicEntry>, Vec<PublicFeed>, Settings);

/// What a request asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Html,
    Rss,
    Atom,
    Json,
    Opml,
}

impl Format {
    fn from_file(file: &str) -> Option<Self> {
        Some(match file {
            "feed.xml" => Self::Rss,
            "feed.atom" => Self::Atom,
            "feed.json" => Self::Json,
            "subscriptions.opml" => Self::Opml,
            _ => return None,
        })
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Html => "text/html; charset=utf-8",
            Self::Rss => "application/rss+xml; charset=utf-8",
            Self::Atom => "application/atom+xml; charset=utf-8",
            Self::Json => "application/feed+json; charset=utf-8",
            Self::Opml => "text/x-opml; charset=utf-8",
        }
    }
}

/// `GET /p/{slug}` (and the shared stylesheet, whose name no slug can take).
pub async fn page(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(wait) = state.inner.public_limit.take(ip, Instant::now()) {
        return too_many(wait);
    }
    if slug == "style.css" {
        return cached(public::STYLE.into(), "text/css; charset=utf-8", false, false, &headers);
    }
    // `/p/{slug}?` (an empty query) is the first page.
    let before = match query.as_deref().filter(|q| !q.is_empty()).map(parse_before) {
        None => None,
        Some(Some(c)) => Some(c),
        Some(None) => return not_found(),
    };
    render(&state, slug, Format::Html, before, &headers).await
}

/// `GET /p/{slug}/{file}`: a feed format, or one entry's own page
/// (`{sort_at}-{identity}`).
pub async fn file(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path((slug, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(wait) = state.inner.public_limit.take(ip, Instant::now()) {
        return too_many(wait);
    }
    if let Some(format) = Format::from_file(&file) {
        return render(&state, slug, format, None, &headers).await;
    }
    match public::parse_entry_key(&file) {
        Some((at, ident)) => entry(&state, slug, at, ident.to_owned(), &headers).await,
        None => not_found(),
    }
}

/// One entry with its neighbours. Titles-only collections have no entry
/// pages; their titles link to the original instead.
async fn entry(state: &AppState, slug: String, at: i64, ident: String, headers: &HeaderMap) -> Response {
    let Some(slug) = lookup_slug(slug) else { return not_found() };
    let loaded = state
        .inner
        .store
        .read(move |c| -> anyhow::Result<Option<(Collection, collections::Located, Settings)>> {
            let Some(col) = collections::published(c, &slug)? else { return Ok(None) };
            if col.settings.show_content == ShowContent::Title {
                return Ok(None);
            }
            let settings = Settings::load(c)?;
            Ok(collections::locate(c, col.id, col.settings.show_content, at, &ident)?.map(|l| (col, l, settings)))
        })
        .await;
    let (col, l, settings) = match loaded {
        Ok(Some(v)) => v,
        Ok(None) => return not_found(),
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "public entry failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let base = state.inner.config.base_url.as_str();
    let lang = Lang::negotiate(headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()));
    let view = View {
        collection: &col,
        base,
        entries: &[],
        next: None,
        lang,
        referrer_whitelist: &settings.referrer_whitelist,
    };
    let body = public::entry_html(&view, &l.entry, l.newer.as_ref(), l.older.as_ref());
    cached(body, Format::Html.content_type(), col.settings.noindex, true, headers)
}

/// The only accepted query is `before=<cursor>`.
fn parse_before(query: &str) -> Option<(i64, String)> {
    let cursor = query.strip_prefix("before=")?;
    public::parse_cursor(cursor).map(|(at, id)| (at, id.to_owned()))
}

async fn render(
    state: &AppState,
    slug: String,
    format: Format,
    before: Option<(i64, String)>,
    headers: &HeaderMap,
) -> Response {
    let Some(slug) = lookup_slug(slug) else { return not_found() };
    let loaded = state
        .inner
        .store
        .read(move |c| -> anyhow::Result<Option<Loaded>> {
            let Some(col) = collections::published(c, &slug)? else { return Ok(None) };
            let settings = Settings::load(c)?;
            let (entries, feeds) = match format {
                Format::Html => {
                    let before = before.as_ref().map(|(at, id)| (*at, id.as_str()));
                    (html_page(c, &col, before)?, Vec::new())
                }
                Format::Opml if !col.settings.publish_opml => return Ok(None),
                Format::Opml => (Vec::new(), collections::feeds(c, col.id)?),
                Format::Rss | Format::Atom | Format::Json if !col.settings.publish_feeds => return Ok(None),
                _ => {
                    let show = col.settings.show_content;
                    (collections::entries(c, col.id, show, None, col.settings.max_items as usize)?, Vec::new())
                }
            };
            Ok(Some((col, entries, feeds, settings)))
        })
        .await;
    let (col, mut entries, feeds, settings) = match loaded {
        Ok(Some(v)) => v,
        Ok(None) => return not_found(),
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "public page failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let next = if format == Format::Html && entries.len() > public::HTML_PAGE {
        entries.truncate(public::HTML_PAGE);
        entries.last().map(public::cursor)
    } else {
        None
    };
    let base = state.inner.config.base_url.as_str();
    // Only the HTML chrome is localised; feeds are the same for everyone.
    let lang = Lang::negotiate(headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()));
    let view = View {
        collection: &col,
        base,
        entries: &entries,
        next,
        lang,
        referrer_whitelist: &settings.referrer_whitelist,
    };
    let body = match format {
        Format::Html => public::html(&view),
        Format::Rss => public::rss(&view),
        Format::Atom => public::atom(&view),
        Format::Json => public::json(&view),
        Format::Opml => public::opml(&view, &feeds),
    };
    cached(body, format.content_type(), col.settings.noindex, format == Format::Html, headers)
}

/// The page's entries (one more than [`public::HTML_PAGE`] when an older page follows). The pages together show
/// the newest `max_items` entries, as the feeds do: the last page stops there.
fn html_page(
    c: &rusqlite::Connection,
    col: &Collection,
    before: Option<(i64, &str)>,
) -> anyhow::Result<Vec<PublicEntry>> {
    let (show, max) = (col.settings.show_content, usize::try_from(col.settings.max_items).unwrap_or(0));
    let shown = match before {
        None => 0,
        Some((at, ident)) => {
            // How many entries the pages up to the cursor showed: its position in the newest `max` (titles only, so
            // this stays cheap). A cursor whose entry is gone stands before its whole `sort_at` group, as in
            // `collections::entries`.
            let window = collections::entries(c, col.id, ShowContent::Title, None, max)?;
            match window.iter().position(|e| e.sort_at == at && e.identity == ident) {
                Some(i) => i + 1,
                None => window.iter().take_while(|e| e.sort_at > at).count(),
            }
        }
    };
    let left = max.saturating_sub(shown);
    if left == 0 {
        return Ok(Vec::new());
    }
    // The look-ahead entry tells that a next page exists, and is only asked for while one can.
    collections::entries(c, col.id, show, before, left.min(public::HTML_PAGE + 1))
}

/// The slug as stored (slugs are lowercase; addresses are not case-sensitive), if it can name a collection at all.
fn lookup_slug(slug: String) -> Option<String> {
    let slug = slug.to_ascii_lowercase();
    (public::slug_problem(&slug).is_none() || is_generated(&slug)).then_some(slug)
}

/// Slugs from [`public::random_slug`] are always valid; this only keeps
/// lookups for any other shape away from the database.
fn is_generated(slug: &str) -> bool {
    slug.len() == 26 && slug.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

/// 200 with an ETag over the body, or 304 when the client already has it.
/// `by_language`: the body follows `Accept-Language` (`Vary`).
fn cached(body: String, content_type: &'static str, noindex: bool, by_language: bool, req: &HeaderMap) -> Response {
    let digest = ring::digest::digest(&ring::digest::SHA256, body.as_bytes());
    let hex = crate::hex(&digest.as_ref()[..16]);
    let etag = format!("\"{hex}\"");
    let fresh = req
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*");
    let mut res = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut res = Response::new(Body::from(body));
        res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        res
    };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    if by_language {
        h.insert(header::VARY, HeaderValue::from_static("accept-language"));
    }
    if noindex {
        h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    }
    res
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")], "not found\n").into_response()
}

fn too_many(wait: u64) -> Response {
    (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, wait.max(1).to_string())], "too many requests\n")
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_refills() {
        let l = Limiter::default();
        let ip = Some(IpAddr::from([192, 0, 2, 1]));
        let t0 = Instant::now();
        for _ in 0..120 {
            assert!(l.take(ip, t0).is_ok());
        }
        assert_eq!(l.take(ip, t0), Err(1));
        // Another client is unaffected.
        assert!(l.take(Some(IpAddr::from([192, 0, 2, 2])), t0).is_ok());
        // Two tokens per second.
        assert!(l.take(ip, t0 + Duration::from_secs(1)).is_ok());
        assert!(l.take(ip, t0 + Duration::from_secs(1)).is_ok());
        assert!(l.take(ip, t0 + Duration::from_secs(1)).is_err());
    }

    /// However many addresses show up, the map never holds more than [`MAX_BUCKETS`]: the addresses that find it full
    /// (with nothing idle to drop) share one bucket, and get their own again once idle buckets can be dropped.
    #[test]
    fn limiter_map_has_a_hard_cap() {
        let l = Limiter::default();
        let addr = |i: u32| Some(IpAddr::from((0x0a00_0000 + i).to_be_bytes()));
        let t0 = Instant::now();
        for i in 0..MAX_BUCKETS as u32 {
            assert!(l.take(addr(i), t0).is_ok());
        }
        let len = |l: &Limiter| l.state.lock().unwrap().by_ip.len();
        assert_eq!(len(&l), MAX_BUCKETS);

        // Every bucket is in use: newcomers share the overflow bucket, the map does not grow.
        let newcomer = |i: u32| addr(MAX_BUCKETS as u32 + i);
        for i in 0..PER_MINUTE as u32 {
            assert!(l.take(newcomer(i), t0).is_ok(), "{i}");
        }
        assert!(l.take(newcomer(1_000_000), t0).is_err(), "the overflow bucket is shared");
        assert_eq!(len(&l), MAX_BUCKETS);
        // Known addresses keep their own buckets meanwhile.
        assert!(l.take(addr(7), t0).is_ok());

        // A flood within the sweep interval does not sweep again (nothing would be dropped anyway); 0.2 s refills
        // less than one token of the shared bucket.
        let pruned = l.state.lock().unwrap().pruned_at;
        assert!(l.take(newcomer(2_000_000), t0 + Duration::from_millis(200)).is_err());
        assert_eq!(l.state.lock().unwrap().pruned_at, pruned);

        // A minute later every bucket is full again (idle): they are dropped and a newcomer gets its own.
        let later = t0 + Duration::from_secs(61);
        assert!(l.take(newcomer(3_000_000), later).is_ok());
        assert_eq!(len(&l), 1);
    }

    /// Regression: with every bucket in use, a new client added a bucket anyway (and scanned the whole table for
    /// each), so many addresses at once grew the map without bound.
    #[test]
    fn limiter_never_holds_more_than_max_buckets() {
        let l = Limiter::default();
        let t0 = Instant::now();
        let ip = |i: usize| Some(IpAddr::from(std::net::Ipv6Addr::from(i as u128 + 1)));
        let len = |l: &Limiter| l.state.lock().unwrap().by_ip.len();
        // Each client takes a token, so no bucket is full and none can be dropped as idle. Past the cap they share
        // the overflow bucket, which runs dry: those requests may be refused.
        for i in 0..MAX_BUCKETS + 2_007 {
            let _ = l.take(ip(i), t0 + Duration::from_micros(i as u64));
            assert!(len(&l) <= MAX_BUCKETS, "after client {i}");
        }
        let state = l.state.lock().unwrap();
        // The clients that found room keep their buckets; the later ones got none of their own.
        assert!(state.by_ip.contains_key(&ip(0)));
        assert!(!state.by_ip.contains_key(&ip(MAX_BUCKETS + 2_006)));
        drop(state);
        // A client still known keeps its state: it is not evicted to make room for itself.
        let busy = ip(0);
        let now = t0 + Duration::from_secs(1);
        let mut granted = 0;
        while l.take(busy, now).is_ok() {
            granted += 1;
        }
        assert!(granted < 130, "{granted}");
        assert_eq!(l.take(busy, now), Err(1));
    }

    #[test]
    fn html_varies_by_language() {
        let html = cached("x".into(), "text/html; charset=utf-8", false, true, &HeaderMap::new());
        assert_eq!(html.headers()[header::VARY], "accept-language");
        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, html.headers()[header::ETAG].clone());
        let again = cached("x".into(), "text/html; charset=utf-8", false, true, &req);
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(again.headers()[header::VARY], "accept-language", "304 keeps Vary");
        let feed = cached("x".into(), "application/rss+xml; charset=utf-8", false, false, &HeaderMap::new());
        assert!(feed.headers().get(header::VARY).is_none());
    }

    #[test]
    fn before_query() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(parse_before(&format!("before=17.{id}")), Some((17, id.to_owned())));
        assert_eq!(parse_before("before=17.xyz"), None);
        assert_eq!(parse_before(&format!("after=17.{id}")), None);
        assert_eq!(parse_before(&format!("before=17.{id}&x=1")), None);
    }
}
