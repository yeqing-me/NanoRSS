//! HTTP layer: router, security headers, auth, embedded SPA.

mod admin;
#[cfg(test)]
mod api_tests;
mod auth;
mod collections;
mod feeds;
mod github;
mod nodeseek;
mod public;
mod reading;
mod security;
mod static_files;

use crate::config::Config;
use crate::fetch::Fetcher;
use crate::secret::KekSource;
use crate::store::Store;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Query, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router, middleware};
use serde::de::DeserializeOwned;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// JSON request bodies; OPML import has its own, larger limit.
const MAX_JSON_BODY: usize = 64 * 1024;

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    store: Store,
    fetcher: Arc<Fetcher>,
    github: Arc<crate::github::GitHub>,
    hasher: crate::auth::Hasher,
    kek_source: KekSource,
    /// One-time token printed at startup while no user exists.
    setup_token: Mutex<Option<String>>,
    /// `Origin` value of our own pages.
    origin: String,
    started_at: u64,
    /// Last "refresh all" (Unix seconds), for rate limiting.
    last_refresh_all: Mutex<i64>,
    /// Last backup (Unix seconds): backups are named after the second they are taken in.
    last_backup: Mutex<i64>,
    /// Per-client limit for `/p/` pages.
    public_limit: public::Limiter,
}

impl AppState {
    pub fn new(
        config: Config,
        store: Store,
        fetcher: Arc<Fetcher>,
        github: Arc<crate::github::GitHub>,
        hasher: crate::auth::Hasher,
        kek_source: KekSource,
        setup_token: Option<String>,
    ) -> Self {
        let started_at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let origin = config.origin();
        Self {
            inner: Arc::new(Inner {
                config,
                store,
                fetcher,
                github,
                hasher,
                kek_source,
                setup_token: Mutex::new(setup_token),
                origin,
                started_at,
                last_refresh_all: Mutex::new(0),
                last_backup: Mutex::new(0),
                public_limit: public::Limiter::default(),
            }),
        }
    }

    /// State over a fresh database in `dir`, fetching through `http`.
    #[cfg(test)]
    pub async fn for_tests(
        dir: &std::path::Path,
        vars: &[(&str, &str)],
        http: crate::safehttp::SafeHttp,
        setup_token: Option<String>,
    ) -> Self {
        Self::for_tests_github(dir, vars, http, setup_token, crate::github::Endpoints::default()).await
    }

    /// [`Self::for_tests`] with GitHub served from `github`.
    #[cfg(test)]
    pub async fn for_tests_github(
        dir: &std::path::Path,
        vars: &[(&str, &str)],
        http: crate::safehttp::SafeHttp,
        setup_token: Option<String>,
        github: crate::github::Endpoints,
    ) -> Self {
        let store = Store::open(dir).unwrap();
        let kek = crate::secret::Kek::from_bytes(&[7u8; 32]).unwrap();
        let keyring = store.write(move |tx| crate::secret::Keyring::init(tx, &kek, 1)).await.unwrap();
        let fetcher = Fetcher::new(store.clone(), Arc::new(http), Arc::new(keyring), 4, 2);
        let github = crate::github::GitHub::new(store.clone(), fetcher.clone(), github);
        let config = Config::for_tests_with(dir, vars);
        let hasher = crate::auth::Hasher::for_tests();
        Self::new(config, store, fetcher, github, hasher, KekSource::External, setup_token)
    }

    fn setup_token(&self) -> Option<String> {
        self.inner.setup_token.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn finish_setup(&self) {
        *self.inner.setup_token.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub fn router(state: AppState) -> Router {
    let public = Router::new()
        .route("/auth/state", get(auth::auth_state))
        .route("/auth/setup", post(auth::setup))
        .route("/auth/login", post(auth::login));
    let protected = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/password", post(auth::change_password))
        .route("/counters", get(reading::counters))
        .route("/folders", get(feeds::list_folders).post(feeds::create_folder))
        .route("/folders/order", put(feeds::order_folders))
        .route("/folders/{id}", patch(feeds::update_folder).delete(feeds::delete_folder))
        .route("/feeds", get(feeds::list_feeds).post(feeds::create_feed))
        .route("/feeds/discover", post(feeds::discover))
        .route("/feeds/refresh", post(feeds::refresh_all))
        .route("/feeds/bulk", patch(feeds::update_many))
        .route("/feeds/bulk/delete", post(feeds::delete_many))
        .route("/feeds/bulk/refresh", post(feeds::refresh_many))
        .route("/feeds/{id}", get(feeds::get_feed).patch(feeds::update_feed).delete(feeds::delete_feed))
        .route("/feeds/{id}/refresh", post(feeds::refresh_feed))
        .route("/feeds/{id}/test", post(feeds::test_feed))
        .route("/feeds/{id}/icon", get(feeds::feed_icon))
        .route("/filtered", get(feeds::list_filtered))
        .route("/filtered/delete", post(feeds::delete_filtered))
        .route("/entries", get(reading::list_entries))
        .route("/entries/mark-read", post(reading::mark_read))
        .route("/entries/{id}", get(reading::get_entry).patch(reading::update_entry))
        .route("/entries/{id}/fulltext", post(reading::fetch_fulltext))
        .route("/proxies", get(admin::list_proxies).post(admin::create_proxy))
        .route("/proxies/{id}", patch(admin::update_proxy).delete(admin::delete_proxy))
        .route("/proxies/{id}/test", post(admin::test_proxy))
        .route("/github/token", get(github::get_token).put(github::put_token).delete(github::delete_token))
        .route("/github/repos", post(github::add_repo))
        .route("/nodeseek/feeds", post(nodeseek::add_feed))
        .route("/collections", get(collections::list).post(collections::create))
        .route("/collections/{id}", get(collections::get).patch(collections::update).delete(collections::delete))
        .route("/settings", get(admin::get_settings).patch(admin::update_settings))
        .route("/opml/export", get(feeds::export_opml))
        .route("/opml/import", post(feeds::import_opml).layer(DefaultBodyLimit::max(crate::opml::MAX_BYTES)))
        .route("/system/status", get(admin::system_status))
        .route("/system/backup", post(admin::backup))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::require_session));
    let api = public
        .merge(protected)
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(MAX_JSON_BODY))
        .layer(middleware::from_fn_with_state(state.clone(), auth::origin_guard));

