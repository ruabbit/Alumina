//! Read-only export of a connected jailbroken (Normal) or SSHRD device into
//! a managed donor profile. The device filesystem is never written: the
//! SSHRD data partition is mounted read-only if mounted at all, and the
//! activation material streams back over SSH stdout inside a tar archive.

use anyhow::{bail, Context, Result, ensure};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;

use crate::pack::Device;

#[derive(Clone, Debug, PartialEq)]
pub enum PlistValue {
    Str(String),
    Int(i64),
    Bool(bool),
    Data(Vec<u8>),
    Array(Vec<PlistValue>),
    Dict(Vec<(String, PlistValue)>),
}

impl PlistValue {
    pub fn get(&self, key: &str) -> Option<&PlistValue> {
        match self {
            PlistValue::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            PlistValue::Str(text) => Some(text),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            PlistValue::Int(value) => Some(*value),
            PlistValue::Str(text) => text.trim().parse().ok(),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<PlistValue>> {
        match self {
            PlistValue::Array(items) => Some(items),
            _ => None,
        }
    }
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn plist_encode_value(value: &PlistValue, out: &mut String) {
    match value {
        PlistValue::Str(text) => {
            out.push_str("<string>");
            out.push_str(&xml_escape(text));
            out.push_str("</string>");
        }
        PlistValue::Int(number) => {
            out.push_str("<integer>");
            out.push_str(&number.to_string());
            out.push_str("</integer>");
        }
        PlistValue::Bool(flag) => out.push_str(if *flag { "<true/>" } else { "<false/>" }),
        PlistValue::Data(bytes) => {
            out.push_str("<data>");
            out.push_str(&base64_encode(bytes));
            out.push_str("</data>");
        }
        PlistValue::Array(items) => {
            out.push_str("<array>");
            for item in items {
                plist_encode_value(item, out);
            }
            out.push_str("</array>");
        }
        PlistValue::Dict(entries) => {
            out.push_str("<dict>");
            for (key, item) in entries {
                out.push_str("<key>");
                out.push_str(&xml_escape(key));
                out.push_str("</key>");
                plist_encode_value(item, out);
            }
            out.push_str("</dict>");
        }
    }
}

pub fn plist_encode(value: &PlistValue) -> Vec<u8> {
    let nl = char::from(10u8);
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    out.push(nl);
    out.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">");
    out.push(nl);
    out.push_str("<plist version=\"1.0\">");
    plist_encode_value(value, &mut out);
    out.push_str("</plist>");
    out.into_bytes()
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.len();
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let triple = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(triple >> 18) as usize & 63] as char);
        out.push(B64[(triple >> 12) as usize & 63] as char);
        out.push(if n > 1 { B64[(triple >> 6) as usize & 63] as char } else { '=' });
        out.push(if n > 2 { B64[triple as usize & 63] as char } else { '=' });
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut vals = Vec::new();
    for ch in text.bytes() {
        if ch == b'=' {
            break;
        }
        if ch.is_ascii_whitespace() {
            continue;
        }
        vals.push(B64.iter().position(|&c| c == ch)? as u32);
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let mut triple = chunk[0] << 18;
        triple |= chunk[1] << 12;
        if chunk.len() > 2 {
            triple |= chunk[2] << 6;
        }
        if chunk.len() > 3 {
            triple |= chunk[3];
        }
        out.push((triple >> 16) as u8);
        if chunk.len() > 2 {
            out.push((triple >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(triple as u8);
        }
    }
    Some(out)
}

fn xml_unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let Some(end) = tail.find(';') else {
            out.push('&');
            rest = tail;
            continue;
        };
        let entity = &tail[..end];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push(char::from(39u8)),
            _ => {
                let decoded = entity
                    .strip_prefix("#x")
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                    .and_then(char::from_u32);
                match decoded {
                    Some(ch) => out.push(ch),
                    None => {
                        out.push('&');
                        out.push_str(entity);
                        out.push(';');
                    }
                }
            }
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

struct PlistParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PlistParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn starts_with(&self, needle: &str) -> bool {
        self.bytes[self.pos..].starts_with(needle.as_bytes())
    }
    fn skip_misc(&mut self) {
        loop {
            while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
                self.pos += 1;
            }
            if self.starts_with("<?") {
                match self.bytes[self.pos..].windows(2).position(|w| w == b"?>") {
                    Some(at) => self.pos += at + 2,
                    None => return,
                }
            } else if self.starts_with("<!") {
                match self.bytes[self.pos..].iter().position(|&byte| byte == b'>') {
                    Some(at) => self.pos += at + 1,
                    None => return,
                }
            } else {
                return;
            }
        }
    }
    fn read_tag(&mut self) -> Option<(String, bool)> {
        if self.peek() != Some(b'<') {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        while self.peek().is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'/' || byte == b'-') {
            self.pos += 1;
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?.to_owned();
        let self_closing = raw.ends_with('/');
        let name = if self_closing { raw.trim_end_matches('/').to_owned() } else { raw };
        while self.peek().is_some_and(|byte| byte != b'>') {
            self.pos += 1;
        }
        self.pos += 1;
        Some((name, self_closing))
    }
    fn read_text_until_lt(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|byte| byte != b'<') {
            self.pos += 1;
        }
        xml_unescape(&String::from_utf8_lossy(&self.bytes[start..self.pos]))
    }
    fn expect_close(&mut self) {
        if self.starts_with("</") {
            let _ = self.read_tag();
        }
    }
    fn parse_value(&mut self) -> Option<PlistValue> {
        self.skip_misc();
        let (tag, self_closing) = self.read_tag()?;
        match tag.as_str() {
            "plist" => {
                let value = self.parse_value()?;
                if !self_closing {
                    self.expect_close();
                }
                Some(value)
            }
            "dict" => {
                let mut entries = Vec::new();
                loop {
                    self.skip_misc();
                    if self.starts_with("</") {
                        self.expect_close();
                        break;
                    }
                    let (key_tag, _) = self.read_tag()?;
                    if key_tag != "key" {
                        return None;
                    }
                    let key = self.read_text_until_lt();
                    self.expect_close();
                    let value = self.parse_value()?;
                    entries.push((key, value));
                }
                Some(PlistValue::Dict(entries))
            }
            "array" => {
                let mut items = Vec::new();
                loop {
                    self.skip_misc();
                    if self.starts_with("</") {
                        self.expect_close();
                        break;
                    }
                    items.push(self.parse_value()?);
                }
                Some(PlistValue::Array(items))
            }
            "string" => {
                if self_closing {
                    Some(PlistValue::Str(String::new()))
                } else {
                    let text = self.read_text_until_lt();
                    self.expect_close();
                    Some(PlistValue::Str(text))
                }
            }
            "integer" => {
                let text = if self_closing { String::new() } else { self.read_text_until_lt() };
                if !self_closing {
                    self.expect_close();
                }
                text.trim().parse::<i64>().ok().map(PlistValue::Int)
            }
            "real" => {
                let text = self.read_text_until_lt();
                self.expect_close();
                text.trim().parse::<f64>().ok().map(|v| PlistValue::Int(v as i64))
            }
            "data" => {
                if self_closing {
                    Some(PlistValue::Data(Vec::new()))
                } else {
                    let text = self.read_text_until_lt();
                    self.expect_close();
                    base64_decode(&text).map(PlistValue::Data)
                }
            }
            "true" => {
                if !self_closing {
                    self.read_text_until_lt();
                    self.expect_close();
                }
                Some(PlistValue::Bool(true))
            }
            "false" => {
                if !self_closing {
                    self.read_text_until_lt();
                    self.expect_close();
                }
                Some(PlistValue::Bool(false))
            }
            _ => None,
        }
    }
}

pub fn plist_decode(bytes: &[u8]) -> Option<PlistValue> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parser = PlistParser { bytes: text.as_bytes(), pos: 0 };
    parser.parse_value()
}

// ---------------------------------------------------------------------------
// usbmuxd client (direct /var/run/usbmuxd, no external iproxy dependency)
// ---------------------------------------------------------------------------

#[cfg(unix)]
const USBMUXD_PATH: &str = "/var/run/usbmuxd";

#[derive(Clone, Debug)]
pub struct UsbDevice {
    pub udid: String,
    pub device_id: u64,
    pub product_id: u64,
    pub connection: String,
}

#[cfg(unix)]
pub struct Usbmuxd {
    stream: UnixStream,
    tag: u32,
    path: String,
}

