use crate::wifi_config::{
    DEFAULT_BSSID, DEFAULT_GATEWAY, DEFAULT_IPV4, DEFAULT_RSSI_DBM, DEFAULT_SSID,
    DEFAULT_SUBNET_MASK, WifiConfig, WifiConnectionState, WifiSecurity, WifiSourceMode,
};
use std::{
    collections::BTreeMap,
    sync::{
        OnceLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Debug)]
pub struct AccessPoint {
    pub rssi: i64,
    pub bssid: String,
    pub channel: u16,
    pub security: WifiSecurity,
}
#[derive(Clone, Debug)]
pub struct Wifi {
    pub current: Option<String>,
    pub networks: BTreeMap<String, AccessPoint>,
    pub simulated: bool,
    pub state: WifiConnectionState,
}
impl Default for Wifi {
    fn default() -> Self {
        let name = DEFAULT_SSID.to_owned();
        Self {
            current: Some(name.clone()),
            networks: BTreeMap::from([(
                name,
                AccessPoint {
                    rssi: i64::from(DEFAULT_RSSI_DBM),
                    bssid: DEFAULT_BSSID.into(),
                    channel: 1,
                    security: WifiSecurity::Open,
                },
            )]),
            simulated: true,
            state: WifiConnectionState::Connected,
        }
    }
}

static RUNTIME_CONFIG: OnceLock<RwLock<WifiConfig>> = OnceLock::new();
static CONFIG_GENERATION: AtomicU64 = AtomicU64::new(1);

fn config_lock() -> &'static RwLock<WifiConfig> {
    RUNTIME_CONFIG.get_or_init(|| RwLock::new(WifiConfig::default()))
}

pub fn config() -> WifiConfig {
    config_lock().read().unwrap().clone()
}

pub fn set_config(cfg: WifiConfig) {
    *config_lock().write().unwrap() = cfg;
    CONFIG_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn config_generation() -> u64 {
    CONFIG_GENERATION.load(Ordering::Acquire)
}

fn wifi_from_config(cfg: &WifiConfig) -> Wifi {
    let current = (cfg.state == WifiConnectionState::Connected).then(|| cfg.ssid.clone());
    let networks = BTreeMap::from([(
        cfg.ssid.clone(),
        AccessPoint {
            rssi: i64::from(cfg.rssi_dbm),
            bssid: cfg.bssid.clone(),
            channel: cfg.channel,
            security: cfg.security,
        },
    )]);
    Wifi {
        current,
        networks,
        simulated: true,
        state: cfg.state,
    }
}
#[cfg(target_os = "macos")]
fn read_host() -> Option<Wifi> {
    unsafe extern "C" {
        fn armv7_wifi_snapshot() -> *mut std::ffi::c_char;
    }
    let ptr = unsafe { armv7_wifi_snapshot() };
    if ptr.is_null() {
        return None;
    }
    let json = unsafe {
        serde_json::from_slice::<serde_json::Value>(std::ffi::CStr::from_ptr(ptr).to_bytes())
    };
    unsafe { libc::free(ptr.cast()) };
    let json = json.ok()?;
    let current = json["current"].as_str().map(str::to_owned);
    let networks = json["networks"]
        .as_object()?
        .iter()
        .filter_map(|(name, row)| {
            Some((
                name.clone(),
                AccessPoint {
                    rssi: row["rssi"].as_i64()?,
                    bssid: row["bssid"].as_str()?.to_owned(),
                    channel: u16::try_from(row["channel"].as_u64()?).ok()?,
                    security: WifiSecurity::Open,
                },
            ))
        })
        .collect();
    let state = if current.is_some() {
        WifiConnectionState::Connected
    } else {
        WifiConnectionState::Disconnected
    };
    Some(Wifi {
        current,
        networks,
        simulated: false,
        state,
    })
}
#[cfg(not(target_os = "macos"))]
fn read_host() -> Option<Wifi> {
    None
}
#[cfg(target_os = "macos")]
pub fn request_access() {
    unsafe extern "C" {
        fn armv7_request_wifi_access();
    }
    // Called from the window event loop in response to a user action.
    unsafe { armv7_request_wifi_access() };
}

// Scans can take several seconds. Keep them off the guest execution thread.
pub fn snapshot() -> Wifi {
    let cfg = config();
    if cfg.source == WifiSourceMode::Simulated {
        return wifi_from_config(&cfg);
    }
    static STATE: OnceLock<RwLock<(Option<Wifi>, Option<Instant>)>> = OnceLock::new();
    let state = STATE.get_or_init(|| RwLock::new((None, None)));
    let mut s = state.write().unwrap();
    if s.1.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
        s.1 = Some(Instant::now());
        std::thread::spawn(move || {
            let result = read_host();
            state.write().unwrap().0 = result;
        });
    }
    let mut view = s.0.clone().unwrap_or_else(|| wifi_from_config(&cfg));
    if cfg.state != WifiConnectionState::Connected {
        view.current = None;
        view.state = cfg.state;
    }
    view
}

