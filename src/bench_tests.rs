//! Zero-dependency microbenchmarks of the core hot paths. Ignored by default so `cargo test` stays fast:
//! `cargo test --release --locked -- --ignored --nocapture bench_`.
//! Each prints `BENCH <name>: median=<us>us p95=<us>us ops_per_sec=<n>`; one op is one call of the measured
//! closure (the `ops` argument counts the items one call processes for the throughput figure).

use crate::feed;
use crate::public::{self, Lang, View};
use crate::store::Store;
use crate::store::collections::{Collection, PublicEntry, PublicFeed, Settings, ShowContent};
use crate::store::entries::{self, NewEntry};
use crate::store::reading::{self, Cursor, Scope, ScopeFilter};
use rusqlite::params;
use std::hint::black_box;
use std::time::Instant;
use url::Url;

const WARMUP: usize = 5;

/// Run `f` `WARMUP` times unmeasured, then `runs` times measured, and print median / p95 / throughput.
/// `items` is how many items one call handles (for `ops_per_sec`).
fn bench(name: &str, runs: usize, items: usize, mut f: impl FnMut()) {
    for _ in 0..WARMUP {
        f();
    }
    let mut us: Vec<f64> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    us.sort_by(|a, b| a.total_cmp(b));
    let median = us[us.len() / 2];
    let p95 = us[(us.len() * 95 / 100).min(us.len() - 1)];
    let ops = (items as f64 / (median / 1e6)).round() as u64;
    println!("BENCH {name}: median={median:.0}us p95={p95:.0}us ops_per_sec={ops}");
}

fn feed_url() -> Url {
    Url::parse("https://blog.example/feed.xml").unwrap()
}

fn atom_payload(items: usize) -> String {
    let mut s = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"><title>Bench &amp; Co</title><id>urn:bench</id>
<link href="https://blog.example/"/><updated>2026-12-01T00:00:00Z</updated>
"#,
    );
    for i in 0..items {
        s.push_str(&format!(
            r#"<entry><title>Post number {i}: a reasonably long headline</title><id>tag:blog.example,2026:{i}</id>
<link href="https://blog.example/post/{i}?utm_source=rss&amp;id={i}"/>
<updated>2026-11-{day:02}T08:00:00Z</updated><author><name>Ann</name></author>
<summary type="html">&lt;p&gt;Short summary of &lt;b&gt;post {i}&lt;/b&gt;&lt;/p&gt;</summary>
<content type="html">&lt;style&gt;p{{color:red}}&lt;/style&gt;&lt;p&gt;Lorem ipsum &lt;a href="/rel/{i}" onclick="x()"&gt;dolor&lt;/a&gt; sit amet, consectetur
adipiscing elit &lt;em&gt;sed do&lt;/em&gt; eiusmod tempor.&lt;/p&gt;&lt;script&gt;alert({i})&lt;/script&gt;
&lt;img src="/img/{i}.png" srcset="/img/{i}@2x.png 2x" alt="pic"&gt;&lt;ul&gt;&lt;li&gt;one&lt;/li&gt;&lt;li&gt;two&lt;/li&gt;&lt;/ul&gt;
&lt;blockquote&gt;A quote &lt;code&gt;with code&lt;/code&gt;&lt;/blockquote&gt;&lt;iframe src="https://evil.example"&gt;&lt;/iframe&gt;
&lt;p&gt;{pad}&lt;/p&gt;</content></entry>
"#,
            day = i % 28 + 1,
            pad = "Sed ut perspiciatis unde omnis iste natus error sit voluptatem. ".repeat(8),
        ));
    }
    s.push_str("</feed>");
    s
}

#[test]
#[ignore = "benchmark"]
fn bench_feed_parse_and_sanitize() {
    let body = atom_payload(50);
    let url = feed_url();
    let parsed = feed::parse(body.as_bytes(), &url).unwrap();
    assert_eq!(parsed.entries.len(), 50);
    assert!(parsed.entries.iter().all(|e| !e.content_html.as_deref().unwrap_or("").contains("<script")));
    bench("feed_parse_50_items", 100, 50, || {
        black_box(feed::parse(black_box(body.as_bytes()), &url).unwrap());
    });
    let html =
        "<p>Hello <a href=\"/x\" onclick=\"y()\">link</a></p><script>alert(1)</script><img src=\"/a.png\">".repeat(40);
    let mut sanitizer = feed::sanitize::Sanitizer::new();
    bench("sanitize_html_x1", 200, 1, || {
        black_box(sanitizer.html(black_box(&html), &url));
    });
}