#[cfg(unix)]
impl Usbmuxd {
    pub fn connect_path(path: &str) -> Result<Self> {
        let stream = UnixStream::connect(path)
            .with_context(|| format!("connect usbmuxd at {path}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self { stream, tag: 0, path: path.to_owned() })
    }

    pub fn connect_default() -> Result<Self> {
        Self::connect_path(USBMUXD_PATH)
    }

    fn send(&mut self, value: &PlistValue) -> Result<()> {
        self.tag += 1;
        let payload = plist_encode(value);
        let mut header = Vec::with_capacity(16);
        header.extend_from_slice(&((payload.len() + 16) as u32).to_le_bytes());
        header.extend_from_slice(&1u32.to_le_bytes());
        header.extend_from_slice(&8u32.to_le_bytes());
        header.extend_from_slice(&self.tag.to_le_bytes());
        self.stream.write_all(&header)?;
        self.stream.write_all(&payload)?;
        self.stream.flush()?;
        Ok(())
    }

    fn recv(&mut self) -> Result<PlistValue> {
        let mut header = [0u8; 16];
        self.stream.read_exact(&mut header)?;
        let total = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        ensure!(total >= 16 && total <= (1 << 20), "usbmuxd message too large: {total}");
        let mut payload = vec![0u8; total - 16];
        self.stream.read_exact(&mut payload)?;
        plist_decode(&payload).context("decode usbmuxd response plist")
    }

    fn request(&mut self, value: PlistValue) -> Result<PlistValue> {
        self.send(&value)?;
        self.recv()
    }

    pub fn list_devices(&mut self) -> Result<Vec<UsbDevice>> {
        let response = self.request(PlistValue::Dict(vec![
            (
                "BundleID".into(),
                PlistValue::Str("org.alumina.export".into()),
            ),
            (
                "ClientVersionString".into(),
                PlistValue::Str("1".into()),
            ),
            ("MessageType".into(), PlistValue::Str("ListDevices".into())),
            ("ProgName".into(), PlistValue::Str("Alumina".into())),
        ]))?;
        let Some(list) = response.get("DeviceList").and_then(|v| v.as_array()) else {
            bail!("usbmuxd ListDevices response has no DeviceList");
        };
        let mut devices = Vec::new();
        for entry in list {
            // Real usbmuxd nests the interesting fields under Properties;
            // accept both layouts.
            let props = entry.get("Properties").unwrap_or(entry);
            let udid = props
                .get("SerialNumber")
                .or_else(|| props.get("UDID"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            if udid.is_empty() {
                continue;
            }
            devices.push(UsbDevice {
                udid,
                device_id: props
                    .get("DeviceID")
                    .or_else(|| entry.get("DeviceID"))
                    .and_then(|v| v.as_int())
                    .unwrap_or(0) as u64,
                product_id: props.get("ProductID").and_then(|v| v.as_int()).unwrap_or(0) as u64,
                connection: props
                    .get("ConnectionType")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
        Ok(devices)
    }

    pub fn connect_device(&self, device_id: u64, port: u16) -> Result<UnixStream> {
        let mut client = Usbmuxd::connect_path(&self.path)?;
        let response = client.request(PlistValue::Dict(vec![
            (
                "BundleID".into(),
                PlistValue::Str("org.alumina.export".into()),
            ),
            ("MessageType".into(), PlistValue::Str("Connect".into())),
            ("ProgName".into(), PlistValue::Str("Alumina".into())),
            ("DeviceID".into(), PlistValue::Int(device_id as i64)),
            (
                "PortNumber".into(),
                PlistValue::Int(port.to_be() as i64),
            ),
        ]))?;
        let code = response.get("Number").and_then(|v| v.as_int()).unwrap_or(-1);
        ensure!(code == 0, "usbmuxd connect to port {port} failed (error {code})");
        client.stream.set_read_timeout(None)?;
        client.stream.set_write_timeout(None)?;
        Ok(client.stream)
    }
}

#[cfg(unix)]
pub fn list_devices() -> Result<Vec<UsbDevice>> {
    Usbmuxd::connect_default()?.list_devices()
}

#[cfg(not(unix))]
pub fn list_devices() -> Result<Vec<UsbDevice>> {
    bail!("device export is only supported on macOS/Linux hosts")
}

// ---------------------------------------------------------------------------
// lockdownd read-only queries over a usbmuxd tunnel (best effort: values
// that require a paired session are simply absent from the result)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn lockdown_roundtrip(stream: &mut UnixStream, value: &PlistValue) -> Result<PlistValue> {
    stream.write_all(&plist_encode(value))?;
    stream.flush()?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find_subslice(&buf, b"</plist>") {
            let text = &buf[..end + 8];
            return plist_decode(text).context("decode lockdownd response");
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            bail!("lockdownd closed the connection");
        }
        buf.extend_from_slice(&chunk[..read]);
        ensure!(buf.len() <= (1 << 20), "lockdownd response too large");
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(unix)]
pub fn lockdown_values(device_id: u64, keys: &[&str]) -> HashMap<String, PlistValue> {
    lockdown_values_at(USBMUXD_PATH, device_id, keys)
}

#[cfg(unix)]
pub fn lockdown_values_at(path: &str, device_id: u64, keys: &[&str]) -> HashMap<String, PlistValue> {
    let mut values = HashMap::new();
    let mut client = match Usbmuxd::connect_path(path) {
        Ok(client) => client,
        Err(_) => return values,
    };
    let mut stream = match client.connect_device(device_id, 62078) {
        Ok(stream) => stream,
        Err(_) => return values,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    for key in keys {
        let request = PlistValue::Dict(vec![
            ("Label".into(), PlistValue::Str("AluminaExport".into())),
            ("QueryType".into(), PlistValue::Str("GetValue".into())),
            ("Domain".into(), PlistValue::Str(String::new())),
            ("Key".into(), PlistValue::Str((*key).to_owned())),
        ]);
        match lockdown_roundtrip(&mut stream, &request) {
            Ok(response) => {
                if let Some(value) = response.get("Value") {
                    values.insert((*key).to_owned(), value.clone());
                }
            }
            Err(_) => break,
        }
    }
    values
}

#[cfg(not(unix))]
pub fn lockdown_values(_device_id: u64, _keys: &[&str]) -> HashMap<String, PlistValue> {
    HashMap::new()
}

// ---------------------------------------------------------------------------
// SSH over a usbmuxd TCP forward (system ssh binary + askpass password)
// ---------------------------------------------------------------------------

#[cfg(unix)]
pub struct SshForward {
    local_port: u16,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl SshForward {
    pub fn start(udid: &str, device_id: u64, device_port: u16) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").context("bind local SSH forward")?;
        listener.set_nonblocking(true)?;
        let local_port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        
        let join = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut local, _)) => {
                        // Each SSH invocation is a fresh TCP connection;
                        // keep accepting until the forward is dropped.
                        std::thread::spawn(move || {
                            match Usbmuxd::connect_default().and_then(|client| client.connect_device(device_id, device_port)) {
                                Ok(mut tunnel) => {
                                    let _ = local.set_nonblocking(false);
                                    splice(&mut local, &mut tunnel);
                                }
                                Err(_) => {}
                            }
                        });
                    }
                    Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { local_port, stop, join: Some(join) })
    }

    pub fn port(&self) -> u16 {
        self.local_port
    }
}

#[cfg(unix)]
impl Drop for SshForward {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(unix)]
fn splice(a: &mut std::net::TcpStream, b: &mut UnixStream) {
    let (Ok(mut a2), Ok(mut b2)) = (a.try_clone(), b.try_clone()) else { return };
    let t1 = std::thread::spawn(move || {
        let _ = std::io::copy(&mut a2, &mut b2);
    });
    let _ = std::io::copy(b, a);
    let _ = a.shutdown(std::net::Shutdown::Both);
    let _ = b.shutdown(std::net::Shutdown::Both);
    let _ = t1.join();
}

pub struct SshOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

#[cfg(unix)]
pub struct Ssh {
    port: u16,
    password: String,
    askpass: PathBuf,
    workdir: PathBuf,
}

#[cfg(unix)]
impl Ssh {
    pub fn new(port: u16, password: &str) -> Result<Self> {
        let workdir = std::env::temp_dir().join(format!("alumina-export-{}-{}", std::process::id(), port));
        std::fs::create_dir_all(&workdir)?;
        let askpass = workdir.join("askpass.sh");
        let mut script = String::from("#!/bin/sh");
        script.push(char::from(10u8));
        script.push_str("printf %s ");
        script.push(char::from(34u8));
        script.push_str("$ALUMINA_EXPORT_PW");
        script.push(char::from(34u8));
        script.push(char::from(10u8));
        std::fs::write(&askpass, script)?;
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            port,
            password: password.to_owned(),
            askpass,
            workdir,
        })
    }

    pub fn run(&self, command: &str) -> Result<SshOutput> {
        let output = std::process::Command::new("/usr/bin/ssh")
            .args([
                "-p",
                &self.port.to_string(),
                "-o", "StrictHostKeyChecking=no",
                "-o", "UserKnownHostsFile=/dev/null",
                "-o", "GlobalKnownHostsFile=/dev/null",
                "-o", "PubkeyAuthentication=no",
                "-o", "PreferredAuthentications=password",
                "-o", "PasswordAuthentication=yes",
                "-o", "ConnectTimeout=10",
                "-o", "LogLevel=ERROR",
                "root@127.0.0.1",
                command,
            ])
            .env("SSH_ASKPASS", &self.askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("ALUMINA_EXPORT_PW", &self.password)
            .env("DISPLAY", ":0")
            .stdin(Stdio::null())
            .output()
            .context("spawn ssh")?;
        Ok(SshOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    pub fn text(&self, command: &str) -> Result<String> {
        let output = self.run(command)?;
        ensure!(
            output.status == 0,
            "ssh command failed ({}): {}",
            output.status,
            output.stderr.trim()
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

#[cfg(unix)]
impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.workdir);
    }
}

// Identity probing parsers (device_infos / ioreg / nvram / lockdownd)

#[derive(Clone, Default, Debug)]
pub struct RawIdentity {
    pub serial: Option<String>,
    pub mlb: Option<String>,
    pub ecid: Option<u64>,
    pub chip_id: Option<u64>,
    pub die_id: Option<u64>,
    pub wifi: Option<String>,
    pub bt: Option<String>,
    pub model: Option<String>,
    pub region: Option<String>,
    pub product_type: Option<String>,
    pub board: Option<String>,
    pub udid: Option<String>,
}

impl RawIdentity {
    fn fill(&mut self, other: RawIdentity) {
        macro_rules! take {
            ($field:ident) => {
                if self.$field.is_none() {
                    self.$field = other.$field;
                }
            };
        }
        take!(serial);
        take!(mlb);
        take!(ecid);
        take!(chip_id);
        take!(die_id);
        take!(wifi);
        take!(bt);
        take!(model);
        take!(region);
        take!(product_type);
        take!(board);
        take!(udid);
    }
    pub fn device(&self) -> Option<Device> {
        match self.product_type.as_deref() {
            Some("iPhone4,1") => return Some(Device::IPhone4_1),
            Some("iPod4,1") => return Some(Device::IPod4_1),
            Some("iPhone5,1") => return Some(Device::IPhone5_1),
            Some("iPhone5,2") => return Some(Device::IPhone5_2),
            Some("iPod5,1") => return Some(Device::IPod5_1),
            _ => {}
        }
        match self.board.as_deref() {
            Some("N94AP") => Some(Device::IPhone4_1),
            Some("N81AP") => Some(Device::IPod4_1),
            Some("N41AP") => Some(Device::IPhone5_1),
            Some("N42AP") => Some(Device::IPhone5_2),
            Some("N78AP") => Some(Device::IPod5_1),
            _ => None,
        }
    }
}

pub fn normalize_mac(text: &str) -> Option<String> {
    let hex: String = text.chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return None;
    }
    let lower = hex.to_ascii_lowercase();
    Some(format!(
        "{}:{}:{}:{}:{}:{}",
        &lower[0..2], &lower[2..4], &lower[4..6], &lower[6..8], &lower[8..10], &lower[10..12]
    ))
}

fn parse_hex_u64(text: &str) -> Option<u64> {
    let trimmed = text.trim().trim_start_matches("0x");
    u64::from_str_radix(trimmed, 16).ok()
}

/// Parse SSHRD device_infos output. Lines look like "hwModel: N94AP"
/// (colon or equals separated, key case varies).
pub fn parse_device_infos(text: &str) -> RawIdentity {
    let mut raw = RawIdentity::default();
    for line in text.lines() {
        let Some(sep) = line.find(':').or_else(|| line.find('=')) else {
            continue;
        };
        let key: String = line[..sep]
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        let value = line[sep + 1..].trim().trim_matches('"');
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "hwmodel" => raw.board = Some(value.to_owned()),
            "serialnumber" => raw.serial = Some(value.to_owned()),
            "ecid" => raw.ecid = parse_hex_u64(value).or_else(|| value.parse().ok()),
            "wifimac" => raw.wifi = normalize_mac(value),
            "btmac" => raw.bt = normalize_mac(value),
            "udid" => raw.udid = Some(value.to_owned()),
            _ => {}
        }
    }
    raw
}

fn ioreg_hex_data(text: &str, key: &str) -> Option<Vec<u8>> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)?;
    let tail = &text[at + needle.len()..];
    let lt = tail.find('<')?;
    let gt = tail[lt..].find('>')? + lt;
    let hex: String = tail[lt + 1..gt].chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
    if hex.len() % 2 != 0 || hex.is_empty() {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

fn ioreg_int(text: &str, key: &str) -> Option<u64> {
    if let Some(bytes) = ioreg_hex_data(text, key) {
        let mut padded = [0u8; 8];
        let take = bytes.len().min(8);
        padded[..take].copy_from_slice(&bytes[..take]);
        return Some(u64::from_le_bytes(padded));
    }
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)?;
    let tail = text[at + needle.len()..].trim_start_matches([' ', '=']);
    let token: String = tail.chars().take_while(|ch| ch.is_ascii_hexdigit() || *ch == 'x').collect();
    if let Some(hex) = token.strip_prefix("0x") {
        parse_hex_u64(hex)
    } else {
        token.parse().ok()
    }
}

fn ioreg_string(text: &str, key: &str) -> Option<String> {
    if let Some(bytes) = ioreg_hex_data(text, key) {
        let text = String::from_utf8_lossy(&bytes).trim_end_matches(char::from(0)).trim().to_owned();
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// Parse an ioreg dump (or a single-node dump) for identity fields.
pub fn parse_ioreg(text: &str) -> RawIdentity {
    let mut raw = RawIdentity::default();
    raw.serial = ioreg_string(text, "serial-number").or_else(|| ioreg_string(text, "IOPlatformSerialNumber"));
    raw.mlb = ioreg_string(text, "mlb-serial-number");
    raw.ecid = ioreg_int(text, "unique-chip-id");
    raw.chip_id = ioreg_int(text, "chip-id");
    raw.die_id = ioreg_int(text, "die-id");
    if let Some(bytes) = ioreg_hex_data(text, "local-mac-address") {
        if bytes.len() == 6 {
            raw.wifi = Some(crate::donor::VirtualIdentity::format_mac(bytes.try_into().unwrap()));
        }
    }
    raw
}

pub fn parse_nvram(text: &str) -> RawIdentity {
    let mut raw = RawIdentity::default();
    for line in text.lines() {
        let Some(eq) = line.find('=') else { continue };
        let key = line[..eq].trim();
        let value = line[eq + 1..].trim();
        match key {
            "serial-number" | "IOPlatformSerialNumber" => {
                if raw.serial.is_none() && !value.is_empty() {
                    raw.serial = Some(value.to_owned());
                }
            }
            "mlb-serial-number" => raw.mlb = Some(value.to_owned()),
            _ => {}
        }
    }
    raw
}

fn lockdown_raw(values: &HashMap<String, PlistValue>) -> RawIdentity {
    let text = |key: &str| values.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let int = |key: &str| values.get(key).and_then(|v| v.as_int()).map(|v| v as u64);
    RawIdentity {
        serial: text("SerialNumber"),
        ecid: int("UniqueChipID"),
        wifi: text("WiFiAddress").and_then(|m| normalize_mac(&m)),
        bt: text("BluetoothAddress").and_then(|m| normalize_mac(&m)),
        model: text("ModelNumber"),
        region: text("RegionInfo"),
        product_type: text("ProductType"),
        udid: text("UniqueDeviceID"),
        ..RawIdentity::default()
    }
}

fn build_identity_json(device: Device, raw: &RawIdentity) -> Result<serde_json::Value> {
    let serial = raw.serial.clone().unwrap_or_default();
    let ecid = raw.ecid.unwrap_or(0);
    let wifi = raw.wifi.clone().unwrap_or_default();
    let bt = raw.bt.clone().unwrap_or_default();
    let mut missing = Vec::new();
    if serial.is_empty() {
        missing.push("serial-number");
    }
    if ecid == 0 {
        missing.push("unique-chip-id");
    }
    if wifi.is_empty() {
        missing.push("Wi-Fi MAC");
    }
    if bt.is_empty() {
        missing.push("Bluetooth MAC");
    }
    ensure!(missing.is_empty(), "device identity is missing: {}", missing.join(", "));
    let (model_default, region_default) = match device {
        Device::IPhone4_1 => ("MD234", "LL/A"),
        Device::IPhone3_1 => ("MC603", "LL/A"),
        Device::IPhone3_2 => ("MD128", "LL/A"),
        Device::IPhone3_3 => ("MC676", "LL/A"),
        Device::IPod4_1 => ("MC540", "LL/A"),
        Device::IPhone5_1 => ("MD634", "LL/A"),
        Device::IPhone5_2 => ("MD654", "LL/A"),
        Device::IPod5_1 => ("MD723", "LL/A"),
    };
    let wlan_path = match device {
        Device::IPhone4_1 | Device::IPhone5_1 | Device::IPhone5_2 | Device::IPod5_1 => "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan",
        Device::IPhone3_1 | Device::IPhone3_2 | Device::IPhone3_3 | Device::IPod4_1 => "IODeviceTree:/arm-io/sdio",
    };
    let bt_path = match device {
        Device::IPhone4_1 | Device::IPhone3_3 | Device::IPhone5_1 | Device::IPhone5_2 | Device::IPod5_1 => "IODeviceTree:/arm-io/uart3/bluetooth",
        Device::IPhone3_1 | Device::IPhone3_2 | Device::IPod4_1 => "IODeviceTree:/arm-io/uart1/bluetooth",
    };
    let mut root = serde_json::Map::new();
    root.insert("serial-number".into(), serde_json::json!(serial));
    if let Some(mlb) = &raw.mlb {
        root.insert("mlb-serial-number".into(), serde_json::json!(mlb));
    }
    root.insert(
        "model-number".into(),
        serde_json::json!(raw.model.clone().unwrap_or_else(|| model_default.to_owned())),
    );
    root.insert(
        "region-info".into(),
        serde_json::json!(raw.region.clone().unwrap_or_else(|| region_default.to_owned())),
    );
    let mut chosen = serde_json::Map::new();
    chosen.insert("unique-chip-id".into(), serde_json::json!(ecid));
    if let Some(chip) = raw.chip_id {
        chosen.insert("chip-id".into(), serde_json::json!(chip));
    }
    if let Some(die) = raw.die_id {
        chosen.insert("die-id".into(), serde_json::json!(die));
    }
    let mut map = serde_json::Map::new();
    map.insert("IODeviceTree:/".into(), serde_json::Value::Object(root));
    map.insert("IODeviceTree:/chosen".into(), serde_json::Value::Object(chosen));
    map.insert(wlan_path.into(), serde_json::json!({ "local-mac-address": wifi }));
    map.insert(bt_path.into(), serde_json::json!({ "local-mac-address": bt }));
    Ok(serde_json::Value::Object(map))
}

// ---------------------------------------------------------------------------
// Streaming tar reader (ustar + GNU longname + pax path override)
// ---------------------------------------------------------------------------

fn tar_octal(field: &[u8]) -> usize {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        // Base-256 encoding.
        let mut value = (field[0] & 0x7f) as u64;
        for byte in &field[1..] {
            value = (value << 8) | *byte as u64;
        }
        return usize::try_from(value).unwrap_or(usize::MAX);
    }
    let text = String::from_utf8_lossy(field);
    usize::from_str_radix(text.trim_matches(|ch| ch == char::from(0) || ch == ' '), 8).unwrap_or(0)
}

fn tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Extract regular files from a tar archive held in memory. Absolute paths
/// and parent traversals are dropped; links are never followed.
pub fn extract_tar(data: &[u8], dest: &Path) -> Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    let mut offset = 0usize;
    let mut long_name: Option<String> = None;
    while offset + 512 <= data.len() {
        let header = &data[offset..offset + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let name = tar_cstr(&header[0..100]);
        let size = tar_octal(&header[124..136]);
        let typeflag = header[156];
        let prefix = if header.len() >= 345 && &header[257..262] == b"ustar" {
            tar_cstr(&header[345..500])
        } else {
            String::new()
        };
        let body_start = offset + 512;
        let body_end = body_start.saturating_add(size).min(data.len());
        let body = &data[body_start..body_end];
        match typeflag {
            b'L' => {
                long_name = Some(String::from_utf8_lossy(body).trim_end_matches(char::from(0)).to_owned());
            }
            b'x' => {
                // pax extended header: look for a path= record.
                let text = String::from_utf8_lossy(body);
                for record in text.split(char::from(10)) {
                    if let Some(at) = record.find(" path=") {
                        long_name = Some(record[at + 6..].to_owned());
                    }
                }
            }
            b'0' | 0 => {
                let full = long_name.take().unwrap_or_else(|| {
                    if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") }
                });
                let rel = sanitize_rel(&full);
                if let Some(rel) = rel {
                    let out_path = dest.join(&rel);
                    if let Some(parent) = out_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&out_path, body)?;
                    written.push(out_path);
                }
            }
            b'5' => {
                let full = long_name.take().unwrap_or_else(|| {
                    if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") }
                });
                if let Some(rel) = sanitize_rel(&full) {
                    std::fs::create_dir_all(dest.join(rel))?;
                }
            }
            _ => {
                long_name = None;
            }
        }
        offset = body_start + size.div_ceil(512) * 512;
    }
    Ok(written)
}

fn sanitize_rel(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn find_named_dir(root: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 6 {
        return None;
    }
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name().to_str() == Some(name) {
                return Some(path);
            }
            if let Some(found) = find_named_dir(&path, name, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_named_file(root: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 6 {
        return None;
    }
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_named_file(&path, name, depth + 1) {
                return Some(found);
            }
        } else if entry.file_name().to_str() == Some(name) {
            return Some(path);
        }
    }
    None
}

fn copy_tree_no_links(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree_no_links(&path, &target)?;
        } else if kind.is_file() {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Normalize an extracted device tree into a Lockdown-shaped records root:
/// activation_records/ plus the data ark and device keys when present.
fn stage_records(extracted: &Path, staging: &Path) -> Result<Option<PathBuf>> {
    let Some(records_dir) = find_named_dir(extracted, "activation_records", 0) else {
        return Ok(None);
    };
    let lockdown = staging.join("Lockdown");
    std::fs::create_dir_all(&lockdown)?;
    copy_tree_no_links(&records_dir, &lockdown.join("activation_records"))?;
    let siblings = ["data_ark.plist", "device_private_key.pem", "device_public_key.pem"];
    for name in siblings {
        let local = records_dir.parent().and_then(|parent| {
            let candidate = parent.join(name);
            candidate.is_file().then_some(candidate)
        });
        let found = local.or_else(|| find_named_file(extracted, name, 0));
        if let Some(found) = found {
            std::fs::copy(&found, lockdown.join(name))?;
        }
    }
    for name in ["IC-Info.sidv", "IC-Info.sisv", "com.apple.commcenter.plist"] {
        if let Some(found) = find_named_file(extracted, name, 0) {
            let _ = std::fs::copy(&found, lockdown.join(name));
        }
    }
    Ok(Some(lockdown))
}

// ---------------------------------------------------------------------------
// Export orchestration
// ---------------------------------------------------------------------------

pub struct ExportRequest {
    pub udid: String,
    pub password: String,
    pub config_dir: PathBuf,
    pub storage_dir: Option<PathBuf>,
    pub name: Option<String>,
}

pub struct ExportOutcome {
    pub profile_id: String,
    pub serial: String,
    pub udid: String,
    pub records: String,
    pub mode: String,
    pub device: Device,
    pub bundle: PathBuf,
}

pub struct PendingUsbExport {
    pub device: Device,
    pub serial: String,
    pub udid: String,
    pub records: String,
    pub mode: String,
    pub inspection: crate::profiles::ImportInspection,
    pub staging_dir: PathBuf,
    pub identity_path: PathBuf,
    pub records_path: Option<PathBuf>,
}

impl Drop for PendingUsbExport {
    fn drop(&mut self) {
        if self.staging_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.staging_dir);
        }
    }
}

pub enum ExportImportResult {
    Imported(ExportOutcome),
    NeedsDuplicateDecision(PendingUsbExport),
}

const LOCKDOWN_KEYS: &[&str] = &[
    "ProductType",
    "ProductVersion",
    "SerialNumber",
    "UniqueChipID",
    "WiFiAddress",
    "BluetoothAddress",
    "ModelNumber",
    "RegionInfo",
    "UniqueDeviceID",
];

const OPTIONAL_DEVICE_FILES: &[&str] = &[
    "/private/var/mobile/Media/iTunes_Control/iTunes/IC-Info.sidv",
    "/private/var/mobile/Library/FairPlay/iTunes_Control/iTunes/IC-Info.sisv",
    "/private/var/wireless/Library/Preferences/com.apple.commcenter.plist",
];

#[cfg(unix)]
fn ssh_ioreg_node(ssh: &Ssh, node: &str) -> RawIdentity {
    let text = ssh
        .text(&format!("ioreg -rd1 -n {node} 2>/dev/null || true"))
        .unwrap_or_default();
    parse_ioreg(&text)
}

/// Best-effort supplement from a host libimobiledevice install: when the
/// device is already paired with this Mac, ideviceinfo answers the full
/// identity set (including ECID) without any password. Absence is fine --
/// SSH probes remain as fallback.
#[cfg(unix)]
fn supplement_from_ideviceinfo(raw: &mut RawIdentity, udid: &str) {
    let query = |key: &str| -> Option<String> {
        let out = std::process::Command::new("ideviceinfo")
            .args(["-u", udid, "-k", key])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!text.is_empty()).then_some(text)
    };
    if raw.product_type.is_none() {
        raw.product_type = query("ProductType");
    }
    if raw.serial.is_none() {
        raw.serial = query("SerialNumber");
    }
    if raw.ecid.is_none() {
        raw.ecid = query("UniqueChipID").and_then(|v| v.parse().ok());
    }
    if raw.wifi.is_none() {
        raw.wifi = query("WiFiAddress").and_then(|m| normalize_mac(&m));
    }
    if raw.bt.is_none() {
        raw.bt = query("BluetoothAddress").and_then(|m| normalize_mac(&m));
    }
    if raw.model.is_none() {
        raw.model = query("ModelNumber");
    }
    if raw.region.is_none() {
        raw.region = query("RegionInfo");
    }
    if raw.udid.is_none() {
        raw.udid = query("UniqueDeviceID");
    }
}

#[cfg(unix)]
fn supplement_from_ioreg(raw: &mut RawIdentity, ssh: &Ssh) {
    let root_dump = ssh
        .text("ioreg -rd1 -c IODeviceTree 2>/dev/null | head -80 || true")
        .unwrap_or_default();
    raw.fill(parse_ioreg(&root_dump));
    let chosen = ssh_ioreg_node(ssh, "chosen");
    raw.fill(RawIdentity { ecid: chosen.ecid, chip_id: chosen.chip_id, die_id: chosen.die_id, ..RawIdentity::default() });
    for node in ["wlan", "sdio"] {
        let parsed = ssh_ioreg_node(ssh, node);
        if parsed.wifi.is_some() {
            raw.fill(RawIdentity { wifi: parsed.wifi, ..RawIdentity::default() });
            break;
        }
    }
    if raw.board.is_none() {
        // Board id (N94AP / N81AP) identifies the product when lockdownd
        // could not answer without a paired session. sysctl is present on
        // stock jailbreaks even when ioreg is not.
        if let Ok(text) = ssh.text("sysctl hw.model 2>/dev/null || true") {
            let value = text.trim().strip_prefix("hw.model:").unwrap_or(text.trim());
            if !value.is_empty() && !value.contains(' ') {
                raw.board = Some(value.to_owned());
            }
        }
        if raw.board.is_none() {
            if let Ok(text) = ssh.text("ioreg -rd1 -c IOPlatformExpertDevice 2>/dev/null || true") {
                if let Some(model) = ioreg_string(&text, "model") {
                    raw.board = Some(model);
                }
            }
        }
    }
    let bt_dump = ssh_ioreg_node(ssh, "bluetooth");
    // In a bluetooth-only node dump the first local-mac-address is BT, not Wi-Fi.
    raw.fill(RawIdentity { bt: bt_dump.wifi, ..RawIdentity::default() });
}

#[cfg(unix)]
fn export_inner(req: &ExportRequest, progress: &dyn Fn(String)) -> Result<ExportImportResult> {
    progress("Listing USB devices via usbmuxd...".into());
    let devices = list_devices()?;
    ensure!(!devices.is_empty(), "no USB device found (connect the jailbroken device or boot SSHRD)");
    let picked = if req.udid.is_empty() {
        devices.into_iter().next().unwrap()
    } else {
        devices
            .into_iter()
            .find(|d| d.udid == req.udid)
            .with_context(|| format!("device {} not found in usbmuxd list", req.udid))?
    };
    let udid = picked.udid.clone();
    let device_id = picked.device_id;

    progress("Reading identity over lockdownd (read-only)...".into());
    let lockdown = lockdown_values(device_id, LOCKDOWN_KEYS);
    let mut raw = lockdown_raw(&lockdown);

    progress("Connecting SSH through usbmuxd forward...".into());
    let mut forward: Option<SshForward> = None;
    let mut ssh: Option<Ssh> = None;
    let mut last_error = String::new();
    for port in [22u16, 2222] {
        match SshForward::start(&udid, device_id, port) {
            Ok(fwd) => {
                let candidate = Ssh::new(fwd.port(), &req.password);
                match candidate {
                    Ok(candidate) => match candidate.text("true") {
                        Ok(_) => {
                            forward = Some(fwd);
                            ssh = Some(candidate);
                            break;
                        }
                        Err(error) => last_error = format!("{error:#}"),
                    },
                    Err(error) => last_error = format!("{error:#}"),
                }
            }
            Err(error) => last_error = format!("{error:#}"),
        }
    }
    let ssh = ssh.with_context(|| format!("SSH authentication failed on ports 22/2222 ({last_error}); device must run OpenSSH (jailbreak) or boot SSHRD, password is the SSH password (default alpine)"))?;
    let _forward_keepalive = forward;

    progress("Probing device mode...".into());
    let has_device_infos = ssh
        .text("test -x /usr/bin/device_infos && echo yes || echo no")
        .map(|text| text.contains("yes"))
        .unwrap_or(false);
    let mode = if has_device_infos { "SSHRD" } else { "Normal" };
    let prefix = if mode == "SSHRD" { "/mnt2" } else { "" };
    if mode == "SSHRD" {
        let mounted = ssh
            .text("mount | grep ' /mnt2 ' || true")
            .map(|text| text.contains("/mnt2"))
            .unwrap_or(false);
        if !mounted {
            progress("Mounting data partition read-only at /mnt2...".into());
            let _ = ssh.run("mount_hfs -r /dev/disk0s1s2 /mnt2 || mount_hfs -r /dev/disk0s2s1 /mnt2");
        }
    }

    progress(format!("Reading hardware identity ({mode} mode)..."));
    if mode == "SSHRD" {
        if has_device_infos {
            if let Ok(text) = ssh.text("/usr/bin/device_infos") {
                raw.fill(parse_device_infos(&text));
            }
        }
        supplement_from_ioreg(&mut raw, &ssh);
        if let Ok(text) = ssh.text("nvram -p 2>/dev/null || true") {
            raw.fill(parse_nvram(&text));
        }
    } else {
        supplement_from_ioreg(&mut raw, &ssh);
        supplement_from_ideviceinfo(&mut raw, &udid);
        if let Ok(text) = ssh.text("nvram -p 2>/dev/null || true") {
            raw.fill(parse_nvram(&text));
        }
    }
    let device = raw
        .device()
        .with_context(|| {
            format!(
                "could not determine device type (product={:?} board={:?}); only iPhone4,1 and iPod4,1 donor profiles are supported",
                raw.product_type, raw.board
            )
        })?;

    let staging = std::env::temp_dir().join(format!(
        "alumina-device-export-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&staging)?;
    let outcome = export_finish(req, &ssh, prefix, device, &raw, &staging, progress);
    let _ = std::fs::remove_dir_all(&staging);
    outcome
}

/// Write the flat, portable export bundle: one folder per device serial
/// holding identity.json beside the activation material (no guest directory
/// hierarchy), plus a small meta.json. The managed profile keeps the
/// Lockdown-shaped internal layout; this bundle is the interchange format
/// and can be re-imported directly (see profiles flat-bundle handling).
#[cfg(unix)]
fn write_bundle(
    config_dir: &Path,
    serial: &str,
    udid: &str,
    device: Device,
    identity_path: &Path,
    lockdown_root: Option<&Path>,
    mode: &str,
) -> Result<PathBuf> {
    let safe: String = serial
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
        .collect();
    let name = if safe.is_empty() { "device".to_owned() } else { safe };
    let dir = config_dir.join("exports").join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::copy(identity_path, dir.join("identity.json"))?;
    if let Some(lockdown) = lockdown_root {
        let records_dir = lockdown.join("activation_records");
        if let Ok(entries) = std::fs::read_dir(&records_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name().to_string_lossy().into_owned();
                if entry.path().is_file() && file_name.ends_with("_record.plist") {
                    let _ = std::fs::copy(entry.path(), dir.join(&file_name));
                }
            }
        }
        for name in [
            "data_ark.plist",
            "device_private_key.pem",
            "device_public_key.pem",
            "IC-Info.sidv",
            "IC-Info.sisv",
            "com.apple.commcenter.plist",
        ] {
            let src = lockdown.join(name);
            if src.is_file() {
                let _ = std::fs::copy(&src, dir.join(name));
            }
        }
    }
    let exported_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let meta = serde_json::json!({
        "serial": serial,
        "product_type": device.product_type(),
        "udid": udid,
        "mode": mode,
        "exported_at": exported_at,
    });
    std::fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
    Ok(dir)
}

#[cfg(unix)]
fn copy_dir_for_pending(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_for_pending(&entry.path(), &target)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Inspect exported device material against the profile library before writing anything.
/// If a matching donor identity (exact UDID) already exists, copies the exported files into
/// a temporary staging folder and returns `NeedsDuplicateDecision` without mutating
/// `profiles/`, `volumes/`, or `exports/`.
#[cfg(unix)]
pub fn finalize_exported_bundle(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    device: Device,
    name: Option<&str>,
    identity_path: &Path,
    lockdown_root: Option<&Path>,
    records_status: &str,
    mode: &str,
) -> Result<ExportImportResult> {
    let parsed = crate::donor::identity(identity_path)?;
    let inspection = crate::profiles::inspect_donor_import(
        config_dir,
        storage_dir,
        device,
        identity_path,
        lockdown_root,
    )?;
    if inspection.has_exact_identity_match() {
        let mut nonce = [0u8; 6];
        getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("generate staging id: {e}"))?;
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let pending_dir = std::env::temp_dir().join(format!(
            "alumina-usb-pending-{}-{hex}",
            std::process::id()
        ));
        let staged = (|| -> Result<(PathBuf, Option<PathBuf>)> {
            std::fs::create_dir_all(&pending_dir)?;
            let staged_id = pending_dir.join("identity.json");
            std::fs::copy(identity_path, &staged_id)?;
            let staged_rec = if let Some(src_rec) = lockdown_root {
                let dst_rec = pending_dir.join("records");
                if src_rec.is_file() {
                    std::fs::create_dir_all(&dst_rec)?;
                    let fname = src_rec.file_name().context("record file name missing")?;
                    let target = dst_rec.join(fname);
                    std::fs::copy(src_rec, &target)?;
                    Some(target)
                } else {
                    copy_dir_for_pending(src_rec, &dst_rec)?;
                    Some(dst_rec)
                }
            } else {
                None
            };
            Ok((staged_id, staged_rec))
        })();
        let (staged_id, staged_rec) = match staged {
            Ok(pair) => pair,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&pending_dir);
                return Err(err);
            }
        };
        return Ok(ExportImportResult::NeedsDuplicateDecision(PendingUsbExport {
            device,
            serial: parsed.serial,
            udid: parsed.udid.unwrap_or_default(),
            records: records_status.to_owned(),
            mode: mode.to_owned(),
            inspection,
            staging_dir: pending_dir,
            identity_path: staged_id,
            records_path: staged_rec,
        }));
    }

