//! Live `locationd` observer and native `com.apple.locationd.simulation` MIG
//! bridge.
//!
//! Instead of guessing whether `locationd` is running from the guest session
//! state, this module tracks:
//! 1. `/usr/libexec/locationd` process `exec` and exit (`pid`, liveness),
//! 2. Actual Mach service check-ins delivered by `launchd`
//!    (`com.apple.locationd.registration`, `.simulation`, `.synchronous`, `.spi`),
//! 3. Actual MIG replies (`RetCode`) from `locationd`'s simulation server,
//! 4. Hardware capability + live Wi-Fi / Baseband availability coupling, and
//! 5. Live GPX route playback stepping and signal-loss transitions.

use crate::pack::Device;
use crate::location_config::{
    CF_ABSOLUTE_TIME_OFFSET, LocationConfig, LocationMode,
    ResolvedLocationSource, SimulatedFix, encode_cllocation_array_plist,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Synthetic kernel-bridge PID used exclusively in the `audit_token_t` of
/// host-originated `com.apple.locationd.simulation` MIG messages.
/// Only `/usr/libexec/locationd` querying `csops_audittoken` for this exact
/// `(pid, version)` receives the `com.apple.locationd.simulation` entitlement.
pub const HOST_LOCATION_SIM_PID: u32 = 0x3FFF_0001;
pub const HOST_LOCATION_SIM_VERSION: u32 = 1;

/// Mach MIG message IDs verified from iOS 5.1.1 (`9B206`) and iOS 6.1.3 (`10B329`)
/// `/usr/libexec/locationd` (`com.apple.locationd.simulation` subsystem `854683..854703`).
pub const MIG_SET_LOCATION_SIMULATION_TYPE: u32 = 854_684;
pub const MIG_SET_LOCATION_INTERVAL: u32 = 854_686;
pub const MIG_SET_LOCATION_REPEAT_BEHAVIOR: u32 = 854_688;
pub const MIG_CLEAR_SIMULATED_LOCATIONS: u32 = 854_689;
pub const MIG_APPEND_SIMULATED_LOCATIONS: u32 = 854_690;
pub const MIG_START_LOCATION_SIMULATION: u32 = 854_691;
pub const MIG_STOP_LOCATION_SIMULATION: u32 = 854_692;
pub const MIG_FLUSH: u32 = 854_702;

/// `CLSimulationDaemonCommLocationSimulationType`:
/// 0 = Raw / Immediate (delivers exact speed, course, and timestamp without interpolation),
/// 1 = EveryInterval (interpolates between queued waypoints and shifts timestamp by +1s),
/// 2 = MovingWithSpeed.
pub const SIM_TYPE_RAW: u32 = 0;
pub const SIM_TYPE_EVERY_INTERVAL: u32 = 1;
/// `CLSimulationDaemonCommLocationRepeatBehavior`:
/// 0 = Unavailable (fires kCLErrorLocationUnknown), 1 = RepeatLast, 2 = Loop.
pub const REPEAT_UNAVAILABLE: u32 = 0;
pub const REPEAT_LAST: u32 = 1;

const LOCATIOND_SERVICES: [&str; 4] = [
    "com.apple.locationd.simulation",
    "com.apple.locationd.registration",
    "com.apple.locationd.synchronous",
    "com.apple.locationd.spi",
];

pub const HOST_SIM_ENTITLEMENT_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.locationd.simulation</key>
	<true/>
</dict>
</plist>
"#;

pub fn host_sim_audit_token() -> [u32; 8] {
    [0, 0, 0, 0, 0, HOST_LOCATION_SIM_PID, 0, HOST_LOCATION_SIM_VERSION]
}

/// Complete Mach-O embedded entitlement slot (`0xfade7171` + big-endian length + XML plist)
/// matching `crate::signature::entitlement_blob`.
pub fn host_sim_entitlement_blob() -> Vec<u8> {
    let total = (8 + HOST_SIM_ENTITLEMENT_XML.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&0xfade_7171u32.to_be_bytes());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(HOST_SIM_ENTITLEMENT_XML);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocationdState {
    NotStarted,
    Starting,
    Ready,
    Exited(i32),
}

impl LocationdState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Exited(_) => "exited",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::NotStarted => "Not started".to_string(),
            Self::Starting => "Starting (awaiting check-in)".to_string(),
            Self::Ready => "Checked in (live)".to_string(),
            Self::Exited(code) => format!("Exited (status {code})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalAvailability {
    Disabled,
    Active(ResolvedLocationSource),
    SignalLost,
    Unavailable(&'static str),
}

impl SignalAvailability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Active(_) => "active",
            Self::SignalLost => "signal_lost",
            Self::Unavailable(_) => "unavailable",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Disabled => "Off (no host override)".to_string(),
            Self::Active(src) => format!("Active · {}", src.label()),
            Self::SignalLost => "Signal lost (simulated)".to_string(),
            Self::Unavailable(reason) => format!("No signal ({reason})"),
        }
    }
}

