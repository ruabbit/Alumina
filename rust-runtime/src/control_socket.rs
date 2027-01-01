//! Local Unix-domain JSON-RPC 2.0 control server (`--control-socket <path.sock>`).
//!
//! Works identically in both visible GUI (`ui::open`) and headless (`--run`)
//! launches by sharing the runtime's `input::Input`, `display::Monitor`,
//! `stop: Arc<AtomicBool>`, and a bounded guest console `LogRing`.
use crate::{display::Monitor, input::Input};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const ACTION_NONE: u8 = 0;
pub const ACTION_STOP_QUIT: u8 = 1;
pub const ACTION_REBOOT: u8 = 2;

const MAX_LOG_LINES: usize = 4096;

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub seq: u64,
    pub text: String,
}

#[derive(Default)]
pub struct LogRing {
    next_seq: u64,
    entries: VecDeque<LogEntry>,
}

impl LogRing {
    pub fn push(&mut self, line: &str) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.entries.len() >= MAX_LOG_LINES {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            seq,
            text: line.to_owned(),
        });
    }

    pub fn query(&self, limit: usize, since_seq: Option<u64>, filter: Option<&str>) -> (Vec<LogEntry>, u64) {
        let mut out: Vec<LogEntry> = self
            .entries
            .iter()
            .filter(|e| since_seq.is_none_or(|s| e.seq >= s))
            .filter(|e| filter.is_none_or(|f| f.is_empty() || e.text.contains(f)))
            .cloned()
            .collect();
        if limit > 0 && out.len() > limit {
            let drain = out.len() - limit;
            out.drain(..drain);
        }
        (out, self.next_seq)
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeMeta {
    pub mode: &'static str,
    pub device: String,
    pub ios: String,
    pub build: String,
    pub instance_id: String,
    pub instance_name: String,
    pub profile_id: Option<String>,
    pub profile_name: Option<String>,
    pub volume_dir: Option<String>,
    pub log_path: Option<String>,
    pub ssh_port: Option<u16>,
    pub gdb_addr: Option<String>,
    pub usbmuxd_socket: Option<String>,
    pub bg_workers: usize,
    pub port_forwards: Vec<String>,
    pub started_unix_ms: u64,
}

#[derive(Clone)]
pub struct ControlState {
    pub input: Input,
    pub screen: Monitor,
    pub stop: Arc<AtomicBool>,
    pub external_action: Arc<AtomicU8>,
    pub logs: Arc<Mutex<LogRing>>,
    pub meta: RuntimeMeta,
    pub started: Instant,
}

pub struct ControlServer {
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ControlServer {
    pub fn start(socket_path: &Path, state: ControlState) -> Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create control socket dir {}", parent.display()))?;
        }
        crate::instances::ensure_unix_socket_available(socket_path, "control socket")?;
        let listener = UnixListener::bind(socket_path)
            .with_context(|| format!("bind control socket {}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .context("set control socket nonblocking")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600));
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = shutdown.clone();
        let path_owned = socket_path.to_path_buf();

        let handle = thread::Builder::new()
            .name("control-socket".into())
            .spawn(move || {
                while !shutdown_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let st = state.clone();
                            let sd = shutdown_bg.clone();
                            let _ = thread::Builder::new()
                                .name("control-client".into())
                                .spawn(move || handle_client(stream, st, sd));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .context("spawn control-socket thread")?;

        Ok(Self {
            socket_path: path_owned,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn handle_client(stream: UnixStream, state: ControlState, shutdown: Arc<AtomicBool>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut writer = writer_stream;
    let mut line = String::new();
    while !shutdown.load(Ordering::Acquire) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let reply = dispatch_json_line(trimmed, &state);
                let Ok(mut encoded) = serde_json::to_vec(&reply) else {
                    break;
                };
                encoded.push(b'\n');
                if writer.write_all(&encoded).is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                continue;
            }
            Err(_) => break,
        }
    }
}

pub fn dispatch_json_line(line: &str, state: &ControlState) -> Value {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("parse error: {e}") }
            });
        }
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32600, "message": "missing string method" }
        });
    };
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    match handle_method(method, &params, state) {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }),
        Err(e) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32000, "message": format!("{e:#}") }
        }),
    }
}

