//! Management API through the full router, against a local feed server.

use super::*;
use crate::safehttp::{Options, Policy, SafeHttp};
use crate::secret::Keyring;
use crate::store::feeds::ProxyMode;
use crate::testutil::{header as head_header, http_server, path, resp};
use axum::body::Body;
use axum::http::{HeaderMap, Method};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tower::ServiceExt as _;

const ORIGIN: &str = "http://localhost:8080";
const SETUP_TOKEN: &str = "api-test-token";

type Routes = Arc<Mutex<HashMap<String, Vec<u8>>>>;

fn rss(title: &str, items: &[&str]) -> Vec<u8> {
    let items: String = items
        .iter()
        .map(|i| {
            format!(
                "<item><title>{i}</title><guid>{i}</guid><description>&lt;p&gt;{i} body&lt;/p&gt;</description></item>"
            )
        })
        .collect();
    let body = format!(
        r#"<rss version="2.0"><channel><title>{title}</title><link>https://site.test/</link>{items}</channel></rss>"#
    );
    resp("200 OK", "Content-Type: application/rss+xml\r\n", body.as_bytes())
}

/// An RSS document whose items carry a publication date (Unix seconds).
fn dated_rss(title: &str, items: &[(&str, i64)]) -> Vec<u8> {
    let items: String = items
        .iter()
        .map(|(i, at)| {
            let date = httpdate::fmt_http_date(std::time::UNIX_EPOCH + Duration::from_secs(*at as u64));
            format!(
                "<item><title>{i}</title><guid>{i}</guid><pubDate>{date}</pubDate><description>&lt;p&gt;{i} body&lt;/p&gt;</description></item>"
            )
        })
        .collect();
    let body = format!(r#"<rss version="2.0"><channel><title>{title}</title>{items}</channel></rss>"#);
    resp("200 OK", "Content-Type: application/rss+xml\r\n", body.as_bytes())
}

fn html(body: &str) -> Vec<u8> {
    resp("200 OK", "Content-Type: text/html\r\n", body.as_bytes())
}

struct Api {
    _dir: tempfile::TempDir,
    state: AppState,
    router: Router,
    routes: Routes,
    /// Every request head the mock server received.
    heads: Arc<Mutex<Vec<String>>>,
    base: String,
    port: u16,
    cookie: String,
    csrf: String,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    raw: Vec<u8>,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or_default()
    }
}

