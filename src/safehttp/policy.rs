//! Destination policy: which URLs the fetcher may request.
//!
//! Scheme, length, userinfo and port rules only; destination addresses are
//! not restricted. `Cidr` is shared with the reverse-proxy trust list.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;
use url::Url;

pub const MAX_URL_LEN: usize = 8 * 1024;
pub const DEFAULT_PORTS: &[u16] = &[80, 443];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                prefix_eq(u32::from(net).into(), u32::from(ip).into(), 32, self.prefix)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => prefix_eq(u128::from(net), u128::from(ip), 128, self.prefix),
            _ => false,
        }
    }
}

fn prefix_eq(a: u128, b: u128, bits: u8, prefix: u8) -> bool {
    prefix == 0 || (a ^ b) >> (bits - prefix) == 0
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (ip, prefix) = match s.split_once('/') {
            Some((ip, p)) => (ip, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = ip.parse().map_err(|_| format!("invalid CIDR `{s}`"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p.parse::<u8>().ok().filter(|p| *p <= max).ok_or_else(|| format!("invalid prefix in `{s}`"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// Why a destination was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    Scheme,
    UrlTooLong,
    Userinfo,
    NoHost,
    Port(u16),
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scheme => f.write_str("only http and https URLs are allowed"),
            Self::UrlTooLong => write!(f, "URL longer than {MAX_URL_LEN} bytes"),
            Self::Userinfo => f.write_str("credentials in URLs are not allowed"),
            Self::NoHost => f.write_str("URL has no host"),
            Self::Port(p) => write!(f, "port {p} is not allowed (see NANORSS_FETCH_ALLOW_PORTS)"),
        }
    }
}

impl std::error::Error for Denied {}

#[derive(Debug, Clone)]
pub struct Policy {
    pub allow_ports: Vec<u16>,
}

impl Default for Policy {
    fn default() -> Self {
        Self { allow_ports: DEFAULT_PORTS.to_vec() }
    }
}

impl Policy {
    /// Static URL checks. Host names are resolved by the client's resolver.
    pub fn check_url(&self, url: &Url) -> Result<(), Denied> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Denied::Scheme);
        }
        if url.as_str().len() > MAX_URL_LEN {
            return Err(Denied::UrlTooLong);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Denied::Userinfo);
        }
        if url.host().is_none() {
            return Err(Denied::NoHost);
        }
        let port = url.port_or_known_default().ok_or(Denied::NoHost)?;
        if !self.allow_ports.contains(&port) {
            return Err(Denied::Port(port));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_parsing() {
        assert_eq!("10.0.0.0/8".parse::<Cidr>().unwrap().to_string(), "10.0.0.0/8");
        assert_eq!("::1".parse::<Cidr>().unwrap().to_string(), "::1/128");
        assert!("10.0.0.0/33".parse::<Cidr>().is_err());
        assert!("nope/8".parse::<Cidr>().is_err());
        assert!("0.0.0.0/0".parse::<Cidr>().unwrap().contains("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn url_checks() {
        let p = Policy::default();
        let check = |s: &str| p.check_url(&Url::parse(s).unwrap());
        assert!(check("https://example.com/feed.xml").is_ok());
        assert!(check("http://example.com:80/").is_ok());
        assert!(check("http://127.0.0.1/").is_ok());
        assert!(check("http://[::1]/").is_ok());
        assert!(check("http://localhost/").is_ok());
        assert!(check("http://198.18.0.77/").is_ok());
        assert!(check("http://169.254.169.254/latest/meta-data/").is_ok());
        assert_eq!(check("ftp://example.com/"), Err(Denied::Scheme));
        assert_eq!(check("file:///etc/passwd"), Err(Denied::Scheme));
        assert_eq!(check("https://u:p@example.com/"), Err(Denied::Userinfo));
        assert_eq!(check("https://example.com:8443/"), Err(Denied::Port(8443)));
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(check(&long), Err(Denied::UrlTooLong));
    }
}
