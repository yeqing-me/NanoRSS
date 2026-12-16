//! Fetch pipeline against an in-process HTTP server and a real database.

use super::*;
use crate::safehttp::{Options, Policy};
use crate::store::feeds::NewFeed;
use crate::store::settings;
use crate::testutil::{header, http_server, path, resp};
use rusqlite::OptionalExtension;

const DAY_SECS: i64 = 86_400;

fn rss(items: &[(&str, &str)]) -> String {
    let items: String = items
        .iter()
        .map(|(guid, body)| {
            format!("<item><title>{guid}</title><guid>{guid}</guid><description>{body}</description></item>")
        })
        .collect();
    format!(
        r#"<rss version="2.0"><channel><title>Test feed</title><link>https://site.test/</link>{items}</channel></rss>"#
    )
}

/// Mutable server behaviour shared with the test.
#[derive(Default)]
struct Server {
    /// path -> full response
    routes: Mutex<HashMap<String, Vec<u8>>>,
    /// Request heads seen, in order.
    seen: Mutex<Vec<String>>,
    /// path -> run once on the first request for it, before the response goes out (the fetch is in flight).
    on_request: Mutex<HashMap<String, Box<dyn FnOnce() + Send>>>,
}

impl Server {
    fn set(&self, path: &str, response: Vec<u8>) {
        lock(&self.routes).insert(path.to_owned(), response);
    }

    fn on_request(&self, path: &str, hook: impl FnOnce() + Send + 'static) {
        lock(&self.on_request).insert(path.to_owned(), Box::new(hook));
    }

    fn last_head(&self) -> String {
        lock(&self.seen).last().cloned().unwrap_or_default()
    }

    fn hits(&self) -> usize {
        lock(&self.seen).len()
    }
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    keyring: Arc<Keyring>,
    fetcher: Arc<Fetcher>,
    server: Arc<Server>,
    base: String,
}

