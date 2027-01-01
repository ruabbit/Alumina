//! Structured Wi-Fi Access Point & Device NIC configuration, strict validators,
//! and explicit classification between simulated attributes and controls that
//! affect actual Guest network traffic.

use serde_json::{Value, json};
use std::net::Ipv4Addr;

pub const DEFAULT_SSID: &str = "ARMv7 Wi-Fi";
pub const DEFAULT_BSSID: &str = "02:00:00:00:00:01";
pub const DEFAULT_RSSI_DBM: i16 = -48;
pub const DEFAULT_CHANNEL: u16 = 1;
pub const DEFAULT_IPV4: [u8; 4] = [10, 0, 2, 15];
pub const DEFAULT_GATEWAY: [u8; 4] = [10, 0, 2, 2];
pub const DEFAULT_SUBNET_MASK: [u8; 4] = [255, 255, 255, 0];
pub const DEFAULT_ROUTER_MAC: &str = "02:00:00:00:02:02";

/// Standard 2.4 GHz and 5 GHz Wi-Fi channels selectable in the UI and validated
/// for custom AP configuration.
pub const VALID_CHANNELS: &[u16] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14,
    36, 40, 44, 48, 52, 56, 60, 64,
    100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    149, 153, 157, 161, 165,
];

/// Controls whether the Guest sees the configurable simulated AP or host macOS
/// Wi-Fi scan names (read-only).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum WifiSourceMode {
    #[default]
    Simulated,
    HostMac,
}

impl WifiSourceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simulated => "simulated",
            Self::HostMac => "host_mac",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Simulated => "Simulated AP",
            Self::HostMac => "Mac Wi-Fi",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "simulated" | "custom" | "virtual" => Some(Self::Simulated),
            "host_mac" | "host" | "mac" => Some(Self::HostMac),
            _ => None,
        }
    }
}

/// 802.11 security type reported in Apple80211 capability/auth queries.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum WifiSecurity {
    #[default]
    Open,
    Wep,
    Wpa,
    Wpa2,
}

impl WifiSecurity {
    pub const ALL: [Self; 4] = [Self::Open, Self::Wep, Self::Wpa, Self::Wpa2];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Wep => "wep",
            Self::Wpa => "wpa",
            Self::Wpa2 => "wpa2",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Wep => "WEP",
            Self::Wpa => "WPA",
            Self::Wpa2 => "WPA2",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" | "none" => Some(Self::Open),
            "wep" => Some(Self::Wep),
            "wpa" | "wpa_psk" | "wpa-psk" => Some(Self::Wpa),
            "wpa2" | "wpa2_psk" | "wpa2-psk" | "rsn" => Some(Self::Wpa2),
            _ => None,
        }
    }

    /// IEEE 802.11 capability info bits: bit 0 = ESS (0x0001), bit 4 = Privacy (0x0010).
    pub fn capability_bits(self) -> u16 {
        match self {
            Self::Open => 0x0001,
            Self::Wep | Self::Wpa | Self::Wpa2 => 0x0011,
        }
    }

    /// Darwin `apple80211_authtype_data` `(authtype_lower, authtype_upper)`.
    pub fn apple80211_auth_types(self) -> (u32, u32) {
        match self {
            Self::Open => (1, 0), // OPEN / NONE
            Self::Wep => (2, 0),  // SHARED / NONE
            Self::Wpa => (1, 2),  // OPEN / WPA_PSK
            Self::Wpa2 => (1, 8), // OPEN / WPA2_PSK
        }
    }

    /// Standard IEEE 802.11 WPA/RSN information element bytes (empty for Open/WEP).
    #[allow(dead_code)]
    pub fn information_element(self) -> &'static [u8] {
        match self {
            Self::Open | Self::Wep => &[],
            // WPA1 Vendor Specific IE (OUI 00:50:F2 type 1, TKIP + PSK)
            Self::Wpa => &[
                0xdd, 22, 0x00, 0x50, 0xf2, 0x01, 0x01, 0x00,
                0x00, 0x50, 0xf2, 0x02, 0x01, 0x00, 0x00, 0x50,
                0xf2, 0x02, 0x01, 0x00, 0x00, 0x50, 0xf2, 0x02,
            ],
            // WPA2 RSN IE (RSN v1, CCMP + PSK)
            Self::Wpa2 => &[
                0x30, 20, 0x01, 0x00,
                0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f,
                0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x02,
                0x00, 0x00,
            ],
        }
    }
}

