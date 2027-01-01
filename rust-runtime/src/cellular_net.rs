//! Real Cellular Data Plane (`pdp_ip0`), Wi-Fi/Cellular failover arbitration,
//! non-blocking 2G/3G/4G bandwidth & latency shaping, and live traffic telemetry.
//!
//! Strictly separates:
//! - **Simulated modem PS attach** (`BasebandRuntime::ps_attached` on QMI/AT wire)
//! - **Real guest cellular IP data plane** (`pdp_ip0` BSD interface index 3,
//!   `IFT_CELLULAR`, `10.64.0.2/32`, `RTM_GET` route, `host_net` outbound bridge,
//!   and per-RAT token-bucket + RTT latency shaping).

use crate::baseband::{BasebandRuntime, CellularDataConfig, RadioAccessTech};
use std::{
    net::Ipv4Addr,
    sync::{
        OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Default point-to-point cellular IPv4 address (`pdp_ip0`, RFC 6598 CGNAT space,
/// completely disjoint from Wi-Fi `en0` `10.0.2.15`).
pub const DEFAULT_CELLULAR_IPV4: [u8; 4] = [10, 64, 0, 2];
pub const DEFAULT_CELLULAR_GATEWAY: [u8; 4] = [10, 64, 0, 1];
pub const DEFAULT_CELLULAR_MASK: [u8; 4] = [255, 255, 255, 255];
pub const CELLULAR_MTU: u32 = 1450;
pub const CELLULAR_IF_INDEX: u8 = 3;
/// Standard Darwin/iOS `IFT_CELLULAR` interface type (`0xff`).
pub const IFT_CELLULAR: u8 = 0xff;
/// `IFF_UP | IFF_POINTOPOINT | IFF_RUNNING | IFF_NOARP | IFF_MULTICAST`.
pub const PDP_FLAGS_UP: u16 = 0x8851;
/// `IFF_POINTOPOINT | IFF_NOARP | IFF_MULTICAST` (down).
pub const PDP_FLAGS_DOWN: u16 = 0x8810;

/// Active outbound IP transport selected by Darwin routing arbitration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTransport {
    Wifi,
    Cellular,
    Offline,
}

impl ActiveTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
            Self::Offline => "offline",
        }
    }

    pub fn interface_name(self) -> Option<&'static str> {
        match self {
            Self::Wifi => Some("en0"),
            Self::Cellular => Some("pdp_ip0"),
            Self::Offline => None,
        }
    }
}

/// Effective link-layer bandwidth & latency profile for cellular data shaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellularLinkProfile {
    pub rat: RadioAccessTech,
    pub downlink_kbps: u32,
    pub uplink_kbps: u32,
    pub rtt_ms: u32,
    pub recv_chunk_bytes: usize,
    pub shaping_enabled: bool,
}

impl CellularLinkProfile {
    /// Realistic per-RAT baseline bandwidth (kbps), RTT (ms), and per-recv burst cap.
    pub fn for_rat(rat: RadioAccessTech) -> Self {
        match rat {
            RadioAccessTech::Gsm | RadioAccessTech::Gprs => Self {
                rat,
                downlink_kbps: 64,
                uplink_kbps: 32,
                rtt_ms: 450,
                recv_chunk_bytes: 2048,
                shaping_enabled: true,
            },
            RadioAccessTech::Edge => Self {
                rat,
                downlink_kbps: 236,
                uplink_kbps: 118,
                rtt_ms: 280,
                recv_chunk_bytes: 4096,
                shaping_enabled: true,
            },
            RadioAccessTech::Umts | RadioAccessTech::Cdma => Self {
                rat,
                downlink_kbps: 1_500,
                uplink_kbps: 384,
                rtt_ms: 110,
                recv_chunk_bytes: 16_384,
                shaping_enabled: true,
            },
            RadioAccessTech::Hspa => Self {
                rat,
                downlink_kbps: 7_200,
                uplink_kbps: 2_000,
                rtt_ms: 70,
                recv_chunk_bytes: 32_768,
                shaping_enabled: true,
            },
            RadioAccessTech::Lte => Self {
                rat,
                downlink_kbps: 30_000,
                uplink_kbps: 10_000,
                rtt_ms: 30,
                recv_chunk_bytes: 65_536,
                shaping_enabled: true,
            },
        }
    }

