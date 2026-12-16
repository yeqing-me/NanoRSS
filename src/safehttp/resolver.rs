//! DNS resolution for the outbound client.
//!
//! The client dials the addresses returned here, or hands the first one to a
//! `socks5` proxy, so the resolved address is the used address. An empty
//! answer is an error: reqwest's socks5 path would otherwise send the bare
//! host name to the proxy.

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::{IpAddr, SocketAddr};
#[cfg(test)]
use std::sync::Arc;

#[derive(Clone)]
pub(super) enum Lookup {
    System,
    #[cfg(test)]
    Static(Arc<std::collections::HashMap<String, Vec<IpAddr>>>),
}

impl Lookup {
    /// Static DNS: `("host", "ip[,ip...]")`.
    #[cfg(test)]
    pub(super) fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let map = pairs
            .iter()
            .map(|(host, ips)| (host.to_string(), ips.split(',').map(|ip| ip.parse::<IpAddr>().unwrap()).collect()))
            .collect();
        Self::Static(Arc::new(map))
    }

    async fn ips(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        match self {
            Self::System => Ok(tokio::net::lookup_host((host, 0)).await?.map(|a| a.ip()).collect()),
            #[cfg(test)]
            Self::Static(map) => map
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("no such host {host}"))),
        }
    }
}

#[derive(Clone)]
pub(super) struct Resolver {
    lookup: Lookup,
}

impl Resolver {
    pub(super) fn new(lookup: Lookup) -> Self {
        Self { lookup }
    }

    async fn resolve_ips(&self, host: String) -> Result<Vec<IpAddr>, Box<dyn std::error::Error + Send + Sync>> {
        let ips = match host.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => self.lookup.ips(&host).await?,
        };
        if ips.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("no addresses for {host}")).into());
        }
        Ok(ips)
    }
}

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let this = self.clone();
        let host =
            name.as_str().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
        Box::pin(async move {
            let ips = this.resolve_ips(host).await?;
            let addrs: Addrs = Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}