fn handle_method(method: &str, params: &Value, state: &ControlState) -> Result<Value> {
    match method {
        "ping" => Ok(json!({
            "pong": true,
            "pid": std::process::id(),
            "mode": state.meta.mode,
        })),
        "status" => {
            let f = state.screen.lock().unwrap().clone();
            let (px, pt) = match f.size {
                Some(sz) => {
                    let (pw, ph) = sz.points();
                    (json!([sz.width, sz.height]), json!([pw, ph]))
                }
                None => (Value::Null, Value::Null),
            };
            Ok(json!({
                "running": !state.stop.load(Ordering::Relaxed),
                "pid": std::process::id(),
                "mode": state.meta.mode,
                "device": state.meta.device,
                "ios": state.meta.ios,
                "build": state.meta.build,
                "instance_id": state.meta.instance_id,
                "instance_name": state.meta.instance_name,
                "profile_id": state.meta.profile_id,
                "profile_name": state.meta.profile_name,
                "volume_dir": state.meta.volume_dir,
                "log_path": state.meta.log_path,
                "screen_px": px,
                "screen_pt": pt,
                "frame_sequence": f.sequence,
                "has_frame": f.pixels.is_some(),
                "asleep": f.asleep,
                "ssh_port": state.meta.ssh_port,
                "gdb_addr": state.meta.gdb_addr,
                "usbmuxd_socket": state.meta.usbmuxd_socket,
                "bg_workers": state.meta.bg_workers,
                "port_forwards": state.meta.port_forwards,
                "started_unix_ms": state.meta.started_unix_ms,
                "uptime_s": (state.started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            }))
        }
        "screenshot" => {
            let frame = state.screen.lock().unwrap().clone();
            let (Some(size), Some(pixels)) = (frame.size, frame.pixels) else {
                anyhow::bail!("no display frame rendered yet");
            };
            let png = encode_rgba_to_rgb_png(size.width, size.height, &pixels)?;
            let sha256 = hex_lower(&Sha256::digest(&png));
            let save_path = params.get("path").and_then(Value::as_str);
            if let Some(p) = save_path {
                let path = Path::new(p);
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, &png).with_context(|| format!("write screenshot to {p}"))?;
            }
            let include_b64 = params
                .get("include_base64")
                .and_then(Value::as_bool)
                .unwrap_or(save_path.is_none());
            let mut out = json!({
                "width": size.width,
                "height": size.height,
                "points_width": size.points().0,
                "points_height": size.points().1,
                "sequence": frame.sequence,
                "asleep": frame.asleep,
                "bytes": png.len(),
                "sha256": sha256,
                "path": save_path,
            });
            if include_b64 {
                out["png_base64"] = Value::String(base64_encode(&png));
            }
            Ok(out)
        }
        "tap" => {
            let x = req_f32(params, "x")?;
            let y = req_f32(params, "y")?;
            let hold_ms = params.get("hold_ms").and_then(Value::as_u64).unwrap_or(80).min(5000);
            crate::input::enqueue(&state.input, 1, x, y);
            thread::sleep(Duration::from_millis(hold_ms));
            crate::input::enqueue(&state.input, 3, x, y);
            Ok(json!({ "ok": true, "action": "tap", "x": x, "y": y, "hold_ms": hold_ms }))
        }
        "long_press" => {
            let x = req_f32(params, "x")?;
            let y = req_f32(params, "y")?;
            let duration_ms = params
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(800)
                .clamp(100, 10000);
            crate::input::enqueue(&state.input, 1, x, y);
            thread::sleep(Duration::from_millis(duration_ms));
            crate::input::enqueue(&state.input, 3, x, y);
            Ok(json!({ "ok": true, "action": "long_press", "x": x, "y": y, "duration_ms": duration_ms }))
        }
        "swipe" => {
            let x1 = req_f32(params, "x1")?;
            let y1 = req_f32(params, "y1")?;
            let x2 = req_f32(params, "x2")?;
            let y2 = req_f32(params, "y2")?;
            let duration_ms = params
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(300)
                .clamp(30, 5000);
            let steps = params
                .get("steps")
                .and_then(Value::as_u64)
                .unwrap_or((duration_ms / 16).clamp(6, 40))
                .clamp(2, 120) as u32;
            let step_delay = Duration::from_millis((duration_ms / u64::from(steps)).max(8));
            crate::input::enqueue(&state.input, 1, x1, y1);
            thread::sleep(step_delay);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let x = x1 + (x2 - x1) * t;
                let y = y1 + (y2 - y1) * t;
                crate::input::enqueue(&state.input, 2, x, y);
                thread::sleep(step_delay);
            }
            crate::input::enqueue(&state.input, 3, x2, y2);
            Ok(json!({
                "ok": true,
                "action": "swipe",
                "from": [x1, y1],
                "to": [x2, y2],
                "steps": steps,
                "duration_ms": duration_ms
            }))
        }
        "type_text" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .context("type_text requires string param 'text'")?;
            let delay_ms = params.get("delay_ms").and_then(Value::as_u64).unwrap_or(35).min(500);
            let mut sent = 0usize;
            for ch in text.chars() {
                let (flags, usage, scalar, base) = char_to_tlinput_key(ch);
                send_key_packet(&state.input, 11, flags, usage, scalar, base);
                thread::sleep(Duration::from_millis(delay_ms / 2 + 5));
                send_key_packet(&state.input, 12, flags, usage, scalar, base);
                if delay_ms > 0 {
                    thread::sleep(Duration::from_millis(delay_ms));
                }
                sent += 1;
            }
            Ok(json!({ "ok": true, "action": "type_text", "chars_sent": sent }))
        }
        "button" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .context("button requires string param 'name' (home|lock|power|sleep|wake)")?;
            let hold_ms = params.get("hold_ms").and_then(Value::as_u64).unwrap_or(120).min(3000);
            let (down, up) = match name.to_ascii_lowercase().as_str() {
                "home" => (4u32, 5u32),
                "lock" | "power" | "sleep" | "wake" => (6u32, 7u32),
                other => anyhow::bail!("unsupported button {other:?}; expected home|lock|power|sleep|wake"),
            };
            crate::input::enqueue(&state.input, down, 0.0, 0.0);
            thread::sleep(Duration::from_millis(hold_ms));
            crate::input::enqueue(&state.input, up, 0.0, 0.0);
            Ok(json!({ "ok": true, "action": "button", "name": name, "hold_ms": hold_ms }))
        }
        "logs" => {
            let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(200).min(MAX_LOG_LINES as u64) as usize;
            let since_seq = params.get("since_seq").and_then(Value::as_u64);
            let filter = params.get("filter").and_then(Value::as_str);
            let (entries, next_seq) = state.logs.lock().unwrap().query(limit, since_seq, filter);
            let lines: Vec<Value> = entries
                .into_iter()
                .map(|e| json!({ "seq": e.seq, "text": e.text }))
                .collect();
            Ok(json!({
                "lines": lines,
                "count": lines.len(),
                "next_seq": next_seq,
            }))
        }
        "perf_snapshot" => {
            let frame = state.screen.lock().unwrap().clone();
            let p = frame.perf;
            Ok(json!({
                "active": p.active,
                "fps": p.fps,
                "frame_ms": p.frame_ms,
                "mips": p.mips,
                "syscalls_per_sec": p.syscalls_per_sec,
                "native_blocks": p.native_blocks,
                "sync_compiles": p.sync_compiles,
                "lift_hits": p.lift_hits,
                "lift_misses": p.lift_misses,
                "lift_hit_rate": p.lift_hit_rate,
                "jit_hit_rate": p.jit_hit_rate,
                "fallback_sources": p.fallback_sources,
                "fallback_hits": p.fallback_hits,
                "fallback_lookups": p.fallback_lookups,
                "fallback_hit_rate": p.fallback_hit_rate,
                "fallback_native_hits": p.fallback_native_hits,
                "processes": p.processes,
                "frames": p.frames,
                "elapsed_secs": p.elapsed_secs,
                "frame_sequence": frame.sequence,
                "asleep": frame.asleep,
            }))
        }
        "wifi_get" => {
            let cfg = crate::wireless::config();
            let snap = crate::wireless::snapshot();
            let ip = crate::wireless::ipv4_address();
            let gw = crate::wireless::ipv4_router();
            let dns: Vec<String> = crate::wireless::dns_servers()
                .into_iter()
                .map(|o| format!("{}.{}.{}.{}", o[0], o[1], o[2], o[3]))
                .collect();
            Ok(json!({
                "config": cfg.to_json(),
                "effective": {
                    "source": if snap.simulated { "simulated" } else { "host_mac" },
                    "ssid": snap.current,
                    "bssid": snap.current.as_deref().and_then(|s| snap.networks.get(s)).map(|ap| ap.bssid.as_str()),
                    "rssi_dbm": snap.current.as_deref().and_then(|s| snap.networks.get(s)).map(|ap| ap.rssi),
                    "channel": snap.current.as_deref().and_then(|s| snap.networks.get(s)).map(|ap| ap.channel),
                    "security": snap.current.as_deref().and_then(|s| snap.networks.get(s)).map(|ap| ap.security.as_str()),
                    "state": snap.state.as_str(),
                    "device_mac": crate::wireless::adapter_mac_string(),
                    "ipv4": format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                    "gateway": format!("{}.{}.{}.{}", gw[0], gw[1], gw[2], gw[3]),
                    "dns": dns,
                    "outbound_allowed": crate::wireless::outbound_traffic_allowed(true),
                }
            }))
        }
        "wifi_set" => {
            let cur = crate::wireless::config();
            let next = cur
                .apply_json_patch(params)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            // Live AP / state changes take effect immediately; Device MAC & IP/GW/DNS
            // apply on next boot without mutating the running adapter MAC when BSSID changes.
            crate::wireless::set_config(next.clone());
            Ok(json!({
                "ok": true,
                "config": next.to_json(),
                "device_mac": crate::wireless::adapter_mac_string(),
                "outbound_allowed": crate::wireless::outbound_traffic_allowed(true),
            }))
        }
        "location_get" => {
            let cfg = crate::location_sim::runtime_config();
            let snap = crate::location_sim::runtime_snapshot();
            Ok(json!({
                "ok": true,
                "config": cfg.to_json(),
                "runtime": snap.to_json(),
            }))
        }
        "location_set" => {
            let device = crate::pack::Device::ALL
                .into_iter()
                .find(|d| d.product_type() == state.meta.device);
            let mut next = crate::location_sim::runtime_config();
            next.apply_json_patch(params, device)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            crate::location_sim::set_runtime_config(next.clone());
            let snap = crate::location_sim::runtime_snapshot();
            Ok(json!({
                "ok": true,
                "config": next.to_json(),
                "runtime": snap.to_json(),
            }))
        }
        "cellular_get" | "network_status" => {
            let snap = crate::cellular_net::telemetry_snapshot(true);
            Ok(cellular_status_json(&snap))
        }
        "cellular_set" => {
            let device = crate::pack::Device::ALL
                .into_iter()
                .find(|d| d.product_type() == state.meta.device);
            let mut rt = crate::modem_usb::active_profile();
            if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
                rt.data.enabled = enabled;
            }
            if let Some(roaming) = params.get("data_roaming").and_then(Value::as_bool) {
                rt.data.data_roaming = roaming;
            }
            if let Some(raw_apn) = params.get("apn").and_then(Value::as_str) {
                let valid = crate::cellular_net::validate_apn(raw_apn)
                    .map_err(|e| anyhow::anyhow!("invalid apn: {e}"))?;
                rt.data.apn = valid;
            }
            if let Some(raw_reg) = params.get("registration").and_then(Value::as_str) {
                let reg = crate::baseband::RegistrationState::parse(raw_reg)
                    .with_context(|| format!("invalid registration state {raw_reg:?}"))?;
                rt.registration = reg;
            }
            if let Some(raw_rat) = params.get("rat").and_then(Value::as_str) {
                let rat = crate::baseband::RadioAccessTech::parse(raw_rat)
                    .with_context(|| format!("invalid RAT {raw_rat:?}"))?;
                if let Some(dev) = device {
                    crate::baseband::validate_rat_for_device(dev, rat)
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                }
                rt.rat = rat;
            }
            if let Some(v) = params.get("downlink_kbps") {
                if v.is_null() {
                    rt.data.downlink_kbps = None;
                } else if let Some(n) = v.as_u64() {
                    rt.data.downlink_kbps = Some((n as u32).clamp(16, 200_000));
                } else {
                    anyhow::bail!("downlink_kbps must be integer or null");
                }
            }
            if let Some(v) = params.get("uplink_kbps") {
                if v.is_null() {
                    rt.data.uplink_kbps = None;
                } else if let Some(n) = v.as_u64() {
                    rt.data.uplink_kbps = Some((n as u32).clamp(16, 100_000));
                } else {
                    anyhow::bail!("uplink_kbps must be integer or null");
                }
            }
            if let Some(v) = params.get("latency_ms") {
                if v.is_null() {
                    rt.data.latency_ms = None;
                } else if let Some(n) = v.as_u64() {
                    rt.data.latency_ms = Some((n as u32).min(5000));
                } else {
                    anyhow::bail!("latency_ms must be integer or null");
                }
            }
            if let Some(shaping) = params.get("shaping_enabled").and_then(Value::as_bool) {
                rt.data.shaping_enabled = shaping;
            }
            if params.get("reset_telemetry").and_then(Value::as_bool) == Some(true) {
                crate::cellular_net::reset_telemetry();
            }
            let plmn = crate::modem_usb::active_sim()
                .map(|s| s.carrier)
                .unwrap_or_else(|| format!("{}{}", crate::baseband::DEFAULT_MCC, crate::baseband::DEFAULT_MNC));
            let has_bb = device.map_or(crate::cellular_net::device_has_baseband(), |d| d.has_baseband());
            crate::modem_usb::set_profile(rt.clone());
            crate::cellular_net::configure_runtime(has_bb, &plmn, &rt.data);
            crate::telephony_bus::on_registration_changed();
            let snap = crate::cellular_net::telemetry_snapshot(true);
            Ok(cellular_status_json(&snap))
        }
        "telephony_status" => {
            let snap = crate::telephony_bus::snapshot();
            Ok(telephony_status_json(&snap))
        }
        "telephony_dial" => {
            let number = params
                .get("number")
                .and_then(Value::as_str)
                .context("telephony_dial requires string param 'number'")?;
            let tone_hz = params.get("tone_hz").and_then(Value::as_f64);
            let call_id = crate::telephony_bus::dial(number, tone_hz)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["call_id"] = json!(call_id);
            Ok(out)
        }
        "telephony_answer" => {
            let call_id = params
                .get("call_id")
                .and_then(Value::as_u64)
                .map(|v| v as u8);
            let tone_hz = params.get("tone_hz").and_then(Value::as_f64);
            let cid = crate::telephony_bus::answer(call_id, tone_hz)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["call_id"] = json!(cid);
            Ok(out)
        }
        "telephony_reject" => {
            let call_id = params
                .get("call_id")
                .and_then(Value::as_u64)
                .map(|v| v as u8);
            let cid = crate::telephony_bus::reject(call_id)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["call_id"] = json!(cid);
            Ok(out)
        }
        "telephony_hangup" => {
            let call_id = params
                .get("call_id")
                .and_then(Value::as_u64)
                .map(|v| v as u8);
            let cid = crate::telephony_bus::hangup(call_id)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["call_id"] = json!(cid);
            Ok(out)
        }
        "telephony_mute" => {
            let muted = params
                .get("muted")
                .and_then(Value::as_bool)
                .context("telephony_mute requires boolean param 'muted'")?;
            crate::telephony_bus::set_muted(muted);
            Ok(telephony_status_json(&crate::telephony_bus::snapshot()))
        }
        "telephony_set_tone" => {
            let tone_hz = params
                .get("tone_hz")
                .and_then(Value::as_f64)
                .context("telephony_set_tone requires numeric param 'tone_hz'")?;
            let applied = crate::telephony_bus::set_tone_hz(tone_hz)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["applied_tone_hz"] = json!(applied);
            Ok(out)
        }
        "telephony_send_sms" => {
            let number = params
                .get("number")
                .and_then(Value::as_str)
                .context("telephony_send_sms requires string param 'number'")?;
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .context("telephony_send_sms requires string param 'text'")?;
            let rec = crate::telephony_bus::send_sms(number, text)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut out = telephony_status_json(&crate::telephony_bus::snapshot());
            out["sent_sms"] = json!({
                "seq": rec.seq,
                "peer_number": rec.peer_number,
                "text": rec.text,
                "timestamp_unix_ms": rec.timestamp_unix_ms,
                "delivered": rec.delivered,
            });
            Ok(out)
        }
        "stop" => {
            state.external_action.store(ACTION_STOP_QUIT, Ordering::Release);
            state.stop.store(true, Ordering::Release);
            #[cfg(target_os = "macos")]
            if state.meta.mode == "gui" {
                crate::mac_input::wake_event_loop();
            }
            Ok(json!({ "ok": true, "stopping": true }))
        }
        "reboot" => {
            state.external_action.store(ACTION_REBOOT, Ordering::Release);
            state.stop.store(true, Ordering::Release);
            #[cfg(target_os = "macos")]
            if state.meta.mode == "gui" {
                crate::mac_input::wake_event_loop();
            }
            Ok(json!({ "ok": true, "rebooting": true }))
        }
        other => anyhow::bail!("unknown control method {other:?}"),
    }
}

