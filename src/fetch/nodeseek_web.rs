//! NodeSeek web scraping: fetch the sorted front page, then fetch each new post's own page and store it.
//! Runs inside the normal feed pipeline (docs/design.md §6), using the feed's proxy route, User-Agent and
//! sealed Cookie through `safehttp`.

use super::{Context, DAY, Failure, Fetcher, Outcome, body_hash, jitter, schedule, stale, store_parsed};
use crate::nodeseek::{self as ns, ListedPost};
use crate::safehttp::{ProxySpec, Request, Route, SafeHttp, ua};
use crate::secret::Keyring;
use crate::store::entries;
use crate::store::entries::NewEntry;
use crate::store::feeds::{self, FeedMeta, FetchSuccess, Validators};
use reqwest::header::{ACCEPT, COOKIE, HeaderMap, HeaderValue};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::task::JoinSet;
use url::Url;
use zeroize::Zeroizing;

const ACCEPT_HTML: &str = "text/html, application/xhtml+xml;q=0.9, */*;q=0.5";
const MAX_PAGE: usize = 2 << 20;

impl Fetcher {
    pub(super) async fn fetch_nodeseek_web(&self, ctx: &Context, now: i64) -> anyhow::Result<Outcome> {
        let state = &ctx.state;
        let cookie = match &state.cookie_enc {
            None => None,
            Some(sealed) => {
                let aad = Keyring::aad("feeds", "cookie_enc", state.id);
                match self.keyring().open_string(&aad, sealed) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        return self
                            .fail(ctx, Failure::new(format!("Cookie cannot be decrypted: {e}"), None), now)
                            .await;
                    }
                }
            }
        };
        let spec = match self.proxy_spec(ctx.proxy_id, ctx.proxy.as_ref()) {
            Ok(s) => s,
            Err(e) => return self.fail(ctx, Failure::new(e, None), now).await,
        };
        let route = spec.as_ref().map_or(Route::Direct, Route::Proxy);
        let user_agent = state.user_agent.clone().unwrap_or_else(ua::compatible);
        let home_url = match Url::parse(&state.url) {
            Ok(u) => u,
            Err(e) => return self.fail(ctx, Failure::new(format!("invalid URL: {e}"), None), now).await,
        };
        let req = match page_request(home_url, &user_agent, cookie.as_ref().map(|c| c.as_str())) {
            Ok(r) => r,
            Err(e) => return self.fail(ctx, Failure::new(e, None), now).await,
        };
        let fetched = match self.http.get_reusing(route, req).await {
            Ok(f) => f,
            Err(e) => return self.fail(ctx, Failure::new(e.to_string(), None), now).await,
        };
        if !fetched.status.is_success() {
            let retry = if matches!(fetched.status.as_u16(), 429 | 503) {
                schedule::retry_after(&fetched.headers, now)
            } else {
                None
            };
            return self.fail(ctx, Failure::new(format!("HTTP {}", fetched.status), retry), now).await;
        }
        if challenged(&fetched.headers, &fetched.body) {
            return self.fail(ctx, Failure::new("blocked by Cloudflare challenge".into(), None), now).await;
        }

        let final_url = fetched.url.clone();
        let body = fetched.body;
        // Always parse the front page: the body hash only versions the response, while unseen posts must still
        // be found even if the list is unchanged.
        let (hash, list) = crate::heavy(move || {
            let hash = body_hash(&final_url, &body);
            let list = ns::parse_list(&String::from_utf8_lossy(&body), &final_url);
            (hash, list)
        })
        .await?;
        if list.is_empty() {
            return self.fail(ctx, Failure::new("no posts found on the NodeSeek front page".into(), None), now).await;
        }

        let plan = schedule::Plan {
            interval_override: state.interval_override,
            default_interval: ctx.settings.default_interval,
            observed_gap: ctx.observed_gap,
            floor: 0,
        };
        let next_fetch_at = schedule::after_success(now, &plan, jitter());

        let id = state.id;
        let seen: HashSet<String> = self.store.read(move |c| entries::seen_keys(c, id)).await?;
        let unseen = list.into_iter().filter(|p| !seen.contains(&p.dedupe_key));
        // Without a cursor this is the first web fetch: take the newest batch and remember the oldest ID in it.
        // Later fetches only consider posts at or above that ID, so older posts already on the front page are
        // not backfilled; failed posts in the first batch and all later new posts remain eligible.
        let (batch, initial_cursor): (Vec<ListedPost>, Option<i64>) = match state.nodeseek_cursor {
            Some(cursor) => {
                let batch =
                    unseen.filter(|p| p.numeric_id().is_some_and(|n| n >= cursor)).take(ns::WEB_BATCH).collect();
                (batch, None)
            }
            None => {
                let batch: Vec<ListedPost> = unseen.take(ns::WEB_BATCH).collect();
                let cursor = batch.iter().filter_map(ListedPost::numeric_id).min();
                (batch, cursor)
            }
        };
        let had_batch = !batch.is_empty();

        let mut new_entries: Vec<NewEntry> = Vec::new();
        let mut first_error: Option<String> = None;
        let mut set = JoinSet::new();
        let mut posts = batch.into_iter();
        loop {
            while set.len() < ns::WEB_CONCURRENCY {
                let Some(post) = posts.next() else { break };
                let http = self.http.clone();
                let spec = spec.clone();
                let user_agent = user_agent.clone();
                let cookie = cookie.clone();
                set.spawn(async move { fetch_post(http, spec, post, user_agent, cookie).await });
            }
            let Some(joined) = set.join_next().await else { break };
            match joined {
                Ok((_, Ok(entry))) => new_entries.push(entry),
                Ok((post_id, Err(e))) => {
                    tracing::warn!(feed = id, post = %post_id, error = %e, "nodeseek post skipped");
                    first_error.get_or_insert(e);
                }
                Err(e) => {
                    tracing::warn!(feed = id, error = %e, "nodeseek post task failed");
                    first_error.get_or_insert(e.to_string());
                }
            }
        }
        if had_batch && new_entries.is_empty() {
            let msg = first_error.unwrap_or_else(|| "no NodeSeek posts could be fetched".into());
            return self.fail(ctx, Failure::new(msg, None), now).await;
        }

        let meta =
            FeedMeta { title: Some("NodeSeek".into()), site_url: Some(ns::WEB_SITE.to_owned()), description: None };
        let ok = feeds::Success {
            result: FetchSuccess::Updated { meta, validators: Validators::default(), body_hash: hash },
            permanent_redirect: None,
            next_fetch_at,
        };
        let oldest_allowed = now - ctx.settings.retain_unread_days * DAY;
        let cursor_to_set = if state.nodeseek_cursor.is_none() { initial_cursor } else { None };
        let config_rev = state.config_rev;
        let state = state.clone();
        let stats =
            self.store.write(move |tx| store_parsed(tx, &state, ok, &new_entries, &[], now, oldest_allowed)).await?;
        let Some(stats) = stats else { return Ok(stale(id)) };
        if let Some(cursor) = cursor_to_set {
            self.store
                .write(move |tx| {
                    tx.execute(
                        "UPDATE feeds SET nodeseek_cursor = ?2
                         WHERE id = ?1 AND config_rev = ?3 AND nodeseek_mode = 'web' AND nodeseek_cursor IS NULL",
                        rusqlite::params![id, cursor, config_rev],
                    )?;
                    Ok(())
                })
                .await?;
        }
        tracing::info!(feed = id, inserted = stats.inserted, updated = stats.updated, "nodeseek web fetched");
        Ok(Outcome::Updated(stats))
    }
}

