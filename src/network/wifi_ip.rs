use crate::model::NetworkAdapterInfo;
use ipconfig::{IfType, OperStatus};
use std::net::IpAddr;

/// Detects active IPv4 network adapters on Windows, prioritizing Wi-Fi (`Ieee80211`).
pub fn detect_local_adapters() -> Vec<NetworkAdapterInfo> {
    let Ok(adapters) = ipconfig::get_adapters() else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for adapter in adapters {
        if adapter.oper_status() != OperStatus::IfOperStatusUp {
            continue;
        }
        if !matches!(
            adapter.if_type(),
            IfType::Ieee80211 | IfType::EthernetCsmacd
        ) {
            continue;
        }

        let desc_lower = adapter.description().to_lowercase();
        let name_lower = adapter.friendly_name().to_lowercase();
        if is_virtual_adapter(&desc_lower, &name_lower) {
            continue;
        }

        let is_wifi = adapter.if_type() == IfType::Ieee80211;
        for ip in adapter.ip_addresses() {
            if let IpAddr::V4(v4) = ip
                && !v4.is_loopback()
                && !v4.is_link_local()
            {
                results.push(NetworkAdapterInfo {
                    name: adapter.friendly_name().to_string(),
                    description: adapter.description().to_string(),
                    ip: v4.to_string(),
                    is_wifi,
                });
            }
        }
    }

    // Put Wi-Fi adapters first, then Ethernet.
    results.sort_by_key(|a| !a.is_wifi);
    results
}

fn is_virtual_adapter(desc_lower: &str, name_lower: &str) -> bool {
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "virtual",
        "hyper-v",
        "vethernet",
        "wsl",
        "vmware",
        "virtualbox",
        "vbox",
        "docker",
        "tailscale",
        "wireguard",
        "openvpn",
        "tap-windows",
        "wintun",
        "loopback",
        "zerotier",
        "hamachi",
    ];
    VIRTUAL_KEYWORDS
        .iter()
        .any(|kw| desc_lower.contains(kw) || name_lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::is_virtual_adapter;

    #[test]
    fn filters_known_virtual_adapters() {
        assert!(is_virtual_adapter(
            "hyper-v virtual ethernet adapter",
            "vethernet (wsl)"
        ));
        assert!(is_virtual_adapter("wireguard tunnel", "wg0"));
        assert!(!is_virtual_adapter(
            "intel(r) wi-fi 6 ax201 160mhz",
            "wi-fi"
        ));
    }
}
