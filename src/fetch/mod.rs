//! Feed fetching: scheduler loop, single-fetch pipeline, daily maintenance
//! (docs/design.md §5.1–§5.3).

pub mod fulltext;
mod icon;
mod nodeseek_web;
pub mod schedule;
#[cfg(test)]
mod tests;

use crate::safehttp::{self, ProxyScheme, ProxySpec, Request, Route, SafeHttp};
use crate::secret::Keyring;
use crate::store::feeds::{self, FetchState, ProxyMode};
use crate::store::settings::Settings;
use crate::store::{self, Store, entries, maintenance};
use crate::{auth, feed, github};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, HeaderName, HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use url::Url;

const DUE_BATCH: usize = 64;
const TICK: Duration = Duration::from_secs(30);
const MAINTENANCE_EVERY: Duration = Duration::from_secs(24 * 3600);
const DAY: i64 = 86_400;
/// Auto-pause after this many consecutive failures ...
const PAUSE_AFTER_ERRORS: i64 = 10;
/// ... if the last success (or creation) is older than this.
const PAUSE_AFTER_SECS: i64 = 7 * DAY;
const MAX_ERROR_LEN: usize = 300;
/// Feeds waiting for an icon lookup or a full-text pass, at most (each feed at most once).
const QUEUE_CAP: usize = 1024;

pub(crate) const ACCEPT_FEEDS: &str = "application/atom+xml, application/rss+xml, application/feed+json, \
                            application/xml;q=0.9, text/xml;q=0.9, application/json;q=0.8, */*;q=0.5";

pub struct Fetcher {
    store: Store,
    http: Arc<SafeHttp>,
    /// Decrypts proxy passwords.
    keyring: Arc<Keyring>,
    wake: Notify,
    inflight: Mutex<HashSet<i64>>,
    global: Arc<Semaphore>,
    concurrency: u32,
    per_host: usize,
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// Feeds that just answered: their site icon may be due (see `icon`). Drained by one background task.
    icons: WorkQueue,
    /// Feeds whose new entries may want their full text (see `fulltext`). Drained by another task, so one slow
    /// article site never holds up the icons of every other feed.
    fulltext_feeds: WorkQueue,
    /// Entries whose full text is being fetched right now.
    fulltext_busy: Mutex<HashSet<i64>>,
    workers: AtomicBool,
}

/// Feed ids waiting for one background worker: each id at most once, at most [`QUEUE_CAP`] of them.
struct WorkQueue {
    state: Mutex<(VecDeque<i64>, HashSet<i64>)>,
    ready: Notify,
}

impl WorkQueue {
    fn new() -> Self {
        Self { state: Mutex::default(), ready: Notify::new() }
    }

    /// `false` when `id` is already waiting or the queue is full (the next fetch of the feed queues it again).
    fn push(&self, id: i64) -> bool {
        let mut state = lock(&self.state);
        if state.0.len() >= QUEUE_CAP || !state.1.insert(id) {
            return false;
        }
        state.0.push_back(id);
        drop(state);
        self.ready.notify_one();
        true
    }

    fn try_pop(&self) -> Option<i64> {
        let mut state = lock(&self.state);
        let id = state.0.pop_front()?;
        state.1.remove(&id);
        Some(id)
    }

    async fn pop(&self) -> i64 {
        loop {
            if let Some(id) = self.try_pop() {
                return id;
            }
            // A push in between leaves a permit behind: this does not miss it.
            self.ready.notified().await;
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.state).0.len()
    }
}

/// Store a parsed document: the converted entries, the ones left unconverted (`unchanged`), and the fetch result.
/// `None`, storing nothing, when the feed was reconfigured (a new address, route or name) or deleted while the
/// fetch ran: its entries belong to the old settings.
fn store_parsed(
    tx: &rusqlite::Connection,
    state: &feeds::FetchState,
    mut ok: feeds::Success,
    new_entries: &[entries::NewEntry],
    unchanged: &[entries::Unchanged],
    now: i64,
    oldest_allowed: i64,
) -> anyhow::Result<Option<entries::UpsertStats>> {
    let id = state.id;
    // Before any entry: a feed that went, whose id now names another, or that was reconfigured gets none.
    if !feeds::is_current(tx, state)? {
        return Ok(None);
    }
    let mut stats = entries::upsert(tx, id, new_entries, now, oldest_allowed)?;
    if !entries::confirm_unchanged(tx, id, unchanged, oldest_allowed, &mut stats)? {
        // A row left out changed under the parse: forget this response, so the next fetch gets the whole feed
        // again and converts every entry.
        ok.result = ok.result.uncache();
    }
    feeds::record_success(tx, state, &ok, now)?;
    Ok(Some(stats))
}