async fn fetch_post(
    http: Arc<SafeHttp>,
    spec: Option<ProxySpec>,
    post: ListedPost,
    user_agent: String,
    cookie: Option<Zeroizing<String>>,
) -> (String, Result<NewEntry, String>) {
    let post_id = post.id.clone();
    let result = async {
        let url = Url::parse(&post.url).map_err(|e| format!("invalid post URL: {e}"))?;
        let req = page_request(url, &user_agent, cookie.as_ref().map(|c| c.as_str()))?;
        let route = spec.as_ref().map_or(Route::Direct, Route::Proxy);
        let fetched = http.get_reusing(route, req).await.map_err(|e| e.to_string())?;
        if !fetched.status.is_success() {
            return Err(format!("post {} answered HTTP {}", post.id, fetched.status));
        }
        if challenged(&fetched.headers, &fetched.body) {
            return Err("blocked by Cloudflare challenge".into());
        }
        let final_url = fetched.url.clone();
        let body = fetched.body;
        let id = post.id.clone();
        let fallback_title = post.title.clone();
        crate::heavy(move || ns::parse_post_entry(&String::from_utf8_lossy(&body), &final_url, &id, &fallback_title))
            .await
            .map_err(|e| e.to_string())?
    }
    .await;
    (post_id, result)
}

fn page_request(url: Url, user_agent: &str, cookie: Option<&str>) -> Result<Request, String> {
    let mut req = Request::get(url).with_user_agent(Some(user_agent)).with_max_body(MAX_PAGE);
    req.headers.insert(ACCEPT, HeaderValue::from_static(ACCEPT_HTML));
    if let Some(cookie) = cookie {
        let value = HeaderValue::from_str(cookie).map_err(|_| "Cookie is not a valid header value".to_owned())?;
        req.headers.insert(COOKIE, value);
    }
    Ok(req)
}

fn challenged(headers: &HeaderMap, body: &[u8]) -> bool {
    headers.contains_key("cf-mitigated") || body.windows(31).any(|w| w == b"<title>Just a moment...</title>")
}
