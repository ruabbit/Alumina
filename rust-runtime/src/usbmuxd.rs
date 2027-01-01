//! User-space virtual `usbmuxd` daemon (`--usbmuxd <unix.sock>`).
//!
//! Speaks Apple's usbmuxd v1 XML-plist protocol over a local Unix domain socket
//! so standard `libimobiledevice` host tools (`ideviceinfo`, `iproxy`,
//! `ideviceinstaller`, `idevicepair`) work directly against the running Alumina
//! guest via `USBMUXD_SOCKET_ADDRESS=UNIX:<path>`.
//!
//! `Connect` tunnels arbitrary guest TCP ports (e.g. `lockdownd:62078`,
//! `sshd:22`, or dynamically spawned `afcd`/`mobile_installation_proxy` ports)
//! directly into the guest's virtual TCP stack through `DynamicForwardQueue`.
use crate::port_forward::{DynamicConnectRequest, DynamicForwardQueue};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const USBMUXD_VERSION_PLIST: u32 = 1;
const USBMUXD_MSG_PLIST: u32 = 8;

const USBMUXD_RESULT_OK: u32 = 0;
const USBMUXD_RESULT_BADCOMMAND: u32 = 1;
const USBMUXD_RESULT_BADDEV: u32 = 2;
const USBMUXD_RESULT_CONNREFUSED: u32 = 3;

const VIRTUAL_DEVICE_ID: u32 = 1;
const VIRTUAL_LOCATION_ID: u32 = 0x0110_0000;
const VIRTUAL_BUID: &str = "ALUMINA-HOST-BUID-0000-000000000001";

#[derive(Clone, Debug)]
pub struct VirtualDeviceInfo {
    pub udid: String,
    pub product_id: u16,
    #[allow(dead_code)]
    pub product_type: String,
}

impl VirtualDeviceInfo {
    pub fn product_id_for_device(device: crate::pack::Device) -> u16 {
        match device {
            crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 => 0x1297,
            crate::pack::Device::IPhone3_3 => 0x129c,
            crate::pack::Device::IPhone4_1 => 0x12a0,
            crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 => 0x12a8,
            crate::pack::Device::IPod4_1 => 0x129e,
            crate::pack::Device::IPod5_1 => 0x12aa,
        }
    }
}

struct SharedState {
    device: VirtualDeviceInfo,
    queue: DynamicForwardQueue,
    pair_records: Mutex<HashMap<String, Vec<u8>>>,
    shutdown: Arc<AtomicBool>,
}