/// What happened to one feed (for logs, tests and the refresh API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    NotModified,
    Updated(entries::UpsertStats),
    Failed(String),
    /// Feed vanished or was disabled before the fetch, or was deleted (its id possibly taken by a new
    /// subscription) or given a new address while it was in flight; nothing was written.
    Skipped,
    /// Another fetch of this feed is already running.
    Busy,
}

/// SHA-256 over (binary version, final URL, body), length-prefixed. The
/// version makes an upgrade re-process every feed once, so parser and
/// sanitiser fixes reach feeds whose bytes never change.
fn body_hash(url: &Url, body: &[u8]) -> Vec<u8> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for part in [crate::VERSION.as_bytes(), url.as_str().as_bytes(), body] {
        ctx.update(&(part.len() as u64).to_le_bytes());
        ctx.update(part);
    }
    ctx.finish().as_ref().to_vec()
}

/// Host slot first, then a global permit: a task holding a global permit must
/// never queue behind its host, or one busy host (GitHub) idles the pool.
async fn acquire_slots(
    host: Arc<Semaphore>,
    global: Arc<Semaphore>,
) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), tokio::sync::AcquireError> {
    let host = host.acquire_owned().await?;
    let global = global.acquire_owned().await?;
    Ok((host, global))
}

/// Removes a feed from the in-flight set when dropped (also when the
/// request that started a manual refresh is cancelled).
struct InflightGuard<'a> {
    set: &'a Mutex<HashSet<i64>>,
    id: i64,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.id);
    }
}

