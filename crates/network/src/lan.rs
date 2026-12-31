//! Local IPv4 candidates come from the OS, without a route probe or DNS query.
use anyhow::{ensure, Context, Result};
use if_addrs::{IfAddr, Ifv4Addr};
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

pub const DEFAULT_PORT: u16 = 42424;

pub(crate) struct LocalLink {
    addr: Ifv4Addr,
    virtual_link: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AddressTier {
    DirectPhysicalLan,
    Other,
    VirtualTunnel,
    Loopback,
}

fn ranked(interfaces: impl IntoIterator<Item = (String, Ifv4Addr, bool)>) -> Vec<LocalLink> {
    let mut links = Vec::new();
    for (name, mut addr, point_to_point) in interfaces {
        let ip = addr.ip;
        if ip.is_loopback() || ip.is_link_local() || !unicast(ip.into()) {
            continue;
        }
        let name = name.to_ascii_lowercase();
        let virtual_link = point_to_point
            || [
                "utun",
                "tun",
                "tap",
                "ppp",
                "wg",
                "tailscale",
                "docker",
                "br-",
                "bridge",
                "virbr",
                "veth",
                "vbox",
                "vmnet",
                "vmenet",
                "vmware",
                "virtualbox",
                "awdl",
                "llw",
                "zt",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        // A /31 or /32 has no directed broadcast. Some platforms omit the
        // broadcast field even when they supply a usable subnet mask.
        addr.broadcast = if !point_to_point && (1..=30).contains(&addr.prefixlen) {
            Some(ip | !addr.netmask)
        } else {
            None
        };
        links.push(LocalLink { addr, virtual_link });
    }
    links
        .sort_unstable_by_key(|link| (link.virtual_link, !link.addr.ip.is_private(), link.addr.ip));
    links
}

pub(crate) fn local_links() -> Vec<LocalLink> {
    ranked(
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|iface| iface.is_oper_up())
            .filter_map(|iface| match iface.addr {
                IfAddr::V4(addr) => Some((iface.name, addr, iface.is_p2p)),
                IfAddr::V6(_) => None,
            }),
    )
}

fn unique_addresses(links: Vec<LocalLink>) -> Vec<Ifv4Addr> {
    let mut seen = HashSet::new();
    links
        .into_iter()
        .map(|link| link.addr)
        .filter(|a| seen.insert(a.ip))
        .collect()
}

pub(crate) fn interfaces() -> Vec<Ifv4Addr> {
    unique_addresses(local_links())
}

pub(crate) fn address_tier_with_links(addr: IpAddr, links: &[LocalLink]) -> AddressTier {
    let addr = addr.to_canonical();
    if addr.is_loopback() {
        return AddressTier::Loopback;
    }
    let IpAddr::V4(ip) = addr else {
        return AddressTier::Other;
    };
    if ip.is_link_local() || !unicast(addr) {
        return AddressTier::Other;
    }
    let mut tier = AddressTier::Other;
    for link in links {
        let mask = link.addr.netmask;
        if ip & mask == link.addr.ip & mask {
            if !link.virtual_link {
                return AddressTier::DirectPhysicalLan;
            }
            tier = AddressTier::VirtualTunnel;
        }
    }
    tier
}

pub(crate) fn address_tier(addr: IpAddr) -> AddressTier {
    address_tier_with_links(addr, &local_links())
}

pub fn invitation_address(listen: SocketAddr) -> SocketAddr {
    if listen.is_ipv4() && listen.ip().is_unspecified() {
        if let Some(link) = interfaces().first() {
            return (link.ip, listen.port()).into();
        }
    }
    listen
}

pub(crate) fn unicast(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
}

/// Only an explicitly entered host name may cause a DNS lookup. QR candidates
/// and discovery data are always handled as literal addresses.
pub async fn resolve_ipv4(input: &str) -> Result<SocketAddr> {
    let (host, port) = match input.split_once(':') {
        Some((host, port)) => {
            ensure!(
                !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()),
                "invalid_address"
            );
            (host, port.parse::<u16>().ok().context("invalid_address")?)
        }
        None => (input, DEFAULT_PORT),
    };
    ensure!(
        port != 0
            && host.len() <= 253
            && host.split('.').all(|part| {
                !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }),
        "invalid_address"
    );
    let address = if let Ok(ip) = host.parse::<Ipv4Addr>() {
        (ip, port).into()
    } else {
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host, port)),
        )
        .await??
        .find(|addr| addr.is_ipv4() && unicast(addr.ip()))
        .context("invalid_address")?
    };
    ensure!(unicast(address.ip()), "invalid_address");
    Ok(address)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn link(name: &str, ip: &str, prefixlen: u8) -> (String, Ifv4Addr, bool) {
        (
            name.into(),
            Ifv4Addr {
                ip: ip.parse().unwrap(),
                netmask: Ipv4Addr::from(
                    u32::MAX.checked_shl(32 - u32::from(prefixlen)).unwrap_or(0),
                ),
                prefixlen,
                broadcast: None,
            },
            false,
        )
    }

    pub(crate) fn test_links() -> Vec<LocalLink> {
        ranked([
            link("en0", "192.168.1.3", 24),
            link("utun5", "192.168.8.2", 24),
        ])
    }

    #[test]
    fn local_subnets_distinguish_physical_tunnels_routed_and_loopback() {
        use AddressTier::*;
        let links = test_links();
        for (ip, expected) in [
            ("192.168.1.254", DirectPhysicalLan),
            ("192.168.8.66", VirtualTunnel),
            ("192.168.2.1", Other),
            ("2001:db8::1", Other),
            ("127.0.0.1", Loopback),
            ("::1", Loopback),
        ] {
            assert_eq!(
                address_tier_with_links(ip.parse().unwrap(), &links),
                expected,
                "{ip}"
            );
        }
    }

    #[test]
    fn physical_match_wins_even_after_an_overlapping_tunnel() {
        use AddressTier::*;
        let mut links = ranked([link("en0", "192.168.1.3", 32), link("wg0", "10.1.1.1", 0)]);
        links.reverse();
        let tier = |ip: &str| address_tier_with_links(ip.parse().unwrap(), &links);
        assert_eq!(tier("192.168.1.3"), DirectPhysicalLan);
        assert_eq!(tier("192.168.1.4"), VirtualTunnel);
        assert_eq!(tier("169.254.1.2"), Other);
        assert_eq!(tier("127.0.0.1"), Loopback);
    }

    #[test]
    fn prefers_physical_private_links_and_omits_unusable_or_duplicate_ips() {
        let input = [
            ("utun1", "10.0.0.1", false),
            ("vmenet0", "10.0.0.2", false),
            ("vpn", "10.0.0.3", true),
            ("en0", "192.168.7.3", false),
            ("bridge0", "192.168.7.3", false),
            ("eth0", "203.0.113.1", false),
            ("wlan0", "10.1.2.3", false),
            ("lo", "127.0.0.1", false),
            ("en1", "169.254.4.1", false),
            ("en2", "0.0.0.0", false),
            ("en3", "255.255.255.255", false),
            ("en4", "224.0.0.1", false),
        ];
        let links = unique_addresses(ranked(input.map(|(name, ip, p2p)| {
            let (name, addr, _) = link(name, ip, 24);
            (name, addr, p2p)
        })));
        assert_eq!(
            links.iter().map(|a| a.ip.to_string()).collect::<Vec<_>>(),
            [
                "10.1.2.3",
                "192.168.7.3",
                "203.0.113.1",
                "10.0.0.1",
                "10.0.0.2",
                "10.0.0.3"
            ]
        );
        assert_eq!(links[0].broadcast, Some(Ipv4Addr::new(10, 1, 2, 255)));
        assert!(links.last().unwrap().broadcast.is_none());
        for s in ["127.0.0.1:9999", "192.0.2.6:9000", "[::]:42424"] {
            let addr = s.parse().unwrap();
            assert_eq!(invitation_address(addr), addr);
        }
    }
}
