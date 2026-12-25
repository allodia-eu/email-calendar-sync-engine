//! Which addresses a request may go to.
//!
//! Discovery follows URLs that a stranger's server wrote, and the token endpoint is one of them. On
//! a person's own machine that is no more than any web page can do. On a server it is a way into
//! the network the server stands in, so such a host sets [`AddressPolicy::PublicOnly`]. Whatever
//! the policy, a document from elsewhere never leads to an address or a name that is this machine's
//! as written ([`names_this_machine`], in `hops.rs`). A name that only resolves to this machine is
//! refused by [`AddressPolicy::PublicOnly`] alone.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// The addresses the requests of this crate may connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressPolicy {
    /// Any: for an app on a person's own device, where a mail server on the office network is as
    /// good as any other.
    Any,
    /// Public addresses only: for a server, which must not be sent into its own network. Private,
    /// link-local, shared, loopback and reserved ranges are refused, after the name is looked up,
    /// so a name that resolves to one is refused as well.
    ///
    /// The environment's proxy settings are ignored, since a proxy would look the name up itself.
    /// A host whose way out is a proxy uses [`Any`](Self::Any) and has the proxy refuse.
    PublicOnly,
}

impl AddressPolicy {
    /// Whether the host of `url` is admitted as written. A name is judged again by what it
    /// resolves to.
    pub(crate) fn admits(self, url: &url::Url) -> bool {
        if self == Self::Any {
            return true;
        }
        match url.host() {
            Some(url::Host::Ipv4(address)) => is_public(address.into()),
            Some(url::Host::Ipv6(address)) => is_public(address.into()),
            Some(url::Host::Domain(_)) => !names_this_machine(url),
            None => false,
        }
    }

    /// `builder` with this policy on every connection it makes.
    pub(crate) fn applied(self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        match self {
            Self::Any => builder,
            Self::PublicOnly => builder.no_proxy().dns_resolver(PublicNames),
        }
    }
}

/// Looks a name up and keeps its public addresses.
struct PublicNames;

impl Resolve for PublicNames {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public = public(found);
            if public.is_empty() {
                return Err("the name has no public address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn public(found: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    found.filter(|address| is_public(address.ip())).collect()
}

/// Whether `url` leads to the machine it is opened on, however it is written.
pub(crate) fn names_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => is_this_machine(address),
        Some(url::Host::Ipv6(address)) => {
            address.is_loopback()
                || address.is_unspecified()
                || embedded(address).is_some_and(is_this_machine)
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            // RFC 6761 §6.3: `localhost` and every name below it.
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

fn is_this_machine(address: Ipv4Addr) -> bool {
    address.is_loopback() || address.octets()[0] == 0
}

/// Whether `address` is one the public internet routes (the IANA special-purpose registries).
fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_documentation()
        // Shared between carrier and customer.
        || (a == 100 && (64..128).contains(&b))
        // Protocol assignments, and benchmarking.
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b))
        // Multicast, reserved and broadcast.
        || a >= 224)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    if let Some(address) = embedded(address) {
        return is_public_v4(address);
    }
    let [a, b, ..] = address.segments();
    // Global unicast is all in 2000::/3. Within it, 2001::/23 is for protocols (Teredo among them)
    // and 2001:db8::/32 and 3fff::/20 are for documentation.
    (0x2000..0x4000).contains(&a)
        && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
        && !(a == 0x3fff && b < 0x1000)
}

/// The IPv4 address `address` stands for: a mapped or compatible one, one behind a translator (RFC
/// 6052), or a 6to4 one.
fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let segments = address.segments();
    let from = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        Some(Ipv4Addr::new(a, b, c, d))
    };
    match segments {
        [0, 0, 0, 0, 0, 0 | 0xffff, high, low]
            if !address.is_loopback() && !address.is_unspecified() =>
        {
            from(high, low)
        }
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] | [0x2002, high, low, ..] => from(high, low),
        _ => None,
    }
}

#[cfg(test)]
#[path = "addresses_tests.rs"]
mod tests;