fn new_entries(n: usize, tag: &str) -> Vec<NewEntry> {
    let content = format!("<p>{}</p>", "Sed ut perspiciatis unde omnis iste natus error. ".repeat(8));
    (0..n)
        .map(|i| NewEntry {
            dedupe_key: format!("guid:{tag}:{i}"),
            url: Some(format!("https://blog.example/{tag}/{i}")),
            title: format!("Entry {i}"),
            author: Some("Ann".into()),
            content_html: Some(content.clone()),
            summary_text: Some("Summary text of the entry".into()),
            enclosures: None,
            content_hash: {
                let mut h = [0u8; 32];
                h[..8].copy_from_slice(&(i as u64).to_le_bytes());
                h
            },
            source_hash: None,
            published_at: Some(1_800_000_000 - i as i64 * 60),
            updated_at: None,
        })
        .collect()
}

fn add_feed(c: &rusqlite::Connection, id: i64, folder: Option<i64>) -> rusqlite::Result<usize> {
    c.execute(
        "INSERT INTO feeds (id, kind, url, title, folder_id, next_fetch_at, created_at, updated_at)
         VALUES (?1, 'feed', ?2, ?3, ?4, 1, 1, 1)",
        params![id, format!("https://feed{id}.example/rss"), format!("Feed {id}"), folder],
    )
}

#[tokio::test]
#[ignore = "benchmark"]
async fn bench_store_upsert_entries() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.write(|tx| Ok(add_feed(tx, 1, None)?)).await.unwrap();
    let now = 1_800_000_000;

    // Initial insert: every run uses a fresh set of dedupe keys.
    let mut runs: Vec<f64> = Vec::new();
    for run in 0..WARMUP + 40 {
        let batch = new_entries(200, &format!("ins{run}"));
        let t = Instant::now();
        let stats = store.write(move |tx| entries::upsert(tx, 1, &batch, now, 0)).await.unwrap();
        let us = t.elapsed().as_secs_f64() * 1e6;
        assert_eq!(stats.inserted, 200);
        if run >= WARMUP {
            runs.push(us);
        }
    }
    report("store_upsert_200_insert", runs, 200);

    // Idempotent re-upsert of identical entries.
    let batch = std::sync::Arc::new(new_entries(200, "same"));
    let b = batch.clone();
    store.write(move |tx| entries::upsert(tx, 1, &b, now, 0)).await.unwrap();
    let mut runs: Vec<f64> = Vec::new();
    for run in 0..WARMUP + 100 {
        let b = batch.clone();
        let t = Instant::now();
        let stats = store.write(move |tx| entries::upsert(tx, 1, &b, now, 0)).await.unwrap();
        let us = t.elapsed().as_secs_f64() * 1e6;
        assert_eq!(stats.inserted, 0);
        if run >= WARMUP {
            runs.push(us);
        }
    }
    report("store_upsert_200_idempotent", runs, 200);
}

fn report(name: &str, mut us: Vec<f64>, items: usize) {
    us.sort_by(|a, b| a.total_cmp(b));
    let median = us[us.len() / 2];
    let p95 = us[(us.len() * 95 / 100).min(us.len() - 1)];
    let ops = (items as f64 / (median / 1e6)).round() as u64;
    println!("BENCH {name}: median={median:.0}us p95={p95:.0}us ops_per_sec={ops}");
}