impl Env {
    async fn new() -> Self {
        let server = Arc::new(Server::default());
        let s = server.clone();
        let addr = http_server(move |head| {
            lock(&s.seen).push(head.to_owned());
            let p = path(head);
            let hook = lock(&s.on_request).remove(p);
            if let Some(hook) = hook {
                hook();
            }
            // RFC 9110: a matching If-None-Match yields 304.
            if p == "/etag" && header(head, "if-none-match") == Some("\"v1\"") {
                return Some(resp("304 Not Modified", "ETag: \"v1\"\r\n", b""));
            }
            Some(lock(&s.routes).get(p).cloned().unwrap_or_else(|| resp("404 Not Found", "", b"")))
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let policy = Policy { allow_ports: vec![addr.port()] };
        let opts = Options {
            connect_timeout: Duration::from_secs(2),
            timeout: Duration::from_secs(3),
            max_body: 64 * 1024,
            ..Default::default()
        };
        let http = Arc::new(SafeHttp::for_tests(policy, opts, &[("feeds.test", "127.0.0.1")]));
        let kek = crate::secret::Kek::from_bytes(&[3u8; 32]).unwrap();
        let keyring = Arc::new(store.write(move |tx| Keyring::init(tx, &kek, 1)).await.unwrap());
        let fetcher = Fetcher::new(store.clone(), http, keyring.clone(), 4, 2);
        Self { _dir: dir, store, keyring, fetcher, server, base: format!("http://feeds.test:{}", addr.port()) }
    }

    /// A socks5 proxy row at a closed local port, password sealed for `seal_for`.
    async fn add_proxy(&self, seal_for: i64) -> i64 {
        let sealed = self.keyring.seal(&Keyring::aad("proxies", "password_enc", seal_for), b"s3cret-pass");
        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO proxies (name, scheme, host, port, username, password_enc, created_at, updated_at)
                     VALUES (?1, 'socks5h', '127.0.0.1', 9, 'u', ?2, 1, 1)",
                    rusqlite::params![format!("warp-{seal_for}"), sealed],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .unwrap()
    }

    async fn add_feed(&self, path: &str) -> i64 {
        let feed = NewFeed {
            url: format!("{}{path}", self.base),
            title: path.to_owned(),
            folder_id: None,
            proxy_mode: ProxyMode::Inherit,
            proxy_id: None,
        };
        self.store.write(move |tx| feeds::insert(tx, &feed, store::now())).await.unwrap()
    }

    async fn sql(&self, sql: &'static str, id: i64) {
        self.store.write(move |tx| Ok(tx.execute(sql, [id])?)).await.unwrap();
    }

    async fn feed_row<T: rusqlite::types::FromSql + Send + 'static>(&self, column: &'static str, id: i64) -> T {
        self.store
            .read(move |c| Ok(c.query_row(&format!("SELECT {column} FROM feeds WHERE id = ?1"), [id], |r| r.get(0))?))
            .await
            .unwrap()
    }

    async fn entries(&self, feed: i64) -> Vec<(String, Option<String>, Option<i64>)> {
        self.store
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT dedupe_key, summary_text, read_at FROM entries WHERE feed_id = ?1 ORDER BY dedupe_key",
                )?;
                let rows = st.query_map([feed], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                Ok(rows.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap()
    }
}

fn ok_feed(extra: &str, body: &str) -> Vec<u8> {
    resp("200 OK", &format!("Content-Type: application/rss+xml\r\n{extra}"), body.as_bytes())
}

fn updated(o: Outcome) -> entries::UpsertStats {
    match o {
        Outcome::Updated(stats) => stats,
        other => panic!("expected an update, got {other:?}"),
    }
}

/// A 200 or an unchanged body (handled like a 304).
fn succeeded(o: Outcome) {
    assert!(matches!(o, Outcome::Updated(_) | Outcome::NotModified), "expected success, got {o:?}");
}

fn failed(o: Outcome) -> String {
    match o {
        Outcome::Failed(msg) => msg,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn conditional_get_dedupe_and_content_updates() {
    let env = Env::new().await;
    env.server.set("/etag", ok_feed("ETag: \"v1\"\r\n", &rss(&[("a", "first"), ("b", "second")])));
    let id = env.add_feed("/etag").await;

    let stats = updated(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!((stats.inserted, stats.updated), (2, 0));
    assert_eq!(env.feed_row::<String>("title", id).await, "Test feed");
    assert_eq!(env.feed_row::<Option<String>>("etag", id).await.as_deref(), Some("\"v1\""));
    assert!(env.server.last_head().to_ascii_lowercase().contains("accept: application/atom+xml"));

    // Second fetch sends the validator and gets a 304.
    assert_eq!(env.fetcher.fetch_one(id).await.unwrap(), Outcome::NotModified);
    assert_eq!(header(&env.server.last_head(), "if-none-match"), Some("\"v1\""));
    assert_eq!(env.feed_row::<Option<String>>("etag", id).await.as_deref(), Some("\"v1\""), "304 keeps validators");

    // The feed changes: entry `a` is edited, `c` is new. Read state survives.
    env.sql("UPDATE entries SET read_at = 1 WHERE feed_id = ?1 AND dedupe_key = 'id:a'", id).await;
    env.server.set("/etag", ok_feed("ETag: \"v2\"\r\n", &rss(&[("a", "edited"), ("b", "second"), ("c", "third")])));
    // Drop our validator so the server answers 200 with the new document.
    env.sql("UPDATE feeds SET etag = NULL WHERE id = ?1", id).await;
    let stats = updated(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!((stats.inserted, stats.updated, stats.unchanged), (1, 1, 1));
    let rows = env.entries(id).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], ("id:a".into(), Some("edited".into()), Some(1)));
    assert_eq!(env.feed_row::<i64>("error_count", id).await, 0);
    assert!(env.feed_row::<i64>("next_fetch_at", id).await > store::now());
}

#[tokio::test]
async fn unchanged_bodies_skip_parsing_and_writes() {
    let env = Env::new().await;
    // No validators: the server answers 200 with the same bytes every time.
    env.server.set("/same", ok_feed("", &rss(&[("a", "one")])));
    let id = env.add_feed("/same").await;
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);
    assert!(env.feed_row::<Option<Vec<u8>>>("body_hash", id).await.is_some());

    // An entry edited locally would be rewritten by a real upsert; it is not.
    env.sql("UPDATE entries SET summary_text = 'local' WHERE feed_id = ?1", id).await;
    env.server.set("/same", ok_feed("ETag: \"late\"\r\n", &rss(&[("a", "one")])));
    assert_eq!(env.fetcher.fetch_one(id).await.unwrap(), Outcome::NotModified);
    assert_eq!(env.entries(id).await[0].1.as_deref(), Some("local"), "an unchanged body is not re-applied");
    // The response is still a full one: new validators are kept.
    assert_eq!(env.feed_row::<Option<String>>("etag", id).await.as_deref(), Some("\"late\""));
    assert_eq!(env.feed_row::<i64>("error_count", id).await, 0);

    // Any change in the bytes is processed normally.
    env.sql("UPDATE feeds SET etag = NULL WHERE id = ?1", id).await;
    env.server.set("/same", ok_feed("", &rss(&[("a", "one"), ("b", "two")])));
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);
}

#[tokio::test]
async fn tombstoned_and_too_old_entries_stay_dead() {
    let env = Env::new().await;
    let old = r#"<rss version="2.0"><channel><title>T</title>
        <item><guid>gone</guid><title>gone</title></item>
        <item><guid>ancient</guid><title>ancient</title><pubDate>Mon, 01 Jan 2001 00:00:00 GMT</pubDate></item>
        <item><guid>fresh</guid><title>fresh</title></item></channel></rss>"#;
    env.server.set("/feed", ok_feed("", old));
    let id = env.add_feed("/feed").await;
    env.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO entry_tombstones (feed_id, dedupe_key, deleted_at) VALUES (?1, 'id:gone', 1)",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let stats = updated(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!((stats.inserted, stats.skipped), (1, 2));
    assert_eq!(env.entries(id).await[0].0, "id:fresh");
}

#[tokio::test]
async fn retry_after_backoff_and_auto_pause() {
    let env = Env::new().await;
    env.server.set("/busy", resp("429 Too Many Requests", "Retry-After: 7200\r\n", b""));
    let id = env.add_feed("/busy").await;

    let msg = failed(env.fetcher.fetch_one(id).await.unwrap());
    assert!(msg.contains("429"), "{msg}");
    let next = env.feed_row::<i64>("next_fetch_at", id).await - store::now();
    assert!((7190..=7200).contains(&next), "Retry-After honoured: {next}");
    assert_eq!(env.feed_row::<i64>("error_count", id).await, 1);
    assert_eq!(env.feed_row::<Option<String>>("last_error", id).await.as_deref(), Some(msg.as_str()));

    // Failing for over a week and the 10th error in a row: pause.
    env.server.set("/busy", resp("500 Internal Server Error", "", b""));
    env.sql("UPDATE feeds SET error_count = 8, created_at = created_at - 8 * 86400 WHERE id = ?1", id).await;
    failed(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!(env.feed_row::<i64>("enabled", id).await, 1, "9 errors: not yet");
    failed(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!(env.feed_row::<i64>("enabled", id).await, 0);
    assert!(env.feed_row::<Option<String>>("paused_reason", id).await.is_some());
    assert_eq!(env.fetcher.fetch_one(id).await.unwrap(), Outcome::Skipped);

    // A feed that was healthy recently is never paused, whatever the count.
    let id2 = env.add_feed("/missing").await;
    env.sql("UPDATE feeds SET error_count = 50, last_success_at = unixepoch() - 3600 WHERE id = ?1", id2).await;
    failed(env.fetcher.fetch_one(id2).await.unwrap());
    assert_eq!(env.feed_row::<i64>("enabled", id2).await, 1);
    let next = env.feed_row::<i64>("next_fetch_at", id2).await - store::now();
    assert!((6 * 3600 - 10..=6 * 3600).contains(&next), "backoff capped at 6h: {next}");
}

#[tokio::test]
async fn bad_bodies_are_recorded_failures() {
    let env = Env::new().await;
    env.server.set("/big", ok_feed("", &"x".repeat(128 * 1024)));
    env.server.set("/html", resp("200 OK", "Content-Type: text/html\r\n", b"<html><body>hi</body></html>"));
    let bomb = r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY a "aaaa">]><rss version="2.0"><channel><title>&a;</title></channel></rss>"#;
    env.server.set("/dtd", ok_feed("", bomb));
    for (path, needle) in [("/big", "larger than"), ("/html", "not a valid feed"), ("/dtd", "document type")] {
        let id = env.add_feed(path).await;
        let msg = failed(env.fetcher.fetch_one(id).await.unwrap());
        assert!(msg.contains(needle), "{path}: {msg}");
        assert_eq!(env.feed_row::<i64>("error_count", id).await, 1);
        assert!(env.entries(id).await.is_empty());
    }
}

#[tokio::test]
async fn permanent_redirects_move_the_subscription_after_confirmation() {
    let env = Env::new().await;
    env.server.set("/new", ok_feed("", &rss(&[("a", "x")])));
    env.server.set("/old", resp("301 Moved Permanently", "Location: /new\r\n", b""));
    env.server.set("/temp", resp("302 Found", "Location: /new\r\n", b""));
    let id = env.add_feed("/old").await;
    let tid = env.add_feed("/temp").await;
    let new_url = format!("{}/new", env.base);

    for round in 1..feeds::REDIRECT_CONFIRMATIONS {
        succeeded(env.fetcher.fetch_one(id).await.unwrap());
        assert_eq!(env.feed_row::<String>("url", id).await, format!("{}/old", env.base), "round {round}");
        assert_eq!(env.feed_row::<i64>("redirect_count", id).await, round);
    }
    succeeded(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!(env.feed_row::<String>("url", id).await, new_url);
    assert_eq!(env.feed_row::<Option<String>>("redirect_to", id).await, None);

    // Temporary redirects never rewrite the URL.
    for _ in 0..feeds::REDIRECT_CONFIRMATIONS + 1 {
        succeeded(env.fetcher.fetch_one(tid).await.unwrap());
    }
    assert_eq!(env.feed_row::<String>("url", tid).await, format!("{}/temp", env.base));
}

#[tokio::test]
async fn missing_default_proxy_fails_closed() {
    let env = Env::new().await;
    env.server.set("/feed", ok_feed("", &rss(&[("a", "x")])));
    let id = env.add_feed("/feed").await;
    env.store.write(|tx| settings::set(tx, "default_proxy_id", &99)).await.unwrap();

    let msg = failed(env.fetcher.fetch_one(id).await.unwrap());
    assert!(msg.contains("proxy 99"), "{msg}");
    assert_eq!(env.server.hits(), 0, "no direct-connection fallback");

    // Direct mode ignores the default proxy.
    env.sql("UPDATE feeds SET proxy_mode = 'direct' WHERE id = ?1", id).await;
    updated(env.fetcher.fetch_one(id).await.unwrap());
}

#[tokio::test]
async fn proxy_passwords_are_decrypted_and_never_bypassed() {
    let env = Env::new().await;
    env.server.set("/feed", ok_feed("", &rss(&[("a", "x")])));
    let id = env.add_feed("/feed").await;

    // Sealed for another row: the AAD check fails, nothing is fetched.
    let pid = env.add_proxy(12345).await;
    env.store.write(move |tx| settings::set(tx, "default_proxy_id", &pid)).await.unwrap();
    let msg = failed(env.fetcher.fetch_one(id).await.unwrap());
    assert!(msg.contains("cannot be decrypted"), "{msg}");

    // Correctly sealed: the proxy (closed port) is used, and fails closed.
    let pid2 = env.add_proxy(pid + 1).await;
    assert_eq!(pid2, pid + 1);
    env.store.write(move |tx| settings::set(tx, "default_proxy_id", &pid2)).await.unwrap();
    let msg = failed(env.fetcher.fetch_one(id).await.unwrap());
    assert!(!msg.contains("decrypted") && !msg.contains("s3cret"), "{msg}");
    assert_eq!(env.server.hits(), 0, "no direct-connection fallback");
}

#[tokio::test]
async fn scheduler_fetches_due_feeds() {
    let env = Env::new().await;
    for i in 0..5 {
        env.server.set(&format!("/f{i}"), ok_feed("", &rss(&[("a", "x"), ("b", "y")])));
        env.add_feed(&format!("/f{i}")).await;
    }
    env.fetcher.spawn();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let count: i64 = env
            .store
            .read(
                |c| Ok(c.query_row("SELECT count(*) FROM feeds WHERE last_success_at IS NOT NULL", [], |r| r.get(0))?),
            )
            .await
            .unwrap();
        if count == 5 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "only {count} feeds fetched");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Every feed was fetched exactly once and rescheduled into the future.
    assert_eq!(env.server.hits(), 5);
    let due: Vec<(i64, String)> = env.store.read(|c| feeds::due_excluding(c, store::now(), &[], 100)).await.unwrap();
    assert!(due.is_empty(), "{due:?}");
}

#[tokio::test]
async fn maintenance_purges_with_tombstones() {
    let env = Env::new().await;
    env.server.set("/feed", ok_feed("", &rss(&[("a", "x"), ("b", "y"), ("c", "z")])));
    let id = env.add_feed("/feed").await;
    updated(env.fetcher.fetch_one(id).await.unwrap());
    // a: read long ago -> purged; b: starred long ago -> kept; c: recent -> kept.
    env.sql(
        "UPDATE entries SET sort_at = sort_at - 100 * 86400, read_at = 1 WHERE feed_id = ?1 AND dedupe_key = 'id:a'",
        id,
    )
    .await;
    env.sql(
        "UPDATE entries SET sort_at = sort_at - 999 * 86400, starred_at = 1 WHERE feed_id = ?1 AND dedupe_key = 'id:b'",
        id,
    )
    .await;

    let purged = env.fetcher.maintain(store::now()).await.unwrap();
    assert_eq!(purged.entries, 1);
    let keys: Vec<String> = env.entries(id).await.into_iter().map(|e| e.0).collect();
    assert_eq!(keys, ["id:b", "id:c"]);

    // The purged entry is still in the feed but must not come back (force a full parse).
    env.sql("UPDATE feeds SET etag = NULL, body_hash = NULL WHERE id = ?1", id).await;
    let stats = updated(env.fetcher.fetch_one(id).await.unwrap());
    assert_eq!((stats.inserted, stats.skipped), (0, 1));
    let tomb: Option<i64> = env
        .store
        .read(move |c| {
            Ok(c.query_row("SELECT deleted_at FROM entry_tombstones WHERE feed_id = ?1", [id], |r| r.get(0))
                .optional()?)
        })
        .await
        .unwrap();
    assert!(tomb.is_some_and(|t| t > store::now() - DAY_SECS));
}

#[tokio::test]
async fn a_busy_host_never_holds_global_permits() {
    let global = Arc::new(Semaphore::new(2));
    let busy = Arc::new(Semaphore::new(1));
    let first = acquire_slots(busy.clone(), global.clone()).await.unwrap();
    // Many more feeds on the same host queue on its slot, not on the pool.
    let queued: Vec<_> = (0..6).map(|_| tokio::spawn(acquire_slots(busy.clone(), global.clone()))).collect();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(global.available_permits(), 1);
    // A feed on another host goes straight through.
    let other = Arc::new(Semaphore::new(1));
    let got = tokio::time::timeout(Duration::from_millis(200), acquire_slots(other, global.clone())).await;
    assert!(matches!(got, Ok(Ok(_))), "another host must not wait behind the busy one");
    drop(first);
    for q in queued {
        q.abort();
    }
}

/// Delete feed `id` and subscribe `url` in its place, from inside the server while `id`'s fetch waits for the
/// response. The write runs to completion before the response goes out: on a helper thread with its own
/// runtime, since the store's writer is a thread of its own and the test runtime has a single thread.
fn replace_during_fetch(env: &Env, path: &str, id: i64, url: String) {
    let db = env.store.clone();
    env.server.on_request(path, move || {
        let replace = db.write(move |tx| {
            assert!(feeds::delete(tx, id)?);
            let feed =
                NewFeed { url, title: "B".into(), folder_id: None, proxy_mode: ProxyMode::Inherit, proxy_id: None };
            let b = feeds::insert(tx, &feed, store::now())?;
            assert_eq!(b, id, "the new subscription takes the deleted feed's id");
            tx.execute("UPDATE feeds SET etag = 'b-etag' WHERE id = ?1", [b])?;
            Ok(())
        });
        std::thread::scope(|s| {
            s.spawn(|| tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(replace).unwrap());
        });
    });
}

#[tokio::test]
async fn a_fetch_in_flight_never_writes_into_a_feed_that_took_its_id() {
    let env = Env::new().await;
    env.server.set("/a", ok_feed("", &rss(&[("a1", "from A"), ("a2", "from A")])));
    let a = env.add_feed("/a").await;
    replace_during_fetch(&env, "/a", a, format!("{}/b", env.base));

    assert_eq!(env.fetcher.fetch_one(a).await.unwrap(), Outcome::Skipped);
    let b = a;
    assert!(env.entries(b).await.is_empty(), "A's entries must not land in B");
    assert_eq!(env.feed_row::<String>("title", b).await, "B");
    assert_eq!(env.feed_row::<Option<String>>("etag", b).await.as_deref(), Some("b-etag"));
    assert_eq!(env.feed_row::<Option<Vec<u8>>>("body_hash", b).await, None);
    assert_eq!(env.feed_row::<Option<i64>>("last_success_at", b).await, None);
    assert_eq!(env.feed_row::<Option<i64>>("last_fetched_at", b).await, None);

    // A failure in flight is dropped the same way.
    env.sql("DELETE FROM feeds WHERE id = ?1", b).await;
    env.server.set("/c", resp("500 Internal Server Error", "", b""));
    let c = env.add_feed("/c").await;
    replace_during_fetch(&env, "/c", c, format!("{}/d", env.base));
    assert_eq!(env.fetcher.fetch_one(c).await.unwrap(), Outcome::Skipped);
    assert_eq!(env.feed_row::<i64>("error_count", c).await, 0);
    assert_eq!(env.feed_row::<Option<String>>("last_error", c).await, None);
    assert_eq!(env.feed_row::<Option<i64>>("last_fetched_at", c).await, None);

    // The new subscription itself fetches normally.
    env.server.set("/d", ok_feed("", &rss(&[("d1", "from D")])));
    updated(env.fetcher.fetch_one(c).await.unwrap());
    assert_eq!(env.entries(c).await.len(), 1);
}

#[tokio::test]
async fn an_unconfirmed_unchanged_entry_forgets_the_response() {
    let env = Env::new().await;
    env.server.set("/feed", ok_feed("ETag: \"v1\"\r\n", &rss(&[("a", "one")])));
    let id = env.add_feed("/feed").await;
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);
    assert!(env.feed_row::<Option<Vec<u8>>>("body_hash", id).await.is_some());

    // The parse left `id:a` unconverted, but its stored row was purged meanwhile.
    let stats = env
        .store
        .write(move |tx| {
            let state = feeds::fetch_state(tx, id)?.unwrap();
            tx.execute("DELETE FROM entries WHERE feed_id = ?1", [id])?;
            let ok = feeds::Success {
                result: feeds::FetchSuccess::Updated {
                    meta: feeds::FeedMeta::default(),
                    validators: feeds::Validators { etag: Some("\"v2\"".into()), ..Default::default() },
                    body_hash: vec![7; 32],
                },
                next_fetch_at: store::now() + 60,
                ..Default::default()
            };
            let gone = entries::Unchanged { dedupe_key: "id:a".into(), published_at: None, source_hash: [1; 32] };
            store_parsed(tx, &state, ok, &[], &[gone], store::now(), 0)
        })
        .await
        .unwrap();
    assert!(stats.is_some());
    assert_eq!(env.feed_row::<Option<Vec<u8>>>("body_hash", id).await, None, "the hash is cleared, not kept");
    assert_eq!(env.feed_row::<Option<String>>("etag", id).await, None);
    // So the same bytes are converted in full again.
    env.server.set("/feed", ok_feed("", &rss(&[("a", "one")])));
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);
}

#[tokio::test]
async fn a_result_for_an_older_configuration_is_dropped() {
    let env = Env::new().await;
    env.server.set("/feed", ok_feed("", &rss(&[("a", "one")])));
    let id = env.add_feed("/feed").await;
    let stored = env
        .store
        .write(move |tx| {
            let state = feeds::fetch_state(tx, id)?.unwrap();
            tx.execute("UPDATE feeds SET config_rev = config_rev + 1 WHERE id = ?1", [id])?;
            let failure = feeds::Failure { error: "boom", next_fetch_at: 1, pause: None };
            let failed = feeds::record_failure(tx, &state, &failure, store::now())?;
            let ok = feeds::Success {
                result: feeds::FetchSuccess::Unchanged { validators: feeds::Validators::default() },
                next_fetch_at: 1,
                ..Default::default()
            };
            let succeeded = feeds::record_success(tx, &state, &ok, store::now())?;
            let parsed = store_parsed(tx, &state, ok, &[], &[], store::now(), 0)?;
            Ok((failed, succeeded, parsed.is_some()))
        })
        .await
        .unwrap();
    assert_eq!(stored, (false, false, false));
    assert_eq!(env.feed_row::<i64>("error_count", id).await, 0);
    assert_eq!(env.feed_row::<Option<i64>>("last_success_at", id).await, None);
}

#[tokio::test]
async fn nodeseek_web_fetches_listed_posts_with_cookie_and_retries_the_same_front_page() {
    let env = Env::new().await;
    let home_path = "/?sortBy=postTime";
    let home = r##"<ul class="post-list">
          <li class="post-list-item"><div class="post-title"><a href="/post-1-1">Pinned</a>
            <span title="置顶"><svg><use href="#pin"></use></svg></span></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-101-1">Post 101</a></div></li>
        </ul>"##;
    env.server.set(home_path, resp("200 OK", "Content-Type: text/html\r\n", home.as_bytes()));
    let id = env.add_feed(home_path).await;
    let sealed = env.keyring.seal(&Keyring::aad("feeds", "cookie_enc", id), b"a=1; b=2");
    env.store
        .write(move |tx| {
            tx.execute(
                "UPDATE feeds SET nodeseek_mode = 'web', cookie_enc = ?2 WHERE id = ?1",
                rusqlite::params![id, sealed],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // The post page is missing: the front page was fetched but the new post failed, so the fetch fails.
    assert!(matches!(env.fetcher.fetch_one(id).await.unwrap(), Outcome::Failed(_)));
    let post = r#"<div class="nsk-post">
      <div class="post-title"><h1><a class="post-title-link">Post 101</a></h1></div>
      <div class="content-item">
        <a class="author-name">alice</a>
        <article class="post-content"><p>Body 101</p><script>alert(1)</script></article>
      </div>
    </div>
    <div class="comments"><article class="post-content"><p>Comment</p></article></div>"#;
    env.server.set("/post-101-1", resp("200 OK", "Content-Type: text/html\r\n", post.as_bytes()));
    // The front page is byte-for-byte unchanged; it is parsed again so the failed post is retried.
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);

    let rows: Vec<(String, Option<String>, Option<String>)> = env
        .store
        .read(move |c| {
            let mut st = c.prepare("SELECT dedupe_key, summary_text, content_html FROM entries WHERE feed_id = ?1")?;
            let rows = st.query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "id:101");
    assert!(rows[0].1.as_deref().is_some_and(|s| s.contains("Body 101")));
    let html = rows[0].2.as_deref().unwrap_or_default();
    assert!(html.contains("Body 101") && !html.contains("script") && !html.contains("Comment"));
    let (title, author): (String, Option<String>) = env
        .store
        .read(move |c| {
            Ok(c.query_row("SELECT title, author FROM entries WHERE feed_id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)
        })
        .await
        .unwrap();
    assert_eq!((title.as_str(), author.as_deref()), ("Post 101", Some("alice")));

    let seen = env.server.seen.lock().unwrap().clone();
    let paths: Vec<&str> = seen.iter().map(|h| path(h)).collect();
    assert!(paths.contains(&home_path), "{paths:?}");
    assert!(paths.contains(&"/post-101-1"), "{paths:?}");
    assert!(!paths.contains(&"/post-1-1"), "pinned posts are skipped: {paths:?}");
    assert!(
        seen.iter()
            .filter(|h| matches!(path(h), "/?sortBy=postTime" | "/post-101-1"))
            .all(|h| header(h, "cookie") == Some("a=1; b=2")),
        "the Cookie is sent to the front page and post pages"
    );
    assert_eq!(env.feed_row::<Option<i64>>("nodeseek_cursor", id).await, Some(101));

    // A later front page has a new post and an older post that was already there when the feed started.
    let home2 = r##"<ul class="post-list">
          <li class="post-list-item"><div class="post-title"><a href="/post-103-1">Post 103</a></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-101-1">Post 101</a></div></li>
          <li class="post-list-item"><div class="post-title"><a href="/post-99-1">Old post</a></div></li>
        </ul>"##;
    env.server.set(home_path, resp("200 OK", "Content-Type: text/html\r\n", home2.as_bytes()));
    let post3 = r#"<div class="nsk-post">
      <div class="post-title"><h1><a class="post-title-link">Post 103</a></h1></div>
      <div class="content-item"><article class="post-content"><p>Body 103</p></article></div>
    </div>"#;
    env.server.set("/post-103-1", resp("200 OK", "Content-Type: text/html\r\n", post3.as_bytes()));
    assert_eq!(updated(env.fetcher.fetch_one(id).await.unwrap()).inserted, 1);
    let seen = env.server.seen.lock().unwrap().clone();
    let paths: Vec<&str> = seen.iter().map(|h| path(h)).collect();
    assert!(paths.contains(&"/post-103-1"), "{paths:?}");
    assert!(!paths.contains(&"/post-99-1"), "posts older than the initial cursor are not backfilled: {paths:?}");
    assert_eq!(paths.iter().filter(|p| **p == "/post-101-1").count(), 2, "already stored posts stay skipped");
    assert_eq!(env.feed_row::<Option<i64>>("nodeseek_cursor", id).await, Some(101));
}

#[test]
fn work_queues_hold_each_feed_once_and_are_bounded() {
    let q = WorkQueue::new();
    assert!(q.push(1));
    assert!(!q.push(1), "already waiting");
    assert!(q.push(2));
    assert_eq!(q.len(), 2);
    assert_eq!(q.try_pop(), Some(1));
    assert!(q.push(1), "queued again once taken");
    for id in 3..(QUEUE_CAP as i64 + 10) {
        q.push(id);
    }
    assert_eq!(q.len(), QUEUE_CAP);
    assert!(!q.push(-1), "full");
}
