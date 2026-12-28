//! Read local interfaces only. No route probes, DNS or external address lookup.
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};

#[tauri::command]
pub async fn local_lan_addresses(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    crate::runtime::blocking(move || {
        let status = crate::network::manage(&app, serde_json::json!({"op":"status"}))?;
        let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
        Ok(candidates(
            status["listen"].as_str(),
            interfaces
                .iter()
                .filter(|interface| interface.is_oper_up())
                .map(|interface| (interface.name.as_str(), interface.ip(), interface.is_p2p())),
        ))
    })
    .await
}

fn candidates<'a>(
    listen: Option<&str>,
    interfaces: impl IntoIterator<Item = (&'a str, IpAddr, bool)>,
) -> Vec<String> {
    let listener = match listen.and_then(|value| value.parse().ok()) {
        Some(SocketAddr::V4(addr)) => addr,
        Some(SocketAddr::V6(_)) => return Vec::new(),
        None => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 42424),
    };
    let mut ranked = Vec::new();
    for (name, ip, point_to_point) in interfaces {
        let IpAddr::V4(ip) = ip else { continue };
        if ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_multicast()
            || ip.is_broadcast()
            || (!listener.ip().is_unspecified() && *listener.ip() != ip)
        {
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
                "vethernet",
                "vbox",
                "vmnet",
                "vmware",
                "virtualbox",
                "awdl",
                "llw",
                "zt",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        ranked.push((virtual_link, !ip.is_private(), ip));
    }
    ranked.sort_unstable();
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter(|&(_, _, ip)| seen.insert(ip))
        .map(|(_, _, ip)| SocketAddrV4::new(ip, listener.port()).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_private_lan_then_other_physical_links_and_deduplicates() {
        let interfaces = [
            ("utun3", "10.0.0.3", false),
            ("eth0", "203.0.113.9", false),
            ("vEthernet (WSL)", "172.18.0.1", false),
            ("en0", "192.168.1.87", false),
            ("vpn", "10.0.0.2", true),
            ("docker0", "172.17.0.1", false),
            ("bridge0", "192.168.1.87", false),
            ("en1", "172.31.0.5", false),
            ("wlan0", "10.1.1.1", false),
        ]
        .map(|(name, ip, p2p)| (name, ip.parse().unwrap(), p2p));
        assert_eq!(
            candidates(Some("0.0.0.0:54321"), interfaces),
            [
                "10.1.1.1:54321",
                "172.31.0.5:54321",
                "192.168.1.87:54321",
                "203.0.113.9:54321",
                "10.0.0.2:54321",
                "10.0.0.3:54321",
                "172.17.0.1:54321",
                "172.18.0.1:54321",
            ]
        );
        assert_eq!(
            candidates(Some("192.168.1.87:50001"), interfaces),
            ["192.168.1.87:50001"]
        );
        assert!(candidates(Some("127.0.0.1:42424"), interfaces).is_empty());
        assert!(candidates(Some("[::]:42424"), interfaces).is_empty());
    }

    #[test]
    fn omits_unusable_addresses_and_defaults_to_the_network_port() {
        let interfaces = [
            "0.0.0.0",
            "127.0.0.2",
            "169.254.1.7",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fe80::1",
            "192.168.0.1",
        ]
        .map(|ip| ("eth0", ip.parse().unwrap(), false));
        assert_eq!(candidates(None, interfaces), ["192.168.0.1:42424"]);
        assert!(candidates(None, []).is_empty());
    }
}
