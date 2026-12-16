//! Outbound HTTP for feed fetching (docs/design.md §5.4).
//!
//! * Every URL — the initial one and each redirect hop — passes
//!   [`Policy::check_url`].
//! * Host names are resolved by [`resolver::Resolver`] and the resolved
//!   addresses are dialled (direct route) or handed to a `socks5` proxy.
//! * `http`, `https` and `socks5h` proxies resolve target names themselves.
//! * A failing proxy is an error. There is never a silent direct fallback.
//! * Redirects are followed manually (at most [`MAX_REDIRECTS`]), within one
//!   deadline for the whole chain; request headers but `Accept` and
//!   `User-Agent` are dropped once a hop leaves the original origin. The
//!   decompressed body is capped while streaming.

mod policy;
mod resolver;
#[cfg(test)]
mod tests;
pub mod ua;

pub use policy::{Cidr, DEFAULT_PORTS, Denied, MAX_URL_LEN, Policy};

use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode};
use resolver::{Lookup, Resolver};
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

pub const MAX_REDIRECTS: usize = 3;
/// Body kept of an error response (not 2xx): enough for a message, never enough to hide its status behind
/// [`Error::BodyTooLarge`].
const ERROR_BODY: usize = 64 << 10;
/// Most memory reserved up front from a `Content-Length`, which the server may not honour.
const INITIAL_CAPACITY: usize = 64 << 10;
/// Idle connections kept per host by the opt-in reusing client (NodeSeek's batch of same-host pages).
const REUSE_IDLE_PER_HOST: usize = 4;

#[derive(Debug, Clone)]
pub struct Options {
    pub connect_timeout: Duration,
    /// Whole request, body included.
    pub timeout: Duration,
    /// Limit on the decompressed body.
    pub max_body: usize,
    /// Sent unless the request names its own (`Request::user_agent`).
    pub user_agent: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            timeout: Duration::from_secs(20),
            max_body: 15 << 20,
            user_agent: ua::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyScheme {
    Http,
    Https,
    Socks5,
    Socks5h,
}

impl ProxyScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
            Self::Socks5h => "socks5h",
        }
    }
}

impl FromStr for ProxyScheme {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "http" => Self::Http,
            "https" => Self::Https,
            "socks5" => Self::Socks5,
            "socks5h" => Self::Socks5h,
            other => return Err(format!("unknown proxy scheme `{other}`")),
        })
    }
}

/// A named proxy (row of the `proxies` table, password already decrypted).
#[derive(Clone)]
pub struct ProxySpec {
    pub id: i64,
    /// Cache key together with `id`: editing a proxy rebuilds its client.
    pub updated_at: i64,
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl fmt::Debug for ProxySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxySpec")
            .field("id", &self.id)
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Route<'a> {
    Direct,
    Proxy(&'a ProxySpec),
}

#[derive(Debug, Clone)]
pub struct Request {
    pub url: Url,
    /// Extra headers (conditional GET, Accept, Authorization, ...). All of
    /// them but `Accept` are dropped as soon as a redirect leaves the original
    /// origin.
    pub headers: HeaderMap,
    /// Sent instead of the default `User-Agent`. Unlike `headers` it is kept
    /// across origins: it says who is asking and is no secret.
    pub user_agent: Option<HeaderValue>,
    /// A tighter body limit than [`Options::max_body`] for this request: what the caller will look at, so a large
    /// answer is never held in memory in full.
    pub max_body: Option<usize>,
    /// Keep the first `max_body` bytes instead of failing when the body is longer.
    pub truncate: bool,
}

impl Request {
    pub fn get(url: Url) -> Self {
        Self { url, headers: HeaderMap::new(), user_agent: None, max_body: None, truncate: false }
    }

    /// Use this `User-Agent`. `None`, or a value no header can carry, keeps
    /// what is already chosen.
    pub fn with_user_agent(mut self, ua: Option<&str>) -> Self {
        if let Some(value) = ua.and_then(|u| HeaderValue::from_str(u).ok()) {
            self.user_agent = Some(value);
        }
        self
    }

    /// Fail once the body is longer than `limit` bytes.
    pub fn with_max_body(mut self, limit: usize) -> Self {
        self.max_body = Some(limit);
        self
    }