fn cellular_status_json(snap: &crate::cellular_net::NetworkTelemetrySnapshot) -> Value {
    let ip = snap.pdp_ipv4;
    let gw = snap.pdp_gateway;
    json!({
        "ok": true,
        "active_transport": snap.active_transport.as_str(),
        "active_interface": snap.active_transport.interface_name(),
        "wifi_up": snap.wifi_up,
        "baseband_enabled": snap.baseband_enabled,
        "simulated_ps_attached": snap.simulated_ps_attached,
        "pdp_ip0_up": snap.pdp_ip0_up,
        "pdp_ipv4": format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
        "pdp_gateway": format!("{}.{}.{}.{}", gw[0], gw[1], gw[2], gw[3]),
        "apn": snap.apn,
        "apn_valid": snap.apn_valid,
        "rat": snap.link.rat.as_str(),
        "registration": snap.registration.as_str(),
        "sim_state": snap.sim_state.as_str(),
        "data_enabled": snap.data_enabled,
        "data_roaming": snap.data_roaming,
        "link": {
            "downlink_kbps": snap.link.downlink_kbps,
            "uplink_kbps": snap.link.uplink_kbps,
            "rtt_ms": snap.link.rtt_ms,
            "shaping_enabled": snap.link.shaping_enabled,
        },
        "telemetry": {
            "wifi_connects": snap.wifi_connects,
            "wifi_tx_bytes": snap.wifi_tx_bytes,
            "wifi_rx_bytes": snap.wifi_rx_bytes,
            "cellular_connects": snap.cellular_connects,
            "cellular_tx_bytes": snap.cellular_tx_bytes,
            "cellular_rx_bytes": snap.cellular_rx_bytes,
            "blocked_connects": snap.blocked_connects,
            "failover_count": snap.failover_count,
            "last_transition_ms": snap.last_transition_ms,
        }
    })
}