    pub fn from_runtime(rt: &BasebandRuntime) -> Self {
        let mut prof = Self::for_rat(rt.rat);
        prof.shaping_enabled = rt.data.shaping_enabled;
        if let Some(dl) = rt.data.downlink_kbps {
            prof.downlink_kbps = dl.clamp(16, 200_000);
            prof.recv_chunk_bytes = if prof.downlink_kbps <= 128 {
                2048
            } else if prof.downlink_kbps <= 512 {
                4096
            } else if prof.downlink_kbps <= 4000 {
                16_384
            } else {
                65_536
            };
        }
        if let Some(ul) = rt.data.uplink_kbps {
            prof.uplink_kbps = ul.clamp(16, 100_000);
        }
        if let Some(lat) = rt.data.latency_ms {
            prof.rtt_ms = lat.min(5000);
        }
        prof
    }

    pub fn downlink_bytes_per_sec(self) -> f64 {
        (f64::from(self.downlink_kbps) * 1000.0) / 8.0
    }

    pub fn uplink_bytes_per_sec(self) -> f64 {
        (f64::from(self.uplink_kbps) * 1000.0) / 8.0
    }
}

/// Validate a custom cellular APN string (empty = auto from carrier preset).
pub fn validate_apn(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 63 {
        return Err("APN must be 63 characters or fewer".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err("APN may only contain ASCII letters, digits, '.', '-', or '_'".into());
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err("APN cannot start/end with '.' or contain '..'".into());
    }
    Ok(trimmed.to_owned())
}

pub fn parse_ipv4(raw: &str) -> Option<[u8; 4]> {
    let ip: Ipv4Addr = raw.trim().parse().ok()?;
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return None;
    }
    Some(ip.octets())
}

#[derive(Clone, Debug)]
struct CellularState {
    device_has_baseband: bool,
    ipv4: [u8; 4],
    gateway: [u8; 4],
    dns: Vec<[u8; 4]>,
    apn_valid: bool,
    resolved_apn: String,
    carrier_plmn: String,
}

impl Default for CellularState {
    fn default() -> Self {
        Self {
            device_has_baseband: false,
            ipv4: DEFAULT_CELLULAR_IPV4,
            gateway: DEFAULT_CELLULAR_GATEWAY,
            dns: Vec::new(),
            apn_valid: true,
            resolved_apn: "3gnet".to_owned(),
            carrier_plmn: crate::baseband::DEFAULT_MCC.to_owned() + crate::baseband::DEFAULT_MNC,
        }
    }
}

static STATE: OnceLock<RwLock<CellularState>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);
static CELLULAR_DATA_PLANE_ENABLED: AtomicBool = AtomicBool::new(false);

// Live atomic traffic & failover telemetry (strictly tracks real socket I/O).
static WIFI_CONNECTS: AtomicU64 = AtomicU64::new(0);
static WIFI_TX_BYTES: AtomicU64 = AtomicU64::new(0);
static WIFI_RX_BYTES: AtomicU64 = AtomicU64::new(0);
static CELL_CONNECTS: AtomicU64 = AtomicU64::new(0);
static CELL_TX_BYTES: AtomicU64 = AtomicU64::new(0);
static CELL_RX_BYTES: AtomicU64 = AtomicU64::new(0);
static BLOCKED_CONNECTS: AtomicU64 = AtomicU64::new(0);
static LAST_TRANSPORT_TAG: AtomicU64 = AtomicU64::new(0); // 0=unset, 1=wifi, 2=cellular, 3=offline
static FAILOVER_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_TRANSITION_MS: AtomicU64 = AtomicU64::new(0);