/// Pure capability + radio-state resolver combining Item 05 (Baseband),
/// Item 06 (Wi-Fi), and Item 07 (Location & GPS).
pub fn evaluate_signal_availability(
    device: Device,
    config: &LocationConfig,
    wifi_connected: bool,
    cellular_registered: bool,
) -> SignalAvailability {
    if config.mode == LocationMode::Disabled {
        return SignalAvailability::Disabled;
    }
    if config.signal_lost {
        return SignalAvailability::SignalLost;
    }
    let resolved = config.source.resolve(device);
    match resolved {
        ResolvedLocationSource::Gps => SignalAvailability::Active(ResolvedLocationSource::Gps),
        ResolvedLocationSource::Wifi => {
            if wifi_connected {
                SignalAvailability::Active(ResolvedLocationSource::Wifi)
            } else {
                SignalAvailability::Unavailable("Wi-Fi disconnected")
            }
        }
        ResolvedLocationSource::Cellular => {
            if cellular_registered {
                SignalAvailability::Active(ResolvedLocationSource::Cellular)
            } else {
                SignalAvailability::Unavailable("Cellular not registered")
            }
        }
    }
}

/// Thread-safe runtime snapshot shared between the guest `World` loop,
/// `control_socket` (`location_get`), and Device Inspector UI.
#[derive(Clone, Debug)]
pub struct LocationRuntimeSnapshot {
    pub device_has_gps: bool,
    pub device_has_cellular: bool,
    pub locationd_state: LocationdState,
    pub locationd_pid: Option<u32>,
    pub registered_services: Vec<String>,
    pub sim_port_ready: bool,
    pub availability: SignalAvailability,
    pub sim_applied: bool,
    pub last_mig_id: Option<u32>,
    pub last_mig_status: Option<i32>,
    pub mig_ok_count: u64,
    pub mig_err_count: u64,
    pub fixes_pushed: u64,
    pub gpx_index: usize,
    pub gpx_total: usize,
    pub gpx_playing: bool,
    pub current_fix: Option<SimulatedFix>,
}

impl Default for LocationRuntimeSnapshot {
    fn default() -> Self {
        Self {
            device_has_gps: false,
            device_has_cellular: false,
            locationd_state: LocationdState::NotStarted,
            locationd_pid: None,
            registered_services: Vec::new(),
            sim_port_ready: false,
            availability: SignalAvailability::Disabled,
            sim_applied: false,
            last_mig_id: None,
            last_mig_status: None,
            mig_ok_count: 0,
            mig_err_count: 0,
            fixes_pushed: 0,
            gpx_index: 0,
            gpx_total: 0,
            gpx_playing: false,
            current_fix: None,
        }
    }
}

impl LocationRuntimeSnapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "capabilities": {
                "gps": self.device_has_gps,
                "wifi": true,
                "cellular": self.device_has_cellular,
            },
            "locationd": {
                "state": self.locationd_state.as_str(),
                "label": self.locationd_state.label(),
                "pid": self.locationd_pid,
                "registered_services": self.registered_services,
                "sim_port_ready": self.sim_port_ready,
            },
            "simulation": {
                "availability": self.availability.as_str(),
                "availability_summary": self.availability.summary(),
                "applied": self.sim_applied,
                "last_mig_id": self.last_mig_id,
                "last_mig_status": self.last_mig_status,
                "mig_ok_count": self.mig_ok_count,
                "mig_err_count": self.mig_err_count,
                "fixes_pushed": self.fixes_pushed,
                "gpx_index": self.gpx_index,
                "gpx_total": self.gpx_total,
                "gpx_playing": self.gpx_playing,
                "current_fix": self.current_fix.as_ref().map(SimulatedFix::to_json),
            }
        })
    }
}

