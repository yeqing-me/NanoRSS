//! Folders, feeds, discovery and OPML (docs/design.md §9).

use super::{ApiError, ApiJson, AppState};
use crate::feed::{self, discover};
use crate::fetch::{Fetcher, Outcome};
use crate::filter::{self, FilterConfig};
use crate::opml;
use crate::safehttp::{self, SafeHttp, ua};
use crate::store::feeds::{self as store_feeds, Changes, FeedInfo, NewFeed, ProxyMode};
use crate::store::folders::{self, Folder};
use crate::store::{self, Store, entries, proxies, settings};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::Instant;
use url::Url;

pub const MAX_URL_LEN: usize = 8192;
const TITLE_CHARS: usize = 300;
/// Minimum gap between fetches of one feed triggered by hand.
const REFRESH_EVERY: i64 = 30;
const REFRESH_ALL_EVERY: i64 = 60;
const MAX_REPORTED_FAILURES: usize = 100;
const ACCEPT_ANY_FEED: &str = "application/atom+xml, application/rss+xml, application/feed+json, \
                               text/html;q=0.9, application/xml;q=0.8, */*;q=0.5";

/// Normalise and check a subscription URL: http(s) only, no credentials,
/// within length limits and allowed by the outbound policy. Bare host names
/// get `https://`.
pub fn feed_url(raw: &str, http: &SafeHttp) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_URL_LEN {
        return Err(format!("URL must be 1 to {MAX_URL_LEN} bytes"));
    }
    let mut url = match Url::parse(raw) {
        Err(url::ParseError::RelativeUrlWithoutBase) => Url::parse(&format!("https://{raw}")),
        other => other,
    }
    .map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are supported".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in URLs are not supported".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("URL has no host".into());
    }
    url.set_fragment(None);
    http.check_url(&url).map_err(|d| format!("blocked: {d}"))?;
    Ok(url)
}

/// Trimmed title; empty means "none".
fn clean_title(raw: &str) -> Result<Option<String>, ApiError> {
    let t = raw.trim();
    if t.chars().count() > TITLE_CHARS || t.chars().any(char::is_control) {
        return Err(ApiError::invalid("invalid_title", format!("title must be at most {TITLE_CHARS} characters")));
    }
    Ok((!t.is_empty()).then(|| t.to_owned()))
}

/// A `User-Agent` from the client: `None` for an empty one ("not set").
pub(super) fn clean_user_agent(raw: &str) -> Result<Option<String>, ApiError> {
    ua::clean(raw).map_err(|m| ApiError::invalid("invalid_user_agent", m))
}

/// Check a proxy choice against the database (inside the write transaction).
pub(super) fn check_proxy(
    c: &rusqlite::Connection,
    mode: ProxyMode,
    proxy_id: Option<i64>,
) -> anyhow::Result<Result<(), ApiError>> {
    Ok(match (mode, proxy_id) {
        (ProxyMode::Proxy, Some(id)) if proxies::exists(c, id)? => Ok(()),
        (ProxyMode::Proxy, Some(_)) => Err(ApiError::invalid("invalid_proxy", "no such proxy")),
        (ProxyMode::Proxy, None) => Err(ApiError::invalid("invalid_proxy", "proxy_mode \"proxy\" needs a proxy_id")),
        (_, Some(_)) => Err(ApiError::invalid("invalid_proxy", "proxy_id is only allowed with proxy_mode \"proxy\"")),
        (_, None) => Ok(()),
    })
}

pub(super) fn check_folder(c: &rusqlite::Connection, folder_id: Option<i64>) -> anyhow::Result<Result<(), ApiError>> {
    Ok(match folder_id {
        Some(id) if folders::get(c, id)?.is_none() => Err(ApiError::invalid("invalid_folder", "no such folder")),
        _ => Ok(()),
    })
}

// ---- folders ----

