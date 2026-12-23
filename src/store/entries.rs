//! Entry upserts (docs/design.md §4.3).

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::HashSet;

use super::feeds::ProxyMode;
use crate::filter::{self, FilterFields, MatchedRule};

/// What is needed to fetch the full text of one entry: its link and its feed's route.
#[derive(Debug, Clone)]
pub struct FulltextJob {
    pub url: Option<String>,
    pub proxy_mode: ProxyMode,
    pub proxy_id: Option<i64>,
    /// The feed's own `User-Agent`, if it has one.
    pub user_agent: Option<String>,
}

pub fn fulltext_job(conn: &Connection, entry_id: i64) -> anyhow::Result<Option<FulltextJob>> {
    let mut st = conn.prepare_cached(
        "SELECT e.url, f.proxy_mode, f.proxy_id, f.user_agent
         FROM entries e JOIN feeds f ON f.id = e.feed_id WHERE e.id = ?1",
    )?;
    Ok(st
        .query_row([entry_id], |r| {
            Ok(FulltextJob {
                url: r.get(0)?,
                proxy_mode: ProxyMode::parse(&r.get::<_, String>(1)?),
                proxy_id: r.get(2)?,
                user_agent: r.get(3)?,
            })
        })
        .optional()?)
}

/// Record an attempt. A failed attempt keeps full text found earlier.
pub fn set_fulltext(conn: &Connection, entry_id: i64, html: Option<&str>, now: i64) -> anyhow::Result<()> {
    conn.prepare_cached("UPDATE entries SET full_html = COALESCE(?2, full_html), full_at = ?3 WHERE id = ?1")?
        .execute(params![entry_id, html, now])?;
    Ok(())
}

/// Newest entries of a feed with automatic full text that have a link and were never tried.
pub fn fulltext_backlog(conn: &Connection, feed_id: i64, limit: usize) -> anyhow::Result<Vec<i64>> {
    let mut st = conn.prepare_cached(
        "SELECT e.id FROM entries e JOIN feeds f ON f.id = e.feed_id
         WHERE e.feed_id = ?1 AND f.fulltext = 1 AND e.full_at IS NULL AND e.url IS NOT NULL
         ORDER BY e.sort_at DESC, e.id DESC LIMIT ?2",
    )?;
    let rows = st.query_map(params![feed_id, limit as i64], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A normalised, sanitised entry ready for storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    pub dedupe_key: String,
    pub url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub content_html: Option<String>,
    pub summary_text: Option<String>,
    /// JSON array `[{url, type, length}]`.
    pub enclosures: Option<String>,
    pub content_hash: [u8; 32],
    /// SHA-256 of the raw input it was made from (`feed::Known`); `None` when it was not made from a feed document.
    pub source_hash: Option<[u8; 32]>,
    pub published_at: Option<i64>,
    pub updated_at: Option<i64>,
}

/// An entry of a feed document whose raw input is the one its stored row was made from: not converted again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unchanged {
    pub dedupe_key: String,
    pub published_at: Option<i64>,
    pub source_hash: [u8; 32],
}

