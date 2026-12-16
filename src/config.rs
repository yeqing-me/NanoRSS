//! Process configuration from `NANORSS_*` environment variables.

use crate::auth::HashStrength;
use crate::safehttp;
use anyhow::{Context, bail};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub const DEFAULT_LISTEN: &str = "0.0.0.0:8080";
pub const DEFAULT_KEK_FILE: &str = "/run/secrets/nanorss_kek";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    /// External base URL without trailing slash, e.g. `https://rss.example.com`.
    pub base_url: String,
    pub log: String,
    pub log_format: LogFormat,
    pub fetch: FetchConfig,
    pub kek_file: PathBuf,
    /// `NANORSS_KEK_FILE` was set explicitly (then it must exist).
    pub kek_file_explicit: bool,
    /// Reverse proxies whose `X-Forwarded-For` is trusted.
    pub trusted_proxies: Vec<safehttp::Cidr>,
    pub password_hash: HashStrength,
}

#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub timeout: Duration,
    pub max_body: usize,
    /// Ports allowed in addition to 80 and 443.
    pub extra_ports: Vec<u16>,
    /// Feeds fetched at the same time, overall and per host.
    pub concurrency: usize,
    pub per_host: usize,
}

impl FetchConfig {
    pub fn policy(&self) -> safehttp::Policy {
        let mut allow_ports = safehttp::DEFAULT_PORTS.to_vec();
        allow_ports.extend(self.extra_ports.iter().filter(|p| !safehttp::DEFAULT_PORTS.contains(p)));
        safehttp::Policy { allow_ports }
    }

    pub fn options(&self) -> safehttp::Options {
        safehttp::Options { timeout: self.timeout, max_body: self.max_body, ..Default::default() }
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let var = |name: &str| get(&format!("NANORSS_{name}")).filter(|v| !v.trim().is_empty());

        let listen = parse_listen(var("LISTEN").as_deref()).map_err(anyhow::Error::msg)?;

        let data_dir = PathBuf::from(var("DATA_DIR").unwrap_or_else(|| "/data".into()));

        let base_url = var("BASE_URL").unwrap_or_else(|| "http://localhost:8080".into());
        let base_url = normalize_base_url(&base_url)?;

        let log = var("LOG").unwrap_or_else(|| "info".into());
        let log_format = match var("LOG_FORMAT").as_deref().map(str::trim) {
            None | Some("text") => LogFormat::Text,
            Some("json") => LogFormat::Json,
            Some(other) => bail!("NANORSS_LOG_FORMAT must be `text` or `json`, got `{other}`"),
        };

        let timeout = match var("FETCH_TIMEOUT") {
            Some(v) => parse_duration(&v).context("NANORSS_FETCH_TIMEOUT")?,
            None => Duration::from_secs(20),
        };
        if !(Duration::from_secs(1)..=Duration::from_secs(300)).contains(&timeout) {
            bail!("NANORSS_FETCH_TIMEOUT must be between 1s and 300s");
        }
        let max_body = match var("FETCH_MAX_BODY") {
            Some(v) => parse_size(&v).context("NANORSS_FETCH_MAX_BODY")?,
            None => 15 << 20,
        };
        if !(64 << 10..=256 << 20).contains(&max_body) {
            bail!("NANORSS_FETCH_MAX_BODY must be between 64KiB and 256MiB");
        }
        let extra_ports = list(var("FETCH_ALLOW_PORTS"))
            .map(|p| p.parse::<u16>().ok().filter(|p| *p != 0).with_context(|| format!("invalid port `{p}`")))
            .collect::<anyhow::Result<_>>()
            .context("NANORSS_FETCH_ALLOW_PORTS")?;
        let count = |name: &str, default: usize, max: usize| -> anyhow::Result<usize> {
            let Some(v) = var(name) else { return Ok(default) };
            v.trim()
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=max).contains(n))
                .with_context(|| format!("NANORSS_{name} must be a number between 1 and {max}, got `{v}`"))
        };
        let concurrency = count("FETCH_CONCURRENCY", 4, 64)?;
        let per_host = count("FETCH_PER_HOST", 2, 16)?;
        let fetch = FetchConfig { timeout, max_body, extra_ports, concurrency, per_host };

        let kek_raw = var("KEK_FILE");
        let kek_file_explicit = kek_raw.is_some();
        let kek_file = PathBuf::from(kek_raw.unwrap_or_else(|| DEFAULT_KEK_FILE.into()));
        let trusted_proxies = list(var("TRUSTED_PROXIES"))
            .map(|c| c.parse().map_err(anyhow::Error::msg))
            .collect::<anyhow::Result<_>>()
            .context("NANORSS_TRUSTED_PROXIES")?;

        let password_hash = match var("PASSWORD_HASH") {
            None => HashStrength::default(),
            Some(v) => v
                .trim()
                .parse()
                .ok()
                .with_context(|| format!("NANORSS_PASSWORD_HASH must be `standard` or `strong`, got `{v}`"))?,
        };

        Ok(Self {
            listen,
            data_dir,
            base_url,
            log,
            log_format,
            fetch,
            kek_file,
            kek_file_explicit,
            trusted_proxies,
            password_hash,
        })
    }

    /// Defaults plus the given `NANORSS_*` variables.
    #[cfg(test)]
    pub fn for_tests_with(data_dir: &std::path::Path, vars: &[(&str, &str)]) -> Self {
        let dir = data_dir.display().to_string();
        Self::from_lookup(|k| {
            if k == "NANORSS_DATA_DIR" {
                return Some(dir.clone());
            }
            vars.iter().find(|(name, _)| *name == k).map(|(_, v)| (*v).to_owned())
        })
        .unwrap()
    }

    pub fn is_https(&self) -> bool {
        self.base_url.starts_with("https://")
    }

    /// `scheme://host[:port]` of `BASE_URL`, as browsers send it in `Origin`.
    pub fn origin(&self) -> String {
        url::Url::parse(&self.base_url).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
    }
}