pub async fn list_folders(State(state): State<AppState>) -> Result<Json<Vec<Folder>>, ApiError> {
    Ok(Json(state.inner.store.read(folders::list).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderBody {
    name: Option<String>,
}

fn folder_name(raw: &str) -> Result<String, ApiError> {
    folders::clean_name(raw).ok_or_else(|| {
        ApiError::invalid("invalid_name", format!("name must be 1 to {} characters", folders::MAX_NAME_CHARS))
    })
}

fn duplicate_folder(e: anyhow::Error) -> ApiError {
    if store::is_unique_violation(&e) {
        ApiError::conflict("duplicate", "a folder with this name already exists")
    } else {
        e.into()
    }
}

pub async fn create_folder(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<FolderBody>,
) -> Result<(StatusCode, Json<Folder>), ApiError> {
    let name = folder_name(body.name.as_deref().unwrap_or_default())?;
    let folder = state
        .inner
        .store
        .write(move |tx| {
            let id = folders::create(tx, &name, store::now())?;
            folders::get(tx, id)?.ok_or_else(|| anyhow::anyhow!("folder vanished"))
        })
        .await
        .map_err(duplicate_folder)?;
    Ok((StatusCode::CREATED, Json(folder)))
}

pub async fn update_folder(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    ApiJson(body): ApiJson<FolderBody>,
) -> Result<Json<Folder>, ApiError> {
    let name = body.name.as_deref().map(folder_name).transpose()?;
    let folder = state
        .inner
        .store
        .write(move |tx| {
            folders::update(tx, id, name.as_deref())?;
            folders::get(tx, id)
        })
        .await
        .map_err(duplicate_folder)?;
    folder.map(Json).ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderOrder {
    ids: Vec<i64>,
}

/// Every folder in the order to list them in. All positions change in one transaction, or none does.
pub async fn order_folders(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<FolderOrder>,
) -> Result<Json<Vec<Folder>>, ApiError> {
    let listed = state
        .inner
        .store
        .write(move |tx| Ok(if folders::reorder(tx, &body.ids)? { Some(folders::list(tx)?) } else { None }))
        .await?;
    listed.map(Json).ok_or_else(|| ApiError::invalid("invalid_order", "ids must name every folder exactly once"))
}

pub async fn delete_folder(State(state): State<AppState>, Path(id): Path<i64>) -> Result<StatusCode, ApiError> {
    let deleted = state.inner.store.write(move |tx| folders::delete(tx, id)).await?;
    if deleted { Ok(StatusCode::NO_CONTENT) } else { Err(ApiError::not_found()) }
}

// ---- feeds ----

pub async fn list_feeds(State(state): State<AppState>) -> Result<Json<Vec<FeedInfo>>, ApiError> {
    Ok(Json(state.inner.store.read(store_feeds::list).await?))
}

pub async fn get_feed(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<FeedInfo>, ApiError> {
    let feed = state.inner.store.read(move |c| store_feeds::get(c, id)).await?;
    feed.map(Json).ok_or_else(ApiError::not_found)
}

fn default_true() -> bool {
    true
}

/// A new subscription. Everything but `url` is optional; the settings a subscription can have are accepted here
/// too, so one request brings back a feed exactly as it was ("subscribe again").
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateFeed {
    url: String,
    folder_id: Option<i64>,
    #[serde(default)]
    proxy_mode: ProxyMode,
    proxy_id: Option<i64>,
    title: Option<String>,
    /// This subscription's own `User-Agent`, sent from the first fetch on; `null` or `""` follows the global setting.
    #[serde(default)]
    user_agent: Option<String>,
    /// Fetch the full text of every new entry from the article's own page.
    #[serde(default)]
    fulltext: bool,
    /// Fixed polling interval in seconds; `null` = adaptive.
    #[serde(default)]
    interval: Option<i64>,
    /// `false`: subscribe paused, without a first fetch.
    #[serde(default = "default_true")]
    enabled: bool,
    /// Keyword blacklist rules; disabled by default.
    #[serde(default)]
    filter: Option<FilterConfig>,
}

fn check_interval(secs: i64) -> Result<(), ApiError> {
    let (lo, hi) = settings::INTERVAL_RANGE;
    if !(lo..=hi).contains(&secs) {
        return Err(ApiError::invalid("out_of_range", format!("interval must be between {lo} and {hi} seconds")));
    }
    Ok(())
}

/// Subscribe and fetch once; a feed whose first fetch fails is not kept. A paused subscription (`enabled: false`)
/// is kept without a fetch.
pub async fn create_feed(
    State(state): State<AppState>,
    ApiJson(mut body): ApiJson<CreateFeed>,
) -> Result<(StatusCode, Json<FeedInfo>), ApiError> {
    let s = &state.inner;
    let url = feed_url(&body.url, s.fetcher.http()).map_err(|m| ApiError::invalid("invalid_url", m))?;
    let user_title = body.title.as_deref().map(clean_title).transpose()?.flatten();
    let user_agent = body.user_agent.as_deref().map(clean_user_agent).transpose()?.flatten();
    if let Some(secs) = body.interval {
        check_interval(secs)?;
    }
    if let Some(filter) = &mut body.filter {
        filter::dedupe_config(filter);
        filter::validate_config(filter).map_err(|m| ApiError::invalid("invalid_filter", m))?;
    }
    let placeholder = url.host_str().unwrap_or_default().to_owned();
    let feed = NewFeed {
        url: url.to_string(),
        title: placeholder,
        folder_id: body.folder_id,
        proxy_mode: body.proxy_mode,
        proxy_id: body.proxy_id,
    };
    let enabled = body.enabled;
    let changes = Changes {
        user_title: user_title.map(Some),
        user_agent: user_agent.map(Some),
        fulltext: body.fulltext.then_some(true),
        interval_override: body.interval.map(Some),
        enabled: (!enabled).then_some(false),
        filter: body.filter,
        ..Default::default()
    };
    let id = s
        .store
        .write(move |tx| {
            if let Err(e) = check_proxy(tx, feed.proxy_mode, feed.proxy_id)? {
                return Ok(Err(e));
            }
            if let Err(e) = check_folder(tx, feed.folder_id)? {
                return Ok(Err(e));
            }
            if store_feeds::id_by_url(tx, &feed.url)?.is_some() {
                return Ok(Err(ApiError::conflict("duplicate", "already subscribed to this URL")));
            }
            let now = store::now();
            let id = store_feeds::insert(tx, &feed, now)?;
            store_feeds::update(tx, id, &changes, now)?;
            if enabled {
                // Last: the settings above may have made the feed due.
                store_feeds::hold_for_first_fetch(tx, id, now)?;
            }
            Ok(Ok(id))
        })
        .await??;

    if enabled {
        // In a task of its own, so a client that goes away does not leave the feed held and unfetched.
        let (fetcher, store) = (s.fetcher.clone(), s.store.clone());
        let fetched = tokio::spawn(async move { first_fetch(&fetcher, &store, id).await })
            .await
            .map_err(anyhow::Error::from)??;
        fetched.map_err(|msg| ApiError::invalid("fetch_failed", msg))?;
    }
    let info = s.store.read(move |c| store_feeds::get(c, id)).await?.ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// The first fetch of a new subscription, owned by the request that added it (the feed is held away from the
/// scheduler, see [`store_feeds::FIRST_FETCH_HOLD`]). Anything but a feed that answered removes the subscription
/// again; `Ok(Err(_))` says why.
pub(super) async fn first_fetch(fetcher: &Fetcher, store: &Store, id: i64) -> anyhow::Result<Result<(), String>> {
    let why = match fetcher.refresh(id).await {
        Ok(Outcome::Updated(_) | Outcome::NotModified) => return Ok(Ok(())),
        Ok(Outcome::Failed(msg)) => msg,
        Ok(Outcome::Busy) => "the feed was already being fetched; try again".to_owned(),
        Ok(Outcome::Skipped) => "the subscription changed during its first fetch; try again".to_owned(),
        Err(e) => {
            if let Err(cleanup) = store.write(move |tx| store_feeds::delete(tx, id)).await {
                tracing::warn!(feed = id, error = %format!("{cleanup:#}"), "removing a feed after a failed first fetch");
            }
            return Err(e);
        }
    };
    store.write(move |tx| store_feeds::delete(tx, id)).await?;
    Ok(Err(why))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeed {
    /// `null` or `""` resets to the title from the feed.
    #[serde(default, deserialize_with = "store::double_option")]
    title: Option<Option<String>>,
    #[serde(default, deserialize_with = "store::double_option")]
    folder_id: Option<Option<i64>>,
    proxy_mode: Option<ProxyMode>,
    proxy_id: Option<i64>,
    enabled: Option<bool>,
    /// Fixed polling interval in seconds; `null` = adaptive.
    #[serde(default, deserialize_with = "store::double_option")]
    interval: Option<Option<i64>>,
    /// A new address for a plain feed; it is fetched right away and the entries stay.
    url: Option<String>,
    /// Fetch the full text of every new entry from the article's own page.
    fulltext: Option<bool>,
    /// This subscription's own `User-Agent`; `null` or `""` follows the global setting.
    #[serde(default, deserialize_with = "store::double_option")]
    user_agent: Option<Option<String>>,
    /// Keyword blacklist rules; omitted leaves them unchanged.
    filter: Option<FilterConfig>,
}

/// How many subscriptions one bulk request may name.
const MAX_BULK: usize = 1000;

fn check_ids(ids: &[i64]) -> Result<(), ApiError> {
    if ids.is_empty() || ids.len() > MAX_BULK {
        return Err(ApiError::invalid("invalid_ids", format!("name between 1 and {MAX_BULK} subscriptions")));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ids {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateMany {
    ids: Vec<i64>,
    #[serde(default, deserialize_with = "store::double_option")]
    folder_id: Option<Option<i64>>,
    proxy_mode: Option<ProxyMode>,
    proxy_id: Option<i64>,
    enabled: Option<bool>,
}

/// Move, re-route, pause or resume several subscriptions in one transaction: all of them or none.
pub async fn update_many(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<UpdateMany>,
) -> Result<Json<Vec<FeedInfo>>, ApiError> {
    check_ids(&body.ids)?;
    if body.proxy_mode.is_none() && body.proxy_id.is_some() {
        return Err(ApiError::invalid("invalid_proxy", "set proxy_mode together with proxy_id"));
    }
    let changes = Changes {
        folder_id: body.folder_id,
        proxy: body.proxy_mode.map(|m| (m, body.proxy_id)),
        enabled: body.enabled,
        ..Default::default()
    };
    let wake = changes.enabled == Some(true) || changes.proxy.is_some();
    // Each subscription once, in the order named.
    let mut seen = HashSet::new();
    let ids: Vec<i64> = body.ids.into_iter().filter(|id| seen.insert(*id)).collect();
    let s = &state.inner;
    let feeds = s
        .store
        .write(move |tx| {
            if let Some((mode, proxy)) = changes.proxy
                && let Err(e) = check_proxy(tx, mode, proxy)?
            {
                return Ok(Err(e));
            }
            if let Err(e) = check_folder(tx, changes.folder_id.flatten())? {
                return Ok(Err(e));
            }
            let now = store::now();
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if !store_feeds::update(tx, id, &changes, now)?.found {
                    // Returning an error rolls the whole transaction back.
                    anyhow::bail!(MissingFeed(id));
                }
                out.extend(store_feeds::get(tx, id)?);
            }
            Ok(Ok(out))
        })
        .await;
    let feeds = match feeds {
        Ok(v) => v?,
        Err(e) => match e.downcast_ref::<MissingFeed>() {
            Some(MissingFeed(id)) => return Err(ApiError::invalid("invalid_feed", format!("no such feed: {id}"))),
            None => return Err(e.into()),
        },
    };
    if wake {
        s.fetcher.wake();
    }
    Ok(Json(feeds))
}

#[derive(Debug)]
struct MissingFeed(i64);

impl std::fmt::Display for MissingFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no such feed: {}", self.0)
    }
}

impl std::error::Error for MissingFeed {}

#[derive(Serialize)]
pub struct Deleted {
    deleted: usize,
}

/// Unsubscribe from several feeds at once; ids that no longer exist are skipped.
pub async fn delete_many(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<Ids>,
) -> Result<Json<Deleted>, ApiError> {
    check_ids(&body.ids)?;
    let deleted = state
        .inner
        .store
        .write(move |tx| {
            let mut n = 0;
            for id in body.ids {
                n += usize::from(store_feeds::delete(tx, id)?);
            }
            Ok(n)
        })
        .await?;
    Ok(Json(Deleted { deleted }))
}

/// Make the named feeds due now.
pub async fn refresh_many(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<Ids>,
) -> Result<(StatusCode, Json<Scheduled>), ApiError> {
    check_ids(&body.ids)?;
    let s = &state.inner;
    let now = store::now();
    let scheduled = s.store.write(move |tx| store_feeds::refresh_many(tx, &body.ids, now)).await?;
    s.fetcher.wake();
    Ok((StatusCode::ACCEPTED, Json(Scheduled { scheduled })))
}

pub async fn update_feed(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    ApiJson(mut body): ApiJson<UpdateFeed>,
) -> Result<Json<FeedInfo>, ApiError> {
    let user_title = match body.title {
        Some(Some(t)) => Some(clean_title(&t)?),
        Some(None) => Some(None),
        None => None,
    };
    if let Some(Some(secs)) = body.interval {
        check_interval(secs)?;
    }
    if body.proxy_mode.is_none() && body.proxy_id.is_some() {
        return Err(ApiError::invalid("invalid_proxy", "set proxy_mode together with proxy_id"));
    }
    if let Some(filter) = &mut body.filter {
        filter::dedupe_config(filter);
        filter::validate_config(filter).map_err(|m| ApiError::invalid("invalid_filter", m))?;
    }
    let user_agent = match &body.user_agent {
        Some(Some(raw)) => Some(clean_user_agent(raw)?),
        Some(None) => Some(None),
        None => None,
    };
    let s = &state.inner;
    let url = match &body.url {
        Some(raw) => {
            Some(feed_url(raw, s.fetcher.http()).map_err(|m| ApiError::invalid("invalid_url", m))?.to_string())
        }
        None => None,
    };
    let changes = Changes {
        user_title,
        folder_id: body.folder_id,
        proxy: body.proxy_mode.map(|m| (m, body.proxy_id)),
        enabled: body.enabled,
        interval_override: body.interval,
        url,
        fulltext: body.fulltext,
        user_agent,
        filter: body.filter,
    };
    let wake = changes.enabled == Some(true)
        || changes.proxy.is_some()
        || changes.url.is_some()
        || changes.user_agent.is_some()
        || changes.filter.is_some();
    let fulltext_on = changes.fulltext == Some(true);
    let info = s
        .store
        .write(move |tx| {
            let mut changes = changes;
            if changes.user_agent == Some(None)
                && store_feeds::get(tx, id)?.is_some_and(|current| current.nodeseek.is_some())
            {
                changes.user_agent = Some(Some(ua::compatible()));
            }
            if let Some(url) = &changes.url {
                let Some(current) = store_feeds::get(tx, id)? else { return Ok(Err(ApiError::not_found())) };
                if (current.kind != "feed" || current.nodeseek.is_some()) && current.url != *url {
                    return Ok(Err(ApiError::invalid(
                        "url_fixed",
                        "the address of this subscription cannot be changed",
                    )));
                }
                if store_feeds::id_by_url(tx, url)?.is_some_and(|other| other != id) {
                    return Ok(Err(ApiError::conflict("duplicate", "already subscribed to this URL")));
                }
            }
            if let Some((mode, proxy)) = changes.proxy
                && let Err(e) = check_proxy(tx, mode, proxy)?
            {
                return Ok(Err(e));
            }
            if let Err(e) = check_folder(tx, changes.folder_id.flatten())? {
                return Ok(Err(e));
            }
            let result = store_feeds::update(tx, id, &changes, store::now())?;
            if !result.found {
                return Ok(Err(ApiError::not_found()));
            }
            let Some(mut info) = store_feeds::get(tx, id)? else { return Ok(Err(ApiError::not_found())) };
            info.refetch_scheduled = Some(result.refetch_scheduled);
            Ok(Ok(info))
        })
        .await??;
    if wake || info.refetch_scheduled == Some(true) {
        s.fetcher.wake();
    }
    if fulltext_on {
        s.fetcher.queue_fulltext(id);
    }
    Ok(Json(info))
}

/// Entries hidden by subscription keyword filters, newest first.
pub async fn list_filtered(State(state): State<AppState>) -> Result<Json<Vec<entries::FilteredEntry>>, ApiError> {
    Ok(Json(state.inner.store.read(|c| entries::list_filtered(c, 200)).await?))
}

/// Remove selected entries from the filtered list; they are tombstoned so later fetches do not bring them back.
pub async fn delete_filtered(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<Ids>,
) -> Result<Json<Deleted>, ApiError> {
    check_ids(&body.ids)?;
    let now = store::now();
    let deleted = state.inner.store.write(move |tx| entries::delete_filtered(tx, &body.ids, now)).await?;
    Ok(Json(Deleted { deleted }))
}

/// The stored site icon. Its URL carries the icon's version (`FeedInfo::icon`), so it can be cached for good.
pub async fn feed_icon(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let icon = state.inner.store.read(move |c| crate::store::icons::get(c, id)).await?;
    let Some((mime, data)) = icon else { return Err(ApiError::not_found()) };
    let mime = HeaderValue::from_str(&mime).unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let cache = HeaderValue::from_static("private, max-age=31536000, immutable");
    Ok(([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)], data).into_response())
}

pub async fn delete_feed(State(state): State<AppState>, Path(id): Path<i64>) -> Result<StatusCode, ApiError> {
    let deleted = state.inner.store.write(move |tx| store_feeds::delete(tx, id)).await?;
    if deleted { Ok(StatusCode::NO_CONTENT) } else { Err(ApiError::not_found()) }
}

#[derive(Serialize)]
pub struct RefreshResult {
    /// `updated`, `not_modified`, `failed` or `skipped` (disabled).
    outcome: &'static str,
    inserted: usize,
    updated: usize,
    error: Option<String>,
    feed: FeedInfo,
}

pub async fn refresh_feed(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<RefreshResult>, ApiError> {
    let s = &state.inner;
    let before = s.store.read(move |c| store_feeds::get(c, id)).await?.ok_or_else(ApiError::not_found)?;
    let wait = before.last_fetched_at.map_or(0, |t| t + REFRESH_EVERY - store::now());
    if wait > 0 {
        return Err(ApiError::rate_limited("too_soon", "this feed was fetched moments ago", wait));
    }
    let (outcome, inserted, updated, error) = match s.fetcher.refresh(id).await? {
        Outcome::Updated(st) => ("updated", st.inserted, st.updated, None),
        Outcome::NotModified => ("not_modified", 0, 0, None),
        Outcome::Failed(e) => ("failed", 0, 0, Some(e)),
        Outcome::Skipped => ("skipped", 0, 0, None),
        Outcome::Busy => return Err(ApiError::conflict("busy", "this feed is being fetched right now")),
    };
    let feed = s.store.read(move |c| store_feeds::get(c, id)).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(RefreshResult { outcome, inserted, updated, error, feed }))
}

/// What to try; whatever is left out is taken from the subscription as stored.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestFeed {
    url: Option<String>,
    proxy_mode: Option<ProxyMode>,
    proxy_id: Option<i64>,
    /// `null` or `""`: follow the global setting.
    #[serde(default, deserialize_with = "store::double_option")]
    user_agent: Option<Option<String>>,
}

#[derive(Serialize)]
pub struct FeedTest {
    /// The address answered with a feed.
    ok: bool,
    /// HTTP status, if a response came back.
    status: Option<u16>,
    elapsed_ms: u64,
    /// The network error, or what is wrong with the document; `None` for a plain HTTP error status.
    error: Option<String>,
    /// The `User-Agent` that was sent.
    user_agent: String,
}

/// Fetch a subscription's address once with the given network and `User-Agent`, without touching the
/// subscription or its schedule: a way to see whether a setting helps before saving it.
pub async fn test_feed(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    ApiJson(body): ApiJson<TestFeed>,
) -> Result<Json<FeedTest>, ApiError> {
    let s = &state.inner;
    if body.proxy_mode.is_none() && body.proxy_id.is_some() {
        return Err(ApiError::invalid("invalid_proxy", "set proxy_mode together with proxy_id"));
    }
    let own = match &body.user_agent {
        Some(Some(raw)) => Some(clean_user_agent(raw)?),
        Some(None) => Some(None),
        None => None,
    };
    let probe = body.proxy_mode.map(|m| (m, body.proxy_id));
    let (feed, global) = s
        .store
        .read(move |c| {
            let Some(feed) = store_feeds::get(c, id)? else { return Ok(Err(ApiError::not_found())) };
            if let Some((mode, proxy)) = probe
                && let Err(e) = check_proxy(c, mode, proxy)?
            {
                return Ok(Err(e));
            }
            Ok(Ok((feed, settings::Settings::load(c)?.user_agent)))
        })
        .await??;
    let url = feed_url(body.url.as_deref().unwrap_or(&feed.url), s.fetcher.http())
        .map_err(|m| ApiError::invalid("invalid_url", m))?;
    let (mode, proxy_id) = probe.unwrap_or((feed.proxy_mode, feed.proxy_id));
    let fallback = if feed.nodeseek.is_some() { ua::compatible() } else { global.unwrap_or_else(ua::default) };
    let user_agent = match own {
        Some(Some(value)) => value,
        Some(None) => fallback,
        None => feed.user_agent.unwrap_or(fallback),
    };

    let mut req = safehttp::Request::get(url).with_user_agent(Some(user_agent.as_str()));
    req.headers.insert(header::ACCEPT, HeaderValue::from_static(crate::fetch::ACCEPT_FEEDS));
    let started = Instant::now();
    let result = s.fetcher.get_via(req, mode, proxy_id).await?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let (status, error) = match result {
        Err(e) => (None, Some(e)),
        Ok(f) if !f.status.is_success() => (Some(f.status.as_u16()), None),
        Ok(f) => {
            let status = f.status.as_u16();
            let (page, final_url) = (f.body, f.url);
            let parsed = crate::heavy(move || feed::parse_owned(page, &final_url).map(drop)).await?;
            (Some(status), parsed.err().map(|e| e.to_string()))
        }
    };
    let ok = error.is_none() && status.is_some_and(|code| (200..300).contains(&code));
    Ok(Json(FeedTest { ok, status, elapsed_ms, error, user_agent }))
}

#[derive(Serialize)]
pub struct Scheduled {
    scheduled: usize,
}

/// Make every enabled feed due; the scheduler works through them.
pub async fn refresh_all(State(state): State<AppState>) -> Result<(StatusCode, Json<Scheduled>), ApiError> {
    let s = &state.inner;
    let now = store::now();
    let wait = *s.last_refresh_all.lock().unwrap_or_else(|e| e.into_inner()) + REFRESH_ALL_EVERY - now;
    if wait > 0 {
        return Err(ApiError::rate_limited("too_soon", "a refresh of all feeds was requested moments ago", wait));
    }
    let scheduled = s.store.write(move |tx| store_feeds::refresh_all(tx, now)).await?;
    // Only a refresh that happened counts: a failed write must not lock the button for a minute.
    *s.last_refresh_all.lock().unwrap_or_else(|e| e.into_inner()) = now;
    s.fetcher.wake();
    Ok((StatusCode::ACCEPTED, Json(Scheduled { scheduled })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverBody {
    url: String,
    #[serde(default)]
    proxy_mode: ProxyMode,
    proxy_id: Option<i64>,
}

#[derive(Serialize)]
pub struct Discovered {
    candidates: Vec<discover::Candidate>,
}

/// Is `url` itself a feed, or does the page link to some?
pub async fn discover(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<DiscoverBody>,
) -> Result<Json<Discovered>, ApiError> {
    let s = &state.inner;
    let url = feed_url(&body.url, s.fetcher.http()).map_err(|m| ApiError::invalid("invalid_url", m))?;
    let (mode, proxy_id) = (body.proxy_mode, body.proxy_id);
    s.store.read(move |c| check_proxy(c, mode, proxy_id)).await??;
    let mut req = safehttp::Request::get(url.clone());
    req.headers.insert(header::ACCEPT, HeaderValue::from_static(ACCEPT_ANY_FEED));
    let fetched = s.fetcher.get_via(req, mode, proxy_id).await?.map_err(|e| ApiError::invalid("fetch_failed", e))?;
    if !fetched.status.is_success() {
        return Err(ApiError::invalid("fetch_failed", format!("HTTP {}", fetched.status)));
    }
    let final_url = fetched.url;
    let body = fetched.body;
    let candidates = crate::heavy(move || {
        if let Ok(parsed) = feed::parse(&body, &final_url) {
            // Subscribe to what the user typed; permanent redirects are
            // followed (and confirmed) by the fetcher.
            return vec![discover::Candidate { url: url.to_string(), title: parsed.meta.title }];
        }
        discover::links(&String::from_utf8_lossy(&body), &final_url)
    })
    .await?;
    if candidates.is_empty() {
        return Err(ApiError::invalid("no_feed_found", "no feed found at this address"));
    }
    Ok(Json(Discovered { candidates }))
}

// ---- OPML ----

pub async fn export_opml(State(state): State<AppState>) -> Result<Response, ApiError> {
    let xml =
        state.inner.store.read(|c| Ok(opml::export(&folders::list(c)?, &store_feeds::list(c)?, store::now()))).await?;
    let headers = [
        (header::CONTENT_TYPE, "text/x-opml; charset=utf-8"),
        (header::CONTENT_DISPOSITION, "attachment; filename=\"nanorss.opml\""),
    ];
    Ok((headers, xml).into_response())
}

/// Raw OPML document as the request body (≤ 2 MiB). Feeds are added
/// without a first fetch; the scheduler picks them up right away.
pub async fn import_opml(State(state): State<AppState>, body: Bytes) -> Result<Json<opml::ImportStats>, ApiError> {
    let s = &state.inner;
    let outlines = crate::blocking(move || opml::parse(&body))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|m| ApiError::invalid("invalid_opml", m))?;
    let mut failed = Vec::new();
    let mut valid: Vec<(String, opml::Outline)> = Vec::new();
    for o in outlines {
        match feed_url(&o.url, s.fetcher.http()) {
            Ok(url) => valid.push((url.to_string(), o)),
            Err(error) => failed.push(opml::ImportFailure { url: o.url.chars().take(300).collect(), error }),
        }
    }
    let mut stats = s.store.write(move |tx| opml::import(tx, &valid, store::now())).await?;
    failed.truncate(MAX_REPORTED_FAILURES);
    stats.failed = failed;
    if stats.imported > 0 {
        s.fetcher.wake();
    }
    Ok(Json(stats))
}