/// Virtual Wi-Fi association state.
///
/// Traffic impact: `Connected` allows outbound non-loopback Guest traffic and
/// keeps `en0` UP+RUNNING; `Disconnected` and `Searching` drop `en0` link flags
/// and fail outbound non-loopback Guest sockets with `ENETUNREACH` (loopback
/// and inbound host-to-guest SSH/port-forwards stay operational).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum WifiConnectionState {
    #[default]
    Connected,
    Disconnected,
    Searching,
}

impl WifiConnectionState {
    pub const ALL: [Self; 3] = [Self::Connected, Self::Disconnected, Self::Searching];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Searching => "searching",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Disconnected => "Disconnected",
            Self::Searching => "Searching",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "connected" | "associated" | "online" => Some(Self::Connected),
            "disconnected" | "offline" | "down" => Some(Self::Disconnected),
            "searching" | "scanning" => Some(Self::Searching),
            _ => None,
        }
    }

    /// Darwin `APPLE80211_IOC_STATE` value (`0=INIT`, `1=SCAN`, `4=RUN`).
    pub fn apple80211_state(self, powered: bool) -> u32 {
        if !powered {
            return 0;
        }
        match self {
            Self::Connected => 4,
            Self::Searching => 1,
            Self::Disconnected => 0,
        }
    }
}

/// Per-environment Wi-Fi AP & Device NIC configuration.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WifiConfig {
    pub source: WifiSourceMode,
    /// Access point SSID (1..=32 UTF-8 bytes, no NUL). Simulated attribute (Live).
    pub ssid: String,
    /// Access point BSSID (`xx:xx:xx:xx:xx:xx`). Simulated attribute (Live);
    /// strictly independent of `device_mac`.
    pub bssid: String,
    /// Optional independent override for Guest `en0` / `IOMACAddress` /
    /// `IODeviceTree local-mac-address` (`xx:xx:xx:xx:xx:xx`). Simulated attribute
    /// (Next boot); never modifies Donor exported identity files.
    pub device_mac: Option<String>,
    /// Signal strength in dBm (`-100..=-20`). Simulated attribute (Live).
    pub rssi_dbm: i16,
    /// 802.11 channel (`1..=14` or standard 5 GHz). Simulated attribute (Live).
    pub channel: u16,
    /// 802.11 security type (`Open`, `WEP`, `WPA`, `WPA2`). Simulated attribute (Live).
    pub security: WifiSecurity,
    /// Connection state (`Connected`, `Disconnected`, `Searching`).
    /// Affects actual Guest outbound traffic & `en0` link state (Live).
    pub state: WifiConnectionState,
    /// Optional Guest `en0` IPv4 address (default `10.0.2.15`). Simulated attribute (Next boot).
    pub ipv4: Option<String>,
    /// Optional Guest IPv4 gateway/router (default `10.0.2.2`). Simulated attribute (Next boot).
    pub gateway: Option<String>,
    /// Optional Guest DNS IPv4 server list (comma/space separated, default host `/etc/resolv.conf`).
    /// Affects actual Guest DNS resolution traffic (Next boot).
    pub dns: Option<String>,
}

impl Default for WifiConfig {
    fn default() -> Self {
        Self {
            source: WifiSourceMode::Simulated,
            ssid: DEFAULT_SSID.to_owned(),
            bssid: DEFAULT_BSSID.to_owned(),
            device_mac: None,
            rssi_dbm: DEFAULT_RSSI_DBM,
            channel: DEFAULT_CHANNEL,
            security: WifiSecurity::Open,
            state: WifiConnectionState::Connected,
            ipv4: None,
            gateway: None,
            dns: None,
        }
    }
}