    /// Read at most `limit` bytes of the body and stop there.
    pub fn truncated_at(mut self, limit: usize) -> Self {
        self.max_body = Some(limit);
        self.truncate = true;
        self
    }
}

#[derive(Debug)]
pub struct Fetched {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// URL of the final response, after redirects.
    pub url: Url,
    /// At least one redirect was followed and every hop was 301/308.
    pub permanent_redirect: bool,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum Error {
    Denied(Denied),
    TooManyRedirects,
    BadRedirect,
    BodyTooLarge {
        limit: usize,
    },
    Timeout,
    Proxy(String),
    /// Transport error; the message never contains the request URL.
    Http(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(d) => write!(f, "blocked: {d}"),
            Self::TooManyRedirects => write!(f, "more than {MAX_REDIRECTS} redirects"),
            Self::BadRedirect => f.write_str("redirect without a valid Location"),
            Self::BodyTooLarge { limit } => write!(f, "response body larger than {limit} bytes"),
            Self::Timeout => f.write_str("timed out"),
            Self::Proxy(m) => write!(f, "proxy configuration: {m}"),
            Self::Http(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

pub struct SafeHttp {
    policy: Arc<Policy>,
    opts: Options,
    lookup: Lookup,
    direct: Client,
    /// proxy id -> (updated_at, client)
    proxied: Mutex<HashMap<i64, (i64, Client)>>,
    /// A second client pair that keeps a few idle connections per host for batched same-host fetches.
    reuse_direct: Client,
    reuse_proxied: Mutex<HashMap<i64, (i64, Client)>>,
}

impl SafeHttp {
    pub fn new(policy: Policy, opts: Options) -> Result<Self, Error> {
        Self::with_lookup(policy, opts, Lookup::System)
    }

    fn with_lookup(policy: Policy, opts: Options, lookup: Lookup) -> Result<Self, Error> {
        // reqwest is built with `rustls-no-provider`; ring keeps the binary small.
        // Err only means a provider is already installed.
        // rustls 0.23.48 deprecates the ring provider because it has no post-quantum key
        // exchange; aws-lc-rs would add one at a large cost in binary size and memory
        // (docs/design.md §13). The provider itself is unchanged.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let direct = build_client(&opts, &lookup, None, 0)?;
        let reuse_direct = build_client(&opts, &lookup, None, REUSE_IDLE_PER_HOST)?;
        Ok(Self {
            policy: Arc::new(policy),
            opts,
            lookup,
            direct,
            proxied: Mutex::default(),
            reuse_direct,
            reuse_proxied: Mutex::default(),
        })
    }

    /// Client with static DNS (`("host", "ip[,ip...]")`) for tests.
    #[cfg(test)]
    pub fn for_tests(policy: Policy, opts: Options, hosts: &[(&str, &str)]) -> Self {
        Self::with_lookup(policy, opts, Lookup::from_pairs(hosts)).unwrap()
    }

    /// Static URL check (scheme, length, userinfo, port).
    pub fn check_url(&self, url: &Url) -> Result<(), Denied> {
        self.policy.check_url(url)
    }

    /// Drop the cached client of a deleted proxy.
    pub fn forget_proxy(&self, id: i64) {
        self.proxied.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        self.reuse_proxied.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }

    fn client(&self, route: Route<'_>, reuse: bool) -> Result<Client, Error> {
        let Route::Proxy(spec) = route else {
            return Ok(if reuse { self.reuse_direct.clone() } else { self.direct.clone() });
        };
        let (cache, idle) = if reuse { (&self.reuse_proxied, REUSE_IDLE_PER_HOST) } else { (&self.proxied, 0) };
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((version, client)) = cache.get(&spec.id)
            && *version == spec.updated_at
        {
            return Ok(client.clone());
        }
        let client = build_client(&self.opts, &self.lookup, Some(spec), idle)?;
        cache.insert(spec.id, (spec.updated_at, client.clone()));
        Ok(client)
    }

    /// One request and its redirects, all within [`Options::timeout`].
    pub async fn get(&self, route: Route<'_>, req: Request) -> Result<Fetched, Error> {
        self.get_with(route, req, false).await
    }

    /// Like [`Self::get`], but keeps up to [`REUSE_IDLE_PER_HOST`] idle connections per host so a batch of
    /// same-host pages does not pay a fresh TLS handshake for every page.
    pub async fn get_reusing(&self, route: Route<'_>, req: Request) -> Result<Fetched, Error> {
        self.get_with(route, req, true).await
    }

    async fn get_with(&self, route: Route<'_>, req: Request, reuse: bool) -> Result<Fetched, Error> {
        let deadline = tokio::time::Instant::now() + self.opts.timeout;
        tokio::time::timeout_at(deadline, self.follow(route, req, reuse)).await.map_err(|_| Error::Timeout)?
    }

    async fn follow(&self, route: Route<'_>, req: Request, reuse: bool) -> Result<Fetched, Error> {
        let client = self.client(route, reuse)?;
        let origin = req.url.origin();
        let mut url = req.url;
        let mut extra = req.headers;
        // A `User-Agent` on the request replaces the client's default one.
        let user_agent = req.user_agent;
        let limit = req.max_body.map_or(self.opts.max_body, |l| l.min(self.opts.max_body));
        if let Some(ua) = &user_agent {
            extra.insert(header::USER_AGENT, ua.clone());
        }
        let mut hops = 0;
        let mut permanent = true;
        loop {
            self.policy.check_url(&url).map_err(Error::Denied)?;
            let resp = client.get(url.clone()).headers(extra.clone()).send().await.map_err(classify)?;
            let status = resp.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                if hops == MAX_REDIRECTS {
                    return Err(Error::TooManyRedirects);
                }
                let mut next = resp
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|loc| url.join(loc).ok())
                    .ok_or(Error::BadRedirect)?;
                // A fragment is the client's business: never sent, and never part of a URL we store.
                next.set_fragment(None);
                permanent &= matches!(status.as_u16(), 301 | 308);
                if next.origin() != origin {
                    // Credentials, validators and cookies belong to the first origin. What we accept and who is
                    // asking are no secret, and the same on every hop.
                    let accept = extra.remove(header::ACCEPT);
                    extra.clear();
                    if let Some(a) = accept {
                        extra.insert(header::ACCEPT, a);
                    }
                    if let Some(ua) = &user_agent {
                        extra.insert(header::USER_AGENT, ua.clone());
                    }
                }
                url = next;
                hops += 1;
                continue;
            }
            let headers = resp.headers().clone();
            // An error page is read only as far as a message goes: a long 429 or 503 must still say so.
            let body = if status.is_success() {
                read_capped(resp, limit, req.truncate).await?
            } else {
                read_capped(resp, limit.min(ERROR_BODY), true).await?
            };
            return Ok(Fetched { status, headers, url, permanent_redirect: hops > 0 && permanent, body });
        }
    }
}

fn build_client(
    opts: &Options,
    lookup: &Lookup,
    proxy: Option<&ProxySpec>,
    idle_per_host: usize,
) -> Result<Client, Error> {
    let resolver = Resolver::new(lookup.clone());
    // `no_proxy` first: it clears system/env proxies; `proxy` below re-adds ours.
    let mut builder = Client::builder()
        .no_proxy()
        .dns_resolver(resolver)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(opts.connect_timeout)
        .timeout(opts.timeout)
        .user_agent(opts.user_agent.clone())
        .http1_only()
        // Ordinary feed fetches keep no idle connections (about 3 MiB over 40 hosts in the load test); the
        // reusing client below opts in for same-host batches.
        .pool_max_idle_per_host(idle_per_host);
    if let Some(p) = proxy {
        let host = if p.host.contains(':') { format!("[{}]", p.host) } else { p.host.clone() };
        let mut px = reqwest::Proxy::all(format!("{}://{host}:{}", p.scheme.as_str(), p.port))
            .map_err(|e| Error::Proxy(error_chain(&e)))?;
        // A password alone is still a credential (an empty user name).
        if p.username.is_some() || p.password.is_some() {
            px = px.basic_auth(p.username.as_deref().unwrap_or_default(), p.password.as_deref().unwrap_or_default());
        }
        builder = builder.proxy(px);
    }
    builder.build().map_err(|e| Error::Http(error_chain(&e)))
}

/// The body, at most `limit` bytes: longer is an error, or with `truncate` the first `limit` bytes.
async fn read_capped(mut resp: reqwest::Response, limit: usize, truncate: bool) -> Result<Vec<u8>, Error> {
    let too_large = Error::BodyTooLarge { limit };
    let declared = resp.content_length().unwrap_or(0);
    if declared > limit as u64 && !truncate {
        return Err(too_large);
    }
    let mut body = Vec::with_capacity(declared.min(limit.min(INITIAL_CAPACITY) as u64) as usize);
    while let Some(chunk) = resp.chunk().await.map_err(classify)? {
        let room = limit - body.len();
        if chunk.len() > room {
            if !truncate {
                return Err(too_large);
            }
            body.extend_from_slice(&chunk[..room]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn classify(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        return Error::Timeout;
    }
    Error::Http(error_chain(&err.without_url()))
}

fn error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(e) = cur {
        let msg = e.to_string();
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        cur = e.source();
    }
    out
}

const SECRET_QUERY_KEYS: &[&str] = &["token", "key", "secret", "password", "passwd", "sig", "code", "auth"];

/// URL for logs: no userinfo or fragment; secret-looking query values masked.
pub fn redact(url: &Url) -> String {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_fragment(None);
    if u.query().is_some() {
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .map(|(k, v)| {
                let lower = k.to_ascii_lowercase();
                let secret = SECRET_QUERY_KEYS.iter().any(|s| lower.contains(s));
                (k.into_owned(), if secret { "REDACTED".to_owned() } else { v.into_owned() })
            })
            .collect();
        u.query_pairs_mut().clear().extend_pairs(pairs);
    }
    u.into()
}