    let profile = crate::profiles::import_donor(
        config_dir,
        device,
        name,
        identity_path,
        lockdown_root,
    )?;
    let bundle = write_bundle(
        config_dir,
        &parsed.serial,
        parsed.udid.as_deref().unwrap_or_default(),
        device,
        identity_path,
        lockdown_root,
        mode,
    )?;
    Ok(ExportImportResult::Imported(ExportOutcome {
        profile_id: profile.id,
        serial: parsed.serial,
        udid: parsed.udid.unwrap_or_default(),
        records: records_status.to_owned(),
        mode: mode.to_owned(),
        device,
        bundle,
    }))
}

/// Complete a pending USB export after the user explicitly chooses to reuse an existing
/// environment or create a new independent environment.
#[cfg(unix)]
pub fn resolve_pending_usb_export(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    pending: PendingUsbExport,
    policy: crate::profiles::DuplicateImportPolicy,
) -> Result<(ExportOutcome, crate::profiles::ImportOutcome)> {
    let device = pending.device;
    let serial = pending.serial.clone();
    let udid = pending.udid.clone();
    let records = pending.records.clone();
    let mode = pending.mode.clone();
    let (profile, import_outcome) = crate::profiles::import_donor_with_policy(
        config_dir,
        storage_dir,
        device,
        &pending.identity_path,
        pending.records_path.as_deref(),
        policy,
    )?;
    let bundle = write_bundle(
        config_dir,
        &serial,
        &udid,
        device,
        &pending.identity_path,
        pending.records_path.as_deref(),
        &mode,
    )?;
    Ok((
        ExportOutcome {
            profile_id: profile.id,
            serial,
            udid,
            records,
            mode,
            device,
            bundle,
        },
        import_outcome,
    ))
}