impl WifiConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn effective_ipv4(&self) -> [u8; 4] {
        self.ipv4
            .as_deref()
            .and_then(|s| parse_usable_ipv4(s).ok())
            .unwrap_or(DEFAULT_IPV4)
    }

    pub fn effective_gateway(&self) -> [u8; 4] {
        self.gateway
            .as_deref()
            .and_then(|s| parse_usable_ipv4(s).ok())
            .unwrap_or(DEFAULT_GATEWAY)
    }

    pub fn effective_mask(&self) -> [u8; 4] {
        DEFAULT_SUBNET_MASK
    }

    pub fn effective_broadcast(&self) -> [u8; 4] {
        let ip = self.effective_ipv4();
        let mask = self.effective_mask();
        [
            ip[0] | !mask[0],
            ip[1] | !mask[1],
            ip[2] | !mask[2],
            ip[3] | !mask[3],
        ]
    }

    pub fn effective_dns(&self) -> Vec<[u8; 4]> {
        self.dns
            .as_deref()
            .and_then(|s| validate_optional_dns(s).ok())
            .unwrap_or_default()
    }

    pub fn device_mac_bytes(&self) -> Option<[u8; 6]> {
        self.device_mac
            .as_deref()
            .and_then(|s| validate_device_mac(s).ok())
            .map(|(bytes, _)| bytes)
    }

    #[allow(dead_code)]
    pub fn bssid_bytes(&self) -> [u8; 6] {
        validate_bssid(&self.bssid)
            .map(|(bytes, _)| bytes)
            .unwrap_or([0x02, 0x00, 0x00, 0x00, 0x00, 0x01])
    }

    /// Normalize valid fields and return a list of `(field, message)` validation
    /// errors if any field is illegal.
    pub fn validate(&self) -> Result<Self, Vec<(String, String)>> {
        let mut errors = Vec::new();
        let mut normalized = self.clone();

        match validate_ssid(&self.ssid) {
            Ok(s) => normalized.ssid = s,
            Err(e) => errors.push(("ssid".into(), e)),
        }
        match validate_bssid(&self.bssid) {
            Ok((_, formatted)) => normalized.bssid = formatted,
            Err(e) => errors.push(("bssid".into(), e)),
        }
        if let Some(raw) = self.device_mac.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match validate_device_mac(raw) {
                Ok((_, formatted)) => normalized.device_mac = Some(formatted),
                Err(e) => errors.push(("device_mac".into(), e)),
            }
        } else {
            normalized.device_mac = None;
        }
        match validate_rssi(self.rssi_dbm) {
            Ok(r) => normalized.rssi_dbm = r,
            Err(e) => errors.push(("rssi_dbm".into(), e)),
        }
        match validate_channel(self.channel) {
            Ok(ch) => normalized.channel = ch,
            Err(e) => errors.push(("channel".into(), e)),
        }

        let mut parsed_ip = None;
        if let Some(raw) = self.ipv4.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match parse_usable_ipv4(raw) {
                Ok(octets) => {
                    parsed_ip = Some(octets);
                    normalized.ipv4 = Some(Ipv4Addr::from(octets).to_string());
                }
                Err(e) => errors.push(("ipv4".into(), format!("Invalid IPv4: {e}"))),
            }
        } else {
            normalized.ipv4 = None;
        }

        let mut parsed_gw = None;
        if let Some(raw) = self.gateway.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match parse_usable_ipv4(raw) {
                Ok(octets) => {
                    parsed_gw = Some(octets);
                    normalized.gateway = Some(Ipv4Addr::from(octets).to_string());
                }
                Err(e) => errors.push(("gateway".into(), format!("Invalid gateway: {e}"))),
            }
        } else {
            normalized.gateway = None;
        }

        if errors.iter().all(|(f, _)| f != "ipv4" && f != "gateway") {
            let eff_ip = parsed_ip.unwrap_or(DEFAULT_IPV4);
            let eff_gw = parsed_gw.unwrap_or(DEFAULT_GATEWAY);
            if eff_ip == eff_gw {
                errors.push((
                    "gateway".into(),
                    "Gateway cannot be the same as the device IPv4 address".into(),
                ));
            }
        }

        if let Some(raw) = self.dns.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match validate_optional_dns(raw) {
                Ok(list) => {
                    let formatted: Vec<String> = list
                        .into_iter()
                        .map(|o| Ipv4Addr::from(o).to_string())
                        .collect();
                    normalized.dns = if formatted.is_empty() {
                        None
                    } else {
                        Some(formatted.join(", "))
                    };
                }
                Err(e) => errors.push(("dns".into(), e)),
            }
        } else {
            normalized.dns = None;
        }

        if errors.is_empty() {
            Ok(normalized)
        } else {
            Err(errors)
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source.as_str(),
            "ssid": self.ssid,
            "bssid": self.bssid,
            "device_mac": self.device_mac,
            "rssi_dbm": self.rssi_dbm,
            "channel": self.channel,
            "security": self.security.as_str(),
            "state": self.state.as_str(),
            "ipv4": self.ipv4,
            "gateway": self.gateway,
            "dns": self.dns,
        })
    }

    /// Lenient JSON loader for persisted settings/profile files (ignores corrupt
    /// individual fields and falls back safely to defaults).
    pub fn from_json(value: &Value) -> Self {
        let mut cfg = Self::default();
        if let Some(raw) = value.get("source").and_then(Value::as_str).and_then(WifiSourceMode::parse) {
            cfg.source = raw;
        }
        if let Some(raw) = value.get("ssid").and_then(Value::as_str)
            && let Ok(valid) = validate_ssid(raw)
        {
            cfg.ssid = valid;
        }
        if let Some(raw) = value.get("bssid").and_then(Value::as_str)
            && let Ok((_, formatted)) = validate_bssid(raw)
        {
            cfg.bssid = formatted;
        }
        if let Some(raw) = value.get("device_mac").and_then(Value::as_str)
            && let Ok((_, formatted)) = validate_device_mac(raw)
        {
            cfg.device_mac = Some(formatted);
        }
        if let Some(raw) = value.get("rssi_dbm").and_then(Value::as_i64)
            && let Ok(v) = i16::try_from(raw)
            && let Ok(valid) = validate_rssi(v)
        {
            cfg.rssi_dbm = valid;
        }
        if let Some(raw) = value.get("channel").and_then(Value::as_u64)
            && let Ok(v) = u16::try_from(raw)
            && let Ok(valid) = validate_channel(v)
        {
            cfg.channel = valid;
        }
        if let Some(raw) = value.get("security").and_then(Value::as_str).and_then(WifiSecurity::parse) {
            cfg.security = raw;
        }
        if let Some(raw) = value.get("state").and_then(Value::as_str).and_then(WifiConnectionState::parse) {
            cfg.state = raw;
        }
        if let Some(raw) = value.get("ipv4").and_then(Value::as_str)
            && let Ok(octets) = parse_usable_ipv4(raw)
        {
            cfg.ipv4 = Some(Ipv4Addr::from(octets).to_string());
        }
        if let Some(raw) = value.get("gateway").and_then(Value::as_str)
            && let Ok(octets) = parse_usable_ipv4(raw)
        {
            cfg.gateway = Some(Ipv4Addr::from(octets).to_string());
        }
        if cfg.effective_ipv4() == cfg.effective_gateway() {
            cfg.gateway = None;
        }
        if let Some(raw) = value.get("dns").and_then(Value::as_str)
            && let Ok(list) = validate_optional_dns(raw)
            && !list.is_empty()
        {
            let formatted: Vec<String> = list.into_iter().map(|o| Ipv4Addr::from(o).to_string()).collect();
            cfg.dns = Some(formatted.join(", "));
        }
        cfg
    }

    /// Strict partial/full patch from JSON (used by control socket / CLI / tests),
    /// rejecting any illegal field value with a descriptive error.
    pub fn apply_json_patch(&self, patch: &Value) -> Result<Self, String> {
        let Some(obj) = patch.as_object() else {
            return Err("Wi-Fi config patch must be a JSON object".into());
        };
        let mut next = self.clone();
        if let Some(v) = obj.get("source") {
            let raw = v.as_str().ok_or_else(|| "source must be a string".to_owned())?;
            next.source = WifiSourceMode::parse(raw)
                .ok_or_else(|| format!("invalid source {raw:?}; expected simulated or host_mac"))?;
        }
        if let Some(v) = obj.get("ssid") {
            let raw = v.as_str().ok_or_else(|| "ssid must be a string".to_owned())?;
            next.ssid = validate_ssid(raw)?;
        }
        if let Some(v) = obj.get("bssid") {
            let raw = v.as_str().ok_or_else(|| "bssid must be a string".to_owned())?;
            let (_, formatted) = validate_bssid(raw)?;
            next.bssid = formatted;
        }
        if let Some(v) = obj.get("device_mac") {
            if v.is_null() {
                next.device_mac = None;
            } else {
                let raw = v.as_str().ok_or_else(|| "device_mac must be a string or null".to_owned())?;
                if raw.trim().is_empty() {
                    next.device_mac = None;
                } else {
                    let (_, formatted) = validate_device_mac(raw)?;
                    next.device_mac = Some(formatted);
                }
            }
        }
        if let Some(v) = obj.get("rssi_dbm") {
            let raw = v.as_i64().ok_or_else(|| "rssi_dbm must be an integer".to_owned())?;
            let rssi = i16::try_from(raw).map_err(|_| "rssi_dbm out of range (-100..-20)".to_owned())?;
            next.rssi_dbm = validate_rssi(rssi)?;
        }
        if let Some(v) = obj.get("channel") {
            let raw = v.as_u64().ok_or_else(|| "channel must be an integer".to_owned())?;
            let ch = u16::try_from(raw).map_err(|_| "channel out of range".to_owned())?;
            next.channel = validate_channel(ch)?;
        }
        if let Some(v) = obj.get("security") {
            let raw = v.as_str().ok_or_else(|| "security must be a string".to_owned())?;
            next.security = WifiSecurity::parse(raw)
                .ok_or_else(|| format!("invalid security {raw:?}; expected open, wep, wpa, or wpa2"))?;
        }
        if let Some(v) = obj.get("state") {
            let raw = v.as_str().ok_or_else(|| "state must be a string".to_owned())?;
            next.state = WifiConnectionState::parse(raw)
                .ok_or_else(|| format!("invalid state {raw:?}; expected connected, disconnected, or searching"))?;
        }
        if let Some(v) = obj.get("ipv4") {
            if v.is_null() {
                next.ipv4 = None;
            } else {
                let raw = v.as_str().ok_or_else(|| "ipv4 must be a string or null".to_owned())?;
                next.ipv4 = if raw.trim().is_empty() { None } else { Some(raw.trim().to_owned()) };
            }
        }
        if let Some(v) = obj.get("gateway") {
            if v.is_null() {
                next.gateway = None;
            } else {
                let raw = v.as_str().ok_or_else(|| "gateway must be a string or null".to_owned())?;
                next.gateway = if raw.trim().is_empty() { None } else { Some(raw.trim().to_owned()) };
            }
        }
        if let Some(v) = obj.get("dns") {
            if v.is_null() {
                next.dns = None;
            } else {
                let raw = v.as_str().ok_or_else(|| "dns must be a string or null".to_owned())?;
                next.dns = if raw.trim().is_empty() { None } else { Some(raw.trim().to_owned()) };
            }
        }
        next.validate().map_err(|errs| {
            errs.into_iter()
                .map(|(f, msg)| format!("{f}: {msg}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }
}

pub fn validate_ssid(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("SSID cannot be empty".into());
    }
    if raw.as_bytes().contains(&0) {
        return Err("SSID cannot contain NUL bytes".into());
    }
    if raw.len() > 32 {
        return Err(format!("SSID is {} UTF-8 bytes (max 32)", raw.len()));
    }
    Ok(raw.to_owned())
}

fn parse_mac_strict(raw: &str, label: &str, require_unicast: bool) -> Result<([u8; 6], String), String> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2 || !p.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(format!("{label} must use xx:xx:xx:xx:xx:xx hex format"));
    }
    let mut bytes = [0u8; 6];
    for (dst, part) in bytes.iter_mut().zip(parts) {
        *dst = u8::from_str_radix(part, 16)
            .map_err(|_| format!("{label} contains invalid hex octet {part:?}"))?;
    }
    if bytes == [0; 6] {
        return Err(format!("{label} cannot be all zeros (00:00:00:00:00:00)"));
    }
    if bytes == [0xff; 6] {
        return Err(format!("{label} cannot be broadcast (ff:ff:ff:ff:ff:ff)"));
    }
    if require_unicast && (bytes[0] & 0x01) != 0 {
        return Err(format!("{label} must be a unicast address (first octet LSB must be 0)"));
    }
    let formatted = format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    );
    Ok((bytes, formatted))
}