// Process-global live handles for the active runtime session (mirrors `wireless.rs`
// and `modem_usb.rs`; `World` also keeps all Mach port state per-instance for
// Item 08 multi-instance readiness).
static RUNTIME_CONFIG: LazyLock<Mutex<LocationConfig>> =
    LazyLock::new(|| Mutex::new(LocationConfig::default()));
static CONFIG_GENERATION: AtomicU64 = AtomicU64::new(0);
static RUNTIME_SNAPSHOT: LazyLock<Mutex<LocationRuntimeSnapshot>> =
    LazyLock::new(|| Mutex::new(LocationRuntimeSnapshot::default()));

pub fn set_runtime_config(config: LocationConfig) {
    if let Ok(mut guard) = RUNTIME_CONFIG.lock() {
        *guard = config;
    }
    CONFIG_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn runtime_config() -> LocationConfig {
    RUNTIME_CONFIG
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn config_generation() -> u64 {
    CONFIG_GENERATION.load(Ordering::Acquire)
}

pub fn reset_runtime_snapshot(device: Device) {
    if let Ok(mut guard) = RUNTIME_SNAPSHOT.lock() {
        *guard = LocationRuntimeSnapshot {
            device_has_gps: device.has_baseband(),
            device_has_cellular: device.has_baseband(),
            ..LocationRuntimeSnapshot::default()
        };
    }
}

pub fn runtime_snapshot() -> LocationRuntimeSnapshot {
    RUNTIME_SNAPSHOT
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn publish_snapshot(snap: &LocationRuntimeSnapshot) {
    if let Ok(mut guard) = RUNTIME_SNAPSHOT.lock() {
        *guard = snap.clone();
    }
}

/// Outgoing MIG message ready to enqueue on `locationd`'s `com.apple.locationd.simulation` port.
pub struct SimMigMessage {
    pub bytes: Vec<u8>,
    pub regions: Vec<(usize, crate::ool::Transfer)>,
    pub audit: [u32; 8],
}

fn push_words(dst: &mut Vec<u8>, ws: &[u32]) {
    for w in ws {
        dst.extend_from_slice(&w.to_le_bytes());
    }
}

/// Receiver-perspective simple MIG message (`msgh_bits = (MOVE_SEND << 8) | MOVE_SEND_ONCE`).
pub fn build_mig_empty(sim_port: u32, reply_port: u32, msgh_id: u32) -> SimMigMessage {
    let mut bytes = Vec::with_capacity(24);
    let bits: u32 = (17 << 8) | 18;
    push_words(&mut bytes, &[bits, 24, reply_port, sim_port, 0, msgh_id]);
    SimMigMessage {
        bytes,
        regions: Vec::new(),
        audit: host_sim_audit_token(),
    }
}

/// Receiver-perspective MIG message with 1 `u32` argument (`msgh_size = 36`).
pub fn build_mig_u32(sim_port: u32, reply_port: u32, msgh_id: u32, value: u32) -> SimMigMessage {
    let mut bytes = Vec::with_capacity(36);
    let bits: u32 = (17 << 8) | 18;
    // Standard little-endian NDR_record_t = [0, 0, 0, 0, 0, 1, 0, 0] -> words [0, 0x00000100].
    push_words(
        &mut bytes,
        &[bits, 36, reply_port, sim_port, 0, msgh_id, 0, 0x0000_0100, value],
    );
    SimMigMessage {
        bytes,
        regions: Vec::new(),
        audit: host_sim_audit_token(),
    }
}

/// Receiver-perspective MIG message with 1 `f64` argument (`msgh_size = 40`).
pub fn build_mig_f64(sim_port: u32, reply_port: u32, msgh_id: u32, value: f64) -> SimMigMessage {
    let mut bytes = Vec::with_capacity(40);
    let bits: u32 = (17 << 8) | 18;
    let raw = value.to_bits();
    let lo = raw as u32;
    let hi = (raw >> 32) as u32;
    push_words(
        &mut bytes,
        &[bits, 40, reply_port, sim_port, 0, msgh_id, 0, 0x0000_0100, lo, hi],
    );
    SimMigMessage {
        bytes,
        regions: Vec::new(),
        audit: host_sim_audit_token(),
    }
}

/// Receiver-perspective complex MIG message for `CLSimulationDaemonAppendSimulatedLocations`
/// (`id = 854690`, `msgh_size = 52`, OOL descriptor at offset `0x1c`).
pub fn build_mig_append_locations(
    sim_port: u32,
    reply_port: u32,
    fixes: &[SimulatedFix],
) -> SimMigMessage {
    let plist = encode_cllocation_array_plist(fixes);
    let len = plist.len() as u32;
    let mut bytes = Vec::with_capacity(52);
    let bits: u32 = 0x8000_0000 | (17 << 8) | 18;
    // Offset 0x00..0x18: mach_msg_header_t
    // Offset 0x18: msgh_descriptor_count = 1
    // Offset 0x1c: ool.address = 0 (filled on copy_out by mach::receive_msg)
    // Offset 0x20: ool.size = len
    // Offset 0x24: ool flags/type = MACH_MSG_OOL_DESCRIPTOR (1) << 24
    // Offset 0x28..0x30: NDR_record_t = [0, 0x00000100]
    // Offset 0x30: count = len (must equal ool.size)
    push_words(
        &mut bytes,
        &[
            bits,
            52,
            reply_port,
            sim_port,
            0,
            MIG_APPEND_SIMULATED_LOCATIONS,
            1,
            0,
            len,
            0x0100_0000,
            0,
            0x0000_0100,
            len,
        ],
    );
    SimMigMessage {
        bytes,
        regions: vec![(0x1c, crate::ool::Transfer::Bytes(Rc::from(plist)))],
        audit: host_sim_audit_token(),
    }
}

/// Per-instance `locationd` observer and simulation controller attached to `World`.
#[derive(Default)]
pub struct LocationSimBridge {
    device: Option<Device>,
    /// Pending `locationd` -> `launchd` `bootstrap_check_in` requests keyed by reply port.
    pending_checkins: HashMap<u32, &'static str>,
    /// `locationd`'s live receive port for `com.apple.locationd.simulation`.
    sim_port: Option<u32>,
    /// Kernel-owned reply port receiving MIG reply messages from `locationd`.
    reply_port: Option<u32>,
    /// Live snapshot of observed `locationd` state and applied simulation.
    snapshot: LocationRuntimeSnapshot,
    /// Last applied config generation + radio state tuple so we push on every real delta.
    last_synced_gen: u64,
    last_synced_wifi_gen: u64,
    last_synced_availability: Option<SignalAvailability>,
    /// Whether `CLSimulationController` is currently started inside `locationd`.
    simulation_running: bool,
    /// GPX playback state.
    gpx_index: usize,
    gpx_last_step: Option<Instant>,
    gpx_finished: bool,
    /// Periodic refresh timestamp for Fixed/GPX active simulation so newly
    /// attaching apps always observe a fresh fix.
    last_fix_push: Option<Instant>,
    /// Track last applied config to detect mode/route changes vs minor toggles.
    last_config: Option<LocationConfig>,
}

impl LocationSimBridge {
    pub fn init_device(&mut self, device: Device) {
        self.device = Some(device);
        self.snapshot.device_has_gps = device.has_baseband();
        self.snapshot.device_has_cellular = device.has_baseband();
        publish_snapshot(&self.snapshot);
    }

    pub fn sim_port(&self) -> Option<u32> {
        self.sim_port
    }

    /// True when the bridge has unapplied local state (initial device setup, or
    /// `com.apple.locationd.simulation` just checked in and has not synced yet).
    #[inline]
    pub fn needs_sync(&self, device: Device) -> bool {
        self.device != Some(device)
            || (self.sim_port.is_some() && self.last_synced_availability.is_none())
    }

    pub fn ensure_reply_port(&mut self, alloc: impl FnOnce() -> u32) -> u32 {
        *self.reply_port.get_or_insert_with(alloc)
    }

    /// Called when `/usr/libexec/locationd` executes in the guest.
    pub fn note_locationd_exec(&mut self, pid: u32) {
        self.snapshot.locationd_state = LocationdState::Starting;
        self.snapshot.locationd_pid = Some(pid);
        self.snapshot.registered_services.clear();
        self.snapshot.sim_port_ready = false;
        self.snapshot.sim_applied = false;
        self.sim_port = None;
        self.pending_checkins.clear();
        self.simulation_running = false;
        self.last_synced_availability = None;
        publish_snapshot(&self.snapshot);
    }

    /// Called when any guest process exits; clears live state if it was `locationd`.
    pub fn note_process_exit(&mut self, pid: u32, exit_status: i32) {
        if self.snapshot.locationd_pid == Some(pid) {
            self.snapshot.locationd_state = LocationdState::Exited(exit_status);
            self.snapshot.locationd_pid = None;
            self.snapshot.registered_services.clear();
            self.snapshot.sim_port_ready = false;
            self.snapshot.sim_applied = false;
            self.sim_port = None;
            self.pending_checkins.clear();
            self.simulation_running = false;
            self.last_synced_availability = None;
            publish_snapshot(&self.snapshot);
        }
    }

    /// Inspect a Mach message sent by `locationd` to `launchd` for a
    /// `bootstrap_check_in` naming one of the 4 `com.apple.locationd.*` services.
    pub fn observe_locationd_send(&mut self, sender_pid: u32, reply_port: u32, msg_bytes: &[u8]) {
        if reply_port == 0 {
            return;
        }
        // Track PID even if exec notification raced.
        if self.snapshot.locationd_pid.is_none() {
            self.snapshot.locationd_pid = Some(sender_pid);
            if self.snapshot.locationd_state == LocationdState::NotStarted {
                self.snapshot.locationd_state = LocationdState::Starting;
            }
        }
        for svc in LOCATIOND_SERVICES {
            if msg_bytes.windows(svc.len()).any(|w| w == svc.as_bytes()) {
                self.pending_checkins.insert(reply_port, svc);
                break;
            }
        }
    }

    /// Inspect a Mach reply sent by `launchd` (PID 1) carrying `MOVE_RECEIVE`
    /// rights back to `locationd`.
    pub fn observe_launchd_reply(&mut self, dest_port: u32, receive_rights: &[u32]) {
        let Some(svc) = self.pending_checkins.remove(&dest_port) else {
            return;
        };
        let Some(&port) = receive_rights.first() else {
            return;
        };
        let mut set: BTreeSet<String> = self.snapshot.registered_services.iter().cloned().collect();
        set.insert(svc.to_string());
        self.snapshot.registered_services = set.into_iter().collect();

        if svc == "com.apple.locationd.simulation" {
            self.sim_port = Some(port);
            self.snapshot.sim_port_ready = true;
            self.snapshot.locationd_state = LocationdState::Ready;
            // Force immediate sync of the active LocationConfig on the next poll.
            self.last_synced_availability = None;
            self.last_synced_gen = 0;
        }
        publish_snapshot(&self.snapshot);
    }

    /// Record a real MIG reply sent by `locationd` back to our `reply_port`.
    pub fn record_mig_reply(&mut self, msgh_id: u32, ret_code: i32) {
        self.snapshot.last_mig_id = Some(msgh_id);
        self.snapshot.last_mig_status = Some(ret_code);
        if ret_code == 0 {
            self.snapshot.mig_ok_count += 1;
            if msgh_id == MIG_FLUSH + 100 || msgh_id == MIG_START_LOCATION_SIMULATION + 100 {
                self.snapshot.sim_applied = self.simulation_running;
            } else if msgh_id == MIG_STOP_LOCATION_SIMULATION + 100 {
                self.snapshot.sim_applied = false;
            }
        } else {
            self.snapshot.mig_err_count += 1;
            if std::env::var_os("ALUMINA_TRACE_LOCATION").is_some() {
                eprintln!(
                    "location_sim MIG reply error: id={msgh_id} ret={ret_code}"
                );
            }
        }
        publish_snapshot(&self.snapshot);
    }

    /// Build any MIG messages that need to be sent to `locationd` right now
    /// (called periodically from the guest scheduler loop).
    pub fn poll_pending_messages(
        &mut self,
        device: Device,
        reply_port: u32,
        wifi_connected: bool,
        wifi_gen: u64,
        cellular_registered: bool,
        guest_unix_now: f64,
    ) -> Vec<SimMigMessage> {
        if self.device != Some(device) {
            self.init_device(device);
        }
        let config_gen = config_generation();
        let mut config = runtime_config();
        config.sanitize_for_device(device);

        let availability =
            evaluate_signal_availability(device, &config, wifi_connected, cellular_registered);

        let config_changed = config_gen != self.last_synced_gen
            || self.last_config.as_ref() != Some(&config);
        let radio_changed = wifi_gen != self.last_synced_wifi_gen
            || self.last_synced_availability.as_ref() != Some(&availability);

        if config_changed {
            // Reset GPX cursor if route changed or play restarted from finished.
            let route_changed = self.last_config.as_ref().is_none_or(|prev| {
                prev.mode != config.mode
                    || prev.gpx_points != config.gpx_points
                    || (!prev.gpx_playing && config.gpx_playing && self.gpx_finished)
            });
            if route_changed {
                self.gpx_index = 0;
                self.gpx_finished = false;
                self.gpx_last_step = None;
            }
        }

        self.snapshot.availability = availability.clone();
        self.snapshot.gpx_total = config.gpx_points.len();
        self.snapshot.gpx_playing =
            config.mode == LocationMode::GpxRoute && config.gpx_playing && !self.gpx_finished;

        let Some(sim_port) = self.sim_port else {
            // Update snapshot even before locationd checks in so UI/RPC see availability.
            self.snapshot.gpx_index = self.gpx_index;
            publish_snapshot(&self.snapshot);
            return Vec::new();
        };

        let now = Instant::now();
        let mut gpx_stepped = false;
        if matches!(availability, SignalAvailability::Active(_))
            && config.mode == LocationMode::GpxRoute
            && config.gpx_playing
            && !config.gpx_points.is_empty()
            && !self.gpx_finished
        {
            let delay = Duration::from_secs_f64(config.gpx_step_delay_secs(self.gpx_index));
            if let Some(last) = self.gpx_last_step {
                if now.duration_since(last) >= delay {
                    if self.gpx_index + 1 < config.gpx_points.len() {
                        self.gpx_index += 1;
                        gpx_stepped = true;
                        self.gpx_last_step = Some(now);
                    } else if config.gpx_loop {
                        self.gpx_index = 0;
                        gpx_stepped = true;
                        self.gpx_last_step = Some(now);
                    } else {
                        self.gpx_finished = true;
                        self.snapshot.gpx_playing = false;
                    }
                }
            } else {
                self.gpx_last_step = Some(now);
            }
        }

        // Refresh active fixed fixes every 1s using the guest's live wall clock
        // so CLLocationManager clients see continuously advancing timestamps
        // with zero host/guest clock skew while GPX steps on its own interval.
        let periodic_refresh = matches!(availability, SignalAvailability::Active(_))
            && self.simulation_running
            && config.mode == LocationMode::Fixed
            && self
                .last_fix_push
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(1));

        if !config_changed && !radio_changed && !gpx_stepped && !periodic_refresh {
            return Vec::new();
        }

        self.last_synced_gen = config_gen;
        self.last_synced_wifi_gen = wifi_gen;
        self.last_synced_availability = Some(availability.clone());
        self.last_config = Some(config.clone());
        self.snapshot.gpx_index = self.gpx_index;

        let mut msgs = Vec::new();
        match &availability {
            SignalAvailability::Active(_) => {
                let unix_now = if guest_unix_now.is_finite() && guest_unix_now > CF_ABSOLUTE_TIME_OFFSET {
                    guest_unix_now
                } else {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(CF_ABSOLUTE_TIME_OFFSET)
                };
                let cf_now = unix_now - CF_ABSOLUTE_TIME_OFFSET;
                if let Some(fix) = config.fix_at(device, self.gpx_index, cf_now) {
                    msgs.push(build_mig_empty(
                        sim_port,
                        reply_port,
                        MIG_CLEAR_SIMULATED_LOCATIONS,
                    ));
                    msgs.push(build_mig_u32(
                        sim_port,
                        reply_port,
                        MIG_SET_LOCATION_SIMULATION_TYPE,
                        SIM_TYPE_EVERY_INTERVAL,
                    ));
                    msgs.push(build_mig_f64(
                        sim_port,
                        reply_port,
                        MIG_SET_LOCATION_INTERVAL,
                        0.0,
                    ));
                    msgs.push(build_mig_u32(
                        sim_port,
                        reply_port,
                        MIG_SET_LOCATION_REPEAT_BEHAVIOR,
                        REPEAT_LAST,
                    ));
                    msgs.push(build_mig_append_locations(
                        sim_port,
                        reply_port,
                        std::slice::from_ref(&fix),
                    ));
                    msgs.push(build_mig_empty(
                        sim_port,
                        reply_port,
                        MIG_START_LOCATION_SIMULATION,
                    ));
                    msgs.push(build_mig_empty(sim_port, reply_port, MIG_FLUSH));

                    self.simulation_running = true;
                    self.last_fix_push = Some(now);
                    self.snapshot.fixes_pushed += 1;
                    self.snapshot.current_fix = Some(fix);
                }
            }
            SignalAvailability::SignalLost | SignalAvailability::Unavailable(_) => {
                // Trigger locationd's own LocationUnavailable notification path
                // (RepeatBehavior = 0 + empty queue + Start + Flush) so active
                // CLLocationManager clients see signal loss immediately, then stop.
                msgs.push(build_mig_empty(
                    sim_port,
                    reply_port,
                    MIG_CLEAR_SIMULATED_LOCATIONS,
                ));
                msgs.push(build_mig_u32(
                    sim_port,
                    reply_port,
                    MIG_SET_LOCATION_REPEAT_BEHAVIOR,
                    REPEAT_UNAVAILABLE,
                ));
                msgs.push(build_mig_empty(
                    sim_port,
                    reply_port,
                    MIG_START_LOCATION_SIMULATION,
                ));
                msgs.push(build_mig_empty(sim_port, reply_port, MIG_FLUSH));
                msgs.push(build_mig_empty(
                    sim_port,
                    reply_port,
                    MIG_STOP_LOCATION_SIMULATION,
                ));
                msgs.push(build_mig_empty(sim_port, reply_port, MIG_FLUSH));

                self.simulation_running = false;
                self.snapshot.sim_applied = false;
                self.snapshot.current_fix = None;
            }
            SignalAvailability::Disabled => {
                if self.simulation_running {
                    msgs.push(build_mig_empty(
                        sim_port,
                        reply_port,
                        MIG_STOP_LOCATION_SIMULATION,
                    ));
                    msgs.push(build_mig_empty(
                        sim_port,
                        reply_port,
                        MIG_CLEAR_SIMULATED_LOCATIONS,
                    ));
                    msgs.push(build_mig_empty(sim_port, reply_port, MIG_FLUSH));
                }
                self.simulation_running = false;
                self.snapshot.sim_applied = false;
                self.snapshot.current_fix = None;
            }
        }

        publish_snapshot(&self.snapshot);
        msgs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location_config::{LocationMode, LocationSource, parse_gpx_xml, SAMPLE_GPX_CUPERTINO};

    #[test]
    fn entitlement_blob_has_valid_code_signature_header() {
        let blob = host_sim_entitlement_blob();
        assert_eq!(&blob[0..4], &0xfade_7171u32.to_be_bytes());
        assert_eq!(u32::from_be_bytes(blob[4..8].try_into().unwrap()) as usize, blob.len());
        let xml = std::str::from_utf8(&blob[8..]).unwrap();
        assert!(xml.contains("<key>com.apple.locationd.simulation</key>"));
        assert!(xml.contains("<true/>"));
    }

    #[test]
    fn signal_availability_couples_hardware_wifi_and_baseband() {
        let mut cfg = LocationConfig::default();
        cfg.mode = LocationMode::Fixed;

        // iPhone Auto -> GPS (works even if Wi-Fi is disconnected).
        assert_eq!(
            evaluate_signal_availability(Device::IPhone4_1, &cfg, false, false),
            SignalAvailability::Active(ResolvedLocationSource::Gps)
        );
        // iPod Auto -> Wi-Fi / Network (requires Wi-Fi Connected).
        assert_eq!(
            evaluate_signal_availability(Device::IPod5_1, &cfg, true, false),
            SignalAvailability::Active(ResolvedLocationSource::Wifi)
        );
        assert_eq!(
            evaluate_signal_availability(Device::IPod5_1, &cfg, false, false),
            SignalAvailability::Unavailable("Wi-Fi disconnected")
        );
        // iPhone Cellular -> requires Baseband registered.
        cfg.source = LocationSource::Cellular;
        assert_eq!(
            evaluate_signal_availability(Device::IPhone4_1, &cfg, true, false),
            SignalAvailability::Unavailable("Cellular not registered")
        );
        assert_eq!(
            evaluate_signal_availability(Device::IPhone4_1, &cfg, false, true),
            SignalAvailability::Active(ResolvedLocationSource::Cellular)
        );
        // Explicit signal_lost overrides all sources.
        cfg.signal_lost = true;
        assert_eq!(
            evaluate_signal_availability(Device::IPhone4_1, &cfg, true, true),
            SignalAvailability::SignalLost
        );
    }

    #[test]
    fn mig_wire_packets_match_locationd_stub_sizes_and_ids() {
        let clear = build_mig_empty(0x100, 0x200, MIG_CLEAR_SIMULATED_LOCATIONS);
        assert_eq!(clear.bytes.len(), 24);
        assert_eq!(u32::from_le_bytes(clear.bytes[0..4].try_into().unwrap()) >> 31, 0);
        assert_eq!(u32::from_le_bytes(clear.bytes[20..24].try_into().unwrap()), 854_689);

        let rpt = build_mig_u32(0x100, 0x200, MIG_SET_LOCATION_REPEAT_BEHAVIOR, REPEAT_LAST);
        assert_eq!(rpt.bytes.len(), 36);
        assert_eq!(u32::from_le_bytes(rpt.bytes[32..36].try_into().unwrap()), 1);

        let iv = build_mig_f64(0x100, 0x200, MIG_SET_LOCATION_INTERVAL, 1.0);
        assert_eq!(iv.bytes.len(), 40);
        let iv_val = f64::from_bits(u64::from_le_bytes(iv.bytes[32..40].try_into().unwrap()));
        assert_eq!(iv_val, 1.0);

        let fix = SimulatedFix {
            latitude: 37.33182,
            longitude: -122.03118,
            altitude: 18.0,
            horizontal_accuracy: 5.0,
            vertical_accuracy: 3.0,
            speed: 1.5,
            course: 45.0,
            cf_timestamp: 789_000_000.0,
            cl_type: 1,
        };
        let app = build_mig_append_locations(0x100, 0x200, &[fix]);
        assert_eq!(app.bytes.len(), 52);
        assert_eq!(u32::from_le_bytes(app.bytes[0..4].try_into().unwrap()) >> 31, 1);
        assert_eq!(u32::from_le_bytes(app.bytes[24..28].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(app.bytes[36..40].try_into().unwrap()), 0x0100_0000);
        let ool_sz = u32::from_le_bytes(app.bytes[32..36].try_into().unwrap());
        let cnt = u32::from_le_bytes(app.bytes[48..52].try_into().unwrap());
        assert_eq!(ool_sz, cnt);
        assert_eq!(app.regions.len(), 1);
        assert_eq!(app.regions[0].0, 0x1c);
        assert_eq!(app.regions[0].1.len(), ool_sz);
    }

    #[test]
    fn bridge_tracks_locationd_checkin_sync_and_exit() {
        let mut bridge = LocationSimBridge::default();
        bridge.init_device(Device::IPhone4_1);
        assert_eq!(bridge.snapshot.locationd_state, LocationdState::NotStarted);

        bridge.note_locationd_exec(142);
        assert_eq!(bridge.snapshot.locationd_state, LocationdState::Starting);
        assert_eq!(bridge.snapshot.locationd_pid, Some(142));

        // Simulate locationd bootstrap_check_in for com.apple.locationd.simulation.
        bridge.observe_locationd_send(142, 0x555, b"\0\0com.apple.locationd.simulation\0");
        bridge.observe_launchd_reply(0x555, &[0x777]);
        assert_eq!(bridge.snapshot.locationd_state, LocationdState::Ready);
        assert_eq!(bridge.sim_port(), Some(0x777));

        let route = parse_gpx_xml(SAMPLE_GPX_CUPERTINO).unwrap();
        let mut cfg = LocationConfig::default();
        cfg.mode = LocationMode::GpxRoute;
        cfg.gpx_name = route.name;
        cfg.gpx_points = route.points;
        cfg.gpx_playing = true;
        set_runtime_config(cfg);

        let guest_unix = CF_ABSOLUTE_TIME_OFFSET + 800_000_000.0;
        let msgs = bridge.poll_pending_messages(Device::IPhone4_1, 0x999, true, 1, false, guest_unix);
        assert_eq!(msgs.len(), 7);
        assert_eq!(
            bridge.snapshot.current_fix.as_ref().map(|f| f.cf_timestamp),
            Some(800_000_000.0)
        );
        bridge.record_mig_reply(MIG_FLUSH + 100, 0);
        assert!(bridge.snapshot.sim_applied);
        assert_eq!(bridge.snapshot.mig_ok_count, 1);

        // Exiting locationd clears live port and applied status immediately.
        bridge.note_process_exit(142, 0);
        assert_eq!(bridge.snapshot.locationd_state, LocationdState::Exited(0));
        assert_eq!(bridge.sim_port(), None);
        assert!(!bridge.snapshot.sim_applied);
    }
}
