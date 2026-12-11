//! Diagnostic breakpoints for configd's NetworkInformation (nwi) and
//! SCNetworkReachability server paths on iOS 6.1.3 (10B329). The addresses are
//! the retail static addresses of configd's own text. Nothing runs unless
//! `ALUMINA_TRACE_NETD` is set in the environment of the runtime.

pub fn table() -> &'static [(u32, &'static str)] {
    &[
        (0x16928, "route_write_ret"),
        (0x11F7A, "reach_get_flags"),
        (0x11F7E, "reach_got_flags"),
        (0x14AEE, "elect_ipv4"),
        (0x14B58, "elect_ipv6"),
        (0x15F6C, "ipmon_service"),
        (0x16B78, "nwi_add"),
        (0x1A508, "nwi_update"),
        (0x1A6DC, "nwi_copy"),
        (0x1A768, "nwi_copy_data"),
    ]
}

/// CaptiveNetworkSupport runs inside configd and sets an interface's
/// primary rank while it probes the network for a captive portal. The guest
/// loader maps the bundle long after `install`, so these retail 10B329
/// addresses are relative to the load address found by `CNS_UUID`.
pub const CNS_UUID: [u8; 16] = [
    0x56, 0xd8, 0x87, 0x8e, 0x46, 0x4d, 0x3d, 0x53, 0x99, 0x13, 0xb7, 0xbd, 0x85, 0x6d, 0x3e, 0x84,
];

pub fn cns_table() -> &'static [(u32, &'static str)] {
    &[
        (0x1A654, "cns_log"),
        (0x1716C, "cns_set_rank"),
        (0x1260C, "cns_attached"),
        (0x12FF0, "cns_nwi_changed"),
        (0x1307C, "cns_list_head"),
        (0x130C2, "cns_ifstate"),
        (0x130D0, "cns_inactive_call"),
        (0x130E6, "cns_signatures"),
        (0x13128, "cns_after_signatures"),
        (0x13144, "cns_wifi_network"),
        (0x131B4, "cns_ssid"),
        (0x131E8, "cns_protected"),
        (0x13284, "cns_decide"),
        (0x13330, "cns_iteration_end"),
        (0x13342, "cns_loop_done"),
        (0x1756C, "cns_copy_wifi"),
        (0x17B0C, "cns_sig_entry"),
        (0x17B38, "cns_sig_key"),
        (0x17B54, "cns_sig_ifname"),
        (0x17B5C, "cns_sig_equal"),
        (0x17B6E, "cns_sig_masks"),
        (0x13364, "cns_inactive"),
        (0x133F0, "cns_evaluating"),
        (0x13820, "cns_maintaining"),
        (0x13B30, "cns_failure"),
        (0x13CF0, "cns_authenticated"),
        (0x57C0, "cns_http_done"),
        (0x5C70, "cns_detect"),
        (0xAA30, "cns_probe_complete"),
    ]
}

thread_local! {
    /// Process id and load address of the bundle in the current configd.
    static CNS_BASE: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

pub fn cns_base(pid: u32) -> u32 {
    let (owner, base) = CNS_BASE.get();
    if owner == pid {
        base
    } else {
        0
    }
}

pub fn set_cns_base(pid: u32, base: u32) {
    CNS_BASE.set((pid, base));
}

static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// The flag is read once, because the message hook runs on every Mach
/// message that carries data.
pub fn enabled() -> bool {
 *ENABLED.get_or_init(|| std::env::var_os("ALUMINA_TRACE_NETD").is_some())
}

/// Whether `pc` is one of the traced configd or bundle entry points.
pub fn known(pc: u32, pid: u32) -> bool {
    if table().iter().any(|(addr, _)| *addr == pc) {
        return true;
    }
    let base = cns_base(pid);
    base != 0 && cns_table().iter().any(|(addr, _)| base.wrapping_add(*addr) == pc)
}

/// Dynamic-store keys and property names cross the Mach IPC boundary as
/// plain text inside serialized property lists. Reporting every message
/// that mentions the network tree identifies the writer of a key.
pub fn ipc(program: &str, pid: u32, id: u32, ms: u128, bytes: &[u8]) {
    if !enabled() {
        return;
    }
    const MARKERS: [&[u8]; 2] = [b"/Network/", b"PrimaryRank"];
    if !MARKERS.iter().any(|marker| contains(bytes, marker)) {
        return;
    }
    let strings = printable_runs(bytes, 4);
    eprintln!(
        "netd-trace ipc ms={ms} program={program} pid={pid} id={id} len={} strings={strings:?}",
        bytes.len()
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Consecutive printable bytes of a serialized property list. Each run is
/// one key, value or dictionary/array type name.
pub fn printable_runs(bytes: &[u8], minimum: usize) -> Vec<String> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        if (0x20..0x7f).contains(&byte) {
            if start.is_none() {
                start = Some(index);
            }
            continue;
        }
        if let Some(first) = start.take() {
            if index - first >= minimum {
                runs.push(String::from_utf8_lossy(&bytes[first..index]).into_owned());
            }
        }
    }
    if let Some(first) = start {
        if bytes.len() - first >= minimum {
            runs.push(String::from_utf8_lossy(&bytes[first..]).into_owned());
        }
    }
    runs
}

pub struct Hit<'a> {
    pub pc: u32,
    /// r0..r12, sp, lr, pc
    pub regs: [u32; 16],
    pub ms: u128,
    pub read: &'a mut dyn FnMut(u32, usize) -> Option<Vec<u8>>,
}