/// `NANORSS_LISTEN` (unset, empty or blank: [`DEFAULT_LISTEN`]); shared with `nanorss healthcheck`, which must
/// probe the address the server listens on.
pub fn parse_listen(raw: Option<&str>) -> Result<SocketAddr, String> {
    let raw = raw.map(str::trim).filter(|v| !v.is_empty()).unwrap_or(DEFAULT_LISTEN);
    raw.parse().map_err(|_| format!("NANORSS_LISTEN is not a socket address: {raw}"))
}

fn normalize_base_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .with_context(|| format!("NANORSS_BASE_URL must start with http:// or https://, got `{raw}`"))?;
    let invalid = || anyhow::anyhow!("NANORSS_BASE_URL is not a valid origin/base URL: `{raw}`");
    if rest.is_empty() || rest.contains(['@', '?', '#', ' ', '\\']) {
        return Err(invalid());
    }
    // What a browser makes of it: a host it can reach, a port that exists.
    let url = url::Url::parse(trimmed).map_err(|_| invalid())?;
    if url.host_str().is_none_or(str::is_empty) || url.cannot_be_a_base() {
        return Err(invalid());
    }
    Ok(trimmed.to_string())
}

fn list(raw: Option<String>) -> impl Iterator<Item = String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
}

/// `20s`, `1500ms`, `2m`, or bare seconds.
fn parse_duration(raw: &str) -> anyhow::Result<Duration> {
    let s = raw.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().with_context(|| format!("invalid duration `{raw}`"))?;
    Ok(match unit.trim() {
        "" | "s" => Duration::from_secs(n),
        "ms" => Duration::from_millis(n),
        "m" => Duration::from_secs(n.checked_mul(60).with_context(|| format!("duration `{raw}` is too long"))?),
        _ => bail!("invalid duration `{raw}` (use e.g. 20s, 1500ms, 2m)"),
    })
}

