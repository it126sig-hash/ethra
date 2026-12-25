use serde::Serialize;

/// A Wi-Fi network returned by the Windows WLAN API.
#[derive(Clone, Serialize)]
pub struct WifiNetwork {
    pub ssid: String,
    /// Signal quality, 0-100.
    pub signal: u32,
    /// "open", "wep", "wpa", "wpa2", "wpa3", "owe", "enterprise" or "other".
    pub security: &'static str,
    pub connected: bool,
    /// Windows has a saved profile for it, so it connects without a password.
    pub saved: bool,
}

/// Wi-Fi scan results and the host's current network metadata.
#[derive(Clone, Serialize)]
pub struct WifiNetworkList {
    pub networks: Vec<WifiNetwork>,
    /// Windows refused to list networks because location access is off for
    /// desktop apps (required for Wi-Fi scans since Windows 11 24H2).
    pub location_denied: bool,
    pub local_ip: Option<String>,
    pub vpn_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{WifiNetwork, WifiNetworkList};

    #[test]
    fn wifi_network_list_preserves_serialized_fields_and_nullable_options() {
        let list = WifiNetworkList {
            networks: vec![WifiNetwork {
                ssid: "Bloom Wi-Fi".into(),
                signal: 87,
                security: "wpa2",
                connected: true,
                saved: false,
            }],
            location_denied: false,
            local_ip: None,
            vpn_name: None,
        };

        assert_eq!(
            serde_json::to_value(list).unwrap(),
            serde_json::json!({
                "networks": [{
                    "ssid": "Bloom Wi-Fi",
                    "signal": 87,
                    "security": "wpa2",
                    "connected": true,
                    "saved": false
                }],
                "location_denied": false,
                "local_ip": null,
                "vpn_name": null
            })
        );
    }
}