/// Cancel a pending duplicate USB export without modifying `profiles/`, `volumes/`, or `exports/`.
pub fn cancel_pending_usb_export(pending: PendingUsbExport) {
    drop(pending);
}

#[cfg(unix)]
fn export_finish(
    req: &ExportRequest,
    ssh: &Ssh,
    prefix: &str,
    device: Device,
    raw: &RawIdentity,
    staging: &Path,
    progress: &dyn Fn(String),
) -> Result<ExportImportResult> {
    progress("Writing identity.json...".into());
    let identity_value = build_identity_json(device, raw)?;
    let identity_path = staging.join("identity.json");
    std::fs::write(&identity_path, serde_json::to_vec_pretty(&identity_value)?)?;
    let parsed = crate::donor::identity(&identity_path)?;

    progress("Streaming activation material over SSH (tar)...".into());
    let lockdown_root = harvest_records(ssh, prefix, staging, progress)?;

    let records_status = match &lockdown_root {
        Some(root) => match crate::donor::records(root, parsed.udid.as_deref())? {
            crate::donor::Records::Matching(count) => format!("matching activation record ({count})"),
            crate::donor::Records::Foreign => {
                bail!("the activation record on the device belongs to another device")
            }
            crate::donor::Records::Unverified => "activation record present but UDID not matched in file bytes".into(),
            crate::donor::Records::Missing => "no activation record found on device".into(),
        },
        None => "no activation files found on device".into(),
    };

    let mode = if prefix.is_empty() { "Normal" } else { "SSHRD" };
    progress("Checking profile library for existing identity...".into());
    finalize_exported_bundle(
        &req.config_dir,
        req.storage_dir.as_deref(),
        device,
        req.name.as_deref(),
        &identity_path,
        lockdown_root.as_deref(),
        &records_status,
        mode,
    )
}

