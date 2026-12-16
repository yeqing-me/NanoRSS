//! NodeSeek subscriptions (docs/design.md §6): fixed RSS or web-scraping source, optional sealed Cookie.

use super::feeds::{check_folder, check_proxy, feed_url, first_fetch};
use super::{ApiError, ApiJson, AppState};
use crate::nodeseek::{self, Mode};
use crate::safehttp::ua;
use crate::secret::Keyring;
use crate::store;
use crate::store::feeds::{self as store_feeds, FeedInfo, NewFeed, ProxyMode};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use rusqlite::params;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeseekBody {
    mode: String,
    #[serde(rename = "cookie", default)]
    cookie_value: Option<String>,
    folder_id: Option<i64>,
    #[serde(default)]
    proxy_mode: ProxyMode,
    proxy_id: Option<i64>,
}

/// Subscribe to NodeSeek through the RSS source or the sorted web front page. The first fetch runs in the
/// background (like a queued refresh), so the request returns as soon as the subscription is stored; a failed
/// first fetch removes it again.
pub async fn add_feed(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<NodeseekBody>,
) -> Result<(StatusCode, Json<FeedInfo>), ApiError> {
    let mode = Mode::parse(&body.mode).ok_or_else(|| ApiError::invalid("invalid_mode", "mode must be rss or web"))?;
    let cookie = match mode {
        Mode::Web => nodeseek::clean_cookie(body.cookie_value.as_deref().unwrap_or_default())
            .map_err(|m| ApiError::invalid("invalid_cookie", m))?,
        Mode::Rss => {
            if body.cookie_value.as_deref().is_some_and(|c| !c.trim().is_empty()) {
                return Err(ApiError::invalid("invalid_cookie", "Cookie is only supported for web scraping"));
            }
            None
        }
    };
    let s = &state.inner;
    let url = feed_url(mode.url(), s.fetcher.http()).map_err(|m| ApiError::invalid("invalid_url", m))?;
    let user_agent = ua::compatible();
    let feed = NewFeed {
        url: url.to_string(),
        title: "NodeSeek".into(),
        folder_id: body.folder_id,
        proxy_mode: body.proxy_mode,
        proxy_id: body.proxy_id,
    };
    let keyring = s.fetcher.keyring().clone();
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
            let sealed = cookie.as_ref().map(|c| keyring.seal(&Keyring::aad("feeds", "cookie_enc", id), c.as_bytes()));
            tx.execute(
                "UPDATE feeds SET nodeseek_mode = ?2, cookie_enc = ?3, user_agent = ?4 WHERE id = ?1",
                params![id, mode.as_str(), sealed, user_agent],
            )?;
            // Last: the settings above may have made the feed due.
            store_feeds::hold_for_first_fetch(tx, id, now)?;
            Ok(Ok(id))
        })
        .await??;

    let info = s.store.read(move |c| store_feeds::get(c, id)).await?.ok_or_else(ApiError::not_found)?;
    let (fetcher, store) = (s.fetcher.clone(), s.store.clone());
    tokio::spawn(async move {
        match first_fetch(&fetcher, &store, id).await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                tracing::warn!(feed = id, error = %msg, "NodeSeek first fetch failed; subscription removed")
            }
            Err(e) => {
                tracing::warn!(feed = id, error = %format!("{e:#}"), "NodeSeek first fetch failed; subscription removed")
            }
        }
    });
    Ok((StatusCode::CREATED, Json(info)))
}