impl Fetcher {
    pub fn new(
        store: Store,
        http: Arc<SafeHttp>,
        keyring: Arc<Keyring>,
        concurrency: usize,
        per_host: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            icons: WorkQueue::new(),
            fulltext_feeds: WorkQueue::new(),
            fulltext_busy: Mutex::default(),
            workers: AtomicBool::new(false),
            store,
            http,
            keyring,
            wake: Notify::new(),
            inflight: Mutex::default(),
            global: Arc::new(Semaphore::new(concurrency.max(1))),
            concurrency: u32::try_from(concurrency.max(1)).unwrap_or(u32::MAX),
            per_host: per_host.max(1),
            hosts: Mutex::default(),
        })
    }

    /// Start the scheduler, the daily maintenance task, the icon worker and the full-text worker.
    pub fn spawn(self: &Arc<Self>) {
        self.spawn_workers();
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = this.dispatch_due().await {
                    tracing::warn!(error = %format!("{e:#}"), "scheduling failed");
                }
                tokio::select! {
                    () = tokio::time::sleep(TICK) => {}
                    () = this.wake.notified() => {}
                }
            }
        });
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            loop {
                if let Err(e) = this.maintain(store::now()).await {
                    tracing::warn!(error = %format!("{e:#}"), "maintenance failed");
                }
                tokio::time::sleep(MAINTENANCE_EVERY).await;
            }
        });
    }

    /// The icon and full-text workers (once). One job at a time each: they are never worth competing with feeds for.
    fn spawn_workers(self: &Arc<Self>) {
        if self.workers.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let id = this.icons.pop().await;
                if let Err(e) = this.refresh_icon(id).await {
                    tracing::debug!(feed = id, error = %format!("{e:#}"), "icon lookup failed");
                }
            }
        });
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let id = this.fulltext_feeds.pop().await;
                if let Err(e) = this.fulltext_backlog(id).await {
                    tracing::debug!(feed = id, error = %format!("{e:#}"), "full text pass failed");
                }
            }
        });
    }

    /// Fetch the full text of a feed's untried entries in the background (automatic full text was switched on).
    pub fn queue_fulltext(&self, feed_id: i64) {
        self.fulltext_feeds.push(feed_id);
    }

    async fn dispatch_due(self: &Arc<Self>) -> anyhow::Result<()> {
        let now = store::now();
        // Feeds still being fetched are left out of the query, not skipped after it: a full batch of them (one slow
        // host) would otherwise hide every due feed behind them until they finish.
        let busy: Vec<i64> = lock(&self.inflight).iter().copied().collect();
        // When the global pool is already saturated, cap queued tasks at DUE_BATCH so we do not spawn hundreds of
        // idle tasks; if a slow host leaves global permits idle, `due_excluding` pulls a full batch past it.
        let limit = if self.global.available_permits() == 0 { DUE_BATCH.saturating_sub(busy.len()) } else { DUE_BATCH };
        if limit == 0 {
            return Ok(());
        }
        let due = self.store.read(move |c| feeds::due_excluding(c, now, &busy, limit)).await?;
        for (id, url) in due {
            if !lock(&self.inflight).insert(id) {
                continue;
            }
            let host = Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
            let this = self.clone();
            tokio::spawn(async move {
                // Released even if the fetch panics, so the feed is not stuck.
                let guard = InflightGuard { set: &this.inflight, id };
                let permits = acquire_slots(this.host_slot(&host), this.global.clone()).await;
                // The due list may predate a fetch of this feed that finished
                // in the meantime; only a fresh read (after our in-flight
                // claim, hence after that fetch committed) is authoritative.
                let now = store::now();
                let result = match this.store.read(move |c| feeds::is_due(c, id, now)).await {
                    Ok(true) => this.fetch_one(id).await.map(drop),
                    Ok(false) => Ok(()),
                    Err(e) => Err(e),
                };
                if let Err(e) = result {
                    tracing::warn!(feed = id, error = %format!("{e:#}"), "fetch bookkeeping failed");
                }
                drop(guard);
                drop(permits);
                this.prune_hosts();
                // Drain backlogs without waiting for the next tick.
                this.wake.notify_one();
            });
        }
        Ok(())
    }

    /// Re-check due feeds now (after feeds were added or rescheduled).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn inflight(&self) -> usize {
        lock(&self.inflight).len()
    }

    pub fn http(&self) -> &SafeHttp {
        &self.http
    }

    pub fn keyring(&self) -> &Arc<Keyring> {
        &self.keyring
    }

    /// Fetch one feed right away (manual refresh, newly added feed), unless
    /// it is already being fetched.
    pub async fn refresh(&self, id: i64) -> anyhow::Result<Outcome> {
        if !lock(&self.inflight).insert(id) {
            return Ok(Outcome::Busy);
        }
        let _guard = InflightGuard { set: &self.inflight, id };
        let _permit = self.global.acquire().await?;
        self.fetch_one(id).await
    }

    /// GET an arbitrary URL over the route a feed with these proxy settings
    /// would use (discovery, proxy test). A request that names no
    /// `User-Agent` gets the global one. `Ok(Err(_))` is a network failure.
    pub async fn get_via(
        &self,
        req: Request,
        mode: ProxyMode,
        proxy_id: Option<i64>,
    ) -> anyhow::Result<Result<safehttp::Fetched, String>> {
        let (pid, row, global_ua) = self
            .store
            .read(move |c| {
                let settings = Settings::load(c)?;
                let (pid, row) = resolve_proxy(c, mode, proxy_id, &settings)?;
                Ok((pid, row, settings.user_agent))
            })
            .await?;
        let req = if req.user_agent.is_none() { req.with_user_agent(global_ua.as_deref()) } else { req };
        let spec = match self.proxy_spec(pid, row.as_ref()) {
            Ok(s) => s,
            Err(e) => return Ok(Err(e)),
        };
        let route = spec.as_ref().map_or(Route::Direct, Route::Proxy);
        Ok(self.http.get(route, req).await.map_err(|e| e.to_string()))
    }

    /// The proxy for a resolved route. Misconfiguration is an error, never a
    /// silent direct connection.
    fn proxy_spec(&self, pid: Option<i64>, row: Option<&feeds::ProxyRow>) -> Result<Option<ProxySpec>, String> {
        let Some(pid) = pid else { return Ok(None) };
        let Some(row) = row else { return Err(format!("proxy {pid} does not exist")) };
        let scheme = row.scheme.parse::<ProxyScheme>()?;
        let password = match &row.password_enc {
            None => None,
            Some(sealed) => {
                let aad = Keyring::aad("proxies", "password_enc", row.id);
                let plain = self
                    .keyring
                    .open_string(&aad, sealed)
                    .map_err(|e| format!("proxy {} password cannot be decrypted: {e}", row.id))?;
                Some(plain.as_str().to_owned())
            }
        };
        Ok(Some(ProxySpec {
            id: row.id,
            updated_at: row.updated_at,
            scheme,
            host: row.host.clone(),
            port: row.port,
            username: row.username.clone(),
            password,
        }))
    }

    fn host_slot(&self, host: &str) -> Arc<Semaphore> {
        lock(&self.hosts).entry(host.to_owned()).or_insert_with(|| Arc::new(Semaphore::new(self.per_host))).clone()
    }

    fn prune_hosts(&self) {
        lock(&self.hosts).retain(|_, s| Arc::strong_count(s) > 1);
    }

    /// Fetch one feed now and record the result. `Err` only for storage
    /// problems; network and parse failures are recorded on the feed.
    pub async fn fetch_one(&self, id: i64) -> anyhow::Result<Outcome> {
        let outcome = self.fetch_feed(id).await?;
        if matches!(outcome, Outcome::Updated(_) | Outcome::NotModified) {
            // The site answers: see whether its icon is due and whether new entries want their full text.
            // Off this path, and never an error of the feed.
            self.icons.push(id);
            self.fulltext_feeds.push(id);
        }
        Ok(outcome)
    }

    async fn fetch_feed(&self, id: i64) -> anyhow::Result<Outcome> {
        let now = store::now();
        let Some(ctx) = self.store.read(move |c| load_context(c, id, now)).await? else {
            return Ok(Outcome::Skipped);
        };
        if ctx.state.nodeseek_mode.as_deref() == Some("web") {
            return self.fetch_nodeseek_web(&ctx, now).await;
        }
        let state = ctx.state.clone();

        let result = match self.prepare(&ctx) {
            Ok((spec, req)) => {
                let route = spec.as_ref().map_or(Route::Direct, Route::Proxy);
                self.http.get(route, req).await.map_err(|e| Failure::new(e.to_string(), None))
            }
            Err(f) => Err(f),
        };

        let fetched = match result {
            Ok(f) => f,
            Err(f) => return self.fail(&ctx, f, now).await,
        };
        let cache_floor = schedule::cache_floor(&fetched.headers, now).unwrap_or(0);
        let plan = schedule::Plan {
            interval_override: state.interval_override,
            default_interval: ctx.settings.default_interval,
            observed_gap: ctx.observed_gap,
            // A 304 keeps the floor learnt from the last full response.
            floor: cache_floor.max(state.ttl_floor.unwrap_or(0)),
        };
        let permanent_redirect = fetched.permanent_redirect.then(|| fetched.url.to_string());

        if fetched.status == StatusCode::NOT_MODIFIED {
            let ok = feeds::Success {
                result: feeds::FetchSuccess::NotModified,
                permanent_redirect,
                next_fetch_at: schedule::after_success(now, &plan, jitter()),
            };
            if !self.store.write(move |tx| feeds::record_success(tx, &state, &ok, now)).await? {
                return Ok(stale(id));
            }
            tracing::debug!(feed = id, "not modified");
            return Ok(Outcome::NotModified);
        }
        if !fetched.status.is_success() {
            let retry = if matches!(fetched.status.as_u16(), 429 | 503) {
                schedule::retry_after(&fetched.headers, now)
            } else {
                None
            };
            let msg = format!("HTTP {}", fetched.status);
            return self.fail(&ctx, Failure::new(msg, retry), now).await;
        }

        let header = |name: HeaderName| fetched.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let etag = header(ETAG);
        let last_modified = header(LAST_MODIFIED);
        let final_url = fetched.url.clone();
        let body = fetched.body;
        let previous = ctx.state.body_hash.clone();
        let (hash, changed) = crate::heavy(move || {
            let hash = body_hash(&final_url, &body);
            // Same bytes from the same URL with the same binary: nothing to parse.
            let changed = previous.as_deref() != Some(&hash[..]);
            (hash, changed.then_some((body, final_url)))
        })
        .await?;
        let parsed = match changed {
            Some((body, final_url)) => {
                // GitHub feeds get their dedupe keys rewritten after the parse (`github::canonicalize`), so the
                // stored rows cannot be matched before it: they are always converted in full.
                let known = if ctx.state.kind == "github" {
                    feed::Known::new()
                } else {
                    self.store.read(move |c| entries::source_hashes(c, id)).await?
                };
                Some(crate::heavy(move || feed::parse_owned_with(body, &final_url, &known)).await?)
            }
            None => None,
        };
        let Some(parsed) = parsed else {
            // A full response: its own caching headers are the floor now, not what an older one said.
            let floor = cache_floor.min(schedule::MAX_WAIT);
            let ok = feeds::Success {
                result: feeds::FetchSuccess::Unchanged {
                    validators: feeds::Validators { etag, last_modified, ttl_floor: (floor > 0).then_some(floor) },
                },
                permanent_redirect,
                next_fetch_at: schedule::after_success(now, &schedule::Plan { floor, ..plan }, jitter()),
            };
            if !self.store.write(move |tx| feeds::record_success(tx, &state, &ok, now)).await? {
                return Ok(stale(id));
            }
            tracing::debug!(feed = id, "body unchanged");
            return Ok(Outcome::NotModified);
        };
        let mut parsed = match parsed {
            Ok(p) => p,
            Err(e) => return self.fail(&ctx, Failure::new(e.to_string(), None), now).await,
        };
        if ctx.state.kind == "github" {
            // Keys shared with the REST backfill; our "owner/repo · Kind" title stays.
            github::canonicalize(&mut parsed.entries);
            parsed.meta.title = None;
        }

        // A full response re-learns the floor (the feed may have dropped its ttl).
        let floor = cache_floor.max(parsed.ttl.unwrap_or(0)).min(schedule::MAX_WAIT);
        let ok = feeds::Success {
            result: feeds::FetchSuccess::Updated {
                meta: parsed.meta,
                validators: feeds::Validators { etag, last_modified, ttl_floor: (floor > 0).then_some(floor) },
                body_hash: hash,
            },
            permanent_redirect,
            next_fetch_at: schedule::after_success(now, &schedule::Plan { floor, ..plan }, jitter()),
        };
        let oldest_allowed = now - ctx.settings.retain_unread_days * DAY;
        let (new_entries, unchanged) = (parsed.entries, parsed.unchanged);
        let stats = self
            .store
            .write(move |tx| store_parsed(tx, &state, ok, &new_entries, &unchanged, now, oldest_allowed))
            .await?;
        let Some(stats) = stats else { return Ok(stale(id)) };
        tracing::info!(
            feed = id,
            url = %Url::parse(&ctx.state.url).map(|u| safehttp::redact(&u)).unwrap_or_default(),
            inserted = stats.inserted,
            updated = stats.updated,
            "fetched"
        );
        Ok(Outcome::Updated(stats))
    }

    /// Resolve the route and build the conditional request. Misconfiguration
    /// fails closed (never falls back to a direct connection).
    fn prepare(&self, ctx: &Context) -> Result<(Option<ProxySpec>, Request), Failure> {
        let url = Url::parse(&ctx.state.url).map_err(|e| Failure::new(format!("invalid URL: {e}"), None))?;
        let spec = self.proxy_spec(ctx.proxy_id, ctx.proxy.as_ref()).map_err(|e| Failure::new(e, None))?;
        // The feed's own name, else the global one, else the built-in default; NodeSeek uses its compatible
        // default instead of the global setting (its Cloudflare rule rejects the plain product token).
        let nodeseek_ua = ctx.state.nodeseek_mode.is_some().then(crate::safehttp::ua::compatible);
        let ua = if ctx.state.nodeseek_mode.is_some() {
            ctx.state.user_agent.as_deref().or(nodeseek_ua.as_deref())
        } else {
            ctx.state.user_agent.as_deref().or(ctx.settings.user_agent.as_deref())
        };
        let mut req = Request::get(url).with_user_agent(ua);
        req.headers.insert(ACCEPT, HeaderValue::from_static(ACCEPT_FEEDS));
        let validator = |v: &Option<String>| v.as_deref().and_then(|s| HeaderValue::from_str(s).ok());
        if let Some(v) = validator(&ctx.state.etag) {
            req.headers.insert(IF_NONE_MATCH, v);
        }
        if let Some(v) = validator(&ctx.state.last_modified) {
            req.headers.insert(IF_MODIFIED_SINCE, v);
        }
        Ok((spec, req))
    }

    async fn fail(&self, ctx: &Context, f: Failure, now: i64) -> anyhow::Result<Outcome> {
        let state = &ctx.state;
        let errors = state.error_count + 1;
        let healthy_since = state.last_success_at.unwrap_or(state.created_at);
        let pause = (errors >= PAUSE_AFTER_ERRORS && healthy_since < now - PAUSE_AFTER_SECS)
            .then(|| format!("paused after {errors} consecutive failures"));
        let mut error: String = f.message.chars().take(MAX_ERROR_LEN).collect();
        if error.is_empty() {
            error = "unknown error".into();
        }
        let next = schedule::after_failure(now, errors, f.retry_at);
        let id = state.id;
        let (err, pause_c, state_c) = (error.clone(), pause.clone(), state.clone());
        let recorded = self
            .store
            .write(move |tx| {
                let fail = feeds::Failure { error: &err, next_fetch_at: next, pause: pause_c.as_deref() };
                feeds::record_failure(tx, &state_c, &fail, now)
            })
            .await?;
        if !recorded {
            return Ok(stale(id));
        }
        tracing::info!(feed = id, error = %error, errors, next_fetch_at = next, paused = pause.is_some(), "fetch failed");
        Ok(Outcome::Failed(error))
    }

    /// Retention purge and database housekeeping.
    pub async fn maintain(&self, now: i64) -> anyhow::Result<maintenance::Purged> {
        let purged = self
            .store
            .write(move |tx| {
                let settings = Settings::load(tx)?;
                let purged = maintenance::purge(tx, &settings, now)?;
                auth::session::purge_expired(tx, now)?;
                auth::throttle::purge(tx, now)?;
                Ok(purged)
            })
            .await?;
        self.store.write_untransacted(maintenance::optimize).await?;
        tracing::info!(entries = purged.entries, tombstones = purged.tombstones, "maintenance done");
        Ok(purged)
    }
}