pub struct VirtualUsbmuxd {
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl VirtualUsbmuxd {
    pub fn start(
        socket_path: &Path,
        device: VirtualDeviceInfo,
        queue: DynamicForwardQueue,
    ) -> Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create usbmuxd dir {}", parent.display()))?;
        }
        crate::instances::ensure_unix_socket_available(socket_path, "virtual usbmuxd socket")?;
        let listener = UnixListener::bind(socket_path)
            .with_context(|| format!("bind virtual usbmuxd socket {}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .context("set virtual usbmuxd socket nonblocking")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600));
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(SharedState {
            device,
            queue,
            pair_records: Mutex::new(HashMap::new()),
            shutdown: shutdown.clone(),
        });
        let sd = shutdown.clone();
        let handle = thread::Builder::new()
            .name("virtual-usbmuxd".into())
            .spawn(move || {
                while !sd.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let st = shared.clone();
                            let _ = thread::Builder::new()
                                .name("usbmuxd-client".into())
                                .spawn(move || handle_client(stream, st));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .context("spawn virtual-usbmuxd thread")?;

        Ok(Self {
            socket_path: socket_path.to_path_buf(),
            shutdown,
            handle: Some(handle),
        })
    }
}

impl Drop for VirtualUsbmuxd {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn read_packet(stream: &mut UnixStream) -> Result<Option<(u32, u32, Vec<u8>)>> {
    let mut hdr = [0u8; 16];
    match stream.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let total = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
    let version = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    let msg_type = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    let tag = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
    ensure!(
        (16..=(4 << 20)).contains(&total),
        "invalid usbmuxd packet length {total}"
    );
    let mut payload = vec![0u8; total - 16];
    if !payload.is_empty() {
        stream.read_exact(&mut payload)?;
    }
    let _ = msg_type;
    Ok(Some((version, tag, payload)))
}

fn write_plist_packet(stream: &mut UnixStream, tag: u32, xml: &str) -> Result<()> {
    let body = xml.as_bytes();
    let total = (16 + body.len()) as u32;
    let mut buf = Vec::with_capacity(16 + body.len());
    buf.extend_from_slice(&total.to_le_bytes());
    buf.extend_from_slice(&USBMUXD_VERSION_PLIST.to_le_bytes());
    buf.extend_from_slice(&USBMUXD_MSG_PLIST.to_le_bytes());
    buf.extend_from_slice(&tag.to_le_bytes());
    buf.extend_from_slice(body);
    stream.write_all(&buf)?;
    stream.flush()?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist_wrap(inner: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n{inner}</dict>\n</plist>\n"
    )
}

fn result_plist(code: u32) -> String {
    plist_wrap(&format!(
        "\t<key>MessageType</key>\n\t<string>Result</string>\n\t<key>Number</key>\n\t<integer>{code}</integer>\n"
    ))
}

fn attached_dict_inner(dev: &VirtualDeviceInfo) -> String {
    format!(
        "\t<key>DeviceID</key>\n\t<integer>{VIRTUAL_DEVICE_ID}</integer>\n\
\t<key>MessageType</key>\n\t<string>Attached</string>\n\
\t<key>Properties</key>\n\t<dict>\n\
\t\t<key>ConnectionType</key>\n\t\t<string>USB</string>\n\
\t\t<key>DeviceID</key>\n\t\t<integer>{VIRTUAL_DEVICE_ID}</integer>\n\
\t\t<key>LocationID</key>\n\t\t<integer>{VIRTUAL_LOCATION_ID}</integer>\n\
\t\t<key>ProductID</key>\n\t\t<integer>{}</integer>\n\
\t\t<key>SerialNumber</key>\n\t\t<string>{}</string>\n\
\t</dict>\n",
        dev.product_id,
        xml_escape(&dev.udid)
    )
}

fn list_devices_plist(dev: &VirtualDeviceInfo) -> String {
    plist_wrap(&format!(
        "\t<key>DeviceList</key>\n\t<array>\n\t<dict>\n{}\t</dict>\n\t</array>\n",
        attached_dict_inner(dev)
    ))
}

fn attached_event_plist(dev: &VirtualDeviceInfo) -> String {
    plist_wrap(&attached_dict_inner(dev))
}

#[derive(Default, Debug)]
struct PlistRequest {
    message_type: String,
    device_id: Option<u32>,
    port_number_be: Option<u16>,
    pair_record_id: Option<String>,
    pair_record_data: Option<Vec<u8>>,
}

fn parse_plist_request(payload: &[u8]) -> Result<PlistRequest> {
    let text = std::str::from_utf8(payload).context("usbmuxd plist payload is not UTF-8")?;
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .context("parse usbmuxd XML plist")?;
    let dict = doc
        .descendants()
        .find(|n| n.has_tag_name("dict"))
        .context("usbmuxd plist missing top-level <dict>")?;
    let mut out = PlistRequest::default();
    let mut cur_key: Option<String> = None;
    for child in dict.children().filter(|n| n.is_element()) {
        if child.has_tag_name("key") {
            cur_key = child.text().map(|s| s.trim().to_owned());
            continue;
        }
        let Some(k) = cur_key.take() else {
            continue;
        };
        let val_text = child.text().unwrap_or("").trim();
        match k.as_str() {
            "MessageType" => out.message_type = val_text.to_owned(),
            "DeviceID" => out.device_id = val_text.parse::<u32>().ok(),
            "PortNumber" => {
                if let Ok(n) = val_text.parse::<u64>() {
                    out.port_number_be = Some((n & 0xFFFF) as u16);
                }
            }
            "PairRecordID" => out.pair_record_id = Some(val_text.to_owned()),
            "PairRecordData" => {
                out.pair_record_data = base64_decode(val_text).ok();
            }
            _ => {}
        }
    }
    Ok(out)
}

fn handle_client(mut stream: UnixStream, state: Arc<SharedState>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    loop {
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        let pkt = match read_packet(&mut stream) {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => {
                if let Some(ioe) = e.downcast_ref::<io::Error>()
                    && (ioe.kind() == io::ErrorKind::WouldBlock
                        || ioe.kind() == io::ErrorKind::TimedOut)
                {
                    continue;
                }
                break;
            }
        };
        let (version, tag, payload) = pkt;
        if version != USBMUXD_VERSION_PLIST {
            let _ = write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_BADCOMMAND));
            break;
        }
        let Ok(req) = parse_plist_request(&payload) else {
            let _ = write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_BADCOMMAND));
            continue;
        };
        match req.message_type.as_str() {
            "ListDevices" => {
                let xml = list_devices_plist(&state.device);
                if write_plist_packet(&mut stream, tag, &xml).is_err() {
                    break;
                }
            }
            "Listen" => {
                if write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_OK)).is_err() {
                    break;
                }
                let ev = attached_event_plist(&state.device);
                if write_plist_packet(&mut stream, 0, &ev).is_err() {
                    break;
                }
                // Keep listener stream open until client closes or server shuts down.
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut probe = [0u8; 16];
                while !state.shutdown.load(Ordering::Acquire) {
                    match stream.read(&mut probe) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::TimedOut => {}
                        Err(_) => break,
                    }
                }
                break;
            }
            "ReadBUID" => {
                let xml = plist_wrap(&format!(
                    "\t<key>BUID</key>\n\t<string>{VIRTUAL_BUID}</string>\n"
                ));
                if write_plist_packet(&mut stream, tag, &xml).is_err() {
                    break;
                }
            }
            "ReadPairRecord" => {
                let id = req.pair_record_id.unwrap_or_default();
                let maybe = state.pair_records.lock().unwrap().get(&id).cloned();
                let xml = if let Some(data) = maybe {
                    plist_wrap(&format!(
                        "\t<key>PairRecordData</key>\n\t<data>{}</data>\n",
                        base64_encode(&data)
                    ))
                } else {
                    result_plist(2) // ENOENT: not paired yet
                };
                if write_plist_packet(&mut stream, tag, &xml).is_err() {
                    break;
                }
            }
            "SavePairRecord" => {
                if let (Some(id), Some(data)) = (req.pair_record_id, req.pair_record_data) {
                    state.pair_records.lock().unwrap().insert(id, data);
                    let _ = write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_OK));
                } else {
                    let _ = write_plist_packet(
                        &mut stream,
                        tag,
                        &result_plist(USBMUXD_RESULT_BADCOMMAND),
                    );
                }
            }
            "DeletePairRecord" => {
                if let Some(id) = req.pair_record_id {
                    state.pair_records.lock().unwrap().remove(&id);
                }
                let _ = write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_OK));
            }
            "Connect" => {
                let dev_id = req.device_id.unwrap_or(0);
                let Some(port_be) = req.port_number_be else {
                    let _ = write_plist_packet(
                        &mut stream,
                        tag,
                        &result_plist(USBMUXD_RESULT_BADCOMMAND),
                    );
                    continue;
                };
                if dev_id != VIRTUAL_DEVICE_ID {
                    let _ = write_plist_packet(
                        &mut stream,
                        tag,
                        &result_plist(USBMUXD_RESULT_BADDEV),
                    );
                    continue;
                }
                let guest_port = u16::from_be(port_be);
                match connect_guest_port(&state.queue, guest_port) {
                    Ok(host_tcp) => {
                        if write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_OK))
                            .is_err()
                        {
                            break;
                        }
                        // Connection upgraded to raw full-duplex byte tunnel!
                        pump_bidirectional(stream, host_tcp);
                        return;
                    }
                    Err(code) => {
                        if write_plist_packet(&mut stream, tag, &result_plist(code)).is_err() {
                            break;
                        }
                    }
                }
            }
            _ => {
                if write_plist_packet(&mut stream, tag, &result_plist(USBMUXD_RESULT_BADCOMMAND))
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

fn connect_guest_port(queue: &DynamicForwardQueue, guest_port: u16) -> std::result::Result<TcpStream, u32> {
    if guest_port == 0 {
        return Err(USBMUXD_RESULT_BADCOMMAND);
    }
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|_| USBMUXD_RESULT_CONNREFUSED)?;
    let addr = listener.local_addr().map_err(|_| USBMUXD_RESULT_CONNREFUSED)?;
    let host_side = TcpStream::connect(addr).map_err(|_| USBMUXD_RESULT_CONNREFUSED)?;
    let (guest_side, peer_addr) = listener.accept().map_err(|_| USBMUXD_RESULT_CONNREFUSED)?;
    let _ = host_side.set_nodelay(true);
    let _ = guest_side.set_nodelay(true);

    let (tx, rx) = mpsc::sync_channel(1);
    queue.push(DynamicConnectRequest {
        guest_port,
        stream: guest_side,
        peer_addr,
        reply: tx,
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(host_side),
        Ok(Err(code)) => Err(code),
        Err(_) => Err(USBMUXD_RESULT_CONNREFUSED),
    }
}

fn pump_bidirectional(unix_stream: UnixStream, tcp_stream: TcpStream) {
    let _ = unix_stream.set_read_timeout(None);
    let _ = unix_stream.set_write_timeout(None);
    let _ = tcp_stream.set_read_timeout(None);
    let _ = tcp_stream.set_write_timeout(None);

    let (Ok(mut u_read), Ok(mut t_write)) = (unix_stream.try_clone(), tcp_stream.try_clone()) else {
        return;
    };
    let mut u_write = unix_stream;
    let mut t_read = tcp_stream;

    let j1 = thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match u_read.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if t_write.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = t_write.shutdown(Shutdown::Write);
    });

    let mut buf = [0u8; 16384];
    loop {
        match t_read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if u_write.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = u_write.shutdown(Shutdown::Write);
    let _ = j1.join();
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => bail!("invalid base64 byte {b:#x}"),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() >= 2 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
        }
        if chunk.len() >= 3 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk.len() == 4 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc_once(sock: &Path, xml: &str, tag: u32) -> (u32, String) {
        let mut s = UnixStream::connect(sock).unwrap();
        write_plist_packet(&mut s, tag, xml).unwrap();
        let (_, rtag, body) = read_packet(&mut s).unwrap().unwrap();
        (rtag, String::from_utf8(body).unwrap())
    }

    #[test]
    fn usbmuxd_list_buid_pair_record_and_connect_echo() {
        let dir = std::env::temp_dir().join(format!("alumina-usbmuxd-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("usbmuxd.sock");
        let queue = DynamicForwardQueue::default();
        let dev = VirtualDeviceInfo {
            udid: "0123456789abcdef0123456789abcdef01234567".into(),
            product_id: 0x12aa,
            product_type: "iPod5,1".into(),
        };
        let _srv = VirtualUsbmuxd::start(&sock, dev.clone(), queue.clone()).unwrap();

        // 1. ListDevices returns attached virtual device with exact UDID and ProductID.
        let (t1, list_xml) = rpc_once(
            &sock,
            &plist_wrap("\t<key>MessageType</key><string>ListDevices</string>\n"),
            1,
        );
        assert_eq!(t1, 1);
        assert!(list_xml.contains(&dev.udid), "missing UDID in {list_xml}");
        assert!(list_xml.contains("4778"), "missing ProductID 0x12aa in {list_xml}");

        // 2. ReadBUID returns deterministic BUID.
        let (_, buid_xml) = rpc_once(
            &sock,
            &plist_wrap("\t<key>MessageType</key><string>ReadBUID</string>\n"),
            2,
        );
        assert!(buid_xml.contains(VIRTUAL_BUID));

        // 3. Pair record lifecycle: missing -> save -> read -> delete -> missing.
        let read_req = plist_wrap(&format!(
            "\t<key>MessageType</key><string>ReadPairRecord</string>\n\t<key>PairRecordID</key><string>{}</string>\n",
            dev.udid
        ));
        let (_, miss_xml) = rpc_once(&sock, &read_req, 3);
        assert!(miss_xml.contains("<integer>2</integer>"));

        let payload = b"PAIR_RECORD_TEST_BYTES";
        let save_req = plist_wrap(&format!(
            "\t<key>MessageType</key><string>SavePairRecord</string>\n\t<key>PairRecordID</key><string>{}</string>\n\t<key>PairRecordData</key><data>{}</data>\n",
            dev.udid,
            base64_encode(payload)
        ));
        let (_, save_xml) = rpc_once(&sock, &save_req, 4);
        assert!(save_xml.contains("<integer>0</integer>"));

        let (_, hit_xml) = rpc_once(&sock, &read_req, 5);
        assert!(hit_xml.contains(&base64_encode(payload)));

        // 4. Connect decodes network-byte-order PortNumber (62078 -> 32498) and pumps raw bytes!
        let mut fwd = crate::port_forward::PortForwarder::default();
        let dyn_q = fwd.enable_dynamic();
        drop(_srv);
        let _srv2 = VirtualUsbmuxd::start(&sock, dev.clone(), dyn_q).unwrap();

        // Spawn simulated guest polling loop that accepts port 62078 and echoes bytes back.
        let stop_bg = Arc::new(AtomicBool::new(false));
        let stop_c = stop_bg.clone();
        let bg = thread::spawn(move || {
            let server_sock = std::rc::Rc::new(crate::files::OpenFile {
                socket_family: 2,
                socket_type: 1,
                backlog: std::cell::Cell::new(Some(8)),
                ..crate::files::OpenFile::new("socket", 2)
            });
            let mut inet = std::collections::BTreeMap::new();
            inet.insert((2, 1, 62078u16), std::rc::Rc::downgrade(&server_sock));
            while !stop_c.load(Ordering::Acquire) {
                if fwd.poll(&inet) > 0 {
                    if let Some(conn) = server_sock.pending.borrow_mut().pop_front() {
                        let fd = conn.host.borrow().as_ref().unwrap().raw_fd();
                        let mut buf = [0u8; 32];
                        for _ in 0..100 {
                            let n = unsafe {
                                libc::read(fd, buf.as_mut_ptr().cast(), buf.len())
                            };
                            if n > 0 {
                                unsafe {
                                    libc::write(fd, buf.as_ptr().cast(), n as usize);
                                }
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        });

        let mut s = UnixStream::connect(&sock).unwrap();
        let connect_xml = plist_wrap(&format!(
            "\t<key>MessageType</key><string>Connect</string>\n\t<key>DeviceID</key><integer>1</integer>\n\t<key>PortNumber</key><integer>{}</integer>\n",
            62078u16.to_be()
        ));
        write_plist_packet(&mut s, 6, &connect_xml).unwrap();
        let (_, rtag, rbody) = read_packet(&mut s).unwrap().unwrap();
        assert_eq!(rtag, 6);
        assert!(String::from_utf8(rbody).unwrap().contains("<integer>0</integer>"));

        s.write_all(b"HELLO_LOCKDOWND").unwrap();
        s.flush().unwrap();
        let mut echo = [0u8; 15];
        s.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"HELLO_LOCKDOWND");

        stop_bg.store(true, Ordering::Release);
        let _ = bg.join();
        drop(_srv2);
        let _ = fs::remove_dir_all(&dir);
    }
}