impl Api {
    async fn new() -> Self {
        let routes: Routes = Arc::default();
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let (r, h) = (routes.clone(), heads.clone());
        let addr = http_server(move |head| {
            h.lock().unwrap().push(head.to_owned());
            let routes = r.lock().unwrap();
            match routes.get(path(head)) {
                // An empty response: never answer (see `Api::hang`).
                Some(out) if out.is_empty() => None,
                Some(out) => Some(out.clone()),
                None => Some(resp("404 Not Found", "", b"")),
            }
        })
        .await;
        let policy = Policy { allow_ports: vec![addr.port()] };
        let opts = Options {
            connect_timeout: Duration::from_secs(2),
            timeout: Duration::from_secs(3),
            max_body: 256 * 1024,
            ..Default::default()
        };
        let hosts = [("feeds.test", "127.0.0.1"), ("api.github.test", "127.0.0.1"), ("github.test", "127.0.0.1")];
        let http = SafeHttp::for_tests(policy, opts, &hosts);
        let dir = tempfile::tempdir().unwrap();
        let github = crate::github::Endpoints {
            api: format!("http://api.github.test:{}/", addr.port()).parse().unwrap(),
            web: format!("http://github.test:{}/", addr.port()).parse().unwrap(),
        };
        let state = AppState::for_tests_github(dir.path(), &[], http, Some(SETUP_TOKEN.into()), github).await;
        let mut api = Self {
            _dir: dir,
            router: router(state.clone()),
            state,
            routes,
            heads,
            base: format!("http://feeds.test:{}", addr.port()),
            port: addr.port(),
            cookie: String::new(),
            csrf: String::new(),
        };
        let r = api
            .send(
                Method::POST,
                "/auth/setup",
                Some(json!({"setup_token": SETUP_TOKEN, "username": "ann", "password": "correct horse battery"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        let set = r.headers[header::SET_COOKIE].to_str().unwrap();
        api.cookie = set.split(';').next().unwrap().to_owned();
        api.csrf = r.body["csrf_token"].as_str().unwrap().to_owned();
        api
    }

    fn serve(&self, path: &str, response: Vec<u8>) {
        self.routes.lock().unwrap().insert(path.to_owned(), response);
    }

    /// Requests for `path` get no answer (until the client's timeout).
    fn hang(&self, path: &str) {
        self.serve(path, Vec::new());
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn raw(&self, method: Method, path: &str, body: Body, content_type: Option<&str>) -> Reply {
        let mut req = Request::builder().method(method.clone()).uri(format!("/api/v1{path}"));
        if !matches!(method, Method::GET | Method::HEAD) {
            req = req.header(header::ORIGIN, ORIGIN).header("x-csrf-token", &self.csrf);
        }
        if !self.cookie.is_empty() {
            req = req.header(header::COOKIE, &self.cookie);
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        let res = self.router.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let raw = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec();
        let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        Reply { status, headers, body, raw }
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        match body {
            Some(v) => self.raw(method, path, Body::from(v.to_string()), Some("application/json")).await,
            None => self.raw(method, path, Body::empty(), None).await,
        }
    }

    async fn get(&self, path: &str) -> Reply {
        self.send(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Reply {
        self.send(Method::POST, path, Some(body)).await
    }

    async fn patch(&self, path: &str, body: Value) -> Reply {
        self.send(Method::PATCH, path, Some(body)).await
    }

    async fn put(&self, path: &str, body: Value) -> Reply {
        self.send(Method::PUT, path, Some(body)).await
    }

    async fn delete(&self, path: &str) -> Reply {
        self.send(Method::DELETE, path, None).await
    }

    /// Subscribe to a served feed; returns its id.
    async fn subscribe(&self, path: &str, items: &[&str]) -> i64 {
        self.serve(path, rss(&format!("Feed {path}"), items));
        let r = self.post("/feeds", json!({"url": self.url(path)})).await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        r.body["id"].as_i64().unwrap()
    }

    /// The single integer a query returns.
    async fn sql_count(&self, sql: &'static str) -> i64 {
        self.state.inner.store.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?)).await.unwrap()
    }

    async fn sql(&self, sql: &'static str) {
        self.state.inner.store.write(move |tx| Ok(tx.execute_batch(sql)?)).await.unwrap();
    }
}

#[tokio::test]
async fn everything_requires_a_session() {
    let mut anon = Api::new().await;
    anon.cookie.clear();
    for path in ["/feeds", "/folders", "/entries", "/counters", "/proxies", "/settings", "/opml/export", "/collections"]
    {
        assert_eq!(anon.get(path).await.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(anon.post("/feeds", json!({"url": "x"})).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn folders_and_feeds() {
    let api = Api::new().await;
    let r = api.post("/folders", json!({"name": " Tech "})).await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.body["name"], "Tech");
    let folder = r.body["id"].as_i64().unwrap();
    assert_eq!(api.post("/folders", json!({"name": "tech"})).await.code(), "duplicate");
    assert_eq!(api.post("/folders", json!({"name": "  "})).await.code(), "invalid_name");

    api.serve("/feed", rss("Example", &["a", "b"]));
    let r = api.post("/feeds", json!({"url": api.url("/feed#frag"), "folder_id": folder})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["title"], "Example");
    assert_eq!(r.body["url"], api.url("/feed"));
    assert_eq!(r.body["folder_id"], folder);
    assert_eq!(r.body["proxy_mode"], "inherit");
    let id = r.body["id"].as_i64().unwrap();
    assert!(r.body["last_success_at"].is_i64());

    let r = api.post("/feeds", json!({"url": api.url("/feed")})).await;
    assert_eq!((r.status, r.code()), (StatusCode::CONFLICT, "duplicate"));
    for bad in ["ftp://feeds.test/x", "http://u:p@feeds.test/x", "http://10.1.2.3/feed", ""] {
        assert_eq!(api.post("/feeds", json!({"url": bad})).await.code(), "invalid_url", "{bad}");
    }
    let r = api.post("/feeds", json!({"url": api.url("/feed2"), "folder_id": 999})).await;
    assert_eq!(r.code(), "invalid_folder");
    let r = api.post("/feeds", json!({"url": api.url("/feed2"), "proxy_mode": "proxy"})).await;
    assert_eq!(r.code(), "invalid_proxy");

    // A page that is not a feed is not kept.
    api.serve("/page", html("<html>hi</html>"));
    let r = api.post("/feeds", json!({"url": api.url("/page")})).await;
    assert_eq!(r.code(), "fetch_failed");
    assert_eq!(api.get("/feeds").await.body.as_array().unwrap().len(), 1);

    let r = api.patch(&format!("/feeds/{id}"), json!({"title": "Mine", "interval": 600, "enabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((r.body["title"].as_str(), r.body["source_title"].as_str()), (Some("Mine"), Some("Example")));
    assert_eq!((r.body["interval_override"].as_i64(), r.body["enabled"].as_bool()), (Some(600), Some(false)));
    let r = api.patch(&format!("/feeds/{id}"), json!({"title": null, "interval": null, "enabled": true})).await;
    assert_eq!((r.body["title"].as_str(), r.body["interval_override"].as_i64()), (Some("Example"), None));
    assert_eq!(api.patch(&format!("/feeds/{id}"), json!({"interval": 5})).await.code(), "out_of_range");
    assert_eq!(api.patch(&format!("/feeds/{id}"), json!({"proxy_id": 1})).await.code(), "invalid_proxy");
    assert_eq!(api.patch(&format!("/feeds/{id}"), json!({"bogus": 1})).await.code(), "bad_request");
    assert_eq!(api.patch("/feeds/999", json!({"title": "x"})).await.status, StatusCode::NOT_FOUND);

    // Deleting the folder unfiles the feed.
    assert_eq!(api.delete(&format!("/folders/{folder}")).await.status, StatusCode::NO_CONTENT);
    assert!(api.get(&format!("/feeds/{id}")).await.body["folder_id"].is_null());
    assert_eq!(api.delete(&format!("/feeds/{id}")).await.status, StatusCode::NO_CONTENT);
    assert_eq!(api.get(&format!("/feeds/{id}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(api.delete(&format!("/feeds/{id}")).await.status, StatusCode::NOT_FOUND);
}

/// Moving a folder used to be two requests, one position each; a failure between them left the list half moved.
#[tokio::test]
async fn folders_are_reordered_all_at_once() {
    let api = Api::new().await;
    let mut ids = Vec::new();
    for name in ["A", "B", "C"] {
        ids.push(api.post("/folders", json!({"name": name})).await.body["id"].as_i64().unwrap());
    }
    let names = |r: &Reply| -> Vec<String> {
        r.body.as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_owned()).collect()
    };

    let r = api.put("/folders/order", json!({"ids": [ids[2], ids[0], ids[1]]})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(names(&r), ["C", "A", "B"]);
    let listed = api.get("/folders").await;
    assert_eq!(names(&listed), ["C", "A", "B"]);
    let positions: Vec<i64> = listed.body.as_array().unwrap().iter().map(|f| f["position"].as_i64().unwrap()).collect();
    assert_eq!(positions, [0, 1, 2]);

    // One left out, one unknown, one twice, none at all: refused, and the order stays.
    for bad in [json!([ids[0], ids[1]]), json!([ids[0], ids[1], 999]), json!([ids[0], ids[0], ids[1]]), json!([])] {
        let r = api.put("/folders/order", json!({"ids": bad.clone()})).await;
        assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "invalid_order"), "{bad}");
    }
    assert_eq!(names(&api.get("/folders").await), ["C", "A", "B"]);

    // "order" is not taken for a folder id: one folder is still renamed and deleted by its own address.
    assert_eq!(api.patch(&format!("/folders/{}", ids[0]), json!({"name": "A2"})).await.body["name"], "A2");
    assert_eq!(api.delete(&format!("/folders/{}", ids[1])).await.status, StatusCode::NO_CONTENT);
    assert_eq!(names(&api.get("/folders").await), ["C", "A2"]);
}

#[tokio::test]
async fn feed_address_can_change() {
    let api = Api::new().await;
    let id = api.subscribe("/old.xml", &["one"]).await;
    let other = api.subscribe("/other.xml", &["x"]).await;
    api.serve("/new.xml", rss("Moved", &["one", "two"]));

    let r = api.patch(&format!("/feeds/{id}"), json!({"url": api.url("/other.xml")})).await;
    assert_eq!((r.status, r.code()), (StatusCode::CONFLICT, "duplicate"));
    assert_eq!(api.patch(&format!("/feeds/{id}"), json!({"url": "ftp://feeds.test/x"})).await.code(), "invalid_url");
    // Saving the form without touching the address is not a change.
    let r = api.patch(&format!("/feeds/{id}"), json!({"url": api.url("/old.xml"), "title": "Mine"})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    api.sql("UPDATE feeds SET etag = 'x', last_modified = 'then', last_fetched_at = 0, next_fetch_at = 9999999999")
        .await;
    let r = api.patch(&format!("/feeds/{id}"), json!({"url": api.url("/new.xml")})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["url"], api.url("/new.xml"));
    assert!(r.body["next_fetch_at"].as_i64().unwrap() < 9_999_999_999, "a new address is fetched right away");
    // The untouched feed keeps its schedule, and the entries of the moved one stay.
    assert_eq!(api.get(&format!("/feeds/{other}")).await.body["next_fetch_at"], 9_999_999_999_i64);
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!((r.body["outcome"].as_str(), r.body["inserted"].as_i64()), (Some("updated"), Some(1)), "{:?}", r.body);
    let list = api.get(&format!("/entries?view=all&feed_id={id}")).await;
    assert_eq!(list.body["items"].as_array().unwrap().len(), 2);

    // A GitHub subscription's address follows its repository.
    api.sql_owned(format!("UPDATE feeds SET kind = 'github' WHERE id = {other}")).await;
    let r = api.patch(&format!("/feeds/{other}"), json!({"url": api.url("/elsewhere.xml")})).await;
    assert_eq!(r.code(), "url_fixed");
}

#[tokio::test]
async fn bulk_changes_are_all_or_nothing() {
    let api = Api::new().await;
    let folder = api.post("/folders", json!({"name": "Tech"})).await.body["id"].as_i64().unwrap();
    let a = api.subscribe("/a.xml", &["a1"]).await;
    let b = api.subscribe("/b.xml", &["b1"]).await;
    let c = api.subscribe("/c.xml", &["c1"]).await;

    let r = api.patch("/feeds/bulk", json!({"ids": [a, b], "folder_id": folder, "enabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let got = r.body.as_array().unwrap();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|f| f["folder_id"] == folder && f["enabled"] == false));
    assert!(api.get(&format!("/feeds/{c}")).await.body["folder_id"].is_null());

    // One unknown id: nothing changes.
    let r = api.patch("/feeds/bulk", json!({"ids": [a, 999], "folder_id": null})).await;
    assert_eq!(r.code(), "invalid_feed");
    assert_eq!(api.get(&format!("/feeds/{a}")).await.body["folder_id"], folder);
    assert_eq!(api.patch("/feeds/bulk", json!({"ids": [], "enabled": true})).await.code(), "invalid_ids");
    assert_eq!(api.patch("/feeds/bulk", json!({"ids": [a], "folder_id": 999})).await.code(), "invalid_folder");
    assert_eq!(api.patch("/feeds/bulk", json!({"ids": [a], "proxy_mode": "proxy"})).await.code(), "invalid_proxy");

    // Only enabled feeds are rescheduled.
    api.sql("UPDATE feeds SET next_fetch_at = 9999999999").await;
    let r = api.post("/feeds/bulk/refresh", json!({"ids": [a, b, c]})).await;
    assert_eq!((r.status, r.body["scheduled"].as_i64()), (StatusCode::ACCEPTED, Some(1)), "{:?}", r.body);

    let r = api.post("/feeds/bulk/delete", json!({"ids": [a, b, 999]})).await;
    assert_eq!((r.status, r.body["deleted"].as_i64()), (StatusCode::OK, Some(2)), "{:?}", r.body);
    let left = api.get("/feeds").await;
    assert_eq!(left.body.as_array().unwrap().iter().map(|f| f["id"].as_i64().unwrap()).collect::<Vec<_>>(), [c]);
}

#[tokio::test]
async fn site_icons_are_fetched_stored_and_served() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-not-a-real-image";
    let api = Api::new().await;
    // The feed's own <link> points away from the test server, so the icon comes from the feed's origin.
    let id = api.subscribe("/blog/feed.xml", &["a"]).await;
    assert!(api.get(&format!("/feeds/{id}")).await.body["icon"].is_null());
    assert_eq!(api.get(&format!("/feeds/{id}/icon")).await.status, StatusCode::NOT_FOUND);
    api.sql("UPDATE feeds SET site_url = NULL").await;
    let fetcher = api.state.inner.fetcher.clone();

    // Nothing usable: an SVG and an HTML error page are not icons. The miss is remembered.
    api.serve("/", html(r#"<link rel="icon" href="/icon.png"><link rel="icon" href="/logo.svg">"#));
    api.serve("/icon.png", html("<html>not found</html>"));
    api.serve(
        "/favicon.ico",
        resp("200 OK", "Content-Type: image/svg+xml\r\n", b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
    );
    assert!(!fetcher.refresh_icon(id).await.unwrap());
    api.serve("/icon.png", resp("200 OK", "Content-Type: image/png\r\n", PNG));
    assert!(!fetcher.refresh_icon(id).await.unwrap(), "asked moments ago");

    api.sql("UPDATE feed_icons SET checked_at = 0").await;
    assert!(fetcher.refresh_icon(id).await.unwrap());
    let feed = api.get(&format!("/feeds/{id}")).await;
    assert!(feed.body["icon"].is_i64(), "{:?}", feed.body);
    let icon = api.get(&format!("/feeds/{id}/icon")).await;
    assert_eq!(icon.status, StatusCode::OK);
    assert_eq!(icon.headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(icon.headers[header::CACHE_CONTROL], "private, max-age=31536000, immutable");
    assert_eq!(icon.headers["x-content-type-options"], "nosniff");
    assert_eq!(icon.raw, PNG);
    // Other API responses are still never cached.
    assert_eq!(feed.headers[header::CACHE_CONTROL], "no-store");

    // A later miss keeps the icon; switching the setting off stops the lookups; a new address forgets it.
    api.serve("/icon.png", html("gone"));
    api.sql("UPDATE feed_icons SET checked_at = 0").await;
    assert!(!fetcher.refresh_icon(id).await.unwrap());
    assert_eq!(api.get(&format!("/feeds/{id}/icon")).await.raw, PNG);
    let r = api.patch("/settings", json!({"fetch_favicons": false})).await;
    assert_eq!(r.body["fetch_favicons"], false, "{:?}", r.body);
    api.sql("UPDATE feed_icons SET checked_at = 0").await;
    assert!(!fetcher.refresh_icon(id).await.unwrap());
    assert_eq!(api.sql_count("SELECT checked_at FROM feed_icons").await, 0);
    api.serve("/moved.xml", rss("Moved", &["a"]));
    api.patch(&format!("/feeds/{id}"), json!({"url": api.url("/moved.xml")})).await;
    assert_eq!(api.get(&format!("/feeds/{id}/icon")).await.status, StatusCode::NOT_FOUND);
}

fn article(text: &str) -> Vec<u8> {
    let para = format!("<p>{}</p>", format!("{text} and a good deal more of the same sentence. ").repeat(6));
    html(&format!(
        "<html><head><title>T</title></head><body><nav><a href=/>Home</a></nav>\
         <article><h1>T</h1>{para}{para}<p><a href=\"/next\" onclick=\"x()\">next</a></p></article>\
         <script>track()</script></body></html>"
    ))
}

#[tokio::test]
async fn full_text_on_request_and_for_feeds_that_ask() {
    let api = Api::new().await;
    let link = |i: &str| {
        format!(
            "<item><title>{i}</title><guid>{i}</guid><link>{}</link><description>short {i}</description></item>",
            api.url(&format!("/posts/{i}"))
        )
    };
    let feed = |items: &[&str]| {
        let items: String = items.iter().map(|i| link(i)).collect();
        resp(
            "200 OK",
            "Content-Type: application/rss+xml\r\n",
            format!(r#"<rss version="2.0"><channel><title>Short</title>{items}</channel></rss>"#).as_bytes(),
        )
    };
    api.serve("/short.xml", feed(&["one", "two"]));
    let id = api.post("/feeds", json!({"url": api.url("/short.xml")})).await.body["id"].as_i64().unwrap();
    let list = api.get(&format!("/entries?view=all&feed_id={id}")).await;
    let entry = |title: &str| {
        list.body["items"].as_array().unwrap().iter().find(|e| e["title"] == title).unwrap()["id"].as_i64().unwrap()
    };
    let (one, two) = (entry("one"), entry("two"));
    assert!(api.get(&format!("/entries/{one}")).await.body["full_html"].is_null());

    // On request: the article's page, reduced and sanitised; the feed's own content stays.
    api.serve("/posts/one", article("The whole first article"));
    let r = api.post(&format!("/entries/{one}/fulltext"), json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let full = r.body["full_html"].as_str().unwrap();
    assert!(full.contains("The whole first article") && full.contains(&api.url("/next")), "{full}");
    assert!(!full.contains("onclick") && !full.contains("track()") && !full.contains("Home"), "{full}");
    assert!(r.body["content_html"].as_str().unwrap().contains("short one"));
    assert!(api.get(&format!("/entries/{one}")).await.body["full_html"].is_string());

    // A page that is missing, or holds no article, says why and stores nothing.
    let r = api.post(&format!("/entries/{two}/fulltext"), json!({})).await;
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "no_fulltext"), "{:?}", r.body);
    assert!(r.body["error"]["message"].as_str().unwrap().contains("404"), "{:?}", r.body);
    api.serve("/posts/two", html("<html><body><p>Please enable cookies.</p></body></html>"));
    assert_eq!(api.post(&format!("/entries/{two}/fulltext"), json!({})).await.code(), "no_fulltext");
    assert!(api.get(&format!("/entries/{two}")).await.body["full_html"].is_null());
    assert_eq!(api.post("/entries/999999/fulltext", json!({})).await.status, StatusCode::NOT_FOUND);
    // A later failure keeps what was found before.
    api.serve("/posts/one", html("gone"));
    assert_eq!(api.post(&format!("/entries/{one}/fulltext"), json!({})).await.code(), "no_fulltext");
    assert!(api.get(&format!("/entries/{one}")).await.body["full_html"].is_string());

    // A feed that asks for it: every entry not tried yet gets one attempt after a fetch.
    let r = api.patch(&format!("/feeds/{id}"), json!({"fulltext": true})).await;
    assert_eq!(r.body["fulltext"], true, "{:?}", r.body);
    api.serve("/short.xml", feed(&["one", "two", "three"]));
    api.serve("/posts/three", article("The whole third article"));
    api.sql("UPDATE feeds SET last_fetched_at = 0").await;
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!(r.body["inserted"], 1, "{:?}", r.body);
    api.state.inner.fetcher.fulltext_backlog(id).await.unwrap();
    let list = api.get(&format!("/entries?view=all&feed_id={id}")).await;
    let three =
        list.body["items"].as_array().unwrap().iter().find(|e| e["title"] == "three").unwrap()["id"].as_i64().unwrap();
    let full = api.get(&format!("/entries/{three}")).await;
    assert!(full.body["full_html"].as_str().unwrap().contains("The whole third article"));
    assert_eq!(api.sql_count("SELECT count(*) FROM entries WHERE full_at IS NULL").await, 0);
}

#[tokio::test]
async fn entries_paging_flags_and_counters() {
    let api = Api::new().await;
    let day = 86_400;
    let now = crate::store::now();
    let dated = [("one", now - 3 * day), ("two", now - 2 * day), ("three", now - day)];
    api.serve("/f", dated_rss("Feed /f", &dated));
    let r = api.post("/feeds", json!({"url": api.url("/f")})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let feed = r.body["id"].as_i64().unwrap();
    let other = api.subscribe("/g", &["x"]).await;

    let r = api.get(&format!("/entries?feed_id={feed}&limit=2")).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let first: Vec<i64> = r.body["items"].as_array().unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert_eq!(first.len(), 2);
    let newest = r.body["newest_cursor"].as_str().unwrap().to_owned();
    let next = r.body["next_cursor"].as_str().unwrap().to_owned();
    let r = api.get(&format!("/entries?feed_id={feed}&limit=2&cursor={next}")).await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1);
    assert!(r.body["next_cursor"].is_null());
    assert!(!first.contains(&r.body["items"][0]["id"].as_i64().unwrap()));
    assert_eq!(api.get("/entries?cursor=!!").await.code(), "invalid_cursor");
    assert_eq!(api.get("/entries?view=bogus").await.code(), "bad_request");

    let entry = first[0];
    let r = api.get(&format!("/entries/{entry}")).await;
    assert!(r.body["content_html"].as_str().unwrap().contains("<p>"));
    assert_eq!(r.body["feed_title"], "Feed /f");

    let c = api.get("/counters").await.body;
    assert_eq!((c["unread"].as_i64(), c["starred"].as_i64()), (Some(4), Some(0)));
    let r = api.patch(&format!("/entries/{entry}"), json!({"read": true, "starred": true})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(api.patch("/entries/999999", json!({"read": true})).await.status, StatusCode::NOT_FOUND);
    let c = api.get("/counters").await.body;
    assert_eq!((c["unread"].as_i64(), c["starred"].as_i64()), (Some(3), Some(1)));
    let starred = api.get("/entries?view=starred").await.body;
    assert_eq!(starred["items"].as_array().unwrap().len(), 1);

    // An entry arriving after the list was loaded stays unread, even one published before everything listed
    // (it sorts below them: a list position would cover it).
    let four = [("four", now - 10 * day)];
    api.serve("/f", dated_rss("Feed /f", &[dated[0], dated[1], dated[2], four[0]]));
    api.sql("UPDATE feeds SET last_fetched_at = 0, etag = NULL, last_modified = NULL").await;
    assert_eq!(api.post(&format!("/feeds/{feed}/refresh"), json!({})).await.body["inserted"], 1);
    let all = api.get(&format!("/entries?view=all&feed_id={feed}")).await.body;
    let titles: Vec<&str> = all["items"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["three", "two", "one", "four"], "the newcomer sorts last");
    let r =
        api.post("/entries/mark-read", json!({"scope": {"view": "unread", "feed_id": feed}, "before": newest})).await;
    assert_eq!(r.body["marked"], 2, "{:?}", r.body);
    let c = api.get("/counters").await.body;
    let unread_of = |id: i64| c["feeds"].as_array().unwrap().iter().find(|f| f["id"] == id).unwrap()["unread"].clone();
    assert_eq!((unread_of(feed), unread_of(other)), (json!(1), json!(1)));
    let left = api.get(&format!("/entries?view=unread&feed_id={feed}")).await.body;
    assert_eq!(left["items"][0]["title"], "four", "{left:?}");

    let ids: Vec<i64> = api.get("/entries?view=unread").await.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(api.post("/entries/mark-read", json!({"ids": ids})).await.body["marked"], 2);
    assert_eq!(api.get("/counters").await.body["unread"], 0);
    assert_eq!(api.post("/entries/mark-read", json!({})).await.code(), "bad_request");
    // A misspelled scope field is refused, not read as "every feed".
    let r = api.post("/entries/mark-read", json!({"scope": {"view": "unread", "feedId": feed}})).await;
    assert_eq!((r.status, r.code()), (StatusCode::BAD_REQUEST, "bad_request"), "{:?}", r.body);
}

/// Oldest first: every entry once across pages, and "mark all read" still stops at what was loaded.
#[tokio::test]
async fn entries_oldest_first() {
    let api = Api::new().await;
    let (day, now) = (86_400, crate::store::now());
    let items: Vec<(String, i64)> = (0..5).map(|i| (format!("e{i}"), now - (10 - i) * day)).collect();
    let refs: Vec<(&str, i64)> = items.iter().map(|(t, at)| (t.as_str(), *at)).collect();
    api.serve("/f", dated_rss("F", &refs));
    let feed = api.post("/feeds", json!({"url": api.url("/f")})).await.body["id"].as_i64().unwrap();

    let mut seen = Vec::new();
    let mut cursor = String::new();
    let mut newest = None;
    for _ in 0..5 {
        let r = api.get(&format!("/entries?feed_id={feed}&order=asc&limit=2&cursor={cursor}")).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        seen.extend(r.body["items"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap().to_owned()));
        newest = newest.or(r.body["newest_cursor"].as_str().map(str::to_owned));
        match r.body["next_cursor"].as_str() {
            Some(next) => cursor = next.to_owned(),
            None => break,
        }
    }
    assert_eq!(seen, ["e0", "e1", "e2", "e3", "e4"]);

    // An entry that arrives later, wherever it sorts, is not covered by the first page's mark.
    let mut more = refs.clone();
    more.push(("late", now - 20 * day));
    api.serve("/f", dated_rss("F", &more));
    api.sql("UPDATE feeds SET last_fetched_at = 0, etag = NULL, last_modified = NULL").await;
    assert_eq!(api.post(&format!("/feeds/{feed}/refresh"), json!({})).await.body["inserted"], 1);
    let body = json!({"scope": {"view": "unread", "feed_id": feed}, "before": newest.unwrap()});
    assert_eq!(api.post("/entries/mark-read", body).await.body["marked"], 5);
    let left = api.get(&format!("/entries?view=unread&feed_id={feed}&order=asc")).await.body;
    let left: Vec<&str> = left["items"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap()).collect();
    assert_eq!(left, ["late"]);
}

#[tokio::test]
async fn refresh_is_rate_limited() {
    let api = Api::new().await;
    let id = api.subscribe("/f", &["a"]).await;
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!((r.status, r.code()), (StatusCode::TOO_MANY_REQUESTS, "too_soon"));
    assert!(r.headers.contains_key(header::RETRY_AFTER));

    api.sql("UPDATE feeds SET last_fetched_at = 0").await;
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    // Same body as the subscribe fetch: handled like a 304.
    assert_eq!(r.body["outcome"], "not_modified");
    assert_eq!(r.body["inserted"], 0);
    assert_eq!(api.post("/feeds/999/refresh", json!({})).await.status, StatusCode::NOT_FOUND);

    let r = api.post("/feeds/refresh", json!({})).await;
    assert_eq!((r.status, r.body["scheduled"].as_i64()), (StatusCode::ACCEPTED, Some(1)));
    assert_eq!(api.post("/feeds/refresh", json!({})).await.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn discovery() {
    let api = Api::new().await;
    api.serve(
        "/blog",
        html(r#"<head><link rel="alternate" type="application/atom+xml" title="Posts" href="/atom"></head>"#),
    );
    api.serve("/feed", rss("Direct", &[]));
    api.serve("/plain", html("<p>nothing here</p>"));

    let r = api.post("/feeds/discover", json!({"url": api.url("/blog")})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["candidates"], json!([{"url": api.url("/atom"), "title": "Posts"}]));
    let r = api.post("/feeds/discover", json!({"url": api.url("/feed")})).await;
    assert_eq!(r.body["candidates"], json!([{"url": api.url("/feed"), "title": "Direct"}]));
    assert_eq!(api.post("/feeds/discover", json!({"url": api.url("/plain")})).await.code(), "no_feed_found");
    assert_eq!(api.post("/feeds/discover", json!({"url": api.url("/missing")})).await.code(), "fetch_failed");
    assert_eq!(api.post("/feeds/discover", json!({"url": "http://127.0.0.1:1/"})).await.code(), "invalid_url");
}

#[tokio::test]
async fn proxies_and_settings() {
    let api = Api::new().await;
    let body = json!({"name": "warp", "scheme": "socks5h", "host": "127.0.0.1", "port": 9, "username": "u", "password": "s3cret-pass"});
    let r = api.post("/proxies", body.clone()).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!((r.body["has_password"].as_bool(), r.body["is_default"].as_bool()), (Some(true), Some(false)));
    assert!(!String::from_utf8_lossy(&r.raw).contains("s3cret"));
    let id = r.body["id"].as_i64().unwrap();
    assert_eq!(api.post("/proxies", body).await.code(), "duplicate");
    let bad = json!({"name": "x", "scheme": "ftp", "host": "h", "port": 1});
    assert_eq!(api.post("/proxies", bad).await.code(), "invalid_proxy");
    assert_eq!(api.post("/proxies", json!({"name": "x"})).await.code(), "invalid_proxy");

    // Sealed at rest, bound to the row.
    let sealed: Vec<u8> = api
        .state
        .inner
        .store
        .read(move |c| Ok(c.query_row("SELECT password_enc FROM proxies WHERE id = ?1", [id], |r| r.get(0))?))
        .await
        .unwrap();
    assert!(!sealed.windows(6).any(|w| w == b"s3cret"));
    let keyring = api.state.inner.fetcher.keyring();
    assert_eq!(
        keyring.open_string(&Keyring::aad("proxies", "password_enc", id), &sealed).unwrap().as_str(),
        "s3cret-pass"
    );

    let r = api.patch(&format!("/proxies/{id}"), json!({"port": 1080, "password": null})).await;
    assert_eq!((r.body["port"].as_i64(), r.body["has_password"].as_bool()), (Some(1080), Some(false)));
    assert_eq!(r.body["username"], "u");

    // The connectivity test fails cleanly against a dead proxy.
    api.patch(&format!("/proxies/{id}"), json!({"port": 9})).await;
    let r = api.post(&format!("/proxies/{id}/test"), json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["ok"], false);
    assert!(r.body["error"].is_string());

    let s = api.get("/settings").await.body;
    assert_eq!((s["page_size"].as_i64(), s["default_proxy_id"].is_null()), (Some(50), true));
    let r = api.patch("/settings", json!({"default_proxy_id": id, "page_size": 20})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((r.body["default_proxy_id"].as_i64(), r.body["page_size"].as_i64()), (Some(id), Some(20)));
    assert_eq!(api.patch("/settings", json!({"default_proxy_id": 999})).await.code(), "invalid_proxy");
    assert_eq!(api.patch("/settings", json!({"page_size": 1000})).await.code(), "out_of_range");
    assert_eq!(api.get("/proxies").await.body[0]["is_default"], true);

    // In use as the default -> 409; once released it can go.
    assert_eq!(api.delete(&format!("/proxies/{id}")).await.code(), "in_use");
    api.patch("/settings", json!({"default_proxy_id": null})).await;
    assert_eq!(api.delete(&format!("/proxies/{id}")).await.status, StatusCode::NO_CONTENT);
    assert_eq!(api.delete(&format!("/proxies/{id}")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn widening_unread_retention_reparses_cached_feeds() {
    let api = Api::new().await;
    let day = 86_400;
    let now = crate::store::now();
    api.serve("/f", dated_rss("F", &[("old", now - 200 * day), ("new", now - day)]));
    let r = api.post("/feeds", json!({"url": api.url("/f")})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let feed = r.body["id"].as_i64().unwrap();
    assert_eq!(api.entry_titles(feed).await, vec!["new"]);

    assert_eq!(api.patch("/settings", json!({"retain_unread_days": 365})).await.status, StatusCode::OK);
    let cached: (Option<String>, Option<String>, Option<Vec<u8>>) = api
        .state
        .inner
        .store
        .read(move |c| {
            Ok(c.query_row("SELECT etag, last_modified, body_hash FROM feeds WHERE id = ?1", [feed], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
        })
        .await
        .unwrap();
    assert_eq!(cached, (None, None, None), "the cache must be cleared so the next fetch parses again");
    api.sql("UPDATE feeds SET last_fetched_at = 0").await;
    let r = api.post(&format!("/feeds/{feed}/refresh"), json!({})).await;
    assert_eq!(r.body["inserted"], 1, "{:?}", r.body);
    assert_eq!(api.entry_titles(feed).await, vec!["new", "old"]);
}

#[tokio::test]
async fn referrer_whitelist_rewrites_images_in_entry_responses() {
    let api = Api::new().await;
    let body = r#"<rss version="2.0"><channel><title>Pics</title><item><title>Pics</title><guid>pics</guid><description>&lt;p&gt;&lt;img src="https://img.example.com/a.png"&gt;&lt;img src="https://other.test/b.png"&gt;&lt;/p&gt;</description></item></channel></rss>"#;
    api.serve("/pics", resp("200 OK", "Content-Type: application/rss+xml\r\n", body.as_bytes()));
    let r = api.post("/feeds", json!({"url": api.url("/pics")})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let feed = r.body["id"].as_i64().unwrap();
    let id = api.get(&format!("/entries?view=all&feed_id={feed}")).await.body["items"][0]["id"].as_i64().unwrap();

    assert_eq!(api.get("/settings").await.body["referrer_whitelist"], json!(["i.111666.best"]));
    for bad in
        [json!([""]), json!(["http://example.com"]), json!(["a b"]), json!(["-bad.test"]), json!(["x".repeat(254)])]
    {
        let r = api.patch("/settings", json!({"referrer_whitelist": bad.clone()})).await;
        assert_eq!(r.code(), "invalid_referrer_whitelist", "{bad:?}");
    }
    let r = api.patch("/settings", json!({"referrer_whitelist": [" Example.COM. ", "example.com"]})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["referrer_whitelist"], json!(["example.com"]));

    let detail = api.get(&format!("/entries/{id}")).await.body;
    let html = detail["content_html"].as_str().unwrap();
    assert!(
        html.contains(r#"<img src="https://img.example.com/a.png" loading="lazy" referrerpolicy="origin">"#),
        "{html}"
    );
    assert!(
        html.contains(r#"<img src="https://other.test/b.png" loading="lazy" referrerpolicy="no-referrer">"#),
        "{html}"
    );
    // Stored HTML keeps the sanitizer's policy; only rendered responses follow the setting.
    let stored: String = api
        .state
        .inner
        .store
        .read(move |c| Ok(c.query_row("SELECT content_html FROM entries WHERE id = ?1", [id], |r| r.get(0))?))
        .await
        .unwrap();
    assert!(stored.contains(r#"referrerpolicy="no-referrer""#) && !stored.contains("origin"), "{stored}");

    assert_eq!(api.patch("/settings", json!({"referrer_whitelist": []})).await.status, StatusCode::OK);
    let detail = api.get(&format!("/entries/{id}")).await.body;
    let html = detail["content_html"].as_str().unwrap();
    assert!(!html.contains(r#"referrerpolicy="origin""#), "{html}");
}

#[tokio::test]
async fn feeds_pinned_to_a_proxy_fail_closed() {
    let api = Api::new().await;
    let r = api.post("/proxies", json!({"name": "dead", "scheme": "socks5h", "host": "127.0.0.1", "port": 9})).await;
    let proxy = r.body["id"].as_i64().unwrap();
    api.serve("/f", rss("F", &["a"]));
    // The first fetch goes through the (dead) proxy and fails; nothing is kept.
    let r = api.post("/feeds", json!({"url": api.url("/f"), "proxy_mode": "proxy", "proxy_id": proxy})).await;
    assert_eq!(r.code(), "fetch_failed", "{:?}", r.body);
    let id = api.subscribe("/f", &["a"]).await;
    let r = api.patch(&format!("/feeds/{id}"), json!({"proxy_mode": "proxy", "proxy_id": proxy})).await;
    assert_eq!(r.body["proxy_mode"], "proxy");
    assert_eq!(api.delete(&format!("/proxies/{proxy}")).await.code(), "in_use");
    api.sql("UPDATE feeds SET last_fetched_at = 0").await;
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!(r.body["outcome"], "failed", "{:?}", r.body);
}

#[tokio::test]
async fn opml_import_export() {
    let api = Api::new().await;
    let doc = format!(
        r#"<?xml version="1.0"?><opml version="2.0"><body>
            <outline text="News"><outline text="A" xmlUrl="{a}"/><outline text="B" xmlUrl="{b}"/></outline>
            <outline text="C" xmlUrl="{c}"/>
            <outline text="Bad" xmlUrl="ftp://nope.test/feed"/>
        </body></opml>"#,
        a = api.url("/a"),
        b = api.url("/b"),
        c = api.url("/c"),
    );
    let import = |doc: String| api.raw(Method::POST, "/opml/import", Body::from(doc), Some("text/x-opml"));
    let r = import(doc.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((r.body["imported"].as_i64(), r.body["existing"].as_i64()), (Some(3), Some(0)));
    assert_eq!(r.body["failed"][0]["url"], "ftp://nope.test/feed");
    assert_eq!(import(doc).await.body["existing"], 3);
    assert_eq!(import("<html/>".into()).await.code(), "invalid_opml");

    let folders = api.get("/folders").await.body;
    assert_eq!(folders.as_array().unwrap().len(), 1);
    let r = api.get("/opml/export").await;
    assert_eq!(r.headers[header::CONTENT_TYPE], "text/x-opml; charset=utf-8");
    let xml = String::from_utf8(r.raw).unwrap();
    let outlines = crate::opml::parse(xml.as_bytes()).unwrap();
    let mut got: Vec<(String, Option<String>)> = outlines.into_iter().map(|o| (o.url, o.folder)).collect();
    got.sort();
    let news = Some("News".to_owned());
    assert_eq!(got, vec![(api.url("/a"), news.clone()), (api.url("/b"), news), (api.url("/c"), None)]);
}

#[tokio::test]
async fn status_and_backup() {
    let api = Api::new().await;
    let r = api.get("/system/status").await;
    assert_eq!(r.body["fetching"], 0);
    let r = api.post("/system/backup", json!({})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let file = r.body["file"].as_str().unwrap();
    let path = api.state.inner.config.data_dir.join("backups").join(file);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

/// Regression: a feed in its failure back-off waited it out (up to six hours) after the proxy it failed over
/// was fixed, and nothing told the interface when queued fetches were done.
#[tokio::test]
async fn failing_feeds_are_retried_when_the_network_changes() {
    let api = Api::new().await;
    let failing = api.subscribe("/f", &["a"]).await;
    api.subscribe("/g", &["b"]).await;
    async fn queued(api: &Api) -> i64 {
        api.get("/system/status").await.body["queued"].as_i64().unwrap()
    }
    let back_off = format!(
        "UPDATE feeds SET error_count = 4, last_error = 'HTTP 403 Forbidden', next_fetch_at = unixepoch() + 9000
         WHERE id = {failing}"
    );
    api.sql_owned(back_off.clone()).await;
    assert_eq!(queued(&api).await, 0);

    let proxy = json!({"name": "warp", "scheme": "socks5h", "host": "127.0.0.1", "port": 9});
    let pid = api.post("/proxies", proxy).await.body["id"].as_i64().unwrap();
    assert_eq!(queued(&api).await, 0, "a new proxy nobody uses changes no route");

    // The same default as before is not a change.
    let r = api.patch("/settings", json!({"page_size": 20, "default_proxy_id": null})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(queued(&api).await, 0);

    // A new default route: the failing feed is due now, the healthy one keeps its schedule.
    let r = api.patch("/settings", json!({"default_proxy_id": pid})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(queued(&api).await, 1);

    // So does an edit of the proxy.
    api.sql_owned(back_off.clone()).await;
    assert_eq!(queued(&api).await, 0);
    let r = api.patch(&format!("/proxies/{pid}"), json!({"scheme": "socks5"})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(queued(&api).await, 1);

    // Paused feeds stay paused.
    api.sql_owned(back_off).await;
    api.sql("UPDATE feeds SET enabled = 0").await;
    api.patch(&format!("/proxies/{pid}"), json!({"scheme": "socks5h"})).await;
    assert_eq!(queued(&api).await, 0);
}

impl Api {
    /// `User-Agent` of the latest request the feed server got for `path`.
    fn ua_of(&self, path: &str) -> String {
        let heads = self.heads.lock().unwrap();
        let head = heads.iter().rev().find(|h| crate::testutil::path(h) == path);
        let head = head.unwrap_or_else(|| panic!("no request for {path}"));
        head_header(head, "user-agent").unwrap_or_default().to_owned()
    }

    /// Fetch a feed now, whatever the manual-refresh limit says.
    async fn refetch(&self, id: i64) {
        self.sql("UPDATE feeds SET last_fetched_at = 0").await;
        let r = self.post(&format!("/feeds/{id}/refresh"), json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    }
}

#[tokio::test]
async fn user_agent_built_in_global_and_per_feed() {
    let api = Api::new().await;
    let built_in = format!("NanoRSS/{} (+https://github.com/DejavuMoe/NanoRSS)", crate::VERSION);
    let nodeseek_ua = format!("Mozilla/5.0 (compatible; NanoRSS/{})", crate::VERSION);
    let item = format!(
        "<item><title>one</title><guid>one</guid><link>{}</link><description>short</description></item>",
        api.url("/posts/one")
    );
    let doc = format!(r#"<rss version="2.0"><channel><title>Blog</title>{item}</channel></rss>"#);
    api.serve("/f", resp("200 OK", "Content-Type: application/rss+xml\r\n", doc.as_bytes()));
    let id = api.post("/feeds", json!({"url": api.url("/f")})).await.body["id"].as_i64().unwrap();
    let feed = format!("/feeds/{id}");
    let due = "SELECT COUNT(*) FROM feeds WHERE next_fetch_at <= unixepoch()";

    // Nothing configured: the built-in one, on the feed and on discovery.
    assert_eq!(api.ua_of("/f"), built_in);
    assert!(api.get(&feed).await.body["user_agent"].is_null());
    let settings = api.get("/settings").await.body;
    assert!(settings["user_agent"].is_null());
    assert_eq!(settings["default_user_agent"], built_in);
    assert_eq!(settings["nodeseek_user_agent"], nodeseek_ua);
    // What is built in cannot be set.
    assert!(api.patch("/settings", json!({"default_user_agent": "x"})).await.status.is_client_error());

    // The global setting applies to feeds that name none, and to requests made for no feed.
    let r = api.patch("/settings", json!({"user_agent": "  Global/1.0 (+https://me.test)  "})).await;
    assert_eq!(r.body["user_agent"], "Global/1.0 (+https://me.test)", "{:?}", r.body);
    api.refetch(id).await;
    assert_eq!(api.ua_of("/f"), "Global/1.0 (+https://me.test)");
    api.serve("/g", rss("Other", &["x"]));
    assert_eq!(api.post("/feeds/discover", json!({"url": api.url("/g")})).await.status, StatusCode::OK);
    assert_eq!(api.ua_of("/g"), "Global/1.0 (+https://me.test)");

    // A feed's own value wins, and setting it retries the feed at once.
    assert_eq!(api.sql_count(due).await, 0);
    let r = api.patch(&feed, json!({"user_agent": "Own/2.0"})).await;
    assert_eq!(r.body["user_agent"], "Own/2.0", "{:?}", r.body);
    assert_eq!(api.sql_count(due).await, 1);
    api.refetch(id).await;
    assert_eq!(api.ua_of("/f"), "Own/2.0");
    // Saving the same value again is no reason to fetch.
    api.patch(&feed, json!({"user_agent": "Own/2.0"})).await;
    assert_eq!(api.sql_count(due).await, 0);

    // The site icon and the full text are asked for under the feed's name too.
    api.sql("UPDATE feeds SET site_url = NULL; UPDATE feed_icons SET checked_at = 0").await;
    api.serve("/", html("<p>home</p>"));
    api.state.inner.fetcher.refresh_icon(id).await.unwrap();
    assert_eq!(api.ua_of("/"), "Own/2.0");
    assert_eq!(api.ua_of("/favicon.ico"), "Own/2.0");
    api.serve("/posts/one", article("The full story"));
    let entry = api.get(&format!("/entries?view=all&feed_id={id}")).await.body["items"][0]["id"].as_i64().unwrap();
    let r = api.post(&format!("/entries/{entry}/fulltext"), json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(api.ua_of("/posts/one"), "Own/2.0");

    // Bulk changes cannot set it.
    let r = api.patch("/feeds/bulk", json!({"ids": [id], "user_agent": "Bulk/1.0"})).await;
    assert!(r.status.is_client_error(), "{:?}", r.body);
    assert_eq!(api.get(&feed).await.body["user_agent"], "Own/2.0");

    // Values that could break out of the header, or that are not plain ASCII, are refused everywhere.
    for bad in ["a\r\nX-Injected: 1", "tab\there", "caf\u{e9}/1.0", &"x".repeat(513)] {
        assert_eq!(api.patch("/settings", json!({"user_agent": bad})).await.code(), "invalid_user_agent", "{bad:?}");
        assert_eq!(api.patch(&feed, json!({"user_agent": bad})).await.code(), "invalid_user_agent", "{bad:?}");
        let r = api.post(&format!("{feed}/test"), json!({"user_agent": bad})).await;
        assert_eq!(r.code(), "invalid_user_agent", "{bad:?}");
    }
    assert_eq!(api.get(&feed).await.body["user_agent"], "Own/2.0");

    // Empty (or null) on the feed follows the global setting again; null there brings the built-in one back.
    assert!(api.patch(&feed, json!({"user_agent": " "})).await.body["user_agent"].is_null());
    api.refetch(id).await;
    assert_eq!(api.ua_of("/f"), "Global/1.0 (+https://me.test)");
    // A new global name retries feeds that are failing.
    api.sql("UPDATE feeds SET error_count = 2, next_fetch_at = unixepoch() + 9000").await;
    assert!(api.patch("/settings", json!({"user_agent": null})).await.body["user_agent"].is_null());
    assert_eq!(api.sql_count(due).await, 1);
    api.refetch(id).await;
    assert_eq!(api.ua_of("/f"), built_in);
}

#[tokio::test]
async fn a_feed_can_be_tested_before_saving() {
    let api = Api::new().await;
    let id = api.subscribe("/f", &["a"]).await;
    let test = format!("/feeds/{id}/test");
    let before = api.get(&format!("/feeds/{id}")).await.body;

    // As stored.
    let r = api.post(&test, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((&r.body["ok"], &r.body["status"], &r.body["error"]), (&json!(true), &json!(200), &Value::Null));
    assert!(r.body["user_agent"].as_str().unwrap().starts_with("NanoRSS/"), "{:?}", r.body);
    assert!(r.body["elapsed_ms"].is_u64());

    // Another name: sent, reported, not saved.
    let r = api.post(&test, json!({"user_agent": "Try/1.0"})).await;
    assert_eq!((&r.body["ok"], &r.body["user_agent"]), (&json!(true), &json!("Try/1.0")), "{:?}", r.body);
    assert_eq!(api.ua_of("/f"), "Try/1.0");

    // Refused by the site.
    api.serve("/f", resp("403 Forbidden", "", b"go away"));
    let r = api.post(&test, json!({})).await;
    assert_eq!((&r.body["ok"], &r.body["status"], &r.body["error"]), (&json!(false), &json!(403), &Value::Null));

    // Answered, but not with a feed.
    api.serve("/f", html("<p>Checking your browser</p>"));
    let r = api.post(&test, json!({})).await;
    assert_eq!((&r.body["ok"], &r.body["status"]), (&json!(false), &json!(200)), "{:?}", r.body);
    assert!(r.body["error"].is_string(), "{:?}", r.body);

    // Another address.
    api.serve("/moved", rss("Moved", &["x"]));
    let r = api.post(&test, json!({"url": api.url("/moved")})).await;
    assert_eq!(r.body["ok"], true, "{:?}", r.body);
    assert_eq!(api.post(&test, json!({"url": "ftp://feeds.test/f"})).await.code(), "invalid_url");

    // Another network: a proxy nothing listens on is an error, never a direct connection.
    let proxy = json!({"name": "dead", "scheme": "socks5h", "host": "127.0.0.1", "port": 9});
    let pid = api.post("/proxies", proxy).await.body["id"].as_i64().unwrap();
    let hits = api.heads.lock().unwrap().len();
    let r = api.post(&test, json!({"proxy_mode": "proxy", "proxy_id": pid})).await;
    assert_eq!((&r.body["ok"], &r.body["status"]), (&json!(false), &Value::Null), "{:?}", r.body);
    assert!(r.body["error"].is_string(), "{:?}", r.body);
    assert_eq!(api.heads.lock().unwrap().len(), hits);
    assert_eq!(api.post(&test, json!({"proxy_mode": "proxy", "proxy_id": 999})).await.code(), "invalid_proxy");
    assert_eq!(api.post(&test, json!({"proxy_id": pid})).await.code(), "invalid_proxy");

    assert_eq!(api.post("/feeds/999/test", json!({})).await.status, StatusCode::NOT_FOUND);
    // None of this touched the subscription.
    assert_eq!(api.get(&format!("/feeds/{id}")).await.body, before);
}

// ---- GitHub ----

fn atom(entries: &[(&str, &str)]) -> Vec<u8> {
    let entries: String = entries
        .iter()
        .map(|(title, link)| {
            format!(
                r#"<entry><id>tag:github.com,2008:{link}</id><updated>2026-11-01T00:00:00Z</updated>
                <link rel="alternate" type="text/html" href="{link}"/><title>{title}</title>
                <content type="html">&lt;p&gt;{title} from Atom&lt;/p&gt;</content></entry>"#
            )
        })
        .collect();
    let body = format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><id>x</id><title>Atom title</title>
        <updated>2026-11-01T00:00:00Z</updated>{entries}</feed>"#
    );
    resp("200 OK", "Content-Type: application/atom+xml\r\n", body.as_bytes())
}

fn api_json(v: Value) -> Vec<u8> {
    let rate = "X-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: 4990\r\nX-RateLimit-Reset: 2000000000\r\n\
                Content-Type: application/json\r\n";
    resp("200 OK", rate, v.to_string().as_bytes())
}

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

impl Api {
    /// Keep backfilled history from 2026 regardless of when the test runs.
    async fn keep_everything(&self) {
        let r = self.patch("/settings", json!({"retain_unread_days": 3650, "retain_read_days": 3650})).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    }

    fn requests_to(&self, host: &str) -> Vec<String> {
        let want = format!("{host}:{}", self.port);
        let heads = self.heads.lock().unwrap();
        heads.iter().filter(|h| head_header(h, "host") == Some(want.as_str())).cloned().collect()
    }

    async fn entry_titles(&self, feed: i64) -> Vec<String> {
        let r = self.get(&format!("/entries?view=all&feed_id={feed}")).await;
        let mut t: Vec<String> =
            r.body["items"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap().to_owned()).collect();
        t.sort();
        t
    }
}

#[tokio::test]
async fn github_without_token_uses_atom_only() {
    let api = Api::new().await;
    api.keep_everything().await;
    assert_eq!(api.get("/github/token").await.body["configured"], false);
    api.serve("/octo/demo/releases.atom", atom(&[("v1.0.0", "https://github.com/octo/demo/releases/tag/v1.0.0")]));
    let fix_link = format!("https://github.com/octo/demo/commit/{SHA_A}");
    api.serve("/octo/demo/commits.atom", atom(&[("Fix", &fix_link)]));
    api.serve("/octo/demo/tags.atom", atom(&[]));

    for (body, code) in [
        (json!({"repo": "not a repo", "sources": [{"kind": "releases"}]}), "invalid_repo"),
        (json!({"repo": "https://gitlab.com/octo/demo", "sources": [{"kind": "releases"}]}), "invalid_repo"),
        (json!({"repo": "octo/demo", "sources": []}), "invalid_sources"),
        (json!({"repo": "octo/demo", "sources": [{"kind": "releases", "branch": "main"}]}), "invalid_sources"),
        (json!({"repo": "octo/demo", "sources": [{"kind": "commits", "branch": "../x"}]}), "invalid_sources"),
        (json!({"repo": "octo/demo", "sources": [{"kind": "releases"}], "folder_id": 99}), "invalid_folder"),
    ] {
        let r = api.post("/github/repos", body).await;
        assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, code), "{:?}", r.body);
    }

    let all = json!([{"kind": "releases"}, {"kind": "commits"}, {"kind": "tags"}]);
    let r = api.post("/github/repos", json!({"repo": "https://github.com/octo/demo", "sources": all})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let feeds = r.body.as_array().unwrap().clone();
    let titles: Vec<&str> = feeds.iter().map(|f| f["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["octo/demo · Releases", "octo/demo · Commits", "octo/demo · Tags"]);
    assert_eq!(feeds[1]["url"], format!("http://github.test:{}/octo/demo/commits.atom", api.port));
    assert_eq!(feeds[0]["kind"], "github");
    let want = json!({"owner": "octo", "name": "demo", "kind": "releases", "branch": null, "private": false});
    assert_eq!(feeds[0]["github"], want);
    let releases = feeds[0]["id"].as_i64().unwrap();
    assert_eq!(api.entry_titles(releases).await, ["v1.0.0"]);
    let key: String = api
        .state
        .inner
        .store
        .read(move |c| Ok(c.query_row("SELECT dedupe_key FROM entries WHERE feed_id = ?1", [releases], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(key, "gh:tag:v1.0.0");
    // A later fetch keeps our title rather than the feed's own.
    api.state.inner.fetcher.fetch_one(releases).await.unwrap();
    assert_eq!(api.get(&format!("/feeds/{releases}")).await.body["title"], "octo/demo · Releases");

    let again = json!({"repo": "octo/demo", "sources": [{"kind": "releases"}]});
    assert_eq!(api.post("/github/repos", again).await.status, StatusCode::CONFLICT);

    // A repository whose feed does not exist leaves nothing behind.
    let r = api.post("/github/repos", json!({"repo": "octo/missing", "sources": [{"kind": "releases"}]})).await;
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "fetch_failed"), "{:?}", r.body);
    assert_eq!(api.get("/feeds").await.body.as_array().unwrap().len(), 3);

    // Without a token nothing ever talks to the REST API.
    assert!(api.requests_to("api.github.test").is_empty());
}

#[tokio::test]
async fn github_with_token_backfills_and_tracks_metadata() {
    let api = Api::new().await;
    api.keep_everything().await;
    let put_token = |token: &'static str| api.send(Method::PUT, "/github/token", Some(json!({ "token": token })));

    api.serve("/user", resp("401 Unauthorized", "", b"{}"));
    let r = put_token("ghp_bad").await;
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "invalid_token"));
    assert_eq!(put_token("has space").await.code(), "invalid_token");
    assert_eq!(api.get("/github/token").await.body["configured"], false);

    api.serve("/user", api_json(json!({"login": "octocat"})));
    let r = put_token(" ghp_secret1234 ").await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["last4"], "1234");
    assert_eq!(r.body["login"], "octocat");
    assert_eq!(r.body["state"], "valid");
    assert_eq!(r.body["rate"]["remaining"], 4990);
    let r = api.get("/github/token").await;
    assert!(!String::from_utf8_lossy(&r.raw).contains("secret"));
    let token_checks = api.requests_to("api.github.test").len();

    let repo = json!({"id": 42, "full_name": "Octo/Demo", "default_branch": "main", "private": false});
    api.serve("/repos/octo/demo", api_json(repo));
    api.serve("/Octo/Demo/releases.atom", atom(&[("v2.0.0", "https://github.com/Octo/Demo/releases/tag/v2.0.0")]));
    let fix_link = format!("https://github.com/Octo/Demo/commit/{SHA_A}");
    api.serve("/Octo/Demo/commits/main.atom", atom(&[("Fix", &fix_link)]));
    let releases_json = json!([
        {"html_url": "https://github.com/Octo/Demo/releases/tag/v2.0.0", "tag_name": "v2.0.0", "name": "v2.0.0",
         "body": "REST notes", "draft": false, "published_at": "2026-11-01T00:00:00Z"},
        {"html_url": "https://github.com/Octo/Demo/releases/tag/v1.0.0", "tag_name": "v1.0.0", "name": null,
         "body": "Old", "draft": false, "published_at": "2026-01-01T00:00:00Z"},
        {"html_url": "https://github.com/Octo/Demo/releases/tag/v3.0.0", "tag_name": "v3.0.0", "name": "draft",
         "body": "", "draft": true, "published_at": null}
    ]);
    api.serve("/repos/Octo/Demo/releases?per_page=30", api_json(releases_json));
    let commits_json = json!([
        {"sha": SHA_A, "html_url": fix_link,
         "commit": {"message": "Fix", "committer": {"date": "2026-11-01T00:00:00Z"}}, "author": {"login": "a"}},
        {"sha": SHA_B, "html_url": format!("https://github.com/Octo/Demo/commit/{SHA_B}"),
         "commit": {"message": "Older\n\nbody", "committer": {"date": "2026-06-01T00:00:00Z"}}, "author": null}
    ]);
    api.serve("/repos/Octo/Demo/commits?sha=main&per_page=50", api_json(commits_json));

    let sources = json!([{"kind": "releases"}, {"kind": "commits"}]);
    let r = api.post("/github/repos", json!({"repo": "octo/demo", "sources": sources})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let feeds = r.body.as_array().unwrap().clone();
    assert_eq!(feeds[0]["title"], "Octo/Demo · Releases");
    assert_eq!(feeds[1]["title"], "Octo/Demo · Commits (main)");
    let (releases, commits) = (feeds[0]["id"].as_i64().unwrap(), feeds[1]["id"].as_i64().unwrap());
    // Overlapping entries are not duplicated; Atom content wins; drafts are skipped.
    assert_eq!(api.entry_titles(releases).await, ["v1.0.0", "v2.0.0"]);
    assert_eq!(api.entry_titles(commits).await, ["Fix", "Older"]);
    let r = api.get(&format!("/entries?view=all&feed_id={releases}")).await;
    let v2 = r.body["items"].as_array().unwrap().iter().find(|e| e["title"] == "v2.0.0").unwrap().clone();
    assert_eq!(v2["summary_text"], "v2.0.0 from Atom");

    // The token goes to the API host only, never to the Atom feeds.
    let api_requests = api.requests_to("api.github.test").split_off(token_checks);
    assert_eq!(api_requests.len(), 3, "{api_requests:#?}");
    assert!(api_requests.iter().all(|h| head_header(h, "authorization") == Some("Bearer ghp_secret1234")));
    let web_requests = api.requests_to("github.test");
    assert!(!web_requests.is_empty());
    assert!(web_requests.iter().all(|h| head_header(h, "authorization").is_none()));

    // Daily metadata refresh: renamed with a new default branch ...
    let renamed = json!({"id": 42, "full_name": "octo/renamed", "default_branch": "dev", "private": false});
    api.serve("/repositories/42", api_json(renamed));
    let gh = api.state.inner.github.clone();
    assert_eq!(gh.refresh_metadata(crate::store::now() + 2 * 86_400).await.unwrap(), 1);
    let f = api.get(&format!("/feeds/{commits}")).await.body;
    assert_eq!(f["url"], format!("http://github.test:{}/octo/renamed/commits/dev.atom", api.port));
    assert_eq!(f["title"], "octo/renamed · Commits (dev)");
    assert_eq!(f["github"]["branch"], "dev");
    let f = api.get(&format!("/feeds/{releases}")).await.body;
    assert_eq!(f["url"], format!("http://github.test:{}/octo/renamed/releases.atom", api.port));

    // ... then no longer visible: treated as private.
    api.serve("/repositories/42", resp("404 Not Found", "", b"{}"));
    assert_eq!(gh.refresh_metadata(crate::store::now() + 4 * 86_400).await.unwrap(), 1);
    assert_eq!(api.get(&format!("/feeds/{releases}")).await.body["github"]["private"], true);

    // A rejected token stops REST calls.
    api.serve("/repositories/42", resp("401 Unauthorized", "", b"{}"));
    gh.refresh_metadata(crate::store::now() + 6 * 86_400).await.unwrap();
    assert_eq!(api.get("/github/token").await.body["state"], "invalid");
    let before = api.requests_to("api.github.test").len();
    gh.refresh_metadata(crate::store::now() + 8 * 86_400).await.unwrap();
    assert_eq!(api.requests_to("api.github.test").len(), before);

    assert_eq!(api.delete("/github/token").await.status, StatusCode::NO_CONTENT);
    assert_eq!(api.get("/github/token").await.body["configured"], false);
}

// ---- collections ----

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Api {
    /// Anonymous `GET` of a public page.
    async fn public(&self, path: &str, if_none_match: Option<&str>) -> Page {
        let mut req = Request::get(path).header(header::ACCEPT, "text/html");
        if let Some(tag) = if_none_match {
            req = req.header(header::IF_NONE_MATCH, tag);
        }
        let res = self.router.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let raw = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        Page { status, headers, body: String::from_utf8(raw.to_vec()).unwrap() }
    }

    async fn sql_owned(&self, sql: String) {
        self.state.inner.store.write(move |tx| Ok(tx.execute_batch(&sql)?)).await.unwrap();
    }
}

fn titles(feed: &[u8]) -> Vec<String> {
    let parsed = feed_rs::parser::parse(feed).unwrap();
    let mut t: Vec<String> = parsed.entries.into_iter().map(|e| e.title.unwrap().content).collect();
    t.sort();
    t
}

#[tokio::test]
async fn collections_publish_only_what_they_should() {
    let api = Api::new().await;
    let folder = api.post("/folders", json!({"name": "Tech"})).await.body["id"].as_i64().unwrap();
    let a = api.subscribe("/feed-a.xml", &["a1", "a2"]).await;
    api.patch(&format!("/feeds/{a}"), json!({"folder_id": folder})).await;
    let b = api.subscribe("/feed-b.xml", &["b1"]).await;
    let _c = api.subscribe("/feed-c.xml", &["c1"]).await;
    // Reader state must never show up publicly.
    api.sql("UPDATE entries SET read_at = 1, starred_at = 1").await;

    let r = api.post("/collections", json!({"title": " Picks "})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let id = r.body["id"].as_i64().unwrap();
    let slug = r.body["slug"].as_str().unwrap().to_owned();
    assert_eq!(slug.len(), 26);
    assert_eq!(r.body["title"], "Picks");
    assert_eq!((r.body["enabled"].as_bool(), r.body["hide_source_urls"].as_bool()), (Some(false), Some(true)));
    assert_eq!((r.body["noindex"].as_bool(), r.body["show_content"].as_str()), (Some(true), Some("summary")));

    let home = format!("/p/{slug}");
    assert_eq!(api.public(&home, None).await.status, StatusCode::NOT_FOUND, "disabled looks like missing");

    let body = json!({"enabled": true, "feed_ids": [b], "folder_ids": [folder]});
    let r = api.patch(&format!("/collections/{id}"), body).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((r.body["feed_ids"].clone(), r.body["folder_ids"].clone()), (json!([b]), json!([folder])));

    let page = api.public(&home, None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(page.headers[header::CACHE_CONTROL], "public, max-age=60, stale-while-revalidate=300");
    assert_eq!(page.headers["x-robots-tag"], "noindex, nofollow");
    assert!(page.headers["content-security-policy"].to_str().unwrap().starts_with("default-src 'none'"));
    assert!(page.headers.get(header::SET_COOKIE).is_none());
    for t in ["a1", "a2", "b1", "a1 body"] {
        assert!(page.body.contains(t), "{t}");
    }
    assert!(!page.body.contains(">c1<"));
    let etag = page.headers[header::ETAG].to_str().unwrap().to_owned();
    let again = api.public(&home, Some(&etag)).await;
    assert_eq!((again.status, again.body.as_str()), (StatusCode::NOT_MODIFIED, ""));

    for file in ["feed.xml", "feed.atom", "feed.json"] {
        let page = api.public(&format!("{home}/{file}"), None).await;
        assert_eq!(page.status, StatusCode::OK, "{file}");
        assert_eq!(titles(page.body.as_bytes()), ["a1", "a2", "b1"], "{file}");
        // Source URLs are hidden by default (source titles are fine);
        // nothing internal leaks.
        let (url_a, url_b) = (api.url("/feed-a.xml"), api.url("/feed-b.xml"));
        for secret in [url_a.as_str(), &url_b, "site.test", "read_at", "starred", "proxy", "error"] {
            assert!(!page.body.contains(secret), "{file} leaks {secret}");
        }
    }
    assert!(!page.body.contains(&api.url("/feed-a.xml")) && !page.body.contains("site.test"));

    // OPML is opt-in and does list feed URLs.
    let opml_path = format!("{home}/subscriptions.opml");
    assert_eq!(api.public(&opml_path, None).await.status, StatusCode::NOT_FOUND);
    api.patch(&format!("/collections/{id}"), json!({"publish_opml": true, "hide_source_urls": false})).await;
    let opml = api.public(&opml_path, None).await;
    assert_eq!(opml.status, StatusCode::OK);
    assert!(opml.body.contains("feed-a.xml") && opml.body.contains("feed-b.xml") && !opml.body.contains("feed-c.xml"));
    assert!(api.public(&home, None).await.body.contains("href=\"https://site.test/\""));

    // With the feeds switched off the page stays up, says nothing about them, and their URLs are gone.
    let r = api.patch(&format!("/collections/{id}"), json!({"publish_feeds": false})).await;
    assert_eq!(r.body["publish_feeds"], false, "{:?}", r.body);
    let page = api.public(&home, None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(!page.body.contains("feed.xml") && !page.body.contains("rel=\"alternate\""));
    assert!(page.body.contains("subscriptions.opml"), "OPML is a separate switch");
    for file in ["feed.xml", "feed.atom", "feed.json"] {
        assert_eq!(api.public(&format!("{home}/{file}"), None).await.status, StatusCode::NOT_FOUND, "{file}");
    }
    api.patch(&format!("/collections/{id}"), json!({"publish_opml": false})).await;
    assert!(!api.public(&home, None).await.body.contains("pub__formats"));
    api.patch(&format!("/collections/{id}"), json!({"publish_feeds": true, "publish_opml": true})).await;
    assert!(api.public(&home, None).await.body.contains("feed.atom"));

    // Disabled feeds and sources of repositories gone private drop out.
    api.patch(&format!("/feeds/{b}"), json!({"enabled": false})).await;
    assert!(!api.public(&home, None).await.body.contains(">b1<"));
    api.sql_owned(format!(
        "INSERT INTO github_repos (id, owner, name, is_private, created_at) VALUES (1, 'o', 'r', 1, 0);
         INSERT INTO github_sources (feed_id, repo_id, kind) VALUES ({a}, 1, 'releases');"
    ))
    .await;
    assert!(!api.public(&home, None).await.body.contains(">a1<"));
    let r = api.patch(&format!("/collections/{id}"), json!({"feed_ids": [a]})).await;
    assert_eq!(r.code(), "private_feed");

    // Unknown files and malformed cursors are plain 404s.
    for path in [format!("{home}/nope"), format!("{home}?before=x"), format!("{home}?page=2")] {
        assert_eq!(api.public(&path, None).await.status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn collection_slugs_validation_and_paging() {
    let api = Api::new().await;
    let items: Vec<String> = (0..35).map(|i| format!("item{i:02}")).collect();
    let feed = api.subscribe("/many", &items.iter().map(String::as_str).collect::<Vec<_>>()).await;

    let body = json!({"title": "One", "slug": "My-Picks", "enabled": true, "feed_ids": [feed]});
    let r = api.post("/collections", body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["slug"], "my-picks");
    let id = r.body["id"].as_i64().unwrap();
    assert_eq!(api.post("/collections", json!({"title": "Two", "slug": "my-picks"})).await.code(), "slug_taken");
    for (body, code) in [
        (json!({"title": "x", "slug": "api"}), "invalid_slug"),
        (json!({"title": "x", "slug": "a_b"}), "invalid_slug"),
        (json!({"title": "  "}), "invalid_title"),
        (json!({}), "invalid_title"),
        (json!({"title": "x", "max_items": 0}), "invalid_max_items"),
        (json!({"title": "x", "feed_ids": [999]}), "invalid_feed"),
        (json!({"title": "x", "folder_ids": [999]}), "invalid_folder"),
        (json!({"title": "x", "rotate_slug": true}), "invalid_slug"),
    ] {
        assert_eq!(api.post("/collections", body.clone()).await.code(), code, "{body}");
    }
    assert_eq!(api.post("/collections", json!({"title": "x", "bogus": 1})).await.code(), "bad_request");

    // All entries share one sort_at; paging must still visit each once.
    let mut seen = Vec::new();
    let mut path = "/p/my-picks".to_owned();
    for _ in 0..2 {
        let page = api.public(&path, None).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        seen.extend(items.iter().filter(|i| page.body.contains(&format!(">{i}<"))).cloned());
        match page.body.split("?before=").nth(1) {
            Some(rest) => path = format!("/p/my-picks?before={}", &rest[..rest.find('"').unwrap()]),
            None => path.clear(),
        }
    }
    assert!(path.is_empty(), "two pages only");
    seen.sort();
    assert_eq!(seen, items);

    // Feeds honour max_items.
    api.patch(&format!("/collections/{id}"), json!({"max_items": 5})).await;
    assert_eq!(titles(api.public("/p/my-picks/feed.atom", None).await.body.as_bytes()).len(), 5);

    // Rotating the slug retires the old address.
    let r = api.patch(&format!("/collections/{id}"), json!({"rotate_slug": true})).await;
    let slug = r.body["slug"].as_str().unwrap().to_owned();
    assert_ne!(slug, "my-picks");
    assert_eq!(api.public("/p/my-picks", None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(api.public(&format!("/p/{slug}"), None).await.status, StatusCode::OK);

    assert_eq!(api.get("/collections").await.body.as_array().unwrap().len(), 1);
    assert_eq!(api.delete(&format!("/collections/{id}")).await.status, StatusCode::NO_CONTENT);
    assert_eq!(api.public(&format!("/p/{slug}"), None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(api.get(&format!("/collections/{id}")).await.status, StatusCode::NOT_FOUND);
}

/// `/p/{slug}/{sort_at}-{id}` links of a page, in order of appearance.
fn entry_links(body: &str, home: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in body.split(&format!("href=\"http://localhost:8080{home}/")).skip(1) {
        let key = &part[..part.find('"').unwrap()];
        // Feed formats are files (`feed.xml`); entry keys have no dot.
        if !key.contains('.') && !out.iter().any(|k: &String| k == key) {
            out.push(key.to_owned());
        }
    }
    out
}

#[tokio::test]
async fn public_entry_pages() {
    let api = Api::new().await;
    let a = api.subscribe("/feed-a.xml", &["a1", "a2", "a3"]).await;
    let hidden = api.subscribe("/feed-b.xml", &["b1"]).await;
    // a2 and a3 share a sort_at: neighbours inside a tie and across it.
    api.sql("UPDATE entries SET sort_at = 2000 WHERE title IN ('a2', 'a3')").await;
    api.sql("UPDATE entries SET sort_at = 1000 WHERE title = 'a1'").await;
    api.sql("UPDATE entries SET sort_at = 3000 WHERE title = 'b1'").await;
    let body = json!({"title": "Picks", "slug": "picks", "enabled": true, "feed_ids": [a]});
    let id = api.post("/collections", body).await.body["id"].as_i64().unwrap();

    let list = api.public("/p/picks", None).await.body;
    let keys = entry_links(&list, "/p/picks");
    assert_eq!(keys.len(), 3, "{list}");
    let pages: Vec<String> = {
        let mut v = Vec::new();
        for k in &keys {
            let page = api.public(&format!("/p/picks/{k}"), None).await;
            assert_eq!(page.status, StatusCode::OK, "{k}");
            assert_eq!(page.headers[header::VARY], "accept-language");
            v.push(page.body);
        }
        v
    };
    // Each page links to the one listed above and below it, nothing else.
    for (i, page) in pages.iter().enumerate() {
        let links = entry_links(page, "/p/picks");
        let want: Vec<String> =
            [i.checked_sub(1), Some(i + 1)].into_iter().flatten().filter_map(|j| keys.get(j).cloned()).collect();
        assert_eq!(links, want, "page {i}");
        assert_eq!(page.matches("aria-disabled=\"true\"").count(), 2 - want.len(), "page {i}");
    }
    assert!(pages[2].contains(">a1</h1>"), "oldest last");
    assert!(!pages.iter().any(|p| p.contains(">b1<")), "other feeds never show");

    // Unknown, malformed or foreign keys are 404s; so is any key once titles only are shown. The foreign key is
    // b1's real one, as a collection that does publish its feed links it.
    let other = json!({"title": "Other", "slug": "other", "enabled": true, "feed_ids": [hidden]});
    assert_eq!(api.post("/collections", other).await.status, StatusCode::CREATED);
    let b_keys = entry_links(&api.public("/p/other", None).await.body, "/p/other");
    assert_eq!(b_keys.len(), 1);
    let b1 = b_keys[0].clone();
    assert!(b1.starts_with("3000-"), "{b1}");
    assert_eq!(api.public(&format!("/p/other/{b1}"), None).await.status, StatusCode::OK, "the key is real");
    for bad in ["1000-00112233445566778899aabbccddeeff", "1000-xyz", &b1] {
        assert_eq!(api.public(&format!("/p/picks/{bad}"), None).await.status, StatusCode::NOT_FOUND, "{bad}");
    }
    let wrong_time = format!("999-{}", &keys[2][keys[2].find('-').unwrap() + 1..]);
    assert_eq!(api.public(&format!("/p/picks/{wrong_time}"), None).await.status, StatusCode::NOT_FOUND);
    api.patch(&format!("/collections/{id}"), json!({"show_content": "title"})).await;
    assert_eq!(api.public(&format!("/p/picks/{}", keys[0]), None).await.status, StatusCode::NOT_FOUND);
    let list = api.public("/p/picks", None).await.body;
    assert!(entry_links(&list, "/p/picks").is_empty());
    assert!(list.contains("<h3 class=\"row__title\" dir=\"auto\">a1</h3>"), "no link of its own: plain text");
}

/// The bucket refills two tokens a second, so a slow runner gets a few more than 120 through before the 429; the
/// exact arithmetic is `public::tests::limiter_refills`.
#[tokio::test]
async fn public_pages_are_rate_limited() {
    let api = Api::new().await;
    let started = std::time::Instant::now();
    let mut ok = 0;
    let limited = loop {
        let page = api.public("/p/style.css", None).await;
        if page.status != StatusCode::OK {
            break page;
        }
        ok += 1;
        assert!(ok <= 120 + 2 * (started.elapsed().as_secs() + 1), "no limit after {ok} requests");
    };
    assert!(ok >= 120, "limited after {ok}");
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers[header::RETRY_AFTER], "1");
}

// ---- regressions ----

/// Regression: a `PATCH` whose slug was taken answered 409, yet had already saved its other fields.
#[tokio::test]
async fn a_refused_collection_update_changes_nothing() {
    let api = Api::new().await;
    let feed = api.subscribe("/f", &["a"]).await;
    let one = api.post("/collections", json!({"title": "One", "slug": "one"})).await.body;
    api.post("/collections", json!({"title": "Two", "slug": "two"})).await;
    let id = one["id"].as_i64().unwrap();

    let body = json!({"title": "Renamed", "enabled": true, "max_items": 7, "slug": "two", "feed_ids": [feed]});
    let r = api.patch(&format!("/collections/{id}"), body).await;
    assert_eq!((r.status, r.code()), (StatusCode::CONFLICT, "slug_taken"), "{:?}", r.body);
    assert_eq!(api.get(&format!("/collections/{id}")).await.body, one, "nothing was saved");
    assert_eq!(api.public("/p/one", None).await.status, StatusCode::NOT_FOUND, "still disabled");

    // Valid, the same request saves everything.
    let body = json!({"title": "Renamed", "enabled": true, "max_items": 7, "slug": "three", "feed_ids": [feed]});
    let r = api.patch(&format!("/collections/{id}"), body).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((r.body["title"].as_str(), r.body["slug"].as_str()), (Some("Renamed"), Some("three")));
}

/// Regression: a new feed was due at once, so the scheduler could take its first fetch from the request that added
/// it. The request then saw `Busy`, skipped its rollback and kept a feed that never worked.
#[tokio::test]
async fn the_first_fetch_belongs_to_the_request() {
    let api = Arc::new(Api::new().await);
    api.hang("/slow.xml");
    let adding = {
        let api = api.clone();
        tokio::spawn(async move { api.post("/feeds", json!({"url": api.url("/slow.xml")})).await })
    };
    // Wait for the first fetch to start.
    let mut id = None;
    for _ in 0..200 {
        if api.state.inner.fetcher.inflight() == 1 {
            id = api.get("/feeds").await.body[0]["id"].as_i64();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let id = id.expect("the first fetch started");
    // Out of the scheduler's reach meanwhile ...
    let due = "SELECT COUNT(*) FROM feeds WHERE next_fetch_at <= unixepoch()";
    assert_eq!(api.sql_count(due).await, 0);
    assert_eq!(api.get("/system/status").await.body["queued"], 0);
    // ... and a manual refresh is told it is busy.
    let r = api.post(&format!("/feeds/{id}/refresh"), json!({})).await;
    assert_eq!((r.status, r.code()), (StatusCode::CONFLICT, "busy"), "{:?}", r.body);
    // The request that added it sees the failure through and removes the feed.
    let r = adding.await.unwrap();
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "fetch_failed"), "{:?}", r.body);
    assert_eq!(api.sql_count("SELECT COUNT(*) FROM feeds").await, 0);

    // A feed that answers gets its real schedule from that first fetch (every 10 minutes here, not the hold).
    api.serve("/f", rss("F", &["a"]));
    let r = api.post("/feeds", json!({"url": api.url("/f"), "interval": 600})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let next = r.body["next_fetch_at"].as_i64().unwrap();
    assert!(next <= crate::store::now() + 660, "{next}");
}

/// Regression: `PATCH /proxies/{id}` took the password out of the body before checking it, so its length limit
/// only held on create.
#[tokio::test]
async fn proxy_password_limit_holds_on_update() {
    let api = Api::new().await;
    let r = api.post("/proxies", json!({"name": "p", "scheme": "socks5h", "host": "127.0.0.1", "port": 9})).await;
    let id = r.body["id"].as_i64().unwrap();
    let long = "x".repeat(1025);
    let r =
        api.post("/proxies", json!({"name": "q", "scheme": "socks5h", "host": "h", "port": 9, "password": long})).await;
    assert_eq!(r.code(), "invalid_proxy");
    let r = api.patch(&format!("/proxies/{id}"), json!({"password": long})).await;
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "invalid_proxy"), "{:?}", r.body);
    assert_eq!(api.get("/proxies").await.body[0]["has_password"], false);
    let r = api.patch(&format!("/proxies/{id}"), json!({"password": "x".repeat(1024)})).await;
    assert_eq!(r.body["has_password"], true, "{:?}", r.body);
}

/// "Subscribe again" sends every setting the feed had; the first fetch already uses them.
#[tokio::test]
async fn a_subscription_can_start_with_its_settings() {
    let api = Api::new().await;
    api.serve("/f", rss("F", &["a"]));
    let r = api
        .post(
            "/feeds",
            json!({"url": api.url("/f"), "user_agent": " Own/1.0 ", "fulltext": true, "interval": 900, "title": "Mine"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(api.ua_of("/f"), "Own/1.0", "the first fetch sent the feed's own name");
    assert_eq!((r.body["user_agent"].as_str(), r.body["fulltext"].as_bool()), (Some("Own/1.0"), Some(true)));
    assert_eq!((r.body["interval_override"].as_i64(), r.body["title"].as_str()), (Some(900), Some("Mine")));
    assert!(r.body["last_success_at"].is_i64());

    // Paused: kept as it is, and not fetched.
    api.serve("/paused", rss("P", &["p"]));
    let hits = api.heads.lock().unwrap().len();
    let r = api.post("/feeds", json!({"url": api.url("/paused"), "enabled": false})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!((r.body["enabled"].as_bool(), r.body["last_fetched_at"].is_null()), (Some(false), true));
    assert_eq!(api.heads.lock().unwrap().len(), hits, "no request");
    // Even from a dead address: nothing is fetched, so nothing can fail.
    let r = api.post("/feeds", json!({"url": api.url("/missing"), "enabled": false})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);

    // The shape the interface sends, with every optional setting unset.
    api.serve("/g", rss("G", &["g"]));
    let body = json!({"url": api.url("/g"), "folder_id": null, "proxy_mode": "inherit", "proxy_id": null,
        "title": null, "user_agent": null, "fulltext": false, "interval": null, "enabled": true});
    let r = api.post("/feeds", body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert!(r.body["user_agent"].is_null() && r.body["interval_override"].is_null());
    assert_eq!((r.body["fulltext"].as_bool(), r.body["enabled"].as_bool()), (Some(false), Some(true)));

    // Checked like an edit, before anything is stored.
    let bad = api.post("/feeds", json!({"url": api.url("/h"), "user_agent": "a\r\nX: 1"})).await;
    assert_eq!(bad.code(), "invalid_user_agent");
    assert_eq!(api.post("/feeds", json!({"url": api.url("/h"), "interval": 5})).await.code(), "out_of_range");
    assert_eq!(api.post("/feeds", json!({"url": api.url("/h"), "enabled": "yes"})).await.code(), "bad_request");
    assert_eq!(api.sql_count("SELECT COUNT(*) FROM feeds").await, 4);
}

#[tokio::test]
async fn keyword_filter_validates_hides_and_lists_entries() {
    let api = Api::new().await;
    let id = api.subscribe("/filter.xml", &["Ad", "Normal"]).await;
    let bad = json!({"filter": {"enabled": true, "rules": [{"target": "nope", "match": "contains", "value": "ad"}]}});
    assert_eq!(api.patch(&format!("/feeds/{id}"), bad).await.code(), "invalid_filter");
    let bad_expr =
        json!({"filter": {"enabled": true, "rules": [{"target": "title", "match": "contains", "value": "广告 and"}]}});
    assert_eq!(api.patch(&format!("/feeds/{id}"), bad_expr).await.code(), "invalid_filter");

    let body = json!({"filter": {"enabled": true, "rules": [
        {"target": "title", "match": "contains", "value": "ad"}
    ]}});
    let r = api.patch(&format!("/feeds/{id}"), body).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["filter"]["enabled"], true);
    let filtered = api.get("/filtered").await;
    assert_eq!(filtered.status, StatusCode::OK);
    let rows = filtered.body.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{:?}", filtered.body);
    assert_eq!(rows[0]["title"], "Ad");
    assert_eq!(rows[0]["feed_id"], id);
    assert_eq!(rows[0]["feed_title"], "Feed /filter.xml");
    assert_eq!(rows[0]["matched_rule"]["target"], "title");
    assert_eq!(rows[0]["matched_rule"]["match"], "contains");
    assert_eq!(rows[0]["matched_rule"]["matched"], "ad");

    let filtered_id = rows[0]["id"].as_i64().unwrap();
    let r = api.post("/filtered/delete", json!({"ids": [filtered_id, 999999]})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["deleted"], 1);
    assert_eq!(api.get("/filtered").await.body.as_array().unwrap().len(), 0);

    let r = api.patch(&format!("/feeds/{id}"), json!({"filter": {"enabled": false, "rules": []}})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(api.get("/filtered").await.body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn keyword_filter_save_removes_duplicate_terms() {
    let api = Api::new().await;
    let id = api.subscribe("/dedupe.xml", &["One", "Two"]).await;
    let value = " 广告 , vps, 广告, 收Zouter, 收zouter, 'a,b', 'A,B', 出 BageVM ";
    let body = json!({"filter": {"enabled": true, "rules": [
        {"target": "title", "match": "contains", "value": value}
    ]}});
    let r = api.patch(&format!("/feeds/{id}"), body).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["filter"]["rules"][0]["value"], "广告,vps,收Zouter,'a,b',出 BageVM");
}

#[tokio::test]
async fn fixed_interval_accepts_one_minute_and_rejects_less() {
    let api = Api::new().await;
    api.serve("/f", rss("F", &["a"]));
    let r = api.post("/feeds", json!({"url": api.url("/f"), "interval": 59})).await;
    assert_eq!(r.code(), "out_of_range");
    let r = api.post("/feeds", json!({"url": api.url("/f"), "interval": 60})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["interval_override"], 60);
    let id = r.body["id"].as_i64().unwrap();
    let r = api.patch(&format!("/feeds/{id}"), json!({"interval": 59})).await;
    assert_eq!(r.code(), "out_of_range");
}

#[tokio::test]
async fn feed_edits_report_and_keep_the_schedule() {
    let api = Api::new().await;
    let a = api.subscribe("/a.xml", &["a"]).await;
    let b = api.subscribe("/b.xml", &["b"]).await;

    // Only the title: no fetch is scheduled.
    let before = api.get(&format!("/feeds/{a}")).await.body["next_fetch_at"].clone();
    let r = api.patch(&format!("/feeds/{a}"), json!({"title": "Renamed"})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!((&r.body["refetch_scheduled"], &r.body["next_fetch_at"]), (&json!(false), &before));
    // A new name to send: fetched right away, and the reply says so.
    let r = api.patch(&format!("/feeds/{a}"), json!({"user_agent": "Other/1.0"})).await;
    assert_eq!(r.body["refetch_scheduled"], true, "{:?}", r.body);

    // Bulk: each subscription once, in the order named.
    let r = api.patch("/feeds/bulk", json!({"ids": [b, a, b, a, b], "enabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let ids: Vec<i64> = r.body.as_array().unwrap().iter().map(|f| f["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, [b, a]);
}

/// Regression: "refresh all" counted a refresh whose write failed, and refused the next one for a minute.
#[tokio::test]
async fn refresh_all_counts_only_what_happened() {
    let api = Api::new().await;
    api.subscribe("/f", &["a"]).await;
    // The write fails (the table is gone for a moment).
    api.sql("ALTER TABLE feeds RENAME TO feeds_away").await;
    let r = api.post("/feeds/refresh", json!({})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{:?}", r.body);
    api.sql("ALTER TABLE feeds_away RENAME TO feeds").await;
    let r = api.post("/feeds/refresh", json!({})).await;
    assert_eq!((r.status, r.body["scheduled"].as_i64()), (StatusCode::ACCEPTED, Some(1)), "{:?}", r.body);
    assert_eq!(api.post("/feeds/refresh", json!({})).await.code(), "too_soon");
}

/// Regression: two backups in one second collided on the file name (500), and the copy got its private mode only
/// after the request was done, so a client that went away left it readable.
#[tokio::test]
async fn backups_are_private_and_one_per_second() {
    let api = Arc::new(Api::new().await);
    let mut pairs = 0;
    loop {
        pairs += 1;
        let (x, y) = (api.clone(), api.clone());
        let (a, b) = tokio::join!(x.post("/system/backup", json!({})), y.post("/system/backup", json!({})));
        let mut codes = [a.status, b.status];
        codes.sort();
        if codes == [StatusCode::CREATED, StatusCode::CREATED] && pairs < 5 {
            // The two straddled a second: try again.
            assert_ne!(a.body["file"], b.body["file"]);
            continue;
        }
        assert_eq!(codes, [StatusCode::CREATED, StatusCode::TOO_MANY_REQUESTS], "{:?} {:?}", a.body, b.body);
        let refused = if a.status == StatusCode::CREATED { &b } else { &a };
        assert_eq!(refused.code(), "too_soon");
        assert_eq!(refused.headers[header::RETRY_AFTER], "1");
        break;
    }
    let dir = api.state.inner.config.data_dir.join("backups");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let meta = entry.unwrap().metadata().unwrap();
        assert!(meta.len() > 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
    }
}

/// Regression: a folder or proxy deleted while GitHub was asked about the repository made the insert fail on its
/// foreign key (500); two sources resolving to one branch were caught only by the database's unique address.
#[tokio::test]
async fn github_sources_are_checked_where_they_are_stored() {
    let api = Api::new().await;
    api.keep_everything().await;
    api.serve("/octo/demo/releases.atom", atom(&[("v1", "https://github.com/octo/demo/releases/tag/v1")]));
    let gh = api.state.inner.github.clone();
    let add = |folder_id: Option<i64>, proxy_mode: ProxyMode, proxy_id: Option<i64>| crate::github::AddRepo {
        repo: crate::github::parse_repo("octo/demo").unwrap(),
        sources: serde_json::from_value(json!([{"kind": "releases"}])).unwrap(),
        folder_id,
        proxy_mode,
        proxy_id,
    };
    // As if the folder and the proxy went away after the request was checked.
    match gh.add_repo(add(Some(999), ProxyMode::Inherit, None)).await.unwrap() {
        Err(crate::github::AddError::Invalid(code, _)) => assert_eq!(code, "invalid_folder"),
        other => panic!("{other:?}"),
    }
    match gh.add_repo(add(None, ProxyMode::Proxy, Some(999))).await.unwrap() {
        Err(crate::github::AddError::Invalid(code, _)) => assert_eq!(code, "invalid_proxy"),
        other => panic!("{other:?}"),
    }
    assert_eq!(api.sql_count("SELECT COUNT(*) FROM feeds").await, 0);
    assert_eq!(api.sql_count("SELECT COUNT(*) FROM github_repos").await, 0);

    // With a token the default branch is known: "commits" and "commits on main" are the same feed.
    api.serve("/user", api_json(json!({"login": "octocat"})));
    assert_eq!(api.put("/github/token", json!({"token": "ghp_secret1234"})).await.status, StatusCode::OK);
    let repo = json!({"id": 42, "full_name": "octo/demo", "default_branch": "main", "private": false});
    api.serve("/repos/octo/demo", api_json(repo));
    let sources = json!([{"kind": "commits"}, {"kind": "commits", "branch": "main"}]);
    let r = api.post("/github/repos", json!({"repo": "octo/demo", "sources": sources})).await;
    assert_eq!((r.status, r.code()), (StatusCode::UNPROCESSABLE_ENTITY, "duplicate_source"), "{:?}", r.body);
    assert_eq!(api.sql_count("SELECT COUNT(*) FROM feeds").await, 0);
}

/// Regression: the HTML pages ignored `max_items` (the feeds honoured it), uppercase slugs and an empty query
/// were 404s.
#[tokio::test]
async fn public_pages_honour_max_items_and_tolerate_addresses() {
    let api = Api::new().await;
    let items: Vec<String> = (0..40).map(|i| format!("item{i:02}")).collect();
    let feed = api.subscribe("/many", &items.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let body = json!({"title": "P", "slug": "picks", "enabled": true, "feed_ids": [feed], "max_items": 35});
    let id = api.post("/collections", body).await.body["id"].as_i64().unwrap();

    // Walks the pages from `start`; returns the items shown on each.
    async fn pages(api: &Api, start: &str) -> Vec<usize> {
        let mut counts = Vec::new();
        let mut path = start.to_owned();
        while !path.is_empty() {
            let page = api.public(&path, None).await;
            assert_eq!(page.status, StatusCode::OK, "{path}");
            counts.push(page.body.matches("class=\"row__title\"").count());
            path = match page.body.split("?before=").nth(1) {
                Some(rest) => format!("/p/picks?before={}", &rest[..rest.find('"').unwrap()]),
                None => String::new(),
            };
            assert!(counts.len() < 5, "{counts:?}");
        }
        counts
    }
    assert_eq!(pages(&api, "/p/picks").await, [30, 5]);
    api.patch(&format!("/collections/{id}"), json!({"max_items": 30})).await;
    assert_eq!(pages(&api, "/p/picks").await, [30], "no page past max_items");
    api.patch(&format!("/collections/{id}"), json!({"max_items": 12})).await;
    assert_eq!(pages(&api, "/p/picks").await, [12]);
    assert_eq!(titles(api.public("/p/picks/feed.atom", None).await.body.as_bytes()).len(), 12);

    // Addresses: case does not matter, an empty query is the first page.
    for path in ["/p/Picks", "/p/PICKS", "/p/picks?", "/p/Picks?"] {
        assert_eq!(api.public(path, None).await.status, StatusCode::OK, "{path}");
    }
    assert_eq!(api.public("/p/PICKS/feed.xml", None).await.status, StatusCode::OK);
    let key = entry_links(&api.public("/p/picks", None).await.body, "/p/picks")[0].clone();
    assert_eq!(api.public(&format!("/p/Picks/{key}"), None).await.status, StatusCode::OK);
    assert_eq!(api.public("/p/picks?before=", None).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn entries_scope_with_feed_and_folder_is_their_intersection() {
    let api = Api::new().await;
    let feed = api.subscribe("/f", &["one", "two"]).await;
    let other = api.subscribe("/g", &["three"]).await;
    let folder = api.post("/folders", json!({"name": "Tech"})).await.body["id"].as_i64().unwrap();
    let elsewhere = api.post("/folders", json!({"name": "News"})).await.body["id"].as_i64().unwrap();
    api.patch(&format!("/feeds/{feed}"), json!({"folder_id": folder})).await;
    api.patch(&format!("/feeds/{other}"), json!({"folder_id": folder})).await;

    // Both ids, matching folder: the feed's entries only, not the rest of the folder.
    let r = api.get(&format!("/entries?view=unread&feed_id={feed}&folder_id={folder}")).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{:?}", r.body);
    assert!(items.iter().all(|e| e["feed_id"] == feed), "{items:?}");
    // Both ids, mismatched folder: nothing, and not an error.
    let r = api.get(&format!("/entries?view=unread&feed_id={feed}&folder_id={elsewhere}")).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["items"].as_array().unwrap().len(), 0, "{:?}", r.body);
    let r = api.get(&format!("/entries?view=unread&folder_id={folder}")).await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 3, "{:?}", r.body);

    let mismatched = json!({"scope": {"view": "unread", "feed_id": feed, "folder_id": elsewhere}});
    let r = api.post("/entries/mark-read", mismatched).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["marked"], 0, "{:?}", r.body);
    assert_eq!(api.get("/counters").await.body["unread"], 3, "a mismatched folder marks nothing");

    let matching = json!({"scope": {"view": "unread", "feed_id": feed, "folder_id": folder}});
    let r = api.post("/entries/mark-read", matching).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["marked"], 2, "{:?}", r.body);
    assert_eq!(api.get("/counters").await.body["unread"], 1, "the folder's other feed stays unread");

    // The SPA's shape: the unused id as an explicit null.
    let r = api
        .post("/entries/mark-read", json!({"scope": {"view": "unread", "feed_id": null, "folder_id": folder}}))
        .await;
    assert_eq!(r.body["marked"], 1, "{:?}", r.body);
}

#[tokio::test]
async fn nodeseek_validates_input_and_keeps_its_driver_url_fixed() {
    let api = Api::new().await;
    for (body, code) in [
        (json!({"mode": "other"}), "invalid_mode"),
        (json!({"mode": "web", "cookie": "bad\nX: 1"}), "invalid_cookie"),
        (json!({"mode": "rss", "cookie": "a=1"}), "invalid_cookie"),
        (json!({"mode": "web", "cookie": "x".repeat(8193)}), "invalid_cookie"),
    ] {
        let r = api.post("/nodeseek/feeds", body.clone()).await;
        assert_eq!(r.code(), code, "{body}");
    }
    let now = crate::store::now();
    let id = api
        .state
        .inner
        .store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO feeds (kind, url, title, next_fetch_at, created_at, updated_at, nodeseek_mode, cookie_enc)
                 VALUES ('feed', 'https://www.nodeseek.com/?sortBy=postTime', 'NodeSeek', ?1, ?1, ?1, 'web', x'01')",
                [now],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .await
        .unwrap();
    let feed = api.get(&format!("/feeds/{id}")).await;
    assert_eq!(feed.body["nodeseek"], json!({"mode": "web", "has_cookie": true}));
    assert_eq!(feed.body["url"], "https://www.nodeseek.com/?sortBy=postTime");
    let r = api.patch(&format!("/feeds/{id}"), json!({"url": api.url("/other")})).await;
    assert_eq!(r.code(), "url_fixed");
    let r = api.patch(&format!("/feeds/{id}"), json!({"title": "Mine"})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["title"], "Mine");
    let compatible = format!("Mozilla/5.0 (compatible; NanoRSS/{})", crate::VERSION);
    let r = api.patch(&format!("/feeds/{id}"), json!({"user_agent": "Own/1.0"})).await;
    assert_eq!(r.body["user_agent"], "Own/1.0", "{:?}", r.body);
    let r = api.patch(&format!("/feeds/{id}"), json!({"user_agent": null})).await;
    assert_eq!(r.body["user_agent"], compatible, "{:?}", r.body);
}

#[tokio::test]
async fn resumed_feed_drops_the_error_that_paused_it() {
    let api = Api::new().await;
    let id = api.subscribe("/f", &["one"]).await;
    api.sql("UPDATE feeds SET enabled = 0, error_count = 30, last_error = 'HTTP 500', paused_reason = 'failing'").await;
    let f = api.get(&format!("/feeds/{id}")).await.body;
    assert_eq!((f["enabled"].clone(), f["last_error"].clone()), (json!(false), json!("HTTP 500")));

    let r = api.patch(&format!("/feeds/{id}"), json!({"enabled": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    for f in [r.body, api.get(&format!("/feeds/{id}")).await.body] {
        assert_eq!(f["enabled"], true);
        assert_eq!(f["error_count"], 0);
        assert!(f["paused_reason"].is_null(), "{f:?}");
        assert!(f["last_error"].is_null(), "{f:?}");
    }
}