    Router::new()
        .route("/healthz", get(healthz))
        .nest("/api/v1", api)
        // Public collections; any other `/p/` path is a 404 (static_files).
        .route("/p/{slug}", get(public::page))
        .route("/p/{slug}/{file}", get(public::file))
        .fallback(static_files::serve)
        .layer(middleware::from_fn_with_state(state.clone(), security::headers))
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

/// JSON error body `{"error": {"code", "message"}}`.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: Cow<'static, str>,
    retry_after: Option<i64>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<Cow<'static, str>>) -> Self {
        Self { status, code, message: message.into(), retry_after: None }
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "not found")
    }

    /// 422: well-formed but semantically invalid input.
    pub fn invalid(code: &'static str, message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
    }

    pub fn conflict(code: &'static str, message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub fn rate_limited(code: &'static str, message: impl Into<Cow<'static, str>>, retry_after: i64) -> Self {
        Self { retry_after: Some(retry_after.max(1)), ..Self::new(StatusCode::TOO_MANY_REQUESTS, code, message) }
    }

    pub fn too_many_attempts(retry_after: i64) -> Self {
        Self {
            retry_after: Some(retry_after.max(1)),
            ..Self::new(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts", "too many failed attempts; try again later")
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        tracing::error!(error = %format!("{err:#}"), "request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({ "error": { "code": self.code, "message": self.message } });
        let mut res = (self.status, Json(body)).into_response();
        if let Some(secs) = self.retry_after {
            res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        res
    }
}

/// `Json<T>` whose rejections are [`ApiError`]s.
pub struct ApiJson<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(e) => Err(ApiError::new(StatusCode::BAD_REQUEST, "bad_request", e.body_text())),
        }
    }
}

/// `Query<T>` whose rejections are [`ApiError`]s.
pub struct ApiQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(Self(v)),
            Err(e) => Err(ApiError::new(StatusCode::BAD_REQUEST, "bad_request", e.body_text())),
        }
    }
}

async fn api_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, header};

    async fn send(uri: &str, accept: &str) -> Response {
        send_as(Method::GET, uri, accept, &[]).await
    }

    async fn send_as(method: Method, uri: &str, accept: &str, vars: &[(&str, &str)]) -> Response {
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let http = crate::safehttp::SafeHttp::for_tests(Default::default(), Default::default(), &[]);
        let app = router(AppState::for_tests(dir.path(), vars, http, None).await);
        let req = Request::builder().method(method).uri(uri).header(header::ACCEPT, accept).body(Body::empty());
        app.oneshot(req.unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn healthz_ok_with_security_headers() {
        let res = send("/healthz", "*/*").await;
        assert_eq!(res.status(), StatusCode::OK);
        let h = res.headers();
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["referrer-policy"], "no-referrer");
        assert!(h["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"));
        assert!(h.get("strict-transport-security").is_none(), "no HSTS over http");
    }

    #[tokio::test]
    async fn api_status_and_404() {
        let res = send("/api/v1/auth/state", "application/json").await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["cache-control"], "no-store");
        let res = send("/api/v1/system/status", "application/json").await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        let res = send("/api/v1/nope", "application/json").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn public_namespace_is_never_the_spa() {
        for path in ["/p/", "/p/anything", "/p/anything/feed.xml", "/p/a/b/c", "/p/no-such-collection"] {
            let res = send(path, "text/html").await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let res = send("/p/style.css", "text/css").await;
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers()["content-security-policy"].to_str().unwrap().starts_with("default-src 'none'"));
    }

    #[tokio::test]
    async fn non_html_unknown_path_is_404() {
        let res = send("/favicon.ico", "image/*").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(send("/foo.json", "*/*").await.status(), StatusCode::NOT_FOUND);
        assert_eq!(send("/index.html.br", "text/html").await.status(), StatusCode::NOT_FOUND);
    }

    /// `curl http://host/` (`Accept: */*`) gets the app, not a 404.
    #[tokio::test]
    async fn root_is_the_app_for_any_client() {
        let res = send("/", "*/*").await;
        // Without a frontend build (CI's Rust jobs) the shell is missing, and says so.
        let built = static_files_built();
        let want = if built { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
        assert_eq!(res.status(), want);
    }

    fn static_files_built() -> bool {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/dist/index.html").exists()
    }

    #[tokio::test]
    async fn static_files_answer_get_and_head_only() {
        let res = send_as(Method::POST, "/", "*/*", &[]).await;
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(res.headers()[header::ALLOW], "GET, HEAD");
        assert_eq!(res.headers()["x-content-type-options"], "nosniff", "security headers on every answer");
        assert_eq!(
            send_as(Method::DELETE, "/settings", "text/html", &[]).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[tokio::test]
    async fn hsts_over_https() {
        let vars = [("NANORSS_BASE_URL", "https://rss.example.com")];
        for path in ["/healthz", "/api/v1/auth/state", "/p/style.css"] {
            let res = send_as(Method::GET, path, "*/*", &vars).await;
            assert_eq!(res.headers()[header::STRICT_TRANSPORT_SECURITY], "max-age=31536000", "{path}");
        }
    }
}