/// Every dedupe key the feed already has: stored entries and tombstones. Used by the NodeSeek web driver to
/// skip posts whose pages it has already fetched or decided to forget.
pub fn seen_keys(conn: &Connection, feed_id: i64) -> anyhow::Result<HashSet<String>> {
    let mut st = conn.prepare_cached(
        "SELECT dedupe_key FROM entries WHERE feed_id = ?1
         UNION
         SELECT dedupe_key FROM entry_tombstones WHERE feed_id = ?1
         UNION
         SELECT dedupe_key FROM filtered_entries WHERE feed_id = ?1",
    )?;
    let rows = st.query_map([feed_id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `source_hash` of a feed's stored entries by dedupe key (see `feed::Known`).
pub fn source_hashes(conn: &Connection, feed_id: i64) -> anyhow::Result<crate::feed::Known> {
    let mut st = conn.prepare_cached(
        "SELECT dedupe_key, source_hash FROM entries WHERE feed_id = ?1 AND length(source_hash) = 32",
    )?;
    let rows = st.query_map([feed_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    let mut known = crate::feed::Known::new();
    for row in rows {
        let (key, hash) = row?;
        if let Ok(hash) = <[u8; 32]>::try_from(hash) {
            known.insert(key, hash);
        }
    }
    Ok(known)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UpsertStats {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    /// Deleted earlier (tombstone) or older than the retention window.
    pub skipped: usize,
}

/// A stored row as [`upsert`] compares it: `(id, content_hash, source_hash, url)`.
type Stored = (i64, Vec<u8>, Option<Vec<u8>>, Option<String>);

/// Insert new entries, refresh changed ones (read/star state untouched), and
/// never resurrect tombstoned or out-of-retention entries. An entry already
/// stored is refreshed whatever its date: a starred or kept entry older than
/// the retention window still receives corrections.
pub fn upsert(
    conn: &Connection,
    feed_id: i64,
    entries: &[NewEntry],
    now: i64,
    oldest_allowed: i64,
) -> anyhow::Result<UpsertStats> {
    let mut stats = UpsertStats::default();
    let filter = filter::load(conn, feed_id)?;
    let mut tombstoned =
        conn.prepare_cached("SELECT 1 FROM entry_tombstones WHERE feed_id = ?1 AND dedupe_key = ?2")?;
    let mut filtered_insert = conn.prepare_cached(
        "INSERT INTO filtered_entries (feed_id, dedupe_key, url, title, filtered_at, matched_rule)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(feed_id, dedupe_key) DO UPDATE SET
             url = excluded.url, title = excluded.title, filtered_at = excluded.filtered_at,
             matched_rule = excluded.matched_rule",
    )?;
    let mut filtered_delete =
        conn.prepare_cached("DELETE FROM filtered_entries WHERE feed_id = ?1 AND dedupe_key = ?2")?;
    let mut entry_delete = conn.prepare_cached("DELETE FROM entries WHERE id = ?1")?;
    let mut existing = conn.prepare_cached(
        "SELECT id, content_hash, source_hash, url FROM entries WHERE feed_id = ?1 AND dedupe_key = ?2",
    )?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO entries (feed_id, dedupe_key, url, title, author, content_html, summary_text, enclosures,
                              content_hash, published_at, updated_at, first_seen_at, sort_at, source_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?;
    // A new link is a new article page: full text fetched from the old one no longer belongs to it.
    let mut update = conn.prepare_cached(
        "UPDATE entries SET url = ?2, title = ?3, author = ?4, content_html = ?5, summary_text = ?6,
                            enclosures = ?7, content_hash = ?8, updated_at = ?9, source_hash = ?10,
                            full_html = CASE WHEN ?11 THEN NULL ELSE full_html END,
                            full_at = CASE WHEN ?11 THEN NULL ELSE full_at END
         WHERE id = ?1",
    )?;
    let mut set_source = conn.prepare_cached("UPDATE entries SET source_hash = ?2 WHERE id = ?1")?;

    // Undated new entries all get `now` as their position, and ties list by id, newest id first. Feeds list
    // newest first, so they are inserted last and in reverse: the first of the document is listed first.
    let mut undated = Vec::new();
    let mut one = |e: &NewEntry, stats: &mut UpsertStats, defer_new: bool| -> anyhow::Result<bool> {
        let found: Option<Stored> = existing
            .query_row(params![feed_id, e.dedupe_key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        let fields = FilterFields {
            title: &e.title,
            content_html: e.content_html.as_deref(),
            summary_text: e.summary_text.as_deref(),
            author: e.author.as_deref(),
            url: e.url.as_deref(),
        };
        if let Some(rule) = filter.as_ref().and_then(|filter| filter.matched_rule(&fields)) {
            if let Some((id, _, _, _)) = &found {
                entry_delete.execute([id])?;
            }
            // A dismissed filtered entry stays dismissed: its tombstone keeps later fetches from re-adding it.
            if tombstoned.exists(params![feed_id, e.dedupe_key])? {
                stats.skipped += 1;
                return Ok(true);
            }
            let rule = serde_json::to_string(&rule)?;
            filtered_insert.execute(params![feed_id, e.dedupe_key, e.url, e.title, now, rule])?;
            stats.skipped += 1;
            return Ok(true);
        }
        filtered_delete.execute(params![feed_id, e.dedupe_key])?;
        let source = e.source_hash.as_ref().map(|h| &h[..]);
        match found {
            Some((id, hash, stored, _)) if hash == e.content_hash => {
                // Same output: remember the input it now comes from, so the next fetch can skip it.
                if source.is_some() && stored.as_deref() != source {
                    set_source.execute(params![id, source])?;
                }
                stats.unchanged += 1;
            }
            Some((id, _, _, url)) => {
                update.execute(params![
                    id,
                    e.url,
                    e.title,
                    e.author,
                    e.content_html,
                    e.summary_text,
                    e.enclosures,
                    &e.content_hash[..],
                    e.updated_at,
                    source,
                    url != e.url
                ])?;
                stats.updated += 1;
            }
            None if e.published_at.is_some_and(|p| p < oldest_allowed)
                || tombstoned.exists(params![feed_id, e.dedupe_key])? =>
            {
                stats.skipped += 1;
            }
            None if defer_new && e.published_at.is_none() => return Ok(false),
            None => {
                // A future publication date must not pin an entry to the top.
                let sort_at = e.published_at.map_or(now, |p| p.min(now));
                insert.execute(params![
                    feed_id,
                    e.dedupe_key,
                    e.url,
                    e.title,
                    e.author,
                    e.content_html,
                    e.summary_text,
                    e.enclosures,
                    &e.content_hash[..],
                    e.published_at,
                    e.updated_at,
                    now,
                    sort_at,
                    source
                ])?;
                stats.inserted += 1;
            }
        }
        Ok(true)
    };
    for e in entries {
        if !one(e, &mut stats, true)? {
            undated.push(e);
        }
    }
    for e in undated.into_iter().rev() {
        one(e, &mut stats, false)?;
    }
    Ok(stats)
}

/// Forget the current filtered list before a filter change is applied to the feed's stored entries.
pub fn reset_filtered(conn: &Connection, feed_id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM filtered_entries WHERE feed_id = ?1", [feed_id])?;
    Ok(())
}

/// Re-evaluate the feed's stored entries against its current filter, hiding matches without touching the source.
pub fn apply_filter_to_existing(conn: &Connection, feed_id: i64, now: i64) -> anyhow::Result<usize> {
    let Some(filter) = filter::load(conn, feed_id)? else { return Ok(0) };
    let mut st = conn.prepare(
        "SELECT id, dedupe_key, url, title, author, content_html, summary_text FROM entries WHERE feed_id = ?1",
    )?;
    let rows = st.query_map([feed_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut hits = Vec::new();
    for row in rows {
        let (id, key, url, title, author, content_html, summary_text) = row?;
        let fields = FilterFields {
            title: &title,
            content_html: content_html.as_deref(),
            summary_text: summary_text.as_deref(),
            author: author.as_deref(),
            url: url.as_deref(),
        };
        if let Some(rule) = filter.matched_rule(&fields) {
            hits.push((id, key, url, title, serde_json::to_string(&rule)?));
        }
    }
    drop(st);
    let mut delete = conn.prepare_cached("DELETE FROM entries WHERE id = ?1")?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO filtered_entries (feed_id, dedupe_key, url, title, filtered_at, matched_rule)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(feed_id, dedupe_key) DO UPDATE SET
             url = excluded.url, title = excluded.title, filtered_at = excluded.filtered_at,
             matched_rule = excluded.matched_rule",
    )?;
    let mut hidden = 0;
    for (id, key, url, title, rule) in hits {
        delete.execute([id])?;
        insert.execute(params![feed_id, key, url, title, now, rule])?;
        hidden += 1;
    }
    Ok(hidden)
}

/// An entry hidden by a feed's keyword filter, as shown on the Filtered settings page.
#[derive(Debug, Clone, Serialize)]
pub struct FilteredEntry {
    pub id: i64,
    pub feed_id: i64,
    pub feed_title: String,
    pub title: String,
    pub url: Option<String>,
    pub filtered_at: i64,
    /// The concrete rule that hid the entry; `None` for rows created before rules were recorded.
    pub matched_rule: Option<MatchedRule>,
}

pub fn list_filtered(conn: &Connection, limit: i64) -> anyhow::Result<Vec<FilteredEntry>> {
    let mut st = conn.prepare_cached(
        "SELECT fe.id, fe.feed_id, COALESCE(f.user_title, f.title), fe.title, fe.url, fe.filtered_at, fe.matched_rule
         FROM filtered_entries fe JOIN feeds f ON f.id = fe.feed_id
         ORDER BY fe.filtered_at DESC, fe.id DESC LIMIT ?1",
    )?;
    let rows = st.query_map([limit], |r| {
        let rule: Option<String> = r.get(6)?;
        Ok(FilteredEntry {
            id: r.get(0)?,
            feed_id: r.get(1)?,
            feed_title: r.get(2)?,
            title: r.get(3)?,
            url: r.get(4)?,
            filtered_at: r.get(5)?,
            matched_rule: rule.and_then(|raw| serde_json::from_str(&raw).ok()),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Delete filtered entries from the list and tombstone them, so later fetches do not bring them back.
pub fn delete_filtered(conn: &Connection, ids: &[i64], now: i64) -> anyhow::Result<usize> {
    let mut get = conn.prepare_cached("SELECT feed_id, dedupe_key FROM filtered_entries WHERE id = ?1")?;
    let mut delete = conn.prepare_cached("DELETE FROM filtered_entries WHERE id = ?1")?;
    let mut tombstone = conn.prepare_cached(
        "INSERT OR REPLACE INTO entry_tombstones (feed_id, dedupe_key, deleted_at) VALUES (?1, ?2, ?3)",
    )?;
    let mut n = 0;
    for id in ids {
        let row: Option<(i64, String)> = get.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((feed_id, key)) = row {
            delete.execute([id])?;
            tombstone.execute(params![feed_id, key, now])?;
            n += 1;
        }
    }
    Ok(n)
}

/// Count the entries a parse left unconverted ([`Unchanged`]) as [`upsert`] would have counted them: skipped when
/// tombstoned or too old, else unchanged. `false` when one no longer matches its stored row (it was deleted or
/// rewritten since the parse read the hashes): the caller must then make the next fetch convert the whole feed.
pub fn confirm_unchanged(
    conn: &Connection,
    feed_id: i64,
    same: &[Unchanged],
    oldest_allowed: i64,
    stats: &mut UpsertStats,
) -> anyhow::Result<bool> {
    let mut tombstoned =
        conn.prepare_cached("SELECT 1 FROM entry_tombstones WHERE feed_id = ?1 AND dedupe_key = ?2")?;
    let mut stored = conn.prepare_cached("SELECT source_hash FROM entries WHERE feed_id = ?1 AND dedupe_key = ?2")?;
    let mut complete = true;
    for e in same {
        // Counted as [`upsert`] counts: a stored row first, whatever its date.
        let hash: Option<Option<Vec<u8>>> =
            stored.query_row(params![feed_id, e.dedupe_key], |r| r.get(0)).optional()?;
        match hash {
            Some(h) if h.as_deref() == Some(&e.source_hash[..]) => stats.unchanged += 1,
            Some(_) => complete = false,
            None if e.published_at.is_some_and(|p| p < oldest_allowed)
                || tombstoned.exists(params![feed_id, e.dedupe_key])? =>
            {
                stats.skipped += 1;
            }
            None => complete = false,
        }
    }
    Ok(complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::store::feeds::{self, NewFeed, ProxyMode};

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    fn entry(key: &str, url: &str, title: &str, published_at: Option<i64>) -> NewEntry {
        let mut e = NewEntry {
            dedupe_key: key.into(),
            url: Some(url.into()),
            title: title.into(),
            author: None,
            content_html: None,
            summary_text: None,
            enclosures: None,
            content_hash: [0; 32],
            source_hash: None,
            published_at,
            updated_at: None,
        };
        e.content_hash = crate::feed::content_hash(&e);
        e
    }

    async fn with_feed(f: impl FnOnce(&Connection, i64) -> anyhow::Result<()> + Send + 'static) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .write(move |tx| {
                let feed = NewFeed {
                    title: "t".into(),
                    url: "https://a.test/feed".into(),
                    folder_id: None,
                    proxy_mode: ProxyMode::Inherit,
                    proxy_id: None,
                };
                let id = feeds::insert(tx, &feed, NOW)?;
                f(tx, id)
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn kept_entries_older_than_retention_still_get_corrections() {
        with_feed(|tx, feed| {
            let old = Some(NOW - 400 * DAY);
            upsert(tx, feed, &[entry("k", "https://a.test/1", "Typo", old)], NOW - 400 * DAY, 0)?;
            tx.execute("UPDATE entries SET starred_at = 1", [])?;
            let fixed = entry("k", "https://a.test/1", "Fixed", old);
            let stats = upsert(tx, feed, &[fixed], NOW, NOW - 30 * DAY)?;
            assert_eq!((stats.updated, stats.skipped), (1, 0));
            let title: String = tx.query_row("SELECT title FROM entries", [], |r| r.get(0))?;
            assert_eq!(title, "Fixed");
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn a_new_link_forgets_the_old_full_text() {
        with_feed(|tx, feed| {
            upsert(tx, feed, &[entry("k", "https://a.test/1", "A", Some(NOW))], NOW, 0)?;
            tx.execute("UPDATE entries SET full_html = '<p>old</p>', full_at = 5", [])?;
            // Another title, same link: the full text stays.
            upsert(tx, feed, &[entry("k", "https://a.test/1", "B", Some(NOW))], NOW, 0)?;
            let full: Option<String> = tx.query_row("SELECT full_html FROM entries", [], |r| r.get(0))?;
            assert!(full.is_some());
            upsert(tx, feed, &[entry("k", "https://a.test/2", "B", Some(NOW))], NOW, 0)?;
            let (full, at): (Option<String>, Option<i64>) =
                tx.query_row("SELECT full_html, full_at FROM entries", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
            assert_eq!((full, at), (None, None));
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn keyword_filter_hides_matching_entries_and_records_them() {
        use crate::filter::{FilterOp, FilterRule};
        with_feed(|tx, feed| {
            let rules = vec![FilterRule { target: "title".into(), op: FilterOp::Contains, value: "广告".into() }];
            tx.execute(
                "UPDATE feeds SET filter_enabled = 1, filter_rules = ?1 WHERE id = ?2",
                params![serde_json::to_string(&rules)?, feed],
            )?;
            let ad = entry("ad", "https://a.test/ad", "广告帖", Some(NOW));
            let ok = entry("ok", "https://a.test/ok", "普通帖", Some(NOW));
            let stats = upsert(tx, feed, &[ad, ok], NOW, 0)?;
            assert_eq!((stats.inserted, stats.skipped), (1, 1));
            assert_eq!(tx.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))?, 1);
            let filtered = list_filtered(tx, 10)?;
            assert_eq!(filtered.len(), 1);
            assert_eq!(
                (filtered[0].title.as_str(), filtered[0].url.as_deref(), filtered[0].feed_title.as_str()),
                ("广告帖", Some("https://a.test/ad"), "t")
            );
            let rule = filtered[0].matched_rule.as_ref().expect("matched rule");
            assert_eq!((rule.target.as_str(), rule.op, rule.matched.as_str()), ("title", FilterOp::Contains, "广告"));
            assert!(seen_keys(tx, feed)?.contains("ad"));
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn deleting_filtered_entries_tombstones_them_and_keeps_them_hidden() {
        use crate::filter::{FilterOp, FilterRule};
        with_feed(|tx, feed| {
            let rules = vec![FilterRule { target: "title".into(), op: FilterOp::Contains, value: "广告".into() }];
            tx.execute(
                "UPDATE feeds SET filter_enabled = 1, filter_rules = ?1 WHERE id = ?2",
                params![serde_json::to_string(&rules)?, feed],
            )?;
            upsert(tx, feed, &[entry("ad", "https://a.test/ad", "广告帖", Some(NOW))], NOW, 0)?;
            let id = list_filtered(tx, 10)?[0].id;
            assert_eq!(delete_filtered(tx, &[id, 999_999], NOW + 1)?, 1);
            assert!(list_filtered(tx, 10)?.is_empty());
            assert!(seen_keys(tx, feed)?.contains("ad"));

            let stats = upsert(tx, feed, &[entry("ad", "https://a.test/ad", "广告帖", Some(NOW))], NOW + 2, 0)?;
            assert_eq!(stats.skipped, 1);
            assert!(list_filtered(tx, 10)?.is_empty());
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn undated_entries_list_in_document_order() {
        with_feed(|tx, feed| {
            let doc = [
                entry("first", "https://a.test/1", "1", None),
                entry("dated", "https://a.test/d", "d", Some(NOW - DAY)),
                entry("second", "https://a.test/2", "2", None),
                entry("third", "https://a.test/3", "3", None),
            ];
            assert_eq!(upsert(tx, feed, &doc, NOW, 0)?.inserted, 4);
            // The reader's order: newest position first, ties newest id first.
            let mut st = tx.prepare("SELECT dedupe_key FROM entries ORDER BY sort_at DESC, id DESC")?;
            let order: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            assert_eq!(order, ["first", "second", "third", "dated"]);
            Ok(())
        })
        .await;
    }
}