fn state_lock() -> &'static RwLock<CellularState> {
    STATE.get_or_init(|| RwLock::new(CellularState::default()))
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Configure cellular data plane metadata for the active launch/profile.
pub fn configure_runtime(
    device_has_baseband: bool,
    carrier_plmn: &str,
    data: &CellularDataConfig,
) {
    let apn_check = validate_apn(&data.apn);
    let (apn_valid, resolved_apn) = match apn_check {
        Ok(valid) if !valid.is_empty() => (true, valid),
        Ok(_) => {
            let fallback = crate::baseband::find_preset(carrier_plmn)
                .map(|p| p.default_apn)
                .unwrap_or("internet");
            (true, fallback.to_owned())
        }
        Err(_) => (false, String::new()),
    };
    let ipv4 = data
        .ipv4
        .as_deref()
        .and_then(parse_ipv4)
        .unwrap_or(DEFAULT_CELLULAR_IPV4);
    let gateway = data
        .gateway
        .as_deref()
        .and_then(parse_ipv4)
        .unwrap_or(DEFAULT_CELLULAR_GATEWAY);
    let dns = data
        .dns
        .as_deref()
        .map(|raw| {
            raw.split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .filter_map(parse_ipv4)
                .collect()
        })
        .unwrap_or_default();

    {
        let mut s = state_lock().write().unwrap();
        s.device_has_baseband = device_has_baseband;
        s.ipv4 = ipv4;
        s.gateway = gateway;
        s.dns = dns;
        s.apn_valid = apn_valid;
        s.resolved_apn = resolved_apn;
        s.carrier_plmn = carrier_plmn.to_owned();
    }
    CELLULAR_DATA_PLANE_ENABLED.store(device_has_baseband, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn reset_telemetry() {
    WIFI_CONNECTS.store(0, Ordering::Relaxed);
    WIFI_TX_BYTES.store(0, Ordering::Relaxed);
    WIFI_RX_BYTES.store(0, Ordering::Relaxed);
    CELL_CONNECTS.store(0, Ordering::Relaxed);
    CELL_TX_BYTES.store(0, Ordering::Relaxed);
    CELL_RX_BYTES.store(0, Ordering::Relaxed);
    BLOCKED_CONNECTS.store(0, Ordering::Relaxed);
    LAST_TRANSPORT_TAG.store(0, Ordering::Relaxed);
    FAILOVER_COUNT.store(0, Ordering::Relaxed);
    LAST_TRANSITION_MS.store(0, Ordering::Relaxed);
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub fn device_has_baseband() -> bool {
    CELLULAR_DATA_PLANE_ENABLED.load(Ordering::Acquire)
}

pub fn ipv4_address() -> [u8; 4] {
    state_lock().read().unwrap().ipv4
}

pub fn ipv4_gateway() -> [u8; 4] {
    state_lock().read().unwrap().gateway
}

pub fn ipv4_mask() -> [u8; 4] {
    DEFAULT_CELLULAR_MASK
}

pub fn dns_servers() -> Vec<[u8; 4]> {
    state_lock().read().unwrap().dns.clone()
}

pub fn resolved_apn() -> String {
    state_lock().read().unwrap().resolved_apn.clone()
}

pub fn apn_valid() -> bool {
    state_lock().read().unwrap().apn_valid
}

/// True when the simulated modem's packet-switched (PS) signaling is attached
/// (independent of whether Wi-Fi is currently preferred).
pub fn simulated_ps_attached() -> bool {
    if !device_has_baseband() || !crate::modem_usb::enabled() {
        return false;
    }
    let has_sim = crate::modem_usb::sim_is_present();
    crate::modem_usb::active_profile().ps_attached(has_sim)
}

/// True when the real guest cellular IP data plane (`pdp_ip0`) is UP and able
/// to carry actual IP packets (requires baseband hardware, baseband emulation
/// active, valid SIM, registered/roaming-allowed PS attach, and valid APN).
pub fn cellular_data_active() -> bool {
    simulated_ps_attached() && apn_valid()
}

/// Current link-layer shaping profile derived from the active baseband runtime.
pub fn active_link_profile() -> CellularLinkProfile {
    CellularLinkProfile::from_runtime(&crate::modem_usb::active_profile())
}

/// Resolve the active outbound IP transport: Wi-Fi (`en0`) always wins when up;
/// otherwise fails over seamlessly to Cellular (`pdp_ip0`) when active; else `Offline`.
pub fn active_transport(wifi_power: bool) -> ActiveTransport {
    let transport = if crate::wireless::wifi_link_up(wifi_power) {
        ActiveTransport::Wifi
    } else if cellular_data_active() {
        ActiveTransport::Cellular
    } else {
        ActiveTransport::Offline
    };
    let tag = match transport {
        ActiveTransport::Wifi => 1u64,
        ActiveTransport::Cellular => 2u64,
        ActiveTransport::Offline => 3u64,
    };
    let prev = LAST_TRANSPORT_TAG.swap(tag, Ordering::AcqRel);
    if prev != 0 && prev != tag {
        FAILOVER_COUNT.fetch_add(1, Ordering::Relaxed);
        LAST_TRANSITION_MS.store(unix_now_ms(), Ordering::Relaxed);
    }
    transport
}

pub fn record_connect(transport: ActiveTransport) {
    match transport {
        ActiveTransport::Wifi => {
            WIFI_CONNECTS.fetch_add(1, Ordering::Relaxed);
        }
        ActiveTransport::Cellular => {
            CELL_CONNECTS.fetch_add(1, Ordering::Relaxed);
        }
        ActiveTransport::Offline => {
            BLOCKED_CONNECTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn record_tx(transport: ActiveTransport, bytes: usize) {
    if bytes == 0 {
        return;
    }
    match transport {
        ActiveTransport::Wifi => {
            WIFI_TX_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        ActiveTransport::Cellular => {
            CELL_TX_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        ActiveTransport::Offline => {}
    }
}

pub fn record_rx(transport: ActiveTransport, bytes: usize) {
    if bytes == 0 {
        return;
    }
    match transport {
        ActiveTransport::Wifi => {
            WIFI_RX_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        ActiveTransport::Cellular => {
            CELL_RX_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        ActiveTransport::Offline => {}
    }
}

#[derive(Clone, Debug)]
pub struct NetworkTelemetrySnapshot {
    pub active_transport: ActiveTransport,
    pub wifi_up: bool,
    pub baseband_enabled: bool,
    pub simulated_ps_attached: bool,
    pub pdp_ip0_up: bool,
    pub pdp_ipv4: [u8; 4],
    pub pdp_gateway: [u8; 4],
    pub apn: String,
    pub apn_valid: bool,
    pub link: CellularLinkProfile,
    pub data_enabled: bool,
    pub data_roaming: bool,
    pub registration: crate::baseband::RegistrationState,
    pub sim_state: crate::baseband::SimCardState,
    pub wifi_connects: u64,
    pub wifi_tx_bytes: u64,
    pub wifi_rx_bytes: u64,
    pub cellular_connects: u64,
    pub cellular_tx_bytes: u64,
    pub cellular_rx_bytes: u64,
    pub blocked_connects: u64,
    pub failover_count: u64,
    pub last_transition_ms: u64,
}

pub fn telemetry_snapshot(wifi_power: bool) -> NetworkTelemetrySnapshot {
    let rt = crate::modem_usb::active_profile();
    let wifi_up = crate::wireless::wifi_link_up(wifi_power);
    let ps = simulated_ps_attached();
    let pdp_up = cellular_data_active();
    let transport = active_transport(wifi_power);
    NetworkTelemetrySnapshot {
        active_transport: transport,
        wifi_up,
        baseband_enabled: device_has_baseband() && crate::modem_usb::enabled(),
        simulated_ps_attached: ps,
        pdp_ip0_up: pdp_up,
        pdp_ipv4: ipv4_address(),
        pdp_gateway: ipv4_gateway(),
        apn: resolved_apn(),
        apn_valid: apn_valid(),
        link: CellularLinkProfile::from_runtime(&rt),
        data_enabled: rt.data.enabled,
        data_roaming: rt.data.data_roaming,
        registration: rt.registration,
        sim_state: rt.sim_state,
        wifi_connects: WIFI_CONNECTS.load(Ordering::Relaxed),
        wifi_tx_bytes: WIFI_TX_BYTES.load(Ordering::Relaxed),
        wifi_rx_bytes: WIFI_RX_BYTES.load(Ordering::Relaxed),
        cellular_connects: CELL_CONNECTS.load(Ordering::Relaxed),
        cellular_tx_bytes: CELL_TX_BYTES.load(Ordering::Relaxed),
        cellular_rx_bytes: CELL_RX_BYTES.load(Ordering::Relaxed),
        blocked_connects: BLOCKED_CONNECTS.load(Ordering::Relaxed),
        failover_count: FAILOVER_COUNT.load(Ordering::Relaxed),
        last_transition_ms: LAST_TRANSITION_MS.load(Ordering::Relaxed),
    }
}

/// Darwin `sockaddr_dl` for `pdp_ip0` (index 3, `IFT_CELLULAR`, 7-byte name, 0-byte link addr).
/// Padded to 16 bytes (4-byte aligned, matching Darwin routing socket alignment).
pub fn pdp_link() -> [u8; 16] {
    [
        15,
        18, // AF_LINK
        CELLULAR_IF_INDEX,
        0,
        IFT_CELLULAR,
        7, // sdl_nlen ("pdp_ip0")
        0, // sdl_alen
        0, // sdl_slen
        b'p',
        b'd',
        b'p',
        b'_',
        b'i',
        b'p',
        b'0',
        0,
    ]
}

pub fn pdp_interface_flags() -> u16 {
    if cellular_data_active() {
        PDP_FLAGS_UP
    } else {
        PDP_FLAGS_DOWN
    }
}

/// Darwin ILP32 `RTM_IFINFO` + optional `RTM_NEWADDR` record for `pdp_ip0` (`NET_RT_IFLIST`).
pub fn pdp_interface_record(family: u32) -> Vec<u8> {
    let flags = pdp_interface_flags();
    let mut msg = vec![0u8; 128];
    msg[..5].copy_from_slice(&[128, 0, 5, 14, 0x10]); // len=128, RTM_VERSION=5, RTM_IFINFO=14, RTA_IFP=0x10
    msg[8..12].copy_from_slice(&u32::from(flags).to_le_bytes());
    msg[12] = CELLULAR_IF_INDEX;
    msg[16] = IFT_CELLULAR; // ifi_type = IFT_CELLULAR
    msg[19] = 0; // ifi_addrlen = 0 (point-to-point)
    msg[20] = 0; // ifi_hdrlen
    msg[24..28].copy_from_slice(&CELLULAR_MTU.to_le_bytes());
    msg[112..128].copy_from_slice(&pdp_link());
    if flags & 0x41 == 0x41 && matches!(family, 0 | 2) {
        let mut hdr = [0u8; 20];
        hdr[..5].copy_from_slice(&[68, 0, 5, 12, 0xa4]); // len=68, RTM_NEWADDR=12, netmask+ifa+brd/dst
        hdr[12] = CELLULAR_IF_INDEX;
        msg.extend(hdr);
        for ip in [ipv4_mask(), ipv4_address(), ipv4_gateway()] {
            msg.extend(crate::wireless::sockaddr(ip));
        }
    }
    msg
}

/// Darwin 32-bit `RTM_GET` route reply targeting `pdp_ip0`.
pub fn pdp_route_message(pid: u32, seq: u32, dst: [u8; 4]) -> Vec<u8> {
    let mut msg = vec![0u8; 92];
    msg[2] = 5; // RTM_VERSION
    msg[3] = 4; // RTM_GET
    msg[4] = CELLULAR_IF_INDEX;
    msg[8..12].copy_from_slice(&0x803u32.to_le_bytes()); // RTF_UP | RTF_GATEWAY | RTF_STATIC
    msg[12..16].copy_from_slice(&0x37u32.to_le_bytes()); // RTA_DST|GATEWAY|NETMASK|IFP|IFA
    msg[16..20].copy_from_slice(&pid.to_le_bytes());
    msg[20..24].copy_from_slice(&seq.to_le_bytes());
    msg[40..44].copy_from_slice(&CELLULAR_MTU.to_le_bytes());
    for ip in [dst, ipv4_gateway(), [0; 4]] {
        msg.extend(crate::wireless::sockaddr(ip));
    }
    msg.extend(pdp_link());
    msg.extend(crate::wireless::sockaddr(ipv4_address()));
    let size = msg.len() as u16;
    msg[..2].copy_from_slice(&size.to_le_bytes());
    msg
}

/// Non-blocking per-socket bandwidth & latency shaper used by `host_net::Socket`.
/// Never calls `thread::sleep`; cooperates with the emulator's `Wait::Socket` scheduler
/// via `Instant` deadlines so guest CPU, SpringBoard, and `locationd` never stall.
#[derive(Clone, Debug)]
pub struct SocketShaper {
    connect_ready_at: Option<Instant>,
    rx_ready_at: Option<Instant>,
    tx_ready_at: Option<Instant>,
    rx_tokens: f64,
    tx_tokens: f64,
    last_refill: Instant,
}

impl SocketShaper {
    pub fn new(transport: ActiveTransport) -> Self {
        let now = Instant::now();
        let prof = active_link_profile();
        let connect_ready_at = if transport == ActiveTransport::Cellular && prof.shaping_enabled && prof.rtt_ms > 0 {
            Some(now + Duration::from_millis(u64::from(prof.rtt_ms)))
        } else {
            None
        };
        let initial_burst_rx = (prof.recv_chunk_bytes as f64).min(prof.downlink_bytes_per_sec() * 0.25).max(1024.0);
        let initial_burst_tx = (prof.recv_chunk_bytes as f64).min(prof.uplink_bytes_per_sec() * 0.25).max(1024.0);
        Self {
            connect_ready_at,
            rx_ready_at: None,
            tx_ready_at: None,
            rx_tokens: initial_burst_rx,
            tx_tokens: initial_burst_tx,
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant, prof: CellularLinkProfile) {
        let dt = now.saturating_duration_since(self.last_refill).as_secs_f64();
        if dt > 0.0 {
            let max_rx = (prof.downlink_bytes_per_sec() * 0.25).max(prof.recv_chunk_bytes as f64);
            let max_tx = (prof.uplink_bytes_per_sec() * 0.25).max(prof.recv_chunk_bytes as f64);
            self.rx_tokens = (self.rx_tokens + dt * prof.downlink_bytes_per_sec()).min(max_rx);
            self.tx_tokens = (self.tx_tokens + dt * prof.uplink_bytes_per_sec()).min(max_tx);
            self.last_refill = now;
        }
    }

    /// Returns `Some(until)` if the simulated cellular RTT handshake has not elapsed yet.
    pub fn connect_wait_until(&mut self, now: Instant) -> Option<Instant> {
        let until = self.connect_ready_at?;
        if now < until {
            Some(until)
        } else {
            self.connect_ready_at = None;
            None
        }
    }

    /// Returns `Some(until)` if RX token bucket is currently pacing this socket.
    pub fn rx_wait_until(&mut self, now: Instant) -> Option<Instant> {
        let prof = active_link_profile();
        if !prof.shaping_enabled {
            self.rx_ready_at = None;
            return None;
        }
        let until = self.rx_ready_at?;
        if now < until {
            Some(until)
        } else {
            self.rx_ready_at = None;
            None
        }
    }

    /// Returns `Some(until)` if TX token bucket is currently pacing this socket.
    pub fn tx_wait_until(&mut self, now: Instant) -> Option<Instant> {
        let prof = active_link_profile();
        if !prof.shaping_enabled {
            self.tx_ready_at = None;
            return None;
        }
        let until = self.tx_ready_at?;
        if now < until {
            Some(until)
        } else {
            self.tx_ready_at = None;
            None
        }
    }

    /// Maximum bytes to pull in one `recvmsg` call when shaping cellular downlink.
    pub fn recv_cap(&self, requested: usize) -> usize {
        let prof = active_link_profile();
        if !prof.shaping_enabled {
            return requested;
        }
        requested.min(prof.recv_chunk_bytes.max(512))
    }

    /// Charge `bytes` received over cellular and compute next RX availability deadline.
    pub fn charge_rx(&mut self, now: Instant, bytes: usize) {
        let prof = active_link_profile();
        if !prof.shaping_enabled || bytes == 0 {
            return;
        }
        self.refill(now, prof);
        self.rx_tokens -= bytes as f64;
        if self.rx_tokens < 0.0 {
            let deficit_s = (-self.rx_tokens) / prof.downlink_bytes_per_sec().max(1.0);
            let wait = Duration::from_secs_f64(deficit_s.clamp(0.0, 2.0));
            self.rx_ready_at = Some(now + wait);
        }
    }

    /// Charge `bytes` sent over cellular and compute next TX availability deadline.
    pub fn charge_tx(&mut self, now: Instant, bytes: usize) {
        let prof = active_link_profile();
        if !prof.shaping_enabled || bytes == 0 {
            return;
        }
        self.refill(now, prof);
        self.tx_tokens -= bytes as f64;
        if self.tx_tokens < 0.0 {
            let deficit_s = (-self.tx_tokens) / prof.uplink_bytes_per_sec().max(1.0);
            let wait = Duration::from_secs_f64(deficit_s.clamp(0.0, 2.0));
            self.tx_ready_at = Some(now + wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseband::{RegistrationState, SimCardState};
    use crate::wifi_config::{WifiConfig, WifiConnectionState};

    #[test]
    fn rat_profiles_order_2g_3g_4g_bandwidth_and_latency_monotonically() {
        let gprs = CellularLinkProfile::for_rat(RadioAccessTech::Gprs);
        let edge = CellularLinkProfile::for_rat(RadioAccessTech::Edge);
        let umts = CellularLinkProfile::for_rat(RadioAccessTech::Umts);
        let hspa = CellularLinkProfile::for_rat(RadioAccessTech::Hspa);
        let lte = CellularLinkProfile::for_rat(RadioAccessTech::Lte);
        assert!(gprs.downlink_kbps < edge.downlink_kbps);
        assert!(edge.downlink_kbps < umts.downlink_kbps);
        assert!(umts.downlink_kbps < hspa.downlink_kbps);
        assert!(hspa.downlink_kbps < lte.downlink_kbps);
        assert!(gprs.rtt_ms > edge.rtt_ms);
        assert!(edge.rtt_ms > umts.rtt_ms);
        assert!(umts.rtt_ms > hspa.rtt_ms);
        assert!(hspa.rtt_ms > lte.rtt_ms);
    }

    #[test]
    fn apn_validation_accepts_carrier_names_and_rejects_invalid_chars() {
        assert_eq!(validate_apn("").unwrap(), "");
        assert_eq!(validate_apn(" 3gnet ").unwrap(), "3gnet");
        assert_eq!(validate_apn("corp.apn-01_test").unwrap(), "corp.apn-01_test");
        assert!(validate_apn("bad apn with spaces").is_err());
        assert!(validate_apn(".leadingdot").is_err());
        assert!(validate_apn("double..dot").is_err());
        assert!(validate_apn(&"a".repeat(64)).is_err());
    }

    #[test]
    fn transport_arbitration_prefers_wifi_fails_over_to_cellular_and_respects_roaming_and_data_switch() {
        let prev_wifi = crate::wireless::config();
        let prev_bb_on = crate::modem_usb::enabled();
        let prev_prof = crate::modem_usb::active_profile();
        let prev_sim = crate::modem_usb::active_sim();

        reset_telemetry();
        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));

        let mut rt = BasebandRuntime::default();
        rt.sim_state = SimCardState::Inserted;
        rt.registration = RegistrationState::Registered;
        rt.data.enabled = true;
        rt.data.apn = "3gnet".into();
        crate::modem_usb::set_profile(rt.clone());
        configure_runtime(true, "46001", &rt.data);

        // 1. Both Wi-Fi and Cellular up -> Wi-Fi wins.
        crate::wireless::set_config(WifiConfig {
            state: WifiConnectionState::Connected,
            ..WifiConfig::default()
        });
        assert_eq!(active_transport(true), ActiveTransport::Wifi);
        assert!(cellular_data_active());

        // 2. Disconnect Wi-Fi -> seamless failover to Cellular (pdp_ip0).
        crate::wireless::set_config(WifiConfig {
            state: WifiConnectionState::Disconnected,
            ..WifiConfig::default()
        });
        assert_eq!(active_transport(true), ActiveTransport::Cellular);
        assert_eq!(pdp_interface_flags(), PDP_FLAGS_UP);

        // 3. Roaming with data_roaming=false -> Offline (even though camped!).
        rt.registration = RegistrationState::Roaming;
        rt.data.data_roaming = false;
        crate::modem_usb::set_profile(rt.clone());
        assert_eq!(active_transport(true), ActiveTransport::Offline);
        assert_eq!(pdp_interface_flags(), PDP_FLAGS_DOWN);

        // 4. Enable data_roaming=true -> Cellular restored.
        rt.data.data_roaming = true;
        crate::modem_usb::set_profile(rt.clone());
        assert_eq!(active_transport(true), ActiveTransport::Cellular);

        // 5. Disable cellular data -> Offline.
        rt.data.enabled = false;
        crate::modem_usb::set_profile(rt.clone());
        assert_eq!(active_transport(true), ActiveTransport::Offline);

        // 6. Invalid APN blocks real data plane even if PS signaling enabled.
        rt.data.enabled = true;
        rt.data.apn = "bad apn!".into();
        crate::modem_usb::set_profile(rt.clone());
        configure_runtime(true, "46001", &rt.data);
        assert!(simulated_ps_attached());
        assert!(!cellular_data_active());
        assert_eq!(active_transport(true), ActiveTransport::Offline);

        // 7. iPod (device_has_baseband=false) never activates cellular.
        rt.data.apn = "3gnet".into();
        configure_runtime(false, "46001", &rt.data);
        assert!(!cellular_data_active());
        assert_eq!(active_transport(true), ActiveTransport::Offline);

        // Restore global state.
        crate::wireless::set_config(prev_wifi);
        crate::modem_usb::set_enabled(prev_bb_on);
        crate::modem_usb::set_profile(prev_prof);
        crate::modem_usb::set_sim(prev_sim);
        configure_runtime(false, "46001", &CellularDataConfig::default());
    }

    #[test]
    fn pdp_interface_record_and_route_publish_cellular_if_index_3_and_ip() {
        let prev_bb_on = crate::modem_usb::enabled();
        let prev_prof = crate::modem_usb::active_profile();
        let prev_sim = crate::modem_usb::active_sim();

        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));
        let rt = BasebandRuntime::default();
        crate::modem_usb::set_profile(rt.clone());
        configure_runtime(true, "46001", &rt.data);

        let rec = pdp_interface_record(2);
        assert_eq!(rec[12], CELLULAR_IF_INDEX);
        assert_eq!(rec[16], IFT_CELLULAR);
        assert_eq!(&rec[120..127], b"pdp_ip0");
        assert!(rec.windows(4).any(|w| w == DEFAULT_CELLULAR_IPV4));
        assert!(rec.windows(4).any(|w| w == DEFAULT_CELLULAR_GATEWAY));

        let route = pdp_route_message(42, 7, [93, 184, 216, 34]);
        assert_eq!(route[4], CELLULAR_IF_INDEX);
        assert!(route.windows(7).any(|w| w == b"pdp_ip0"));
        assert!(route.windows(4).any(|w| w == DEFAULT_CELLULAR_IPV4));

        crate::modem_usb::set_enabled(prev_bb_on);
        crate::modem_usb::set_profile(prev_prof);
        crate::modem_usb::set_sim(prev_sim);
        configure_runtime(false, "46001", &CellularDataConfig::default());
    }

    #[test]
    fn shaper_enforces_rtt_and_downlink_pacing_without_blocking_thread() {
        let prev_prof = crate::modem_usb::active_profile();
        let mut rt = BasebandRuntime::default();
        rt.rat = RadioAccessTech::Edge; // 236 kbps = 29,500 B/s, 280ms RTT
        rt.data.shaping_enabled = true;
        crate::modem_usb::set_profile(rt);

        let t0 = Instant::now();
        let mut shaper = SocketShaper::new(ActiveTransport::Cellular);
        // Connect wait should be ~280ms
        let until = shaper.connect_wait_until(t0).expect("cellular connect RTT deadline");
        assert!(until.saturating_duration_since(t0) >= Duration::from_millis(200));
        assert!(shaper.connect_wait_until(t0 + Duration::from_millis(300)).is_none());

        // Charging 32 KB on 236 kbps (~29.5 KB/s) produces a non-zero rx_wait_until deadline.
        shaper.charge_rx(t0, 32_768);
        let rx_until = shaper.rx_wait_until(t0).expect("32KB burst on EDGE must pace RX");
        assert!(rx_until.saturating_duration_since(t0) >= Duration::from_millis(500));

        crate::modem_usb::set_profile(prev_prof);
    }
}