/// The outcome of a fetch whose feed went, changed identity or was reconfigured while it was in flight.
fn stale(id: i64) -> Outcome {
    tracing::debug!(feed = id, "feed deleted, replaced or reconfigured during fetch; result dropped");
    Outcome::Skipped
}

struct Context {
    state: FetchState,
    settings: Settings,
    observed_gap: Option<i64>,
    /// Effective proxy after resolving `inherit`.
    proxy_id: Option<i64>,
    proxy: Option<feeds::ProxyRow>,
}

fn load_context(c: &rusqlite::Connection, id: i64, now: i64) -> anyhow::Result<Option<Context>> {
    let Some(state) = feeds::fetch_state(c, id)? else { return Ok(None) };
    let settings = Settings::load(c)?;
    let observed_gap = feeds::observed_gap(c, id, now)?;
    let (proxy_id, proxy) = resolve_proxy(c, state.proxy_mode, state.proxy_id, &settings)?;
    Ok(Some(Context { state, settings, observed_gap, proxy_id, proxy }))
}

/// The proxy a feed with these settings uses (`inherit` resolved to the default), and its row if it still exists.
fn resolve_proxy(
    c: &rusqlite::Connection,
    mode: ProxyMode,
    proxy_id: Option<i64>,
    settings: &Settings,
) -> anyhow::Result<(Option<i64>, Option<feeds::ProxyRow>)> {
    let id = match mode {
        ProxyMode::Direct => None,
        ProxyMode::Proxy => proxy_id,
        ProxyMode::Inherit => settings.default_proxy_id,
    };
    let row = id.map(|p| feeds::proxy(c, p)).transpose()?.flatten();
    Ok((id, row))
}

struct Failure {
    message: String,
    retry_at: Option<i64>,
}

impl Failure {
    fn new(message: String, retry_at: Option<i64>) -> Self {
        Self { message, retry_at }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Uniform-ish value in [-1, 1] without a RNG dependency.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, RandomState};
    let n = RandomState::new().hash_one(std::time::Instant::now());
    (n % 2001) as f64 / 1000.0 - 1.0
}