fn telephony_status_json(snap: &crate::telephony_bus::TelephonySnapshot) -> Value {
    let active_call = snap.active_call.as_ref().map(|c| {
        json!({
            "call_id": c.call_id,
            "peer_number": c.peer_number,
            "direction": c.direction.as_str(),
            "state": c.state.as_str(),
            "started_unix_ms": c.started_unix_ms,
            "answered_unix_ms": c.answered_unix_ms,
            "duration_ms": c.duration_ms,
            "audio": {
                "tx_frames": c.audio.tx_frames,
                "tx_bytes": c.audio.tx_bytes,
                "tx_freq_hz": c.audio.tx_freq_hz,
                "muted": c.audio.muted,
                "rx_frames": c.audio.rx_frames,
                "rx_bytes": c.audio.rx_bytes,
                "rx_rms": c.audio.rx_rms,
                "rx_recent_rms": c.audio.rx_recent_rms,
                "rx_dominant_freq_hz": c.audio.rx_dominant_freq_hz,
                "rx_sha256": c.audio.rx_sha256,
            }
        })
    });
    let call_history: Vec<Value> = snap
        .call_history
        .iter()
        .map(|h| {
            json!({
                "seq": h.seq,
                "call_id": h.call_id,
                "peer_number": h.peer_number,
                "direction": h.direction.as_str(),
                "answered": h.answered,
                "duration_ms": h.duration_ms,
                "end_reason": h.end_reason.as_str(),
                "started_unix_ms": h.started_unix_ms,
                "ended_unix_ms": h.ended_unix_ms,
                "audio_rx_frames": h.audio_rx_frames,
                "audio_rx_dominant_freq_hz": h.audio_rx_dominant_freq_hz,
                "audio_tx_frames": h.audio_tx_frames,
                "audio_tx_freq_hz": h.audio_tx_freq_hz,
            })
        })
        .collect();
    let sms_history: Vec<Value> = snap
        .sms_history
        .iter()
        .map(|m| {
            json!({
                "seq": m.seq,
                "direction": m.direction.as_str(),
                "peer_number": m.peer_number,
                "text": m.text,
                "timestamp_unix_ms": m.timestamp_unix_ms,
                "delivered": m.delivered,
                "error": m.error,
            })
        })
        .collect();
    json!({
        "ok": true,
        "local_simulated_only": true,
        "active": snap.active,
        "virtual_number": snap.virtual_number,
        "bus_dir": snap.bus_dir,
        "voice_sms_ready": snap.voice_sms_ready,
        "cellular_data_enabled": snap.cellular_data_enabled,
        "tx_tone_hz": snap.tx_tone_hz,
        "muted": snap.muted,
        "peers": snap.peers,
        "active_call": active_call,
        "call_history": call_history,
        "sms_history": sms_history,
    })
}