pub fn validate_bssid(raw: &str) -> Result<([u8; 6], String), String> {
    parse_mac_strict(raw, "BSSID", true)
}

pub fn validate_device_mac(raw: &str) -> Result<([u8; 6], String), String> {
    parse_mac_strict(raw, "Device Wi-Fi MAC", true)
}

pub fn validate_rssi(rssi: i16) -> Result<i16, String> {
    if !(-100..=-20).contains(&rssi) {
        return Err(format!("RSSI {rssi} dBm out of range (-100 to -20 dBm)"));
    }
    Ok(rssi)
}

pub fn validate_channel(channel: u16) -> Result<u16, String> {
    if VALID_CHANNELS.contains(&channel) {
        Ok(channel)
    } else {
        Err(format!("Channel {channel} is not a valid 2.4 GHz (1-14) or 5 GHz Wi-Fi channel"))
    }
}

pub fn parse_usable_ipv4(raw: &str) -> Result<[u8; 4], String> {
    let trimmed = raw.trim();
    let addr: Ipv4Addr = trimmed
        .parse()
        .map_err(|_| format!("{trimmed:?} is not a valid IPv4 address (expected a.b.c.d)"))?;
    if addr.is_unspecified() {
        return Err("0.0.0.0 is unspecified".into());
    }
    if addr.is_loopback() {
        return Err("loopback address (127.0.0.0/8) is not valid for en0".into());
    }
    if addr.is_broadcast() {
        return Err("255.255.255.255 broadcast address is not valid".into());
    }
    if addr.is_multicast() {
        return Err("multicast address (224.0.0.0/4) is not valid".into());
    }
    let octets = addr.octets();
    if octets[3] == 0 || octets[3] == 255 {
        return Err("host octet cannot be .0 (network) or .255 (broadcast)".into());
    }
    Ok(octets)
}

