//! What the sandbox may not reach through PromptScope: this computer's own addresses.
//!
//! PromptScope runs on this computer, so a request it forwards to `127.0.0.1` or `localhost`
//! lands on this computer's own services (databases, dev servers, admin pages). The sandbox
//! reaches this computer only as `host.docker.internal`, on the ports the user opened
//! (`mitm.rs`). Link-local addresses are refused too: cloud machines serve their
//! credentials there (169.254.169.254).
//!
//! Two checks: `refusal` looks at the name and its addresses before a request is forwarded,
//! and `OwnAddressFilter` drops such addresses from every lookup the forwarding client makes,
//! so a name that answers differently the second time cannot get through either.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// This computer (loopback, "any"), or link-local.
pub fn is_own_address(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_local_name(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost")
}

/// Why the sandbox may not reach `host`, or `None` when it may. A name that cannot be looked
/// up here is let through: behind a company proxy, only the proxy may know it.
pub async fn refusal(host: &str, port: u16) -> Option<String> {
    let bare = host.trim_matches(['[', ']']);
    let own = if is_local_name(bare) {
        true
    } else if let Ok(ip) = bare.parse::<IpAddr>() {
        is_own_address(ip)
    } else {
        match tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((bare, port)),
        )
        .await
        {
            Ok(Ok(addrs)) => addrs.into_iter().any(|a| is_own_address(a.ip())),
            _ => false,
        }
    };
    own.then(|| {
        format!(
            "PromptScope: {host} is the user's own computer, which the sandbox may not reach this way. \
             Use host.docker.internal with a port the user opened, or have the user add {host} to the \
             project's local sites (both in PromptScope → Sandbox → Programs on this computer)."
        )
    })
}

/// A resolver that leaves out this computer's own addresses.
pub struct OwnAddressFilter;

impl Resolve for OwnAddressFilter {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if is_local_name(&host) {
                return Err(format!("{host} is this computer").into());
            }
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| !is_own_address(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} has no address outside this computer").into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_own_addresses() {
        for own in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "169.254.169.254",
            "::1",
            "::",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_own_address(own.parse().unwrap()), "{own}");
        }
        for other in ["8.8.8.8", "10.0.0.5", "192.168.65.254", "2606:4700::1"] {
            assert!(!is_own_address(other.parse().unwrap()), "{other}");
        }
    }

    #[tokio::test]
    async fn refuses_this_computer_by_name_and_address() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "app.localhost",
            "127.0.0.1",
            "[::1]",
            "0.0.0.0",
        ] {
            assert!(refusal(host, 80).await.is_some(), "{host}");
        }
        assert!(refusal("10.0.0.5", 80).await.is_none());
        // A name that does not resolve here is left to the company proxy.
        assert!(refusal("no-such-host.invalid", 443).await.is_none());
    }

    #[tokio::test]
    async fn the_resolver_drops_own_addresses() {
        assert!(
            OwnAddressFilter
                .resolve("localhost".parse().unwrap())
                .await
                .is_err()
        );
    }
}