fn req_f32(params: &Value, key: &str) -> Result<f32> {
    let v = params
        .get(key)
        .and_then(Value::as_f64)
        .with_context(|| format!("missing numeric param {key:?}"))?;
    ensure!(v.is_finite(), "param {key:?} must be finite");
    Ok(v as f32)
}

fn char_to_tlinput_key(ch: char) -> (u32, u32, u32, u32) {
    match ch {
        '\n' | '\r' => (0, 40, 13, 13),
        '\x08' | '\x7f' => (0, 42, 8, 8),
        '\t' => (0, 43, 9, 9),
        ' ' => (0, 44, b' ' as u32, b' ' as u32),
        'a'..='z' => {
            let code = ch as u32;
            (0, 4 + (code - b'a' as u32), code, code)
        }
        'A'..='Z' => {
            let lower = ch.to_ascii_lowercase() as u32;
            (0x20000, 4 + (lower - b'a' as u32), ch as u32, lower)
        }
        '1'..='9' => {
            let code = ch as u32;
            (0, 30 + (code - b'1' as u32), code, code)
        }
        '0' => (0, 39, b'0' as u32, b'0' as u32),
        other => {
            let code = other as u32;
            (0, 0, code, code)
        }
    }
}

fn send_key_packet(input: &Input, phase: u32, flags: u32, usage: u32, scalar: u32, base: u32) {
    let mut packet = [0u8; 20];
    for (slot, word) in packet
        .chunks_exact_mut(4)
        .zip([phase, flags, usage, scalar, base])
    {
        slot.copy_from_slice(&word.to_le_bytes());
    }
    crate::input::push_tagged(input, packet, "control");
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/// Pure-Rust standard Base64 encoder (RFC 4648).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for c in &mut chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for chunk in bytes.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD;
        s2 %= MOD;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let c = crc32(&out[start..]);
    out.extend_from_slice(&c.to_be_bytes());
}

