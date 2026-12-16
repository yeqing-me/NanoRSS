//! Entries and unread counters (docs/design.md §9).

use super::{ApiError, ApiJson, ApiQuery, AppState};
use crate::store;
use crate::store::reading::{self, Counters, Cursor, EntryDetail, EntrySummary, MarkBefore, Scope, ScopeFilter, View};
use crate::store::settings::Settings;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    #[default]
    Desc,
    Asc,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    #[serde(default)]
    view: View,
    feed_id: Option<i64>,
    folder_id: Option<i64>,
    cursor: Option<String>,
    /// Defaults to the `page_size` setting; at most 100.
    limit: Option<i64>,
    #[serde(default)]
    order: Order,
}

#[derive(Serialize)]
pub struct Page {
    items: Vec<EntrySummary>,
    next_cursor: Option<String>,
    /// How far "mark all read" reaches for this load: pass it as `before` to mark-read so entries that arrive
    /// later stay unread.
    newest_cursor: Option<String>,
}

fn cursor(raw: Option<&str>) -> Result<Option<Cursor>, ApiError> {
    raw.filter(|c| !c.is_empty())
        .map(|c| Cursor::decode(c).ok_or_else(|| ApiError::invalid("invalid_cursor", "malformed cursor")))
        .transpose()
}

pub async fn list_entries(
    State(state): State<AppState>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<Page>, ApiError> {
    let after = cursor(q.cursor.as_deref())?;
    let scope = Scope { view: q.view, filter: ScopeFilter::from_ids(q.feed_id, q.folder_id) };
    let ascending = matches!(q.order, Order::Asc);
    let (items, next, mark) = state
        .inner
        .store
        .read(move |c| {
            let limit = match q.limit {
                Some(n) => n,
                None => Settings::load(c)?.page_size,
            };
            reading::list(c, &scope, after, limit, ascending)
        })
        .await?;
    Ok(Json(Page { items, next_cursor: next.map(Cursor::encode), newest_cursor: mark.map(MarkBefore::encode) }))
}

/// Rewrite image referrer policies for the current whitelist (`docs/design.md` §5.5).
fn apply_referrer(entry: &mut EntryDetail, whitelist: &[String]) {
    for field in [&mut entry.content_html, &mut entry.full_html] {
        if let Some(html) = field.take() {
            *field = Some(match crate::feed::referrer::apply(&html, whitelist) {
                std::borrow::Cow::Borrowed(_) => html,
                std::borrow::Cow::Owned(out) => out,
            });
        }
    }
}

pub async fn get_entry(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<EntryDetail>, ApiError> {
    let entry = state
        .inner
        .store
        .read(move |c| {
            let Some(mut entry) = reading::get(c, id)? else { return Ok(None) };
            let whitelist = Settings::load(c)?.referrer_whitelist;
            apply_referrer(&mut entry, &whitelist);
            Ok(Some(entry))
        })
        .await?;
    entry.map(Json).ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flags {
    read: Option<bool>,
    starred: Option<bool>,
}

/// Fetch the article's own page over the feed's route, keep its readable part next to what the feed sent,
/// and return the entry with it. Nothing readable there (or no page) is 422 `no_fulltext`, with the reason.
pub async fn fetch_fulltext(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<EntryDetail>, ApiError> {
    let s = &state.inner;
    match s.fetcher.fulltext(id).await? {
        Ok(false) => return Err(ApiError::not_found()),
        Ok(true) => {}
        Err(crate::fetch::fulltext::Failure(why)) => return Err(ApiError::invalid("no_fulltext", why)),
    }
    let entry = s
        .store
        .read(move |c| {
            let Some(mut entry) = reading::get(c, id)? else { return Ok(None) };
            let whitelist = Settings::load(c)?.referrer_whitelist;
            apply_referrer(&mut entry, &whitelist);
            Ok(Some(entry))
        })
        .await?;
    entry.map(Json).ok_or_else(ApiError::not_found)
}

pub async fn update_entry(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    ApiJson(flags): ApiJson<Flags>,
) -> Result<StatusCode, ApiError> {
    let found =
        state.inner.store.write(move |tx| reading::set_flags(tx, id, flags.read, flags.starred, store::now())).await?;
    if found { Ok(StatusCode::NO_CONTENT) } else { Err(ApiError::not_found()) }
}

/// Either explicit `ids`, or everything in `scope` at or older than `before`
/// (the first cursor position the client has seen, so newer arrivals stay
/// unread).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkRead {
    ids: Option<Vec<i64>>,
    scope: Option<Scope>,
    before: Option<String>,
}

#[derive(Serialize)]
pub struct Marked {
    marked: usize,
}

pub async fn mark_read(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<MarkRead>,
) -> Result<Json<Marked>, ApiError> {
    let store = &state.inner.store;
    let now = store::now();
    let marked = match (body.ids, body.scope) {
        (Some(ids), None) if body.before.is_none() => {
            if ids.len() > reading::MAX_IDS {
                return Err(ApiError::invalid("too_many_ids", format!("at most {} ids", reading::MAX_IDS)));
            }
            store.write(move |tx| reading::mark_read_ids(tx, &ids, now)).await?
        }
        (None, Some(scope)) => {
            let up_to = body
                .before
                .as_deref()
                .filter(|c| !c.is_empty())
                .map(|c| MarkBefore::decode(c).ok_or_else(|| ApiError::invalid("invalid_cursor", "malformed cursor")))
                .transpose()?;
            store.write(move |tx| reading::mark_read_scope(tx, &scope, up_to, now)).await?
        }
        _ => return Err(ApiError::invalid("bad_request", "send either `ids` or `scope` (with optional `before`)")),
    };
    Ok(Json(Marked { marked }))
}

pub async fn counters(State(state): State<AppState>) -> Result<Json<Counters>, ApiError> {
    Ok(Json(state.inner.store.read(reading::counters).await?))
}