pub fn adapter_address(suffix: u8) -> [u8; 6] {
    let uuid = crate::io_service::device_uuid();
    [(uuid[0] & 0xfc) | 2, uuid[1], uuid[2], uuid[3], uuid[4], suffix]
}
// The en0 link address follows the board's WLAN identity: the virtual board
// UUID by default, or the donor/virtual identity (or explicit Wi-Fi MAC
// override) selected for this launch. Modifying AP BSSID never modifies this.
static ADAPTER: RwLock<Option<[u8; 6]>> = RwLock::new(None);
pub fn set_adapter_address(address: [u8; 6]) {
    *ADAPTER.write().unwrap() = Some(address);
}
pub fn clear_adapter_address() {
    *ADAPTER.write().unwrap() = None;
}
pub fn adapter() -> [u8; 6] {
    ADAPTER.read().unwrap().unwrap_or_else(|| adapter_address(1))
}
pub fn adapter_mac_string() -> String {
    let [a, b, c, d, e, f] = adapter();
    format!("{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
}
pub fn link() -> [u8; 17] {
    let [a,b,c,d,e,f] = adapter();
    [17,18,2,0,6,3,6,0,b'e',b'n',b'0',a,b,c,d,e,f]
}
#[allow(dead_code)]
pub const ADDRESS: [u8; 4] = DEFAULT_IPV4;
#[allow(dead_code)]
pub const ROUTER: [u8; 4] = DEFAULT_GATEWAY;
#[allow(dead_code)]
pub const MASK: [u8; 4] = DEFAULT_SUBNET_MASK;
#[allow(dead_code)]
pub const BROADCAST: [u8; 4] = [10, 0, 2, 255];

pub fn ipv4_address() -> [u8; 4] {
    config().effective_ipv4()
}
pub fn ipv4_router() -> [u8; 4] {
    config().effective_gateway()
}
pub fn ipv4_mask() -> [u8; 4] {
    config().effective_mask()
}
pub fn ipv4_broadcast() -> [u8; 4] {
    config().effective_broadcast()
}
pub fn dns_servers() -> Vec<[u8; 4]> {
    config().effective_dns()
}
pub fn wifi_link_up(power: bool) -> bool {
    power && snapshot().current.is_some()
}
pub fn outbound_traffic_allowed(power: bool) -> bool {
    wifi_link_up(power)
}
pub fn sockaddr(ip: [u8; 4]) -> [u8; 16] {
    let mut addr = [0; 16];
    addr[..2].copy_from_slice(&[16, 2]);
    addr[4..8].copy_from_slice(&ip);
    addr
}
pub fn interface_flags(power: bool) -> u16 {
    if power && snapshot().current.is_some() { 0x8863 } else { 0x8822 }
}
pub fn interface_record(family: u32, flags: u16) -> Vec<u8> {
    let mut msg = vec![0; 132];
    msg[..5].copy_from_slice(&[132, 0, 5, 14, 0x10]);
    msg[8..12].copy_from_slice(&u32::from(flags).to_le_bytes());
    msg[12] = 2;
    // Darwin ILP32 if_msghdr embeds if_data at byte 16. en0 exposes
    // Ethernet framing even when its underlying radio is powered down.
    msg[16] = 6; // ifi_type = IFT_ETHER
    msg[19] = 6; // ifi_addrlen
    msg[20] = 14; // ifi_hdrlen
    msg[24..28].copy_from_slice(&1500u32.to_le_bytes());
    msg[112..129].copy_from_slice(&link());
    if flags & 0x40 != 0 && matches!(family, 0 | 2) {
        let mut hdr = [0u8; 20];
        hdr[..5].copy_from_slice(&[68, 0, 5, 12, 0xa4]);
        hdr[12] = 2;
        msg.extend(hdr);
        for ip in [ipv4_mask(), ipv4_address(), ipv4_broadcast()] {
            msg.extend(sockaddr(ip));
        }
    }
    msg
}

#[cfg(target_os = "macos")]
pub mod guest {
    use crate::{machine::Machine, macho};
    use anyhow::{Result, ensure};
    use icicle_vm::cpu::mem::perm;
    use std::collections::{BTreeMap, VecDeque};
    const CODE: u32 = 0xfff90000;
    pub struct Adapter {
        pub hooks: BTreeMap<u32, (u32, bool)>,
        photo_view: u32,
        power: (u32, u32),
        valid: bool,
        code: &'static [u8],
    }
    impl Adapter {
        pub fn for_cache(cache: &[u8], device: crate::pack::Device, build: &str) -> Self {
            use sha2::{Digest, Sha256};
            let (description, code) = match (device, build) {
                (crate::pack::Device::IPhone4_1, "9B206") => (
                    include_str!("../resources/9B206/net-device.json"),
                    include_bytes!("../resources/9B206/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPhone4_1, _) => (
                    include_str!("../resources/net-device.json"),
                    include_bytes!("../resources/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPod4_1, "9B206") => (
                    include_str!("../resources/iPod4,1/9B206/net-device.json"),
                    include_bytes!("../resources/iPod4,1/9B206/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPhone3_1, "9B206") => (
                    include_str!("../resources/iPhone3,1/9B206/net-device.json"),
                    include_bytes!("../resources/iPhone3,1/9B206/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPhone3_1, "9A334") => (
                    include_str!("../resources/iPhone3,1/9A334/net-device.json"),
                    include_bytes!("../resources/iPhone3,1/9A334/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPhone3_3, "9B206") => (
                    include_str!("../resources/iPhone3,3/9B206/net-device.json"),
                    include_bytes!("../resources/iPhone3,3/9B206/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPhone3_3, "9A334") => (
                    include_str!("../resources/iPhone3,3/9A334/net-device.json"),
                    include_bytes!("../resources/iPhone3,3/9A334/net-device.bin").as_slice(),
                ),
                (crate::pack::Device::IPod4_1 | crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3
                    | crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 | crate::pack::Device::IPod5_1, _) => (
                    include_str!("../resources/iPod4,1/9A334/net-device.json"),
                    include_bytes!("../resources/iPod4,1/9A334/net-device.bin").as_slice(),
                ),
            };
            let spec: serde_json::Value = serde_json::from_str(description)
                    .expect("radio adapter manifest");
            let mut hooks = BTreeMap::new();
            let valid = format!("{:x}", Sha256::digest(cache)) == spec["cache"].as_str().unwrap();
            if valid {
                for item in spec["hooks"].as_array().unwrap() {
                    let site = item[0].as_u64().unwrap() as u32;
                    let target = item[1].as_u64().unwrap() as u32;
                    hooks.insert(site, (target, item[2].as_bool().unwrap()));
                }
            }
            let power = &spec["power"];
            let site = power[0].as_u64().unwrap() as u32;
            let reducer = power[1].as_u64().unwrap() as u32;
            if valid { hooks.insert(site, (power[2].as_u64().unwrap() as u32, false)); }
            let photo = &spec["photo_view"];
            let photo_view = photo[0].as_u64().unwrap() as u32;
            if valid { hooks.insert(photo_view, (photo[1].as_u64().unwrap() as u32, false)); }
            Self { hooks, photo_view, power: (site, reducer), valid, code }
        }
        pub fn install(&self, m: &mut Machine) -> Result<()> {
            if !self.valid {
                return Ok(());
            }
            let code = self.code;
            ensure!(code.len() <= 0xf000, "radio image too large");
            macho::map(
                &mut m.vm.cpu,
                CODE,
                (code.len() as u64).next_multiple_of(4096),
                5,
            )?;
            macho::copy_in(&mut m.vm.cpu, CODE, code, perm::NONE)?;
            // Per-process bootstrap send-right cache, separate from executable code.
            macho::map(&mut m.vm.cpu, CODE + 0xf000, 4096, 3)?;
            for (&site, &(_, cellular)) in &self.hooks {
                if site == self.photo_view && m.program != "/Applications/MobileSlideShow.app/MobileSlideShow" { continue; }
                if !cellular || m.pack.device.telephony_stubs(m.world.offline_modem) {
                    let bytes = if site & 1 != 0 {
                        &[0x76, 0xdf][..]
                    } else {
                        &[0x76, 0, 0, 0xef][..]
                    };
                    macho::copy_in(&mut m.vm.cpu, site & !1, bytes, perm::NONE)?;
                }
            }
            Ok(())
        }
    }
    fn scan_record(ssid: &str, ap: &super::AccessPoint) -> Option<[u8; 140]> {
        if ssid.is_empty() || ssid.len() > 32 || ssid.as_bytes().contains(&0) { return None; }
        let mut record = [0; 140];
        let channel = u32::from(ap.channel);
        for (word, value) in record[..16].chunks_exact_mut(4).zip([1u32, 1, channel, if channel <= 14 { 0xa } else { 0xc }]) {
            word.copy_from_slice(&value.to_le_bytes());
        }
        record[16..18].copy_from_slice(&(-92i16).to_le_bytes());
        record[18..20].copy_from_slice(&(ap.rssi.clamp(-127, 0) as i16).to_le_bytes());
        record[20..22].copy_from_slice(&100u16.to_le_bytes());
        record[22..24].copy_from_slice(&ap.security.capability_bits().to_le_bytes()); // ESS [+ Privacy]
        let mut mac = ap.bssid.split(':');
        for byte in &mut record[24..30] { *byte = u8::from_str_radix(mac.next()?, 16).ok()?; }
        if mac.next().is_some() { return None; }
        record[30] = 4;
        for (word, rate) in record[32..48].chunks_exact_mut(4).zip([6u32, 12, 24, 54]) {
            word.copy_from_slice(&rate.to_le_bytes());
        }
        record[92] = ssid.len() as u8;
        record[93..93 + ssid.len()].copy_from_slice(ssid.as_bytes());
        Some(record)
    }

    // Every network the host can see, strongest first, with the associated
    // network in front. A guest Wi-Fi list is only complete when the scan
    // returns the networks the host is not joined to as well.
    pub fn scan_results(wifi: &super::Wifi) -> VecDeque<[u8; 140]> {
        let mut networks: Vec<(&String, &super::AccessPoint)> = wifi.networks.iter().collect();
        let associated = |name: &String| wifi.current.as_ref() == Some(name);
        networks.sort_by(|(name, left), (other, right)| {
            associated(other)
                .cmp(&associated(name))
                .then_with(|| right.rssi.cmp(&left.rssi))
                .then_with(|| name.cmp(other))
        });
        networks
            .into_iter()
            .filter_map(|(name, ap)| scan_record(name, ap))
            .collect()
    }

    // Builds the value and byte record an ILP32 apple80211 get request copies
    // out. Pure so the record layout can be checked against the original
    // wifid and SpringBoard parsers without a host radio.
    pub(crate) fn wifi_query(
        kind: u32,
        capacity: usize,
        wifi: &super::Wifi,
        powered: bool,
        scan: &VecDeque<[u8; 140]>,
    ) -> Result<(u32, Vec<u8>), u32> {
        let current = wifi
            .current
            .as_deref()
            .filter(|_| powered)
            .and_then(|ssid| wifi.networks.get(ssid).map(|ap| (ssid, ap)));
        let words = |w: &[u32]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let (val, bytes) = match kind {
            11 => {
                let record = scan.front().ok_or(5u32)?; // EIO terminates the scan list
                if capacity < record.len() { return Err(22); }
                (0, record.to_vec())
            }
            // CARD_CAPABILITIES is a bit array, not a word record: wifid zeroes a 5-byte
            // buffer, asks for len=5 and reads bits 0..=34 as data[i / 8] & (1 << (i % 8)).
            // Purplish answers the 4-byte version record {1}, which wifid reads as bit 0
            // plus its own zeroed bytes, so the same five bytes are returned here.
            12 => (0, vec![1, 0, 0, 0, 0]),
            // RSSI bounds {min, max, threshold}; wifid stores the third word as
            // SignalStrengthThreshold and reads data+4, +8 and +12 only.
            106 => (0, words(&[1, (-90i32) as u32, (-40i32) as u32, (-80i32) as u32])),
            27 => {
                let channel = current.map_or(1, |(_, ap)| u32::from(ap.channel));
                (0, words(&[1, 1, 1, channel, if channel <= 14 { 0xa } else { 0xc }]))
            }
            19 => (u32::from(powered), words(&[1, 1, powered.into(), 0, 0, 0])),
            13 => {
                let effective = if current.is_some() {
                    super::WifiConnectionState::Connected
                } else if wifi.state == super::WifiConnectionState::Searching {
                    super::WifiConnectionState::Searching
                } else {
                    super::WifiConnectionState::Disconnected
                };
                let state = effective.apple80211_state(powered);
                (state, words(&[1, state]))
            }
            15 => (1, words(&[1, 1])), // station mode
            1 | 2 | 4 | 9 | 16 | 17 | 103 => {
                let (ssid, ap) = current.ok_or(6u32)?;
                let channel = u32::from(ap.channel);
                let flags = if channel <= 14 { 0x0a } else { 0x0c };
                let rssi = ap.rssi.clamp(-127, 0) as i32;
                let noise = -92i32;
                match kind {
                    1 => (0, ssid.as_bytes().to_vec()),
                    2 => {
                        let (lower, upper) = ap.security.apple80211_auth_types();
                        (0, words(&[1, lower, upper]))
                    }
                    4 => (0, words(&[1, 1, channel, flags])),
                    16 => (0, words(&[1, 1, 1, rssi as u32, 0, 0, 0, rssi as u32, 0, 0, 0, 0, 0])),
                    17 => (0, words(&[1, 1, 1, noise as u32, 0, 0, 0, noise as u32, 0, 0, 0, 0, 0])),
                    _ => {
                        let mac: Vec<u8> = ap.bssid.split(':').map(|part| u8::from_str_radix(part, 16))
                            .collect::<Result<_, _>>().map_err(|_| 6u32)?;
                        if mac.len() != 6 { return Err(6); }
                        if kind == 9 {
                            let mut out = if capacity == 6 { vec![] } else { words(&[1]) };
                            out.extend(mac);
                            (0, out)
                        } else {
                            (0, scan_record(ssid, ap).ok_or(6u32)?.to_vec())
                        }
                    }
                }
            }
            _ => return Err(45),
        };
        Ok((val, bytes))
    }

    // Apple80211 kernel events (vendor 1, class 6, subclass 1) in the layout
    // wifid's PF_SYSTEM reader parses: six header words {total size, vendor,
    // class, subclass, id, event code}, the 16-byte interface name at 0x18 and
    // the event-specific trailer at 0x28.
    const SCAN_COMPLETE: u32 = 10;
    const LINK_CHANGED: u32 = 4;
    const RSSI_CHANGED: u32 = 37;
    const CURRENT_NETWORK: u32 = 103;

    pub(crate) fn kernel_event(id: u32, code: u32, trailer: &[u8]) -> Vec<u8> {
        let mut event = vec![0u8; 0x28 + trailer.len()];
        let total = event.len() as u32;
        for (word, value) in event[..24].chunks_exact_mut(4).zip([total, 1, 6, 1, id, code]) {
            word.copy_from_slice(&value.to_le_bytes());
        }
        event[24..27].copy_from_slice(b"en0");
        event[0x28..].copy_from_slice(trailer);
        event
    }

    // LINK_CHANGED carries {isLinkdown, rssi}. wifid reads the link-down reason
    // fields behind them only when the byte at +0x68 is set, so a link-up record
    // that omits them still spans 0x6c bytes.
    pub(crate) fn link_up_trailer(rssi: i32) -> Vec<u8> {
        let mut trailer = vec![0u8; 0x6c];
        trailer[4..8].copy_from_slice(&rssi.to_le_bytes());
        trailer
    }

    pub(crate) fn link_down_trailer() -> Vec<u8> {
        let mut trailer = vec![0u8; 0x6c];
        trailer[0..4].copy_from_slice(&1u32.to_le_bytes()); // isLinkdown = 1
        trailer
    }

    impl Machine {
        fn next_event_id(&self) -> u32 {
            let id = self.world.event_id.get().wrapping_add(1);
            self.world.event_id.set(id);
            id
        }
        /// Queues one record on every PF_SYSTEM socket subscribed to the
        /// Apple80211 event class and reports each socket that took it.
        /// Darwin's filter is hierarchical: a zero level matches the rest of
        /// the hierarchy.
        fn deliver_kernel_event(&self, event: &[u8], mut delivered: impl FnMut(std::rc::Rc<crate::files::OpenFile>)) -> usize {
            let mut count = 0;
            for file in self.world.event_sockets.borrow().iter().filter_map(|s| s.upgrade()) {
                let matches = {
                    let options = file.options.borrow();
                    options.get(&(32, 1)).filter(|filter| filter.len() == 12 && !file.defunct.get())
                        .is_some_and(|filter| filter.chunks_exact(4).zip([1, 6, 1]).take_while(|(word, _)| *word != [0; 4])
                            .all(|(word, expected)| u32::from_le_bytes(word.try_into().unwrap()) == expected))
                };
                if matches && file.event_kernel.as_ref().is_some_and(|ep| ep.post_record(event).is_ok()) {
                    count += 1;
                    delivered(file);
                }
            }
            count
        }
        fn start_wifi_scan(&self) {
            let wifi = super::snapshot();
            *self.world.wifi_scan.borrow_mut() = scan_results(&wifi);
            let event = kernel_event(self.next_event_id(), SCAN_COMPLETE, &[]);
            let delivered = self.deliver_kernel_event(&event, |_| {});
            if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                eprintln!("wifi scan complete results={} subscribers={delivered}", self.world.wifi_scan.borrow().len());
            }
        }
        /// A real driver reports a completed association as a LINK_CHANGED event
        /// and later RSSI changes as RSSI_CHANGED. wifid takes the signal
        /// strength it publishes to SpringBoard and Preferences from these two
        /// events alone, never from the RSSI ioctl, so without them every Wi-Fi
        /// indicator stays at its weakest bar. The virtual link is up from the
        /// first request on, so the event is queued behind wifid's first request
        /// for the current network that finds a subscriber: that is the point at
        /// which a real driver's association completes and wifid has started its
        /// device and armed its link-quality timers. A wifid that restarts opens
        /// a new socket, which gets the announcement again.
        pub(crate) fn sync_wifi_link_events(&self, wifi: &super::Wifi) {
            let associated = wifi
                .current
                .as_deref()
                .and_then(|ssid| wifi.networks.get(ssid).map(|ap| (ssid, ap)));
            if !self.world.wifi_power.get() {
                self.world.wifi_link_reported.set(false);
                *self.world.wifi_associated_key.borrow_mut() = None;
                return;
            }
            let Some((ssid, ap)) = associated else {
                if self.world.wifi_link_reported.get() {
                    let event = kernel_event(self.next_event_id(), LINK_CHANGED, &link_down_trailer());
                    let delivered = self.deliver_kernel_event(&event, |_| {});
                    if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                        eprintln!("wifi kev link_down subscribers={delivered}");
                    }
                }
                self.world.wifi_link_reported.set(false);
                self.world.wifi_rssi_reported.set(None);
                *self.world.wifi_associated_key.borrow_mut() = None;
                return;
            };
            let rssi = ap.rssi.clamp(-127, 0) as i32;
            let sinks_alive = self.world.wifi_link_sinks.borrow().iter()
                .all(|sink| sink.upgrade().is_some_and(|file| !file.defunct.get()));
            let assoc_changed = self
                .world
                .wifi_associated_key
                .borrow()
                .as_ref()
                .is_none_or(|(s, b)| s != ssid || b != &ap.bssid);
            let link = !self.world.wifi_link_reported.get() || !sinks_alive || assoc_changed;
            if !link && self.world.wifi_rssi_reported.get() == Some(rssi) {
                return;
            }
            let trailer = if link { link_up_trailer(rssi) } else { rssi.to_le_bytes().to_vec() };
            let event = kernel_event(self.next_event_id(), if link { LINK_CHANGED } else { RSSI_CHANGED }, &trailer);
            let mut sinks = Vec::new();
            let delivered = self.deliver_kernel_event(&event, |file| sinks.push(std::rc::Rc::downgrade(&file)));
            if delivered == 0 {
                return; // wifid has not opened its event socket yet; retry on the next request
            }
            if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                eprintln!("wifi kev code={} rssi={rssi} subscribers={delivered}", if link { LINK_CHANGED } else { RSSI_CHANGED });
            }
            if link {
                *self.world.wifi_link_sinks.borrow_mut() = sinks;
                *self.world.wifi_associated_key.borrow_mut() = Some((ssid.to_owned(), ap.bssid.clone()));
            }
            self.world.wifi_link_reported.set(true);
            self.world.wifi_rssi_reported.set(Some(rssi));
        }
        /// ILP32 apple80211req, shared by the original iOS 6 Wi-Fi clients.
        pub fn wifi_ioctl(&mut self, request: u32, write: bool, uid: u32) -> Result<(), u32> {
            let result = self.wifi_ioctl_inner(request, write, uid);
            // A failed read matters too: it is how a powered-down or
            // disconnected radio reports that the link is gone.
            if !write && self.read(request, 32)
                .is_ok_and(|req| u32::from_le_bytes(req[16..20].try_into().unwrap()) == CURRENT_NETWORK)
            {
                self.sync_wifi_link_events(&super::snapshot());
            }
            if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                let kind = self.read(request, 32)
                    .map(|req| u32::from_le_bytes(req[16..20].try_into().unwrap()))
                    .unwrap_or(0);
                let capacity = self.read(request, 32)
                    .map(|req| u32::from_le_bytes(req[24..28].try_into().unwrap()))
                    .unwrap_or(0);
                match result {
                    Ok(()) => eprintln!("wifi ioctl result {} {} kind={kind} cap={capacity} -> ok", self.program, if write { "set" } else { "get" }),
                    Err(errno) => eprintln!("wifi ioctl result {} {} kind={kind} cap={capacity} -> errno={errno}", self.program, if write { "set" } else { "get" }),
                }
            }
            result
        }
        fn wifi_ioctl_inner(&mut self, request: u32, write: bool, uid: u32) -> Result<(), u32> {
            let req = self.read(request, 32).map_err(|_| 14u32)?;
            if !req.starts_with(b"en0\0") { return Err(6); }
            let field = |at| u32::from_le_bytes(req[at..at+4].try_into().unwrap());
            let kind = field(16);
            if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                eprintln!("wifi ioctl {} {} kind={kind}", self.program, if write { "set" } else { "get" });
            }
            let capacity = field(24) as usize;
            let data = field(28);
            if write {
                if uid != 0 { return Err(1); }
                if kind == 10 {
                    if !self.world.wifi_power.get() { return Err(6); }
                    self.start_wifi_scan();
                    return Ok(());
                }
                if kind != 19 { return Err(45); }
                let power = if capacity == 0 { field(20) } else {
                    if capacity < 12 { return Err(22); }
                    let words = self.read(data, 12).map_err(|_| 14u32)?;
                    if words[..4] != 1u32.to_le_bytes() || words[4..8] != 1u32.to_le_bytes() { return Err(22); }
                    u32::from_le_bytes(words[8..12].try_into().unwrap())
                };
                if power > 1 { return Err(22); }
                self.world.wifi_power.set(power == 1);
                if power == 0 { self.world.wifi_scan.borrow_mut().clear(); }
                return Ok(());
            }

            let (val, bytes) = wifi_query(
                kind,
                capacity,
                &super::snapshot(),
                self.world.wifi_power.get(),
                &self.world.wifi_scan.borrow(),
            )?;
            let n = capacity.min(bytes.len());
            if n > 0 { self.put(data, &bytes[..n]).map_err(|_| 14u32)?; }
            self.put(request + 20, &val.to_le_bytes()).map_err(|_| 14u32)?;
            self.put(request + 24, &(n as u32).to_le_bytes()).map_err(|_| 14u32)?;
            if kind == 11 { self.world.wifi_scan.borrow_mut().pop_front(); }
            Ok(())
        }
        pub fn radio_dispatch(&mut self, raw: i32) -> Result<bool> {
            let pc = self.vm.cpu.read_pc() as u32;
            if raw == 0x7d000010 && (CODE..CODE + 0x10000).contains(&pc) {
                use crate::machine::reg;
                let [op, addr, size] = [0, 1, 2].map(|r| reg(&self.vm.cpu, r));
                let on = self.world.wifi_power.get();
                let result = match op {
                    1 if size == 8 + 64 * 53 => {
                        let view = super::snapshot();
                        let mut out = vec![0; size as usize];
                        let mut rows: Vec<_> = view
                            .networks
                            .iter()
                            .filter(|(n, _)| {
                                !n.is_empty() && n.len() <= 32 && !n.as_bytes().contains(&0)
                            })
                            .collect();
                        rows.sort_by_key(|(n, _)| Some(n.as_str()) != view.current.as_deref());
                        rows.truncate(if on { 64 } else { 0 });
                        out[..4].copy_from_slice(&(rows.len() as u32).to_le_bytes());
                        let current = rows
                            .iter()
                            .position(|(n, _)| Some(n.as_str()) == view.current.as_deref())
                            .map_or(-1, |v| v as i32);
                        out[4..8].copy_from_slice(&current.to_le_bytes());
                        for (row, (name, ap)) in out[8..].chunks_exact_mut(53).zip(rows) {
                            row[..name.len()].copy_from_slice(name.as_bytes());
                            row[33] = ap.rssi.clamp(-127, 0) as i8 as u8;
                            if ap.bssid.len() == 17 && ap.bssid.is_ascii() {
                                row[34..51].copy_from_slice(ap.bssid.as_bytes());
                            }
                            row[52] = ap.channel.min(255) as u8;
                        }
                        self.put(addr, &out)?;
                        0
                    }
                    2 => u32::from(on),
                    3 => {
                        self.world.wifi_power.set(size != 0);
                        0
                    }
                    4 => u32::from(self.world.bluetooth_power.get()),
                    5 => u32::from(self.world.bluetooth_power.replace(size != 0) != (size != 0)),
                    9 => {
                        let version = if self.pack.device.is_mdm9615_baseband() {
                            crate::modem_mdm9615::firmware_version(self.pack.build).unwrap_or_default()
                        } else {
                            crate::modem_usb::firmware_version(self.pack.build)
                        };
                        if size as usize <= version.len() { 22 } else {
                            self.put(addr, version.as_bytes())?;
                            self.put(addr + version.len() as u32, &[0])?;
                            0
                        }
                    }
                    8 => {
                        if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                            eprintln!("Bluetooth discovery {} {}", self.program, match size { 1 => "started", 2 => "completed", _ => "cancelled" });
                        }
                        0
                    }
                    _ => 22,
                };
                self.bsd_return(result, false);
                return Ok(true);
            }
            if !self.cache_mapped {
                return Ok(false);
            }
            let thumb = self.vm.cpu.isa_mode() != 0;
            let site = pc.wrapping_sub(if thumb { 2 } else { 4 }) | u32::from(thumb);
            if let Some(&(target, cellular)) = self
                .world
                .net_adapter
                .get()
                .and_then(|n| n.hooks.get(&site))
                && (!cellular || self.pack.device.telephony_stubs(self.world.offline_modem))
            {
                if std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                    eprintln!(
                        "virtual radio {} entry={site:x} target={target:x}",
                        self.program
                    );
                }
                let (power, reducer) = self.world.net_adapter.get().unwrap().power;
                let destination = if site == power && crate::modular_power::execute(self, reducer).is_some() {
                    crate::machine::reg(&self.vm.cpu, 14)
                } else { target };
                self.vm.cpu.set_isa_mode((destination & 1) as u8);
                self.vm.cpu.write_pc(u64::from(destination & !1));
                return Ok(true);
            }
            Ok(false)
        }
    }
}