impl Hit<'_> {
    fn word(&mut self, addr: u32) -> Option<u32> {
        let bytes = (self.read)(addr, 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn words(&mut self, addr: u32, count: usize) -> Option<Vec<u32>> {
        let bytes = (self.read)(addr, count * 4)?;
        let words = bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        Some(words)
    }

    fn cstring(&mut self, addr: u32, max: usize) -> Option<String> {
        let bytes = (self.read)(addr, max)?;
        let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(max);
        Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
    }

    /// A guest CFString is `{isa, flags, ptr, length}`. Bit 0x10 of the flags
    /// selects UTF-16 text, everything else is read as bytes.
    fn cfstring(&mut self, addr: u32) -> Option<String> {
        let header = self.words(addr, 4)?;
        let length = header[3] as usize;
        if length > 4096 {
            return None;
        }
        let unicode = header[1] & 0x10 != 0;
        let bytes = (self.read)(header[2], if unicode { length * 2 } else { length })?;
        let text = if unicode {
            String::from_utf16_lossy(
                &bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect::<Vec<u16>>(),
            )
        } else {
            bytes.iter().map(|&byte| byte as char).collect::<String>()
        };
        Some(text)
    }

    fn cfstring_field(&mut self, addr: u32) -> String {
        self.cfstring(addr).unwrap_or_else(|| "<non-CFString>".to_owned())
    }
}

fn hex(words: &[u32]) -> String {
    words
        .iter()
        .map(|word| format!("{word:08x}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Formats the varargs of a `SCLoggerLog` call the way the guest would.
/// Varargs start in r3 and continue at the stack pointer.
fn log_arguments(hit: &mut Hit<'_>, format: &str, arguments: &[u32]) -> String {
    let mut chars = format.chars().peekable();
    let mut next = 0usize;
    let mut values = Vec::new();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            continue;
        }
        while matches!(chars.peek(), Some('-' | '+' | ' ' | '#' | '.' | '*' | '0'..='9')) {
            chars.next();
        }
        let mut longs = 0usize;
        while matches!(chars.peek(), Some('l' | 'h' | 'z' | 'j' | 't')) {
            longs += usize::from(chars.peek() == Some(&'l'));
            chars.next();
        }
        let Some(conversion) = chars.next() else {
            break;
        };
        let wide = matches!(conversion, 'f' | 'e' | 'g') || longs >= 2;
        // A double or long long vararg starts on an even word.
        if wide {
            next += next & 1;
        }
        let Some(&value) = arguments.get(next) else {
            break;
        };
        next += if wide { 2 } else { 1 };
        values.push(match conversion {
            '@' => hit.cfstring(value).unwrap_or_else(|| format!("{value:#x}")),
            's' => hit.cstring(value, 256).unwrap_or_else(|| format!("{value:#x}")),
            _ => format!("{value:#x}"),
        });
    }
    format!("{values:?}")
}

/// Prints one line per breakpoint hit. The register meanings were read from
/// the retail disassembly of configd-10B329.
pub fn hit(hit: &mut Hit<'_>) {
    let [r0, r1, r2, r3, r4, r5, r6, _r7, r8, _r9, r10, r11, _r12, sp, lr, ..] = hit.regs;
    let name = table()
        .iter()
        .find(|(addr, _)| *addr == hit.pc)
        .map(|(_, name)| *name)
        .or_else(|| {
            let base = CNS_BASE.get().1;
            cns_table()
                .iter()
                .find(|(addr, _)| base.wrapping_add(*addr) == hit.pc)
                .map(|(_, name)| *name)
        })
        .unwrap_or("?");
    let mut line = format!(
        "netd-trace ms={} {name} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x}",
        hit.ms
    );
    if name.starts_with("cns_") && !matches!(name, "cns_log" | "cns_set_rank" | "cns_detect" | "cns_http_done") {
        line.push_str(&format!(
            " r4={r4:#x} r6={r6:#x} r8={r8:#x} r10={r10:#x} r11={r11:#x} lr={lr:#x} stack={}",
            hit.words(sp, 5).as_deref().map(hex).unwrap_or_default()
        ));
    }
    match name {
        "route_write_ret" => {
            line.push_str(&format!(
                " bytes={} hdr={:?}",
                r0 as i32,
                hit.words(sp.wrapping_add(0x20), 8).as_deref().map(hex)
            ));
        }
        "reach_get_flags" => {
            line.push_str(&format!(
                " target_isa={:#x} fields={} ipv6={:#x} target_text={:?}",
                hit.word(r0).unwrap_or(0),
                hit.words(r10.wrapping_add(0x128), 7)
                    .as_deref()
                    .map(hex)
                    .unwrap_or_default(),
                hit.word(r10.wrapping_add(0x15c)).unwrap_or(0),
                hit.cfstring(r0)
            ));
        }
        "reach_got_flags" => {
            line.push_str(&format!(
                " status={} flags={:#x}",
                r0 as i32,
                hit.word(sp.wrapping_add(0x190)).unwrap_or(0)
            ));
        }
        "elect_ipv4" | "elect_ipv6" => {
            line.push_str(&format!(" service={:?}", hit.cfstring(r0)));
        }
        "ipmon_service" => {
            let entry = hit.words(r5, 8).unwrap_or_default();
            line.push_str(&format!(
                " entry={} ifname={:?}",
                hex(&entry),
                hit.cfstring_field(entry[1])
            ));
        }
        "nwi_add" => {
            line.push_str(&format!(
                " af={} flags={r3:#x} ifname={:?} extra={:?}",
                r2 as i32,
                hit.cstring(r1, 16),
                hit.words(sp, 3).as_deref().map(hex)
            ));
        }
        "nwi_update" => {
            let size = hit.word(r0.wrapping_add(8)).unwrap_or(0) as usize;
            let dump = (hit.read)(r0, size.min(0x200)).unwrap_or_default();
            let text: String = dump
                .chunks(64)
                .map(|entry| {
                    let printable: String = entry
                        .iter()
                        .map(|&byte| if (0x20..0x7f).contains(&byte) { byte as char } else { '.' })
                        .collect();
                    let words: Vec<String> = entry
                        .chunks_exact(4)
                        .map(|chunk| format!("{:08x}", u32::from_le_bytes(chunk.try_into().unwrap())))
                        .collect();
                    format!("[{} | {}]", words.join(","), printable)
                })
                .collect::<Vec<_>>()
                .join("\n    ");
            line.push_str(&format!(
                " size={size} dumped={} header={:?}\n    {text}",
                dump.len(),
                hit.words(r0, 8).as_deref().map(hex)
            ));
        }
        "nwi_copy" => {
            line.push_str(&format!(" request={r5:#x} connection={r11:#x}"));
        }
        "nwi_copy_data" => {
            line.push_str(&format!(
                " data={r6:#x} reply={r10:#x} out={} data_words={}",
                hit.words(sp.wrapping_add(0x18), 2).as_deref().map(hex).unwrap_or_default(),
                if r6 == 0 {
                    "-".to_owned()
                } else {
                    hit.words(r6, 4).as_deref().map(hex).unwrap_or_default()
                }
            ));
        }
        "cns_log" => {
            let format = hit.cfstring(r2).unwrap_or_default();
            let mut arguments = vec![r3];
            arguments.extend(hit.words(sp, 8).unwrap_or_default());
            line.push_str(&format!(
                " level={r1:#x} format={format:?} args={}",
                log_arguments(hit, &format, &arguments)
            ));
        }
        "cns_set_rank" => {
            line.push_str(&format!(" rank={r1:#x} interface={r0:#x}"));
        }
        "cns_sig_entry" | "cns_sig_key" | "cns_sig_ifname" => {
            line.push_str(&format!(" text={:?}", hit.cfstring(if name == "cns_sig_entry" { r1 } else { r0 })));
        }
        "cns_detect" => {
            line.push_str(&format!(
                " url={:?} interface={:?} agent={:?} timeout={r3:#x}",
                hit.cfstring(r0),
                hit.cfstring(r1),
                hit.cfstring(r2)
            ));
        }
        "cns_http_done" => {
            line.push_str(&format!(" status={r1:#x} r2={r2:#x} r3={r3:#x} stack={}",
                hit.words(sp, 4).as_deref().map(hex).unwrap_or_default()));
        }
        _ => {}
    }
    eprintln!("{line}");
}