#[cfg(unix)]
fn harvest_records(
    ssh: &Ssh,
    prefix: &str,
    staging: &Path,
    progress: &dyn Fn(String),
) -> Result<Option<PathBuf>> {
    let lockdown = format!("{prefix}/private/var/root/Library/Lockdown");
    let mad = format!("{prefix}/private/var/mobile/Library/mad");
    let containers = format!("{prefix}/private/var/containers/Data/System");
    let probe = format!(
        "for d in {lockdown} {mad}; do [ -d \"$d\" ] && echo \"FOUND $d\"; done;          for d in {containers}/*/Library/activation_records; do [ -d \"$d\" ] && echo \"FOUND $d\"; done; true"
    );
    let found_text = ssh.text(&probe).unwrap_or_default();
    let found: Vec<String> = found_text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("FOUND "))
        .map(str::to_owned)
        .collect();
    let root = if found.iter().any(|path| path == &lockdown) {
        lockdown.clone()
    } else if found.iter().any(|path| path == &mad) {
        mad.clone()
    } else if let Some(any) = found.first() {
        any.clone()
    } else {
        progress("No activation directory found on device".into());
        return Ok(None);
    };
    let is_containers = root.contains("/containers/Data/System/");
    let find_root = if is_containers {
        root.clone()
    } else {
        root.clone()
    };
    let listing = ssh.text(&format!("find {find_root} -type f 2>/dev/null || true"))?;
    let mut files: Vec<String> = listing
        .lines()
        .map(str::trim)
        .filter(|path| {
            path.contains("activation_records/")
                || path.ends_with("data_ark.plist")
                || path.ends_with("device_private_key.pem")
                || path.ends_with("device_public_key.pem")
        })
        .map(str::to_owned)
        .collect();
    if is_containers {
        if let Ok(ark) = ssh.text(&format!(
            "ls {prefix}/private/var/containers/Data/System/*/Library/internal/data_ark.plist 2>/dev/null || true"
        )) {
            for line in ark.lines() {
                let line = line.trim();
                if !line.is_empty() && !files.iter().any(|f| f == line) {
                    files.push(line.to_owned());
                }
            }
        }
    }
    for optional in OPTIONAL_DEVICE_FILES {
        let candidate = format!("{prefix}{optional}");
        if ssh.text(&format!("test -e {candidate} && echo yes || echo no")).map(|t| t.contains("yes")).unwrap_or(false)
            && !files.iter().any(|f| f == &candidate)
        {
            files.push(candidate);
        }
    }
    ensure!(!files.is_empty(), "activation directory {root} contains no transferable files");
    progress(format!("Streaming {} activation files...", files.len()));
    let tar_command = format!("tar -cf - {}", files.join(" "));
    let streamed = ssh.run(&tar_command)?;
    ensure!(
        streamed.status == 0,
        "device tar failed ({}): {}",
        streamed.status,
        streamed.stderr.trim()
    );
    let extracted = staging.join("extracted");
    std::fs::create_dir_all(&extracted)?;
    extract_tar(&streamed.stdout, &extracted)?;
    stage_records(&extracted, staging)
}

