//! NodeSeek web scraping: fetch the sorted front page, then fetch each new post's own page and store it.
//! Runs inside the normal feed pipeline (docs/design.md §6), using the feed's proxy route, User-Agent and
//! sealed Cookie through `safehttp`.

use super::{Context, DAY, Failure, Fetcher, Outcome, body_hash, jitter, schedule, stale, store_parsed};
use crate::nodeseek::{self as ns, ListedPost};
use crate::safehttp::{Request, Route, ua};
use crate::secret::Keyring;
use crate::store::entries;
use crate::store::entries::NewEntry;
use crate::store::feeds::{self, FeedMeta, FetchSuccess, Validators};
use reqwest::header::{ACCEPT, COOKIE, HeaderMap, HeaderValue};
use std::collections::HashSet;
use url::Url;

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
        let fetched = match self.http.get(route, req).await {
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
        // Always parse the front page: the body hash only versions the response, while unseen posts (a backlog
        // past one batch, or a post whose page failed last time) must still be found even if the list is unchanged.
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
        let batch: Vec<ListedPost> =
            list.into_iter().filter(|p| !seen.contains(&p.dedupe_key)).take(ns::WEB_BATCH).collect();
        let mut new_entries: Vec<NewEntry> = Vec::new();
        let mut first_error: Option<String> = None;
        for post in &batch {
            let url = match Url::parse(&post.url) {
                Ok(u) => u,
                Err(e) => {
                    tracing::warn!(feed = id, post = %post.id, error = %e, "nodeseek post skipped");
                    continue;
                }
            };
            let req = match page_request(url, &user_agent, cookie.as_ref().map(|c| c.as_str())) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(feed = id, post = %post.id, error = %e, "nodeseek post skipped");
                    first_error.get_or_insert(e);
                    continue;
                }
            };
            let fetched = match self.http.get(route, req).await {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!(feed = id, post = %post.id, error = %e, "nodeseek post skipped");
                    first_error.get_or_insert(e.to_string());
                    continue;
                }
            };
            if !fetched.status.is_success() {
                let why = format!("post {} answered HTTP {}", post.id, fetched.status);
                tracing::warn!(feed = id, post = %post.id, error = %why, "nodeseek post skipped");
                first_error.get_or_insert(why);
                continue;
            }
            if challenged(&fetched.headers, &fetched.body) {
                tracing::warn!(feed = id, post = %post.id, "nodeseek post skipped: blocked by Cloudflare challenge");
                first_error.get_or_insert("blocked by Cloudflare challenge".into());
                continue;
            }
            let final_url = fetched.url.clone();
            let body = fetched.body;
            let (post_id, fallback_title) = (post.id.clone(), post.title.clone());
            let parsed = match crate::heavy(move || {
                ns::parse_post_entry(&String::from_utf8_lossy(&body), &final_url, &post_id, &fallback_title)
            })
            .await
            {
                Ok(parsed) => parsed,
                Err(e) => {
                    tracing::warn!(feed = id, post = %post.id, error = %e, "nodeseek post skipped");
                    first_error.get_or_insert(e.to_string());
                    continue;
                }
            };
            match parsed {
                Ok(entry) => new_entries.push(entry),
                Err(e) => {
                    tracing::warn!(feed = id, post = %post.id, error = %e, "nodeseek post skipped");
                    first_error.get_or_insert(e);
                }
            }
        }
        if !batch.is_empty() && new_entries.is_empty() {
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
        let state = state.clone();
        let stats =
            self.store.write(move |tx| store_parsed(tx, &state, ok, &new_entries, &[], now, oldest_allowed)).await?;
        let Some(stats) = stats else { return Ok(stale(id)) };
        tracing::info!(feed = id, inserted = stats.inserted, updated = stats.updated, "nodeseek web fetched");
        Ok(Outcome::Updated(stats))
    }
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