#[tokio::test]
#[ignore = "benchmark"]
async fn bench_store_reading_list_and_counters() {
    const FEEDS: i64 = 50;
    const ENTRIES: i64 = 5_000;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .write(|tx| {
            for f in 1..=5 {
                tx.execute(
                    "INSERT INTO folders (id, name, position, created_at) VALUES (?1, ?2, ?1, 1)",
                    params![f, format!("Folder {f}")],
                )?;
            }
            for f in 1..=FEEDS {
                add_feed(tx, f, (f % 6 != 0).then_some(f % 5 + 1))?;
            }
            let mut st = tx.prepare(
                "INSERT INTO entries (feed_id, dedupe_key, url, title, summary_text, content_hash,
                                      published_at, first_seen_at, sort_at, read_at)
                 VALUES (?1, ?2, ?3, ?4, 'summary', ?5, ?6, ?6, ?6, ?7)",
            )?;
            for i in 0..ENTRIES {
                let at = 1_800_000_000 - i * 60;
                let read = (i % 10 < 7).then_some(at + 10);
                st.execute(params![
                    i % FEEDS + 1,
                    format!("guid:{i}"),
                    format!("https://x.example/{i}"),
                    format!("Entry {i}"),
                    &(i as u64).to_le_bytes()[..],
                    at,
                    read
                ])?;
            }
            tx.execute_batch("ANALYZE")?;
            Ok(())
        })
        .await
        .unwrap();

    let scopes = [
        ("all", Scope { view: reading::View::All, filter: ScopeFilter::All }),
        ("unread", Scope { view: reading::View::Unread, filter: ScopeFilter::All }),
        ("feed", Scope { view: reading::View::All, filter: ScopeFilter::Feed(7) }),
        ("folder", Scope { view: reading::View::All, filter: ScopeFilter::Folder(2) }),
    ];
    for (name, scope) in scopes {
        let out = store
            .read(move |c| {
                let mut first_page = Vec::new();
                let mut deep_page = Vec::new();
                let (items, next, _) = reading::list(c, &scope, None, 50, false)?;
                assert!(!items.is_empty());
                let deep: Option<Cursor> = next;
                for _ in 0..WARMUP + 200 {
                    let t = Instant::now();
                    black_box(reading::list(c, &scope, None, 50, false)?);
                    first_page.push(t.elapsed().as_secs_f64() * 1e6);
                    let t = Instant::now();
                    black_box(reading::list(c, &scope, deep, 50, false)?);
                    deep_page.push(t.elapsed().as_secs_f64() * 1e6);
                }
                Ok((first_page.split_off(WARMUP), deep_page.split_off(WARMUP)))
            })
            .await
            .unwrap();
        report(&format!("store_list_{name}_first_page_50"), out.0, 50);
        report(&format!("store_list_{name}_next_page_50"), out.1, 50);
    }
    let us = store
        .read(|c| {
            let mut v = Vec::new();
            for i in 0..WARMUP + 200 {
                let t = Instant::now();
                black_box(reading::counters(c)?);
                if i >= WARMUP {
                    v.push(t.elapsed().as_secs_f64() * 1e6);
                }
            }
            Ok(v)
        })
        .await
        .unwrap();
    report("store_counters", us, 1);
}

fn public_fixture(n: usize) -> (Collection, Vec<PublicEntry>) {
    let c = Collection {
        id: 1,
        slug: "bench".into(),
        settings: Settings {
            title: "Bench reads".into(),
            description: Some("Things worth reading".into()),
            enabled: true,
            show_content: ShowContent::Full,
            hide_source_urls: false,
            noindex: false,
            publish_opml: true,
            publish_feeds: true,
            max_items: 50,
        },
        feed_ids: vec![1],
        folder_ids: vec![],
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    };
    let source = PublicFeed {
        title: "Example & Co".into(),
        url: "https://example.com/feed.xml".into(),
        site_url: Some("https://example.com/".into()),
    };
    let body =
        format!("<p>{} <a href=\"https://example.com/x\">link</a></p>", "Lorem ipsum dolor sit amet. ".repeat(40));
    let entries = (0..n)
        .map(|i| PublicEntry {
            identity: format!("{i:032x}"),
            url: Some(format!("https://example.com/post/{i}?a=1&b=2")),
            title: format!("Post {i} <with> & markup"),
            author: Some("Ann".into()),
            summary_text: Some("A plain summary of the post, long enough to be realistic in a list.".into()),
            content_html: Some(body.clone()),
            published_at: Some(1_700_000_000 - i as i64 * 3600),
            updated_at: None,
            sort_at: 1_700_000_000 - i as i64 * 3600,
            source: source.clone(),
        })
        .collect();
    (c, entries)
}

fn view<'a>(c: &'a Collection, all: &[PublicEntry], e: &'a [PublicEntry], lang: Lang) -> View<'a> {
    View {
        collection: c,
        base: "https://rss.example.org",
        entries: e,
        next: Some(public::cursor(&all[public::HTML_PAGE - 1])),
        lang,
        referrer_whitelist: &[],
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_public_render() {
    let (c, entries) = public_fixture(50);
    let page = &entries[..public::HTML_PAGE];
    let list = view(&c, &entries, page, Lang::En);
    assert!(public::html(&list).contains("Post 0"));
    bench("public_html_list_30", 300, 30, || {
        black_box(public::html(black_box(&list)));
    });
    let zh = view(&c, &entries, page, Lang::ZhCn);
    bench("public_html_list_30_zh", 300, 30, || {
        black_box(public::html(black_box(&zh)));
    });
    let all = view(&c, &entries, &entries, Lang::En);
    bench("public_entry_page", 1000, 1, || {
        black_box(public::entry_html(&all, &entries[1], Some(&entries[0]), Some(&entries[2])));
    });
    bench("public_json_feed_50", 300, 50, || {
        black_box(public::json(black_box(&all)));
    });
}