pub fn export_from_device(
    req: &ExportRequest,
    progress: &dyn Fn(String),
) -> Result<ExportImportResult> {
    #[cfg(unix)]
    {
        export_inner(req, progress)
    }
    #[cfg(not(unix))]
    {
        let _ = (req, progress);
        bail!("device export is only supported on macOS/Linux hosts")
    }
}

/// USB product-id to device mode name, as reported by usbmuxd
/// ListDevices Properties.ProductID.
pub fn usb_mode_name(product_id: u64) -> &'static str {
    match product_id {
        0x1227 => "DFU",
        0x1281 => "Recovery",
        0x1290..=0x12b0 => "Normal",
        _ => "Other",
    }
}

pub fn is_dfu_product(product_id: u64) -> bool {
    product_id == 0x1227
}

/// Poll usbmuxd until told to stop, streaming device snapshots. Used by
/// the manual DFU entry assistant to watch for mode transitions live.
#[cfg(unix)]
pub fn watch_modes(stop: Arc<AtomicBool>, tx: std::sync::mpsc::Sender<Vec<UsbDevice>>) {
    while !stop.load(Ordering::Relaxed) {
        if let Ok(devices) = list_devices() {
            if tx.send(devices).is_err() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

#[cfg(not(unix))]
pub fn watch_modes(_stop: Arc<AtomicBool>, _tx: std::sync::mpsc::Sender<Vec<UsbDevice>>) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn dict(pairs: Vec<(&str, PlistValue)>) -> PlistValue {
        PlistValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("alumina-export-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plist_roundtrip_preserves_nested_values() {
        let value = dict(vec![
            ("Name", PlistValue::Str("A&B <x> Engine".into())),
            ("Count", PlistValue::Int(42)),
            ("Flag", PlistValue::Bool(true)),
            ("Blob", PlistValue::Data(vec![1, 2, 3, 250])),
            ("List", PlistValue::Array(vec![PlistValue::Str("a".into()), PlistValue::Int(-7)])),
            ("Nested", dict(vec![("Inner", PlistValue::Str("v".into()))])),
        ]);
        let encoded = plist_encode(&value);
        assert_eq!(plist_decode(&encoded), Some(value));
    }

    fn read_usbmuxd_message(stream: &mut UnixStream) -> Option<PlistValue> {
        let mut header = [0u8; 16];
        stream.read_exact(&mut header).ok()?;
        let total = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        let mut payload = vec![0u8; total - 16];
        stream.read_exact(&mut payload).ok()?;
        plist_decode(&payload)
    }

    fn write_usbmuxd_message(stream: &mut UnixStream, value: &PlistValue, tag: u32) {
        let payload = plist_encode(value);
        let mut header = Vec::new();
        header.extend_from_slice(&((payload.len() + 16) as u32).to_le_bytes());
        header.extend_from_slice(&1u32.to_le_bytes());
        header.extend_from_slice(&8u32.to_le_bytes());
        header.extend_from_slice(&tag.to_le_bytes());
        stream.write_all(&header).unwrap();
        stream.write_all(&payload).unwrap();
        stream.flush().unwrap();
    }

    fn read_lockdown_request(stream: &mut UnixStream) -> Option<PlistValue> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = find_subslice(&buf, b"</plist>") {
                return plist_decode(&buf[..end + 8]);
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return None,
                Ok(read) => buf.extend_from_slice(&chunk[..read]),
            }
        }
    }

    #[test]
    fn usbmuxd_list_devices_parses_mock_response() -> Result<()> {
        let dir = tempdir("list");
        let path = dir.join("usbmuxd.sock");
        let listener = UnixListener::bind(&path)?;
        let server_path = path.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_usbmuxd_message(&mut stream).unwrap();
            assert_eq!(request.get("MessageType").and_then(|v| v.as_str()), Some("ListDevices"));
            let response = dict(vec![
                ("MessageType", PlistValue::Str("Result".into())),
                (
                    "DeviceList",
                    PlistValue::Array(vec![dict(vec![
                        ("DeviceID", PlistValue::Int(7)),
                        ("ProductID", PlistValue::Int(4776)),
                        (
                            "SerialNumber",
                            PlistValue::Str("87e71bb60e62dfd30b772f573b7e4232e32a279f".into()),
                        ),
                        ("ConnectionType", PlistValue::Str("USB".into())),
                    ])]),
                ),
            ]);
            write_usbmuxd_message(&mut stream, &response, 1);
        });
        let mut client = Usbmuxd::connect_path(server_path.to_str().unwrap())?;
        let devices = client.list_devices()?;
        drop(handle);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].udid, "87e71bb60e62dfd30b772f573b7e4232e32a279f");
        assert_eq!(devices[0].device_id, 7);
        assert_eq!(devices[0].product_id, 4776);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn lockdown_values_reads_mock_device() {
        let dir = tempdir("lockdown");
        let path = dir.join("usbmuxd.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server_path = path.clone();
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { continue };
                std::thread::spawn(move || {
                let request = match read_usbmuxd_message(&mut stream) { Some(request) => request, None => return };
            assert_eq!(request.get("MessageType").and_then(|v| v.as_str()), Some("Connect"));
            assert_eq!(request.get("PortNumber").and_then(|v| v.as_int()), Some(62078u16.to_be() as i64));
            write_usbmuxd_message(
                &mut stream,
                &dict(vec![
                    ("MessageType", PlistValue::Str("Result".into())),
                    ("Number", PlistValue::Int(0)),
                ]),
                1,
            );
            while let Some(request) = read_lockdown_request(&mut stream) {
                let key = request.get("Key").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                let value = match key.as_str() {
                    "ProductType" => PlistValue::Str("iPhone4,1".into()),
                    "SerialNumber" => PlistValue::Str("C37H3N3NDTC0".into()),
                    "UniqueChipID" => PlistValue::Int(4003045371145),
                    "WiFiAddress" => PlistValue::Str("44:d8:84:39:78:0c".into()),
                    _ => {
                        let _ = stream.write_all(&plist_encode(&dict(vec![(
                            "MessageType",
                            PlistValue::Str("Error".into()),
                        )])));
                        continue;
                    }
                };
                let response = dict(vec![
                    ("Label", PlistValue::Str("AluminaExport".into())),
                    ("QueryType", PlistValue::Str("GetValue".into())),
                    ("Value", value),
                ]);
                stream.write_all(&plist_encode(&response)).unwrap();
                stream.flush().unwrap();
            }
        });
        }
        });
        let values = lockdown_values_at(server_path.to_str().unwrap(), 7, &["ProductType", "SerialNumber", "UniqueChipID", "WiFiAddress", "Nope"]);
        drop(handle);
        assert_eq!(values.get("ProductType").and_then(|v| v.as_str()), Some("iPhone4,1"));
        assert_eq!(values.get("SerialNumber").and_then(|v| v.as_str()), Some("C37H3N3NDTC0"));
        assert_eq!(values.get("UniqueChipID").and_then(|v| v.as_int()), Some(4003045371145));
        assert!(!values.contains_key("Nope"));
        let raw = lockdown_raw(&values);
        assert_eq!(raw.device(), Some(Device::IPhone4_1));
        assert_eq!(raw.wifi.as_deref(), Some("44:d8:84:39:78:0c"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn device_infos_output_parses_identity_fields() {
        let text = "hwModel: N94AP\nserialNumber: C37H3N3NDTC0\nECID: 00000a1b2c3d4e5f\nwifiMac: 44:D8:84:39:78:0C\nbtMac: 44:d8:84:39:78:0d\nudid: abcdef0123456789abcdef0123456789abcdef01\n";
        let raw = parse_device_infos(text);
        assert_eq!(raw.board.as_deref(), Some("N94AP"));
        assert_eq!(raw.serial.as_deref(), Some("C37H3N3NDTC0"));
        assert_eq!(raw.ecid, Some(0xa1b2c3d4e5f));
        assert_eq!(raw.wifi.as_deref(), Some("44:d8:84:39:78:0c"));
        assert_eq!(raw.bt.as_deref(), Some("44:d8:84:39:78:0d"));
        assert_eq!(raw.device(), Some(Device::IPhone4_1));
    }

    #[test]
    fn ioreg_dump_parses_serial_and_chip() {
        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }
        let serial_hex = hex(b"C37H3N3NDTC0\0");
        let ecid_le = 4003045371145u64.to_le_bytes();
        let text = format!(
            "    \"serial-number\" = <{serial_hex}>\n    \"unique-chip-id\" = <{}>\n    \"chip-id\" = <{}>\n",
            hex(&ecid_le),
            hex(&35136u32.to_le_bytes())
        );
        let raw = parse_ioreg(&text);
        assert_eq!(raw.serial.as_deref(), Some("C37H3N3NDTC0"));
        assert_eq!(raw.ecid, Some(4003045371145));
        assert_eq!(raw.chip_id, Some(35136));
    }

    fn tar_entry(name: &str, data: &[u8]) -> Vec<u8> {
        let mut block = vec![0u8; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[100..108].copy_from_slice(b"0000644\0");
        let size_octal = format!("{:011o}\0", data.len());
        block[124..136].copy_from_slice(size_octal.as_bytes());
        block[156] = b'0';
        block[257..262].copy_from_slice(b"ustar");
        for byte in &mut block[148..156] {
            *byte = b' ';
        }
        let sum: u32 = block.iter().map(|b| *b as u32).sum();
        block[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        block[154] = 0;
        block[155] = b' ';
        let mut out = block;
        out.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        out.extend(vec![0u8; pad]);
        out
    }

    #[test]
    fn tar_extract_writes_files_and_rejects_traversal() -> Result<()> {
        let dir = tempdir("tar");
        let mut archive = Vec::new();
        archive.extend(tar_entry(
            "private/var/root/Library/Lockdown/activation_records/abc_record.plist",
            b"record-bytes",
        ));
        archive.extend(tar_entry("../evil.txt", b"x"));
        archive.extend(vec![0u8; 1024]);
        let written = extract_tar(&archive, &dir)?;
        assert_eq!(written.len(), 1);
        let kept = dir.join("private/var/root/Library/Lockdown/activation_records/abc_record.plist");
        assert_eq!(std::fs::read(&kept)?, b"record-bytes");
        assert!(!dir.parent().unwrap().join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn exported_identity_roundtrips_through_donor_parser() -> Result<()> {
        let raw = RawIdentity {
            serial: Some("C37H3N3NDTC0".into()),
            mlb: Some("C072027TN8RDR42D".into()),
            ecid: Some(4003045371145),
            chip_id: Some(35136),
            die_id: Some(4196307795703570496),
            wifi: Some("44:d8:84:39:78:0c".into()),
            bt: Some("44:d8:84:39:78:0d".into()),
            model: Some("MD234".into()),
            region: Some("LL/A".into()),
            product_type: Some("iPhone4,1".into()),
            ..RawIdentity::default()
        };
        let json = build_identity_json(Device::IPhone4_1, &raw)?;
        let dir = tempdir("identity");
        let path = dir.join("identity.json");
        std::fs::write(&path, serde_json::to_vec(&json)?)?;
        let parsed = crate::donor::identity(&path)?;
        assert!(parsed.missing.is_empty(), "{:?}", parsed.missing);
        assert_eq!(
            parsed.udid,
            Some(crate::donor::udid("C37H3N3NDTC0", 4003045371145, "44:d8:84:39:78:0c", "44:d8:84:39:78:0d"))
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn staged_records_match_exported_udid() -> Result<()> {
        let udid = crate::donor::udid("C37H3N3NDTC0", 4003045371145, "44:d8:84:39:78:0c", "44:d8:84:39:78:0d");
        let root = tempdir("stage");
        let extracted = root.join("extracted");
        let records_dir = extracted.join("private/var/root/Library/Lockdown/activation_records");
        std::fs::create_dir_all(&records_dir)?;
        std::fs::write(
            records_dir.join("xyz_record.plist"),
            format!("prefix {udid} suffix"),
        )?;
        std::fs::write(
            extracted.join("private/var/root/Library/Lockdown/data_ark.plist"),
            b"ark",
        )?;
        let staging = root.join("staging");
        let lockdown = stage_records(&extracted, &staging)?.expect("records staged");
        assert!(lockdown.join("activation_records/xyz_record.plist").is_file());
        assert!(lockdown.join("data_ark.plist").is_file());
        assert!(matches!(
            crate::donor::records(&lockdown, Some(&udid))?,
            crate::donor::Records::Matching(_)
        ));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
    #[test]
    fn flat_bundle_imports_into_guest_lockdown_layout() -> Result<()> {
        let raw = RawIdentity {
            serial: Some("C37H3N3NDTC0".into()),
            ecid: Some(4003045371145),
            wifi: Some("44:d8:84:39:78:0c".into()),
            bt: Some("44:d8:84:39:78:0d".into()),
            product_type: Some("iPhone4,1".into()),
            ..RawIdentity::default()
        };
        let identity = build_identity_json(Device::IPhone4_1, &raw)?;
        let udid = crate::donor::udid("C37H3N3NDTC0", 4003045371145, "44:d8:84:39:78:0c", "44:d8:84:39:78:0d");
        let root = tempdir("bundle");
        let bundle = root.join("C37H3N3NDTC0");
        std::fs::create_dir_all(&bundle)?;
        std::fs::write(bundle.join("identity.json"), serde_json::to_vec(&identity)?)?;
        std::fs::write(
            bundle.join("activation_record.plist"),
            format!("record-for-{udid}"),
        )?;
        std::fs::write(bundle.join("data_ark.plist"), b"ark")?;
        std::fs::write(bundle.join("device_private_key.pem"), b"key")?;
        assert_eq!(
            crate::pack::activation_prefix(&bundle)?,
            "/private/var/root/Library/Lockdown"
        );
        let config = root.join("config");
        std::fs::create_dir_all(&config)?;
        let profile = crate::profiles::import_donor(
            &config,
            Device::IPhone4_1,
            None,
            &bundle.join("identity.json"),
            Some(&bundle),
        )?;
        let records_root = crate::profiles::records_dir(&config, &profile.id)?;
        let lockdown = records_root.join("private/var/root/Library/Lockdown");
        assert!(lockdown.join("activation_records/activation_record.plist").is_file());
        assert!(lockdown.join("data_ark.plist").is_file());
        assert!(lockdown.join("device_private_key.pem").is_file());
        assert!(!lockdown.join("activation_records/identity.json").exists());
        assert!(matches!(
            crate::donor::records(&records_root, Some(&udid))?,
            crate::donor::Records::Matching(_)
        ));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn write_bundle_produces_flat_serial_folder() -> Result<()> {
        let root = tempdir("writebundle");
        let lockdown = root.join("Lockdown");
        let records_dir = lockdown.join("activation_records");
        std::fs::create_dir_all(&records_dir)?;
        std::fs::write(records_dir.join("activation_record.plist"), b"rec")?;
        std::fs::write(lockdown.join("data_ark.plist"), b"ark")?;
        std::fs::write(lockdown.join("device_private_key.pem"), b"key")?;
        std::fs::write(lockdown.join("IC-Info.sidv"), b"sidv")?;
        let identity_path = root.join("identity.json");
        std::fs::write(&identity_path, b"{}")?;
        let config = root.join("config");
        let bundle = write_bundle(
            &config,
            "C37H3N3NDTC0",
            "abc123",
            Device::IPhone4_1,
            &identity_path,
            Some(&lockdown),
            "Normal",
        )?;
        assert_eq!(bundle, config.join("exports/C37H3N3NDTC0"));
        for name in [
            "identity.json",
            "activation_record.plist",
            "data_ark.plist",
            "device_private_key.pem",
            "IC-Info.sidv",
            "meta.json",
        ] {
            assert!(bundle.join(name).is_file(), "missing {name}");
        }
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(bundle.join("meta.json"))?)?;
        assert_eq!(meta["serial"], "C37H3N3NDTC0");
        assert_eq!(meta["product_type"], "iPhone4,1");
        assert_eq!(meta["mode"], "Normal");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
    #[test]
    fn usb_mode_names_map_known_product_ids() {
        assert_eq!(usb_mode_name(0x1227), "DFU");
        assert_eq!(usb_mode_name(0x1281), "Recovery");
        assert_eq!(usb_mode_name(4754), "Normal");
        assert_eq!(usb_mode_name(4776), "Normal");
        assert_eq!(usb_mode_name(0x9999), "Other");
        assert!(is_dfu_product(0x1227));
        assert!(!is_dfu_product(4754));
    }

    #[cfg(unix)]
    #[test]
    fn usb_export_duplicate_prompts_and_supports_cancel_reuse_and_create_new() -> Result<()> {
        let root = tempdir("usb-dup-flow");
        let config = root.join("config");
        std::fs::create_dir_all(&config)?;

        let make_synth = |sub: &str, serial: &str, ecid: u64, wifi: &str, bt: &str, extra: Option<(&str, &[u8])>| -> Result<(PathBuf, PathBuf)> {
            let dir = root.join(sub);
            let lockdown = dir.join("Lockdown");
            std::fs::create_dir_all(lockdown.join("activation_records"))?;
            let raw = RawIdentity {
                serial: Some(serial.into()),
                ecid: Some(ecid),
                wifi: Some(wifi.into()),
                bt: Some(bt.into()),
                product_type: Some("iPhone4,1".into()),
                ..RawIdentity::default()
            };
            let id_json = build_identity_json(Device::IPhone4_1, &raw)?;
            let id_path = dir.join("identity.json");
            std::fs::write(&id_path, serde_json::to_vec(&id_json)?)?;
            let udid = crate::donor::udid(serial, ecid, wifi, bt);
            std::fs::write(
                lockdown.join("activation_records/activation_record.plist"),
                format!("bplist00AccountToken{udid}"),
            )?;
            std::fs::write(lockdown.join("data_ark.plist"), b"ark-base")?;
            if let Some((name, bytes)) = extra {
                std::fs::write(lockdown.join(name), bytes)?;
            }
            Ok((id_path, lockdown))
        };

        let (id1, rec1) = make_synth("exp1", "C39USBDUP001", 4003045371301, "44:d8:84:20:00:01", "44:d8:84:20:00:02", None)?;
        let (id2, rec2) = make_synth(
            "exp2",
            "C39USBDUP001",
            4003045371301,
            "44:d8:84:20:00:01",
            "44:d8:84:20:00:02",
            Some(("IC-Info.sidv", b"EXTRA_USB_SIDV")),
        )?;

        // 1. First USB export imports cleanly without duplicate prompt.
        let first_res = finalize_exported_bundle(
            &config,
            Some(&config),
            Device::IPhone4_1,
            Some("First USB Env"),
            &id1,
            Some(&rec1),
            "2 activation files",
            "Normal",
        )?;
        let first_id = match first_res {
            ExportImportResult::Imported(out) => out.profile_id,
            ExportImportResult::NeedsDuplicateDecision(_) => anyhow::bail!("first export must not prompt duplicate"),
        };
        let vol1 = config.join(format!("volumes/iPhone4,1-10B329/{first_id}/user-volume.bin"));
        std::fs::create_dir_all(vol1.parent().unwrap())?;
        std::fs::write(&vol1, b"FIRST_ENV_VOLUME")?;

        // Seed a second existing environment under the same identity (missing activation records) so we can test targeting specific env.
        let second_profile = crate::profiles::import_donor(
            &config,
            Device::IPhone4_1,
            Some("Second USB Env (No Records)"),
            &id1,
            None,
        )?;
        let vol2 = config.join(format!("volumes/iPhone4,1-9B206/{}/user-volume.bin", second_profile.id));
        std::fs::create_dir_all(vol2.parent().unwrap())?;
        std::fs::write(&vol2, b"SECOND_ENV_VOLUME")?;

        let export_marker = config.join("exports/C39USBDUP001/meta.json");
        let orig_export_meta = std::fs::read(&export_marker)?;

        // 2. Duplicate USB export MUST NOT mutate profiles/, volumes/, or exports/ before user decides!
        let dup_cancel = finalize_exported_bundle(
            &config,
            Some(&config),
            Device::IPhone4_1,
            None,
            &id2,
            Some(&rec2),
            "3 activation files",
            "Normal",
        )?;
        let pending_cancel = match dup_cancel {
            ExportImportResult::NeedsDuplicateDecision(p) => p,
            ExportImportResult::Imported(_) => anyhow::bail!("duplicate USB export must require confirmation"),
        };
        let cancel_staging = pending_cancel.staging_dir.clone();
        assert!(cancel_staging.is_dir());
        assert_eq!(pending_cancel.inspection.matching_environments.len(), 2);

        // Cancel leaves library, volumes, and exports 100% unchanged and deletes staging dir.
        cancel_pending_usb_export(pending_cancel);
        assert!(!cancel_staging.exists());
        let donor_count = |cfg: &Path| -> Result<usize> {
            Ok(crate::profiles::list(cfg, Device::IPhone4_1)?
                .into_iter()
                .filter(|p| p.kind == crate::profiles::ProfileKind::Donor)
                .count())
        };
        assert_eq!(donor_count(&config)?, 2);
        assert_eq!(std::fs::read(&vol1)?, b"FIRST_ENV_VOLUME");
        assert_eq!(std::fs::read(&vol2)?, b"SECOND_ENV_VOLUME");
        assert_eq!(std::fs::read(&export_marker)?, orig_export_meta);
        assert!(!crate::profiles::inspect_profile_activation(&config, &second_profile.id)?.has_records);

        // 3. Reuse specific env #1 (already has records): preserves existing records & volume untouched!
        let dup_reuse1 = finalize_exported_bundle(
            &config,
            Some(&config),
            Device::IPhone4_1,
            None,
            &id2,
            Some(&rec2),
            "3 activation files",
            "Normal",
        )?;
        let pending_reuse1 = match dup_reuse1 {
            ExportImportResult::NeedsDuplicateDecision(p) => p,
            ExportImportResult::Imported(_) => anyhow::bail!("expected duplicate prompt"),
        };
        let staging1 = pending_reuse1.staging_dir.clone();
        let (out_r1, imp_r1) = resolve_pending_usb_export(
            &config,
            Some(&config),
            pending_reuse1,
            crate::profiles::DuplicateImportPolicy::ReuseExistingEnvironment {
                target_id: first_id.clone(),
            },
        )?;
        assert!(!staging1.exists());
        assert_eq!(out_r1.profile_id, first_id);
        assert_eq!(imp_r1, crate::profiles::ImportOutcome::ReusedPreservedExistingRecords);
        assert!(!crate::profiles::records_dir(&config, &first_id)?.join("private/var/root/Library/Lockdown/IC-Info.sidv").exists());
        assert_eq!(std::fs::read(&vol1)?, b"FIRST_ENV_VOLUME");

        // 4. Reuse specific env #2 (missing records): fills missing records non-destructively while keeping its volume!
        let dup_reuse2 = finalize_exported_bundle(
            &config,
            Some(&config),
            Device::IPhone4_1,
            None,
            &id2,
            Some(&rec2),
            "3 activation files",
            "Normal",
        )?;
        let pending_reuse2 = match dup_reuse2 {
            ExportImportResult::NeedsDuplicateDecision(p) => p,
            ExportImportResult::Imported(_) => anyhow::bail!("expected duplicate prompt"),
        };
        let (out_r2, imp_r2) = resolve_pending_usb_export(
            &config,
            Some(&config),
            pending_reuse2,
            crate::profiles::DuplicateImportPolicy::ReuseExistingEnvironment {
                target_id: second_profile.id.clone(),
            },
        )?;
        assert_eq!(out_r2.profile_id, second_profile.id);
        assert_eq!(imp_r2, crate::profiles::ImportOutcome::ReusedFilledMissingRecords);
        assert!(crate::profiles::records_dir(&config, &second_profile.id)?.join("private/var/root/Library/Lockdown/IC-Info.sidv").is_file());
        assert_eq!(std::fs::read(&vol2)?, b"SECOND_ENV_VOLUME");

        // 5. CreateNewEnvironment adds a 3rd independent env under the same identity group without touching #1 or #2.
        let dup_new = finalize_exported_bundle(
            &config,
            Some(&config),
            Device::IPhone4_1,
            None,
            &id2,
            Some(&rec2),
            "3 activation files",
            "Normal",
        )?;
        let pending_new = match dup_new {
            ExportImportResult::NeedsDuplicateDecision(p) => p,
            ExportImportResult::Imported(_) => anyhow::bail!("expected duplicate prompt"),
        };
        let (out_new, imp_new) = resolve_pending_usb_export(
            &config,
            Some(&config),
            pending_new,
            crate::profiles::DuplicateImportPolicy::CreateNewEnvironment {
                name: Some("USB Third Env".into()),
            },
        )?;
        assert_eq!(imp_new, crate::profiles::ImportOutcome::CreatedNew);
        assert_ne!(out_new.profile_id, first_id);
        assert_ne!(out_new.profile_id, second_profile.id);
        assert_eq!(donor_count(&config)?, 3);
        assert_eq!(std::fs::read(&vol1)?, b"FIRST_ENV_VOLUME");
        assert_eq!(std::fs::read(&vol2)?, b"SECOND_ENV_VOLUME");

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