// 32-bit Darwin RTM_GET response, including the interface and its local address.
pub fn route_message(pid: u32, seq: u32, dst: [u8; 4]) -> Vec<u8> {
    let mut msg = vec![0u8; 92];
    msg[2] = 5;
    msg[3] = 4;
    msg[4] = 2;
    msg[8..12].copy_from_slice(&0x803u32.to_le_bytes());
    msg[12..16].copy_from_slice(&0x37u32.to_le_bytes());
    msg[16..20].copy_from_slice(&pid.to_le_bytes());
    msg[20..24].copy_from_slice(&seq.to_le_bytes());
    msg[40..44].copy_from_slice(&1500u32.to_le_bytes());
    for ip in [dst, ipv4_router(), [0; 4]] {
        msg.extend(sockaddr(ip));
    }
    msg.extend(link());
    msg.extend([0; 3]);
    msg.extend(sockaddr(ipv4_address()));
    let size = msg.len() as u16;
    msg[..2].copy_from_slice(&size.to_le_bytes());
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[cfg(target_os = "macos")]
    #[test]
    fn ios6_guest_can_read_and_toggle_virtual_wifi_power() -> anyhow::Result<()> {
        use crate::{machine::Machine, pack::Pack, macho};
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        macho::map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;
        machine.put(0x2000, b"en0\0")?;
        machine.put(0x2010, &19u32.to_le_bytes())?;
        machine.put(0x2018, &24u32.to_le_bytes())?;
        machine.put(0x201c, &0x2100u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(machine.u32(0x2108)?, 1);
        machine.put(0x2108, &0u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, true, 501), Err(1));
        assert!(machine.world.wifi_power.get());
        assert_eq!(machine.wifi_ioctl(0x2000, true, 0), Ok(()));
        machine.put(0x2010, &13u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(machine.u32(0x2104)?, 0);
        machine.put(0x2010, &1u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Err(6));
        Ok(())
    }

    #[test]
    fn kernel_event_records_follow_the_wifid_reader_layout() {
        let word = |bytes: &[u8], at: usize| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let link = guest::kernel_event(7, 4, &guest::link_up_trailer(-48));
        assert_eq!(link.len(), 0x94);
        assert_eq!((0..6).map(|i| word(&link, i * 4)).collect::<Vec<_>>(), [0x94, 1, 6, 1, 7, 4]);
        assert_eq!(&link[24..40], b"en0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        assert_eq!(word(&link, 0x28), 0); // link up
        assert_eq!(word(&link, 0x2c), -48);
        assert!(link[0x30..].iter().all(|&byte| byte == 0)); // no link-down reason fields
        let rssi = guest::kernel_event(9, 37, &(-60i32).to_le_bytes());
        assert_eq!(rssi.len(), 0x2c);
        assert_eq!((0..6).map(|i| word(&rssi, i * 4)).collect::<Vec<_>>(), [0x2c, 1, 6, 1, 9, 37]);
        assert_eq!(&rssi[0x28..], &(-60i32).to_le_bytes());
        let scan = guest::kernel_event(3, 10, &[]);
        assert_eq!((scan.len(), word(&scan, 20)), (40, 10));
    }

    #[cfg(target_os = "macos")]
    fn event_subscriber(machine: &mut crate::machine::Machine) -> (crate::files::Endpoint, std::rc::Rc<crate::files::OpenFile>) {
        use std::cell::RefCell;
        let (reader, sender) = crate::files::Endpoint::pair(false);
        let filter: Vec<u8> = [1u32, 6, 1].iter().flat_map(|level| level.to_le_bytes()).collect();
        let file = std::rc::Rc::new(crate::files::OpenFile {
            socket_family: 32,
            socket_type: 3,
            event_kernel: Some(sender),
            options: RefCell::new(BTreeMap::from([((32, 1), filter)])),
            ..crate::files::OpenFile::new("socket", 2)
        });
        machine.world.event_sockets.borrow_mut().push(std::rc::Rc::downgrade(&file));
        (reader, file)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wifid_receives_one_link_event_then_only_signal_changes() -> anyhow::Result<()> {
        use crate::{machine::Machine, pack::Pack, macho};
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        let view = |rssi: i64| Wifi {
            current: Some("lab".to_owned()),
            networks: BTreeMap::from([("lab".to_owned(), AccessPoint { rssi, bssid: "02:00:00:00:00:09".to_owned(), channel: 6, security: WifiSecurity::Open })]),
            simulated: true,
            state: WifiConnectionState::Connected,
        };
        // Without a subscriber the link stays unreported so the event is retried.
        machine.sync_wifi_link_events(&view(-48));
        assert!(!machine.world.wifi_link_reported.get());
        let (reader, file) = event_subscriber(&mut machine);
        let next = |reader: &crate::files::Endpoint| -> Option<Vec<u8>> {
            let size = reader.available();
            if size == 0 { return None; }
            let record = reader.peek(size);
            reader.consume(size);
            Some(record)
        };
        // The first request that finds wifid's socket reports the association once.
        machine.sync_wifi_link_events(&view(-48));
        let link = next(&reader).expect("link event");
        assert_eq!(link[20..24], 4u32.to_le_bytes());
        assert_eq!(link[0x28..0x30], [0, 0, 0, 0, 0xd0, 0xff, 0xff, 0xff]);
        assert!(machine.world.wifi_link_reported.get());
        machine.sync_wifi_link_events(&view(-48));
        assert!(next(&reader).is_none());
        // A changed strength goes out as RSSI_CHANGED; an unchanged one does not.
        machine.sync_wifi_link_events(&view(-60));
        // Event ids 1 and 2 went to the unreported link and the link event.
        let mut expected = vec![0x2c, 0, 0, 0, 1, 0, 0, 0, 6, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 37, 0, 0, 0, b'e', b'n', b'0'];
        expected.extend([0; 13]);
        expected.extend((-60i32).to_le_bytes());
        assert_eq!(next(&reader), Some(expected));
        machine.sync_wifi_link_events(&view(-60));
        assert!(next(&reader).is_none());
        // Powering the radio down or losing the association forgets the link, so
        // the next association is announced again.
        machine.world.wifi_power.set(false);
        machine.sync_wifi_link_events(&view(-60));
        assert!(!machine.world.wifi_link_reported.get());
        machine.world.wifi_power.set(true);
        machine.sync_wifi_link_events(&view(-60));
        let link = next(&reader).expect("link event after power cycle");
        assert_eq!(link[20..24], 4u32.to_le_bytes());
        assert_eq!(link[0x2c..0x30], (-60i32).to_le_bytes());
        // A restarted wifid opens a new socket and is told about the link again.
        drop(file);
        let (reader, _restarted) = event_subscriber(&mut machine);
        machine.sync_wifi_link_events(&view(-60));
        assert_eq!(next(&reader).expect("link event for the restarted wifid")[20..24], 4u32.to_le_bytes());
        // Only a read of the current network re-checks the link, so a scan
        // request alone never queues an event. The scan-complete record
        // reaches the same socket.
        machine.sync_wifi_link_events(&super::snapshot());
        while next(&reader).is_some() {}
        macho::map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;
        machine.put(0x2000, b"en0\0")?;
        machine.put(0x2010, &19u32.to_le_bytes())?;
        machine.put(0x2014, &24u32.to_le_bytes())?;
        machine.put(0x201c, &0x2100u32.to_le_bytes())?;
        machine.world.wifi_link_reported.set(false);
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert!(next(&reader).is_none(), "a power read must not announce the link");
        machine.put(0x2010, &103u32.to_le_bytes())?;
        machine.put(0x2014, &140u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(next(&reader).expect("link announced with the current network")[20..24], 4u32.to_le_bytes());
        // A current-network read that fails because the radio is off forgets the link.
        machine.world.wifi_power.set(false);
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Err(6));
        assert!(!machine.world.wifi_link_reported.get());
        machine.world.wifi_power.set(true);
        machine.put(0x2010, &10u32.to_le_bytes())?;
        machine.put(0x2014, &0u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, true, 0), Ok(()));
        let scan = next(&reader).expect("scan event");
        assert_eq!((scan.len(), scan[20..24].to_vec(), scan[24..27].to_vec()), (40, 10u32.to_le_bytes().to_vec(), b"en0".to_vec()));
        assert!(next(&reader).is_none());
        Ok(())
    }

    #[test]
    fn route_and_interface_records_publish_matching_en0_link_address() {
        let iflist = interface_record(2, 0x8863);
        assert_eq!(&iflist[112..129], &link());
        assert_eq!(&iflist[16..21], &[6, 0, 0, 6, 14]);
        assert_eq!(iflist[19], iflist[112 + 6]); // ifi_addrlen == sdl_alen
        let route = route_message(42, 7, [10, 0, 2, 1]);
        assert_eq!(&route[140..157], &link());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn scan_lists_every_visible_network_with_the_associated_one_first() -> anyhow::Result<()> {
        use crate::{machine::Machine, pack::Pack, macho};
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        macho::map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;
        let ap = |rssi: i64, bssid: &str| AccessPoint {
            rssi,
            bssid: bssid.to_owned(),
            channel: 6,
            security: WifiSecurity::Open,
        };
        // The associated network is weaker than two others, and one SSID is
        // too long to be a valid 802.11 SSID.
        let wifi = Wifi {
            current: Some("home".to_owned()),
            networks: BTreeMap::from([
                ("home".to_owned(), ap(-71, "02:00:00:00:00:01")),
                ("cafe".to_owned(), ap(-52, "02:00:00:00:00:02")),
                ("guest".to_owned(), ap(-52, "02:00:00:00:00:03")),
                ("x".repeat(33), ap(-30, "02:00:00:00:00:04")),
            ]),
            simulated: false,
            state: WifiConnectionState::Connected,
        };
        let results = super::guest::scan_results(&wifi);
        fn name(record: &[u8; 140]) -> String {
            let length = usize::from(record[92]);
            String::from_utf8_lossy(&record[93..93 + length]).into_owned()
        }
        let names: Vec<_> = results.iter().map(|record| name(record)).collect();
        assert_eq!(names, ["home", "cafe", "guest"]);
        assert_eq!(&results[0][24..30], &[2, 0, 0, 0, 0, 1]);

        // The guest drains the list through the scan-result request. Each
        // request returns the front record and the next one ends with EIO.
        machine.put(0x2000, b"en0\0")?;
        machine.put(0x2010, &11u32.to_le_bytes())?;
        machine.put(0x2018, &140u32.to_le_bytes())?;
        machine.put(0x201c, &0x2100u32.to_le_bytes())?;
        *machine.world.wifi_scan.borrow_mut() = results;
        for expected in ["home", "cafe", "guest"] {
            assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
            let record: [u8; 140] = machine.read(0x2100, 140)?.try_into().unwrap();
            assert_eq!(name(&record), expected);
            assert_eq!(machine.u32(0x2018)?, 140);
        }
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Err(5));
        Ok(())
    }

    #[test]
    fn rssi_and_noise_records_put_the_reading_where_wifid_parses_it() {
        let wifi = Wifi {
            current: Some("lab".to_owned()),
            networks: BTreeMap::from([(
                "lab".to_owned(),
                AccessPoint {
                    rssi: -67,
                    bssid: "02:00:00:00:00:09".to_owned(),
                    channel: 6,
                    security: WifiSecurity::Open,
                },
            )]),
            simulated: false,
            state: WifiConnectionState::Connected,
        };
        let scan = VecDeque::new();
        let words = |record: &[u8]| -> Vec<i32> {
            record
                .chunks_exact(4)
                .map(|word| i32::from_le_bytes(word.try_into().unwrap()))
                .collect()
        };
        // wifid copies 52 bytes and takes the CURRENT_RSSI sample from the
        // reading slots at +12 and +24, so both have to carry the value.
        let (value, rssi) = guest::wifi_query(16, 52, &wifi, true, &scan).unwrap();
        assert_eq!((value, rssi.len()), (0, 52));
        assert_eq!(
            words(&rssi),
            [1, 1, 1, -67, 0, 0, 0, -67, 0, 0, 0, 0, 0]
        );
        let (_, noise) = guest::wifi_query(17, 52, &wifi, true, &scan).unwrap();
        assert_eq!(
            words(&noise),
            [1, 1, 1, -92, 0, 0, 0, -92, 0, 0, 0, 0, 0]
        );
        // A reading below the radio's signed 8-bit floor is clamped, and the
        // scan record carries the same clamped value.
        let mut weak = wifi.clone();
        weak.networks.get_mut("lab").unwrap().rssi = -140;
        let (_, rssi) = guest::wifi_query(16, 52, &weak, true, &scan).unwrap();
        assert_eq!(words(&rssi)[3], -127);
        assert_eq!(guest::scan_results(&weak)[0][18..20], (-127i16).to_le_bytes());
        // With the radio powered down there is no association to read from.
        assert_eq!(guest::wifi_query(16, 52, &wifi, false, &scan), Err(6));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn card_capabilities_bitmap_matches_the_wifid_bit_parser() -> anyhow::Result<()> {
        use crate::{machine::Machine, pack::Pack, macho};
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        macho::map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;
        machine.put(0x2000, b"en0\0")?;
        machine.put(0x2010, &12u32.to_le_bytes())?;
        machine.put(0x2018, &5u32.to_le_bytes())?;
        machine.put(0x201c, &0x2100u32.to_le_bytes())?;
        // The device start gate asks for len=5 and wifid parses it as data[i / 8] & (1 << (i % 8)).
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(machine.read(0x2100, 5)?, [1, 0, 0, 0, 0]);
        assert_eq!(machine.u32(0x2018)?, 5);
        assert_eq!(machine.u32(0x2014)?, 0);
        let bitmap = machine.read(0x2100, 5)?;
        let set = (0..=34u32)
            .filter(|bit| bitmap[(bit / 8) as usize] & (1 << (bit % 8)) != 0)
            .collect::<Vec<_>>();
        // Only the version bit Purplish reports; none of 7, 20, 29, 32 or 33 advertises a
        // driver feature this emulator does not implement.
        assert_eq!(set, [0]);
        // The interface enumeration probe asks for len=0x88 and only reads the ioctl status.
        machine.put(0x2018, &0x88u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(machine.u32(0x2018)?, 5);
        assert_eq!(machine.read(0x2100, 5)?, [1, 0, 0, 0, 0]);
        // A short buffer stays successful, as Purplish does, so no other client that used to
        // see ENOTSUP starts failing.
        machine.put(0x2018, &0u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        assert_eq!(machine.u32(0x2018)?, 0);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rssi_bounds_report_purplish_values_without_an_association() -> anyhow::Result<()> {
        use crate::{machine::Machine, pack::Pack, macho};
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        macho::map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;
        machine.put(0x2000, b"en0\0")?;
        // Power the card off so the RSSI bounds cannot come from an associated network.
        machine.put(0x2010, &19u32.to_le_bytes())?;
        machine.put(0x2014, &0u32.to_le_bytes())?;
        machine.put(0x2018, &0u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, true, 0), Ok(()));
        assert!(!machine.world.wifi_power.get());
        machine.put(0x2010, &106u32.to_le_bytes())?;
        machine.put(0x2018, &16u32.to_le_bytes())?;
        machine.put(0x201c, &0x2100u32.to_le_bytes())?;
        assert_eq!(machine.wifi_ioctl(0x2000, false, 501), Ok(()));
        let record = machine.read(0x2100, 16)?;
        let words = record
            .chunks_exact(4)
            .map(|word| i32::from_le_bytes(word.try_into().unwrap()))
            .collect::<Vec<_>>();
        // wifid reads data+4, +8 and +12 as RSSI_MIN, RSSI_MAX and RSSI_THRESHOLD.
        assert_eq!(words, [1, -90, -40, -80]);
        assert_eq!(machine.u32(0x2018)?, 16);
        assert_eq!(machine.u32(0x2014)?, 0);
        Ok(())
    }

    #[test]
    fn custom_chinese_ssid_bssid_security_and_states_query_cleanly_without_changing_device_mac() {
        let prev_cfg = config();
        let prev_mac = adapter();
        set_adapter_address([0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);

        // 1. Chinese SSID + WPA2 + custom BSSID
        let mut cfg = WifiConfig {
            ssid: "测试热点WiFi".into(),
            bssid: "02:11:22:33:44:55".into(),
            device_mac: Some("02:aa:bb:cc:dd:ee".into()),
            rssi_dbm: -52,
            channel: 36,
            security: WifiSecurity::Wpa2,
            state: WifiConnectionState::Connected,
            ipv4: Some("10.20.30.40".into()),
            gateway: Some("10.20.30.1".into()),
            dns: Some("1.1.1.1, 8.8.8.8".into()),
            source: WifiSourceMode::Simulated,
        };
        set_config(cfg.clone());
        let snap = snapshot();
        let scan = VecDeque::new();
        let (_, ssid_bytes) = guest::wifi_query(1, 64, &snap, true, &scan).unwrap();
        assert_eq!(ssid_bytes, "测试热点WiFi".as_bytes());
        let (_, auth_bytes) = guest::wifi_query(2, 12, &snap, true, &scan).unwrap();
        assert_eq!(auth_bytes, [1u32, 1, 8].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
        let (_, bssid_bytes) = guest::wifi_query(9, 6, &snap, true, &scan).unwrap();
        assert_eq!(bssid_bytes, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
        let (_, cur_rec) = guest::wifi_query(103, 140, &snap, true, &scan).unwrap();
        assert_eq!(u16::from_le_bytes(cur_rec[22..24].try_into().unwrap()), 0x0011); // ESS | Privacy
        assert_eq!(adapter(), [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);

        // 2. Same SSID, different BSSID -> BSSID changes, Device MAC stays identical.
        cfg.bssid = "02:99:88:77:66:55".into();
        set_config(cfg.clone());
        let snap2 = snapshot();
        let (_, bssid2) = guest::wifi_query(9, 6, &snap2, true, &scan).unwrap();
        assert_eq!(bssid2, [0x02, 0x99, 0x88, 0x77, 0x66, 0x55]);
        assert_eq!(adapter(), [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);

        // 3. Searching state reports APPLE80211_S_SCAN (1) and drops association + flags.
        cfg.state = WifiConnectionState::Searching;
        set_config(cfg.clone());
        let snap_s = snapshot();
        assert_eq!(guest::wifi_query(13, 8, &snap_s, true, &scan).unwrap().0, 1);
        assert_eq!(guest::wifi_query(1, 32, &snap_s, true, &scan), Err(6));
        assert_eq!(interface_flags(true), 0x8822);
        assert!(!outbound_traffic_allowed(true));

        // 4. Disconnected state reports APPLE80211_S_INIT (0).
        cfg.state = WifiConnectionState::Disconnected;
        set_config(cfg.clone());
        let snap_d = snapshot();
        assert_eq!(guest::wifi_query(13, 8, &snap_d, true, &scan).unwrap().0, 0);
        assert!(!outbound_traffic_allowed(true));

        // 5. Custom IPv4 / Gateway / Broadcast reflected in interface_record and route_message.
        cfg.state = WifiConnectionState::Connected;
        set_config(cfg);
        assert_eq!(ipv4_address(), [10, 20, 30, 40]);
        assert_eq!(ipv4_router(), [10, 20, 30, 1]);
        assert_eq!(ipv4_broadcast(), [10, 20, 30, 255]);
        let route = route_message(1, 2, [0, 0, 0, 0]);
        assert_eq!(&route[92 + 16 + 4..92 + 16 + 8], &[10, 20, 30, 1]);
        assert_eq!(&route[route.len() - 12..route.len() - 8], &[10, 20, 30, 40]);

        set_config(prev_cfg);
        set_adapter_address(prev_mac);
    }
}