/// `15MiB`, `512KiB`, `1048576` (bytes). `K`/`M`/`KB`/`MB` are read as binary units too.
fn parse_size(raw: &str) -> anyhow::Result<usize> {
    let s = raw.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: usize = num.parse().with_context(|| format!("invalid size `{raw}`"))?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        _ => bail!("invalid size `{raw}` (use e.g. 15MiB, 512KiB)"),
    };
    n.checked_mul(mult).with_context(|| format!("size `{raw}` is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(pairs: &[(&str, &str)]) -> anyhow::Result<Config> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn defaults() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.listen.to_string(), "0.0.0.0:8080");
        assert_eq!(c.base_url, "http://localhost:8080");
        assert!(!c.is_https());
        assert_eq!(c.log_format, LogFormat::Text);
        assert_eq!(c.password_hash, HashStrength::Standard);
        assert_eq!(cfg(&[("NANORSS_PASSWORD_HASH", "strong")]).unwrap().password_hash, HashStrength::Strong);
    }

    #[test]
    fn base_url_validation() {
        assert_eq!(
            cfg(&[("NANORSS_BASE_URL", "https://rss.example.com/")]).unwrap().base_url,
            "https://rss.example.com"
        );
        assert!(cfg(&[("NANORSS_BASE_URL", "ftp://x")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://user@x")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://rss.example.com:99999")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://exa mple.com")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://[::1")]).is_err());
        assert!(cfg(&[("NANORSS_BASE_URL", "https://:443")]).is_err());
        assert_eq!(
            cfg(&[("NANORSS_BASE_URL", " https://example.com/reader/ ")]).unwrap().base_url,
            "https://example.com/reader"
        );
    }

    #[test]
    fn listen_and_log_format_are_trimmed() {
        let c = cfg(&[("NANORSS_LISTEN", " 127.0.0.1:9000 "), ("NANORSS_LOG_FORMAT", " json\n")]).unwrap();
        assert_eq!(c.listen.to_string(), "127.0.0.1:9000");
        assert_eq!(c.log_format, LogFormat::Json);
        assert_eq!(parse_listen(None).unwrap().to_string(), DEFAULT_LISTEN);
        assert_eq!(parse_listen(Some("   ")).unwrap().to_string(), DEFAULT_LISTEN);
        assert!(parse_listen(Some("8080")).is_err());
    }

    #[test]
    fn huge_durations_are_errors_not_overflows() {
        assert!(parse_duration(&format!("{}m", u64::MAX / 2)).is_err());
        assert!(cfg(&[("NANORSS_FETCH_TIMEOUT", "307445734561825861m")]).is_err());
    }

    #[test]
    fn rejects_bad_values() {
        assert!(cfg(&[("NANORSS_LISTEN", "nope")]).is_err());
        assert!(cfg(&[("NANORSS_LOG_FORMAT", "xml")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_TIMEOUT", "0s")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_TIMEOUT", "20h")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_MAX_BODY", "1GiB")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_ALLOW_PORTS", "0")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_ALLOW_PORTS", "70000")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_CONCURRENCY", "0")]).is_err());
        assert!(cfg(&[("NANORSS_FETCH_PER_HOST", "lots")]).is_err());
        assert!(cfg(&[("NANORSS_TRUSTED_PROXIES", "proxy")]).is_err());
        assert!(cfg(&[("NANORSS_PASSWORD_HASH", "weak")]).is_err());
    }

    #[test]
    fn fetch_settings() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.fetch.timeout, Duration::from_secs(20));
        assert_eq!(c.fetch.max_body, 15 << 20);
        assert_eq!(c.fetch.policy().allow_ports, vec![80, 443]);
        assert_eq!((c.fetch.concurrency, c.fetch.per_host), (4, 2));
        assert!(!c.kek_file_explicit && c.trusted_proxies.is_empty());

        let c = cfg(&[
            ("NANORSS_FETCH_TIMEOUT", "1500ms"),
            ("NANORSS_FETCH_MAX_BODY", "512KiB"),
            ("NANORSS_FETCH_ALLOW_PORTS", "8080,443"),
            ("NANORSS_FETCH_CONCURRENCY", "16"),
            ("NANORSS_FETCH_PER_HOST", "1"),
        ])
        .unwrap();
        assert_eq!(c.fetch.timeout, Duration::from_millis(1500));
        assert_eq!(c.fetch.max_body, 512 << 10);
        assert_eq!(c.fetch.policy().allow_ports, vec![80, 443, 8080]);
        assert_eq!((c.fetch.concurrency, c.fetch.per_host), (16, 1));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_size("15MB").unwrap(), 15 << 20);
    }
}