/// Encode an RGBA8888 framebuffer into a standard RGB888 PNG (stored DEFLATE zlib stream).
pub fn encode_rgba_to_rgb_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    ensure!(width > 0 && height > 0, "empty screenshot dimensions");
    let expected = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .context("screenshot size overflow")?;
    ensure!(
        rgba.len() == expected,
        "RGBA buffer length {} != expected {}",
        rgba.len(),
        expected
    );

    // Build raw PNG scanlines (filter byte 0 + RGB triplets per row).
    let row_rgb = width * 3;
    let mut raw = Vec::with_capacity((row_rgb + 1) * height);
    for row in rgba.chunks_exact(width * 4) {
        raw.push(0u8); // Filter type 0 (None)
        for px in row.chunks_exact(4) {
            raw.push(px[0]);
            raw.push(px[1]);
            raw.push(px[2]);
        }
    }

    // Wrap raw scanlines in zlib stream with uncompressed DEFLATE stored blocks (RFC 1951).
    let max_block = 65535usize;
    let n_blocks = raw.len().div_ceil(max_block).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + n_blocks * 5 + 4);
    zlib.push(0x78); // CMF: DEFLATE, 32K window
    zlib.push(0x01); // FLG: no dict, fastest, FCHECK valid (0x7801 % 31 == 0)
    let mut offset = 0usize;
    loop {
        let rem = raw.len() - offset;
        let len = rem.min(max_block);
        let is_final = offset + len >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
        if is_final {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type: Truecolor RGB
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Frame, PerfSnapshot, ScreenSize};
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn base64_and_png_encoding_are_valid() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

        let rgba = [255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let png = encode_rgba_to_rgb_png(2, 2, &rgba).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert!(png.ends_with(b"\x00\x00\x00\x00IEND\xaeB`\x82"));
    }

    #[test]
    fn log_ring_filters_and_advances_sequence() {
        let mut ring = LogRing::default();
        ring.push("boot start");
        ring.push("PID 120 exec /usr/sbin/sshd");
        ring.push("SpringBoard ready");
        let (all, next) = ring.query(10, None, None);
        assert_eq!(all.len(), 3);
        assert_eq!(next, 3);
        let (since, _) = ring.query(10, Some(1), None);
        assert_eq!(since.len(), 2);
        assert_eq!(since[0].seq, 1);
        let (filtered, _) = ring.query(10, None, Some("sshd"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].seq, 1);
    }

    #[test]
    fn unix_control_socket_handles_full_jsonrpc_roundtrip() -> Result<()> {
        let mut rand = [0u8; 6];
        let _ = getrandom::fill(&mut rand);
        let tag: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let sock = std::env::temp_dir().join(format!("alumina-ctrl-test-{tag}.sock"));
        let png_out = std::env::temp_dir().join(format!("alumina-ctrl-shot-{tag}.png"));

        let input = Input::default();
        let screen = Monitor::default();
        {
            let mut f = screen.lock().unwrap();
            *f = Frame {
                sequence: 7,
                size: Some(ScreenSize { width: 4, height: 2 }),
                pixels: Some(Arc::from(vec![0x80u8; 4 * 2 * 4])),
                asleep: false,
                perf: PerfSnapshot {
                    active: true,
                    fps: 58.5,
                    mips: 95.2,
                    frames: 42,
                    processes: 28,
                    ..Default::default()
                },
                last_present: None,
            };
        }
        let logs = Arc::new(Mutex::new(LogRing::default()));
        logs.lock().unwrap().push("hello control socket");
        let stop = Arc::new(AtomicBool::new(false));
        let external_action = Arc::new(AtomicU8::new(ACTION_NONE));

        let server = ControlServer::start(
            &sock,
            ControlState {
                input: input.clone(),
                screen,
                stop: stop.clone(),
                external_action: external_action.clone(),
                logs,
                meta: RuntimeMeta {
                    mode: "headless",
                    device: "iPod5,1".into(),
                    ios: "6.1.3".into(),
                    build: "10B329".into(),
                    instance_id: "test-inst".into(),
                    instance_name: "Test iPod".into(),
                    profile_id: Some("virtual-iPod5,1".into()),
                    profile_name: Some("Virtual iPod touch 5".into()),
                    volume_dir: None,
                    log_path: None,
                    ssh_port: Some(2222),
                    gdb_addr: None,
                    usbmuxd_socket: None,
                    bg_workers: 2,
                    port_forwards: vec!["127.0.0.1:2222->22".into()],
                    started_unix_ms: now_unix_ms(),
                },
                started: Instant::now(),
            },
        )?;

        let mut stream = UnixStream::connect(&sock)?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut rpc = |id: u32, method: &str, params: Value| -> Result<Value> {
            let mut req = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))?;
            req.push(b'\n');
            stream.write_all(&req)?;
            stream.flush()?;
            let mut line = String::new();
            reader.read_line(&mut line)?;
            Ok(serde_json::from_str(&line)?)
        };

        let pong = rpc(1, "ping", json!({}))?;
        assert_eq!(pong["result"]["pong"], true);

        let st = rpc(2, "status", json!({}))?;
        assert_eq!(st["result"]["device"], "iPod5,1");
        assert_eq!(st["result"]["frame_sequence"], 7);
        assert_eq!(st["result"]["ssh_port"], 2222);

        let shot = rpc(3, "screenshot", json!({ "path": png_out.to_str().unwrap(), "include_base64": true }))?;
        assert_eq!(shot["result"]["width"], 4);
        assert_eq!(shot["result"]["height"], 2);
        assert!(shot["result"]["png_base64"].as_str().unwrap().len() > 20);
        assert!(png_out.is_file());

        let _ = rpc(4, "tap", json!({ "x": 100, "y": 200, "hold_ms": 10 }))?;
        let _ = rpc(5, "type_text", json!({ "text": "Hi\n", "delay_ms": 0 }))?;
        let _ = rpc(6, "button", json!({ "name": "home", "hold_ms": 10 }))?;
        assert!(input.lock().unwrap().len() >= 10);

        let lg = rpc(7, "logs", json!({ "limit": 10 }))?;
        assert_eq!(lg["result"]["count"], 1);
        assert_eq!(lg["result"]["lines"][0]["text"], "hello control socket");

        let perf = rpc(8, "perf_snapshot", json!({}))?;
        assert_eq!(perf["result"]["frames"], 42);
        assert_eq!(perf["result"]["processes"], 28);

        let stp = rpc(9, "stop", json!({}))?;
        assert_eq!(stp["result"]["stopping"], true);
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(external_action.load(Ordering::Acquire), ACTION_STOP_QUIT);

        server.stop();
        let _ = fs::remove_file(&png_out);
        assert!(!sock.exists());
        Ok(())
    }

    #[test]
    fn second_control_server_rejects_live_socket_without_unlinking() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("alumina-ctl-conflict-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let sock = dir.join("shared.sock");

        let mk_state = |inst_id: &str| ControlState {
            input: Input::default(),
            screen: Monitor::default(),
            stop: Arc::new(AtomicBool::new(false)),
            external_action: Arc::new(AtomicU8::new(ACTION_NONE)),
            logs: Arc::new(Mutex::new(LogRing::default())),
            meta: RuntimeMeta {
                mode: "headless",
                device: "iPhone4,1".into(),
                ios: "6.1.3".into(),
                build: "10B329".into(),
                instance_id: inst_id.into(),
                instance_name: inst_id.into(),
                profile_id: None,
                profile_name: None,
                volume_dir: None,
                log_path: None,
                ssh_port: None,
                gdb_addr: None,
                usbmuxd_socket: None,
                bg_workers: 1,
                port_forwards: Vec::new(),
                started_unix_ms: now_unix_ms(),
            },
            started: Instant::now(),
        };

        let first = ControlServer::start(&sock, mk_state("first"))?;
        let err = ControlServer::start(&sock, mk_state("second"))
            .err()
            .expect("second control server on live socket must fail");
        assert!(
            format!("{err:#}").contains("control socket conflict"),
            "unexpected error: {err:#}"
        );

        // First server must remain alive and respond to ping.
        let mut stream = UnixStream::connect(&sock)?;
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"status\",\"params\":{}}\n")?;
        stream.flush()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let resp: Value = serde_json::from_str(&line)?;
        assert_eq!(resp["result"]["instance_id"], "first");

        first.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