pub fn validate_optional_dns(raw: &str) -> Result<Vec<[u8; 4]>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for token in trimmed.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let part = token.trim();
        if part.is_empty() {
            continue;
        }
        let octets = parse_usable_ipv4(part).map_err(|e| format!("Invalid DNS {part:?}: {e}"))?;
        if !out.contains(&octets) {
            out.push(octets);
        }
    }
    if out.len() > 3 {
        return Err("At most 3 DNS servers are supported".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_chinese_utf8_ssid_and_rejects_overlong_or_empty() {
        assert_eq!(validate_ssid("测试热点WiFi").unwrap(), "测试热点WiFi");
        assert_eq!("测试热点WiFi".len(), 16);
        assert!(validate_ssid("").is_err());
        assert!(validate_ssid("bad\0name").is_err());
        // 11 Chinese chars = 33 UTF-8 bytes > 32 limit.
        assert!(validate_ssid("一二三四五六七八九十甲").is_err());
        // 10 Chinese chars + 2 ASCII = 32 UTF-8 bytes == exact limit.
        assert!(validate_ssid("一二三四五六七八九十ab").is_ok());
    }

    #[test]
    fn validates_bssid_and_device_mac_independently() {
        let (bssid_bytes, bssid_str) = validate_bssid("AA:BB:CC:11:22:33").unwrap();
        assert_eq!(bssid_bytes, [0xaa, 0xbb, 0xcc, 0x11, 0x22, 0x33]);
        assert_eq!(bssid_str, "aa:bb:cc:11:22:33");

        // Reject malformed, zero, broadcast, and multicast addresses.
        assert!(validate_bssid("aa:bb:cc:11:22").is_err());
        assert!(validate_bssid("zz:bb:cc:11:22:33").is_err());
        assert!(validate_bssid("00:00:00:00:00:00").is_err());
        assert!(validate_bssid("ff:ff:ff:ff:ff:ff").is_err());
        assert!(validate_device_mac("01:00:5e:00:00:01").is_err()); // multicast bit set

        // Patching BSSID never modifies device_mac.
        let base = WifiConfig {
            ssid: "测试热点WiFi".into(),
            bssid: "02:11:22:33:44:55".into(),
            device_mac: Some("02:aa:bb:cc:dd:ee".into()),
            ..WifiConfig::default()
        };
        let patched = base
            .apply_json_patch(&json!({ "bssid": "02:99:88:77:66:55" }))
            .unwrap();
        assert_eq!(patched.bssid, "02:99:88:77:66:55");
        assert_eq!(patched.device_mac.as_deref(), Some("02:aa:bb:cc:dd:ee"));
    }

    #[test]
    fn validates_ipv4_gateway_dns_and_rejects_illegal_addresses() {
        let cfg = WifiConfig {
            ssid: "LabNet".into(),
            bssid: "02:10:20:30:40:50".into(),
            device_mac: Some("02:fe:dc:ba:98:76".into()),
            rssi_dbm: -55,
            channel: 36,
            security: WifiSecurity::Wpa2,
            state: WifiConnectionState::Connected,
            ipv4: Some("192.168.50.25".into()),
            gateway: Some("192.168.50.1".into()),
            dns: Some("1.1.1.1, 8.8.8.8".into()),
            source: WifiSourceMode::Simulated,
        };
        let valid = cfg.validate().unwrap();
        assert_eq!(valid.effective_ipv4(), [192, 168, 50, 25]);
        assert_eq!(valid.effective_gateway(), [192, 168, 50, 1]);
        assert_eq!(valid.effective_broadcast(), [192, 168, 50, 255]);
        assert_eq!(valid.effective_dns(), vec![[1, 1, 1, 1], [8, 8, 8, 8]]);

        // Illegal IP / gateway / DNS / channel / RSSI.
        let mut bad = cfg.clone();
        bad.ipv4 = Some("999.1.2.3".into());
        bad.gateway = Some("127.0.0.1".into());
        bad.dns = Some("224.0.0.1".into());
        bad.channel = 99;
        bad.rssi_dbm = 10;
        let errs = bad.validate().unwrap_err();
        assert!(errs.iter().any(|(f, _)| f == "ipv4"));
        assert!(errs.iter().any(|(f, _)| f == "gateway"));
        assert!(errs.iter().any(|(f, _)| f == "dns"));
        assert!(errs.iter().any(|(f, _)| f == "channel"));
        assert!(errs.iter().any(|(f, _)| f == "rssi_dbm"));

        // Same IP and gateway rejected.
        let mut same = cfg.clone();
        same.gateway = same.ipv4.clone();
        let errs = same.validate().unwrap_err();
        assert!(errs.iter().any(|(f, _)| f == "gateway"));
    }

    #[test]
    fn json_round_trip_preserves_all_fields() {
        let cfg = WifiConfig {
            source: WifiSourceMode::Simulated,
            ssid: "中文热点-5G".into(),
            bssid: "02:aa:11:bb:22:cc".into(),
            device_mac: Some("02:44:55:66:77:88".into()),
            rssi_dbm: -63,
            channel: 149,
            security: WifiSecurity::Wpa,
            state: WifiConnectionState::Searching,
            ipv4: Some("10.10.20.30".into()),
            gateway: Some("10.10.20.1".into()),
            dns: Some("9.9.9.9, 1.1.1.1".into()),
        };
        let encoded = cfg.to_json();
        let decoded = WifiConfig::from_json(&encoded);
        assert_eq!(decoded, cfg);
    }
}
