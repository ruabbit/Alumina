//! Built-in GDB / LLDB Remote Serial Protocol (RSP) debugging stub (`--gdb [HOST:]PORT`).
//!
//! Exposes the guest ARMv7 `icicle-vm` CPU and memory directly to native macOS
//! `lldb` (`gdb-remote 127.0.0.1:<port>`) or `gdb-multiarch` with zero overhead
//! when `--gdb` is not enabled.
//!
//! Supports:
//! - `qSupported`, `QStartNoAckMode`, `qHostInfo`, `qProcessInfo`,
//!   `qRegisterInfo0..16`, `qXfer:features:read:target.xml`
//! - `qfThreadInfo` / `qsThreadInfo` / `qC` / `Hg` / `Hc` / `qThreadStopInfo`
//! - `?` stop reply (`T05` / `T02` / `T0b`), `g` / `G` / `p` / `P` ARMv7 registers (r0..r15 + cpsr)
//! - `m` / `M` / `X` guest memory read/write (safe unmapped handling returning `E14`)
//! - `Z0` / `z0` software breakpoints via `icicle_vm::Vm::add_breakpoint` / `remove_breakpoint`
//! - `s` / `c` / `vCont?` / `vCont;c` / `vCont;s` single-step and continue (including stepping off breakpoints)
//! - `0x03` async Ctrl-C interrupt, `D` detach, `k` kill.
use crate::machine::{reg, set};
use anyhow::{Context, Result, ensure};
use icicle_vm::{
    Vm,
    cpu::{ValueSource, mem::perm},
};
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const TARGET_XML: &str = r#"<?xml version="1.0"?>
<!DOCTYPE target SYSTEM "gdb-target.dtd">
<target version="1.0">
  <architecture>arm</architecture>
  <feature name="org.gnu.gdb.arm.core">
    <reg name="r0" bitsize="32" regnum="0" type="uint32"/>
    <reg name="r1" bitsize="32" regnum="1" type="uint32"/>
    <reg name="r2" bitsize="32" regnum="2" type="uint32"/>
    <reg name="r3" bitsize="32" regnum="3" type="uint32"/>
    <reg name="r4" bitsize="32" regnum="4" type="uint32"/>
    <reg name="r5" bitsize="32" regnum="5" type="uint32"/>
    <reg name="r6" bitsize="32" regnum="6" type="uint32"/>
    <reg name="r7" bitsize="32" regnum="7" type="uint32"/>
    <reg name="r8" bitsize="32" regnum="8" type="uint32"/>
    <reg name="r9" bitsize="32" regnum="9" type="uint32"/>
    <reg name="r10" bitsize="32" regnum="10" type="uint32"/>
    <reg name="r11" bitsize="32" regnum="11" type="uint32"/>
    <reg name="r12" bitsize="32" regnum="12" type="uint32"/>
    <reg name="sp" bitsize="32" regnum="13" type="data_ptr"/>
    <reg name="lr" bitsize="32" regnum="14" type="code_ptr"/>
    <reg name="pc" bitsize="32" regnum="15" type="code_ptr"/>
    <reg name="cpsr" bitsize="32" regnum="16" type="uint32"/>
  </feature>
</target>
"#;

const CPSR_BITS: [(&str, u32); 10] = [
    ("NG", 31),
    ("ZR", 30),
    ("CY", 29),
    ("OV", 28),
    ("Q", 27),
    ("GE1", 16),
    ("GE2", 17),
    ("GE3", 18),
    ("GE4", 19),
    ("TB", 5),
];

#[derive(Clone, Debug)]
pub struct GdbConfig {
    pub listen_addr: SocketAddr,
    /// Optional substring matched against `machine.program` (e.g. `AluminaHello`).
    /// When `None`, attaches immediately to the initial `--run` process.
    pub target_filter: Option<String>,
}

impl GdbConfig {
    pub fn parse_addr(spec: &str) -> Result<SocketAddr> {
        let addr: SocketAddr = if spec.contains(':') {
            spec.parse()
                .with_context(|| format!("invalid --gdb address {spec:?} (expected [HOST:]PORT)"))?
        } else {
            let port: u16 = spec
                .parse()
                .with_context(|| format!("invalid --gdb port {spec:?}"))?;
            SocketAddr::from(([127, 0, 0, 1], port))
        };
        ensure!(addr.port() != 0, "--gdb port must be non-zero");
        Ok(addr)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    Continue,
    SingleStep,
    Detach,
    Kill,
}

pub struct GdbStub {
    listener: TcpListener,
    pub listen_addr: SocketAddr,
    target_filter: Option<String>,
    attached_pid: Option<u32>,
    client: Option<TcpStream>,
    no_ack: bool,
    detached: bool,
    breakpoints: BTreeSet<u64>,
    pub single_step_pending: bool,
    read_buf: Vec<u8>,
}

impl GdbStub {
    pub fn listen(config: &GdbConfig) -> Result<Self> {
        let listener = TcpListener::bind(config.listen_addr).map_err(|e| {
            if e.kind() == io::ErrorKind::AddrInUse {
                anyhow::anyhow!(
                    "GDB port conflict: {} is already in use by another instance or process (pass --gdb <HOST:PORT> with a distinct port)",
                    config.listen_addr
                )
            } else {
                anyhow::Error::new(e)
                    .context(format!("bind GDB RSP listener on {}", config.listen_addr))
            }
        })?;
        let listen_addr = listener.local_addr()?;
        listener
            .set_nonblocking(true)
            .context("set GDB RSP listener nonblocking")?;
        Ok(Self {
            listener,
            listen_addr,
            target_filter: config.target_filter.clone(),
            attached_pid: None,
            client: None,
            no_ack: false,
            detached: false,
            breakpoints: BTreeSet::new(),
            single_step_pending: false,
            read_buf: Vec::with_capacity(4096),
        })
    }

    /// True if this process should be attached by the GDB stub.
    pub fn matches_target(&self, pid: u32, root_pid: u32, program: &str) -> bool {
        if self.detached {
            return false;
        }
        if let Some(attached) = self.attached_pid {
            return attached == pid;
        }
        match &self.target_filter {
            Some(substr) => program.contains(substr.as_str()),
            None => pid == root_pid,
        }
    }

    pub fn is_attached_pid(&self, pid: u32) -> bool {
        !self.detached && self.attached_pid == Some(pid)
    }

    pub fn has_breakpoint(&self, pc: u64) -> bool {
        self.breakpoints.contains(&(pc & !1))
    }

    /// Block waiting for a GDB/LLDB client to connect to the target process at initial entry.
    pub fn wait_for_client(
        &mut self,
        pid: u32,
        tid: u32,
        program: &str,
        vm: &mut Vm,
        cancel: &Arc<AtomicBool>,
        report: &mut impl FnMut(String),
    ) -> Result<ResumeAction> {
        if self.detached {
            return Ok(ResumeAction::Detach);
        }
        self.attached_pid = Some(pid);
        if self.client.is_none() {
            report(format!(
                "GDB RSP waiting for debugger on {} (pid={pid} {program} pc={:#010x})",
                self.listen_addr,
                vm.cpu.read_pc()
            ));
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ResumeAction::Kill);
                }
                match self.listener.accept() {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                        report(format!(
                            "GDB RSP client connected from {peer} (pid={pid} {program})"
                        ));
                        self.client = Some(stream);
                        self.no_ack = false;
                        self.read_buf.clear();
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => return Err(e).context("accept GDB RSP client"),
                }
            }
        }
        self.serve_stop(pid, tid, 5, false, vm, cancel)
    }

    /// Non-blocking poll for async Ctrl-C (`0x03`) interrupt while target is running.
    pub fn poll_interrupt(&mut self) -> bool {
        let mut interrupted = false;
        let mut disconnected = false;
        if let Some(stream) = self.client.as_mut() {
            let _ = stream.set_nonblocking(true);
            let mut tmp = [0u8; 64];
            match stream.read(&mut tmp) {
                Ok(0) => {
                    disconnected = true;
                }
                Ok(n) => {
                    for &b in &tmp[..n] {
                        if b == 0x03 {
                            interrupted = true;
                        } else {
                            self.read_buf.push(b);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        }
        if disconnected {
            self.detached = true;
            self.client = None;
        }
        interrupted
    }

    /// Notify debugger that the target exited normally with `exit_code`.
    pub fn notify_exit(&mut self, exit_code: u32) {
        if self.client.is_some() && !self.detached {
            let pkt = format!("W{:02x}", exit_code & 0xff);
            let _ = self.send_packet(&pkt);
        }
        self.detached = true;
        self.client = None;
    }

    /// Enter the synchronous RSP command loop while the target is halted.
    pub fn serve_stop(
        &mut self,
        pid: u32,
        tid: u32,
        signal: u8,
        send_stop_reply: bool,
        vm: &mut Vm,
        cancel: &Arc<AtomicBool>,
    ) -> Result<ResumeAction> {
        self.single_step_pending = false;
        if send_stop_reply {
            let reply = format_stop_reply(signal, tid, vm);
            if self.send_packet(&reply).is_err() {
                self.clear_all_breakpoints(vm);
                self.detached = true;
                self.client = None;
                return Ok(ResumeAction::Detach);
            }
        }
        loop {
            if cancel.load(Ordering::Relaxed) {
                self.clear_all_breakpoints(vm);
                return Ok(ResumeAction::Kill);
            }
            let packet = match self.recv_packet()? {
                Some(p) => p,
                None => {
                    self.clear_all_breakpoints(vm);
                    self.detached = true;
                    self.client = None;
                    return Ok(ResumeAction::Detach);
                }
            };
            if let Some(action) = self.handle_packet(&packet, pid, tid, signal, vm)? {
                match action {
                    ResumeAction::SingleStep => {
                        self.single_step_pending = true;
                        return Ok(ResumeAction::SingleStep);
                    }
                    ResumeAction::Continue => {
                        self.single_step_pending = false;
                        return Ok(ResumeAction::Continue);
                    }
                    ResumeAction::Detach => {
                        self.clear_all_breakpoints(vm);
                        self.detached = true;
                        self.client = None;
                        return Ok(ResumeAction::Detach);
                    }
                    ResumeAction::Kill => {
                        self.clear_all_breakpoints(vm);
                        self.detached = true;
                        self.client = None;
                        return Ok(ResumeAction::Kill);
                    }
                }
            }
        }
    }

    fn clear_all_breakpoints(&mut self, vm: &mut Vm) {
        for bp in std::mem::take(&mut self.breakpoints) {
            let _ = vm.remove_breakpoint(bp);
        }
    }

    fn handle_packet(
        &mut self,
        pkt: &[u8],
        pid: u32,
        tid: u32,
        signal: u8,
        vm: &mut Vm,
    ) -> Result<Option<ResumeAction>> {
        if pkt.is_empty() {
            self.send_packet("")?;
            return Ok(None);
        }
        // Binary write packet `Xaddr,len:data` may contain non-UTF-8 bytes.
        if pkt[0] == b'X' {
            let reply = handle_binary_write(&pkt[1..], vm);
            self.send_packet(&reply)?;
            return Ok(None);
        }
        let s = String::from_utf8_lossy(pkt);
        let s = s.as_ref();

        if s == "?" {
            self.send_packet(&format_stop_reply(signal, tid, vm))?;
            return Ok(None);
        }
        if s == "QStartNoAckMode" {
            self.send_packet("OK")?;
            self.no_ack = true;
            return Ok(None);
        }
        if s.starts_with("qSupported") {
            self.send_packet(
                "PacketSize=4000;QStartNoAckMode+;qXfer:features:read+;vContSupported+;swbreak+",
            )?;
            return Ok(None);
        }
        if s == "qHostInfo" {
            self.send_packet(
                "cputype:12;cpusubtype:9;ostype:ios;vendor:apple;endian:little;ptrsize:4;hostname:616c756d696e61;",
            )?;
            return Ok(None);
        }
        if s == "qProcessInfo" {
            self.send_packet(&format!(
                "pid:{pid:x};parent-pid:1;real-uid:0;real-gid:0;effective-uid:0;effective-gid:0;cputype:c;cpusubtype:9;ostype:ios;vendor:apple;endian:little;ptrsize:4;"
            ))?;
            return Ok(None);
        }
        if s == "qVAttachOrWaitSupported" {
            self.send_packet("OK")?;
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix("qRegisterInfo") {
            if let Ok(idx) = u32::from_str_radix(rest, 16) {
                self.send_packet(&register_info(idx))?;
            } else {
                self.send_packet("E45")?;
            }
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix("qXfer:features:read:target.xml:") {
            let reply = xfer_slice(TARGET_XML.as_bytes(), rest);
            self.send_packet(&reply)?;
            return Ok(None);
        }
        if s == "qfThreadInfo" {
            self.send_packet(&format!("m{tid:x}"))?;
            return Ok(None);
        }
        if s == "qsThreadInfo" {
            self.send_packet("l")?;
            return Ok(None);
        }
        if s == "qC" {
            self.send_packet(&format!("QC{tid:x}"))?;
            return Ok(None);
        }
        if s.starts_with("qThreadStopInfo") {
            self.send_packet(&format_stop_reply(signal, tid, vm))?;
            return Ok(None);
        }
        if s.starts_with("Hg") || s.starts_with("Hc") || s.starts_with('T') {
            self.send_packet("OK")?;
            return Ok(None);
        }
        if s == "g" {
            let mut out = String::with_capacity(17 * 8);
            for i in 0..17 {
                let val = read_arm_reg(vm, i);
                for b in val.to_le_bytes() {
                    out.push_str(&format!("{b:02x}"));
                }
            }
            self.send_packet(&out)?;
            return Ok(None);
        }
        if let Some(hex) = s.strip_prefix('G') {
            if let Some(bytes) = decode_hex(hex) {
                for (i, chunk) in bytes.chunks_exact(4).take(17).enumerate() {
                    let val = u32::from_le_bytes(chunk.try_into().unwrap());
                    write_arm_reg(vm, i, val);
                }
                self.send_packet("OK")?;
            } else {
                self.send_packet("E22")?;
            }
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix('p') {
            if let Ok(idx) = usize::from_str_radix(rest, 16)
                && idx < 17
            {
                let val = read_arm_reg(vm, idx);
                self.send_packet(&hex_le32(val))?;
            } else {
                self.send_packet("E45")?;
            }
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix('P') {
            if let Some((reg_s, val_s)) = rest.split_once('=')
                && let Ok(idx) = usize::from_str_radix(reg_s, 16)
                && idx < 17
                && let Some(bytes) = decode_hex(val_s)
                && bytes.len() == 4
            {
                let val = u32::from_le_bytes(bytes.try_into().unwrap());
                write_arm_reg(vm, idx, val);
                self.send_packet("OK")?;
            } else {
                self.send_packet("E22")?;
            }
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix('m') {
            let reply = handle_mem_read(rest, vm);
            self.send_packet(&reply)?;
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix('M') {
            let reply = handle_mem_write(rest, vm);
            self.send_packet(&reply)?;
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix("Z0,") {
            let addr_str = rest.split(',').next().unwrap_or("");
            if let Ok(raw) = u64::from_str_radix(addr_str, 16) {
                let addr = raw & !1;
                vm.add_breakpoint(addr);
                self.breakpoints.insert(addr);
                self.send_packet("OK")?;
            } else {
                self.send_packet("E22")?;
            }
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix("z0,") {
            let addr_str = rest.split(',').next().unwrap_or("");
            if let Ok(raw) = u64::from_str_radix(addr_str, 16) {
                let addr = raw & !1;
                let _ = vm.remove_breakpoint(addr);
                self.breakpoints.remove(&addr);
                self.send_packet("OK")?;
            } else {
                self.send_packet("E22")?;
            }
            return Ok(None);
        }
        if s == "vCont?" {
            self.send_packet("vCont;c;C;s;S")?;
            return Ok(None);
        }
        if let Some(rest) = s.strip_prefix("vCont;") {
            let first = rest.split(';').next().unwrap_or("");
            if first.starts_with('s') || first.starts_with('S') {
                return Ok(Some(ResumeAction::SingleStep));
            }
            if first.starts_with('c') || first.starts_with('C') {
                return Ok(Some(ResumeAction::Continue));
            }
            self.send_packet("")?;
            return Ok(None);
        }
        if s == "c" || s.starts_with('c') || s.starts_with('C') {
            return Ok(Some(ResumeAction::Continue));
        }
        if s == "s" || s.starts_with('s') || s.starts_with('S') {
            return Ok(Some(ResumeAction::SingleStep));
        }
        if s == "D" || s.starts_with("D;") {
            self.send_packet("OK")?;
            return Ok(Some(ResumeAction::Detach));
        }
        if s == "k" || s.starts_with("vKill") {
            let _ = self.send_packet("OK");
            return Ok(Some(ResumeAction::Kill));
        }
        // Unsupported optional query (e.g. jThreadsInfo, qMemoryRegionInfo, qOffsets, etc.):
        // RSP standard requires returning an empty packet `$#00`.
        self.send_packet("")?;
        Ok(None)
    }

    fn send_packet(&mut self, payload: &str) -> Result<()> {
        let Some(stream) = self.client.as_mut() else {
            return Ok(());
        };
        let frame = encode_rsp_packet(payload.as_bytes());
        stream.write_all(&frame)?;
        stream.flush()?;
        Ok(())
    }

    fn recv_packet(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(pkt) = extract_packet(&mut self.read_buf) {
                if !self.no_ack
                    && let Some(stream) = self.client.as_mut()
                {
                    let _ = stream.write_all(b"+");
                    let _ = stream.flush();
                }
                return Ok(Some(pkt));
            }
            let Some(stream) = self.client.as_mut() else {
                return Ok(None);
            };
            let mut tmp = [0u8; 4096];
            match stream.read(&mut tmp) {
                Ok(0) => return Ok(None),
                Ok(n) => self.read_buf.extend_from_slice(&tmp[..n]),
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => return Err(e).context("read GDB RSP packet"),
            }
        }
    }
}

pub fn read_arm_reg(vm: &Vm, idx: usize) -> u32 {
    match idx {
        0..=14 => reg(&vm.cpu, idx),
        15 => vm.cpu.read_pc() as u32,
        16 => read_cpsr(vm),
        _ => 0,
    }
}

pub fn write_arm_reg(vm: &mut Vm, idx: usize, val: u32) {
    match idx {
        0..=14 => set(&mut vm.cpu, idx, val),
        15 => vm.cpu.write_pc(u64::from(val & !1)),
        16 => write_cpsr(vm, val),
        _ => {}
    }
}

fn read_cpsr(vm: &Vm) -> u32 {
    let mut cpsr = 0x10u32;
    for (name, bit) in CPSR_BITS {
        if let Some(vn) = vm.cpu.arch.sleigh.get_varnode(name)
            && vm.cpu.read_var::<u8>(vn) != 0
        {
            cpsr |= 1u32 << bit;
        }
    }
    if vm.cpu.isa_mode() != 0 {
        cpsr |= 1u32 << 5;
    } else {
        cpsr &= !(1u32 << 5);
    }
    cpsr
}

fn write_cpsr(vm: &mut Vm, cpsr: u32) {
    for (name, bit) in CPSR_BITS {
        if let Some(vn) = vm.cpu.arch.sleigh.get_varnode(name) {
            let v: u8 = u8::from((cpsr >> bit) & 1 != 0);
            vm.cpu.write_var(vn, v);
        }
    }
    vm.cpu.set_isa_mode(u8::from((cpsr >> 5) & 1 != 0));
}

fn format_stop_reply(signal: u8, tid: u32, vm: &Vm) -> String {
    let sp = hex_le32(read_arm_reg(vm, 13));
    let lr = hex_le32(read_arm_reg(vm, 14));
    let pc = hex_le32(read_arm_reg(vm, 15));
    let cpsr = hex_le32(read_arm_reg(vm, 16));
    format!("T{signal:02x}thread:{tid:x};0d:{sp};0e:{lr};0f:{pc};10:{cpsr};")
}

fn register_info(idx: u32) -> String {
    match idx {
        0..=12 => {
            let extra = match idx {
                7 => "generic:fp;",
                12 => "alt-name:ip;",
                _ => "",
            };
            format!(
                "name:r{idx};bitsize:32;offset:{};encoding:uint;format:hex;set:General Purpose Registers;gcc:{idx};dwarf:{idx};{extra}",
                idx * 4
            )
        }
        13 => "name:sp;alt-name:r13;bitsize:32;offset:52;encoding:uint;format:hex;set:General Purpose Registers;gcc:13;dwarf:13;generic:sp;".into(),
        14 => "name:lr;alt-name:r14;bitsize:32;offset:56;encoding:uint;format:hex;set:General Purpose Registers;gcc:14;dwarf:14;generic:lr;".into(),
        15 => "name:pc;alt-name:r15;bitsize:32;offset:60;encoding:uint;format:hex;set:General Purpose Registers;gcc:15;dwarf:15;generic:pc;".into(),
        16 => "name:cpsr;alt-name:flags;bitsize:32;offset:64;encoding:uint;format:hex;set:General Purpose Registers;gcc:16;dwarf:16;generic:flags;".into(),
        _ => "E45".into(),
    }
}

fn handle_mem_read(rest: &str, vm: &mut Vm) -> String {
    let Some((addr_s, len_s)) = rest.split_once(',') else {
        return "E22".into();
    };
    let (Ok(addr), Ok(len)) = (
        u64::from_str_radix(addr_s, 16),
        usize::from_str_radix(len_s, 16),
    ) else {
        return "E22".into();
    };
    if len == 0 {
        return String::new();
    }
    let len = len.min(0x4000);
    let mut buf = vec![0u8; len];
    if vm.cpu.mem.read_bytes(addr, &mut buf, perm::NONE).is_err() {
        return "E14".into();
    }
    let mut out = String::with_capacity(len * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn handle_mem_write(rest: &str, vm: &mut Vm) -> String {
    let Some((hdr, hex)) = rest.split_once(':') else {
        return "E22".into();
    };
    let Some((addr_s, len_s)) = hdr.split_once(',') else {
        return "E22".into();
    };
    let (Ok(addr), Ok(len)) = (
        u64::from_str_radix(addr_s, 16),
        usize::from_str_radix(len_s, 16),
    ) else {
        return "E22".into();
    };
    let Some(bytes) = decode_hex(hex) else {
        return "E22".into();
    };
    if bytes.len() != len {
        return "E22".into();
    }
    if bytes.is_empty() {
        return "OK".into();
    }
    if vm.cpu.mem.write_bytes(addr, &bytes, perm::NONE).is_err() {
        return "E14".into();
    }
    "OK".into()
}

fn handle_binary_write(rest: &[u8], vm: &mut Vm) -> String {
    let Some(colon) = rest.iter().position(|&b| b == b':') else {
        return "E22".into();
    };
    let hdr = std::str::from_utf8(&rest[..colon]).unwrap_or("");
    let Some((addr_s, len_s)) = hdr.split_once(',') else {
        return "E22".into();
    };
    let (Ok(addr), Ok(len)) = (
        u64::from_str_radix(addr_s, 16),
        usize::from_str_radix(len_s, 16),
    ) else {
        return "E22".into();
    };
    let unescaped = unescape_rsp_binary(&rest[colon + 1..]);
    if unescaped.len() != len {
        return "E22".into();
    }
    if unescaped.is_empty() {
        return "OK".into();
    }
    if vm.cpu.mem.write_bytes(addr, &unescaped, perm::NONE).is_err() {
        return "E14".into();
    }
    "OK".into()
}

fn unescape_rsp_binary(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'}' && i + 1 < data.len() {
            out.push(data[i + 1] ^ 0x20);
            i += 2;
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

fn xfer_slice(data: &[u8], range: &str) -> String {
    let Some((off_s, len_s)) = range.split_once(',') else {
        return "E22".into();
    };
    let (Ok(off), Ok(len)) = (
        usize::from_str_radix(off_s, 16),
        usize::from_str_radix(len_s, 16),
    ) else {
        return "E22".into();
    };
    if off >= data.len() {
        return "l".into();
    }
    let end = (off + len).min(data.len());
    let prefix = if end >= data.len() { 'l' } else { 'm' };
    let mut out = String::with_capacity(1 + (end - off));
    out.push(prefix);
    out.push_str(&String::from_utf8_lossy(&data[off..end]));
    out
}

fn hex_le32(val: u32) -> String {
    let b = val.to_le_bytes();
    format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3])
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn encode_rsp_packet(payload: &[u8]) -> Vec<u8> {
    let cksum: u8 = payload.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(b'$');
    out.extend_from_slice(payload);
    out.push(b'#');
    out.extend_from_slice(format!("{cksum:02x}").as_bytes());
    out
}

fn extract_packet(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    // Discard leading ACK/NACK/interrupt noise before '$'.
    while let Some(&first) = buf.first() {
        if first == b'$' {
            break;
        }
        buf.remove(0);
    }
    let hash_pos = buf.iter().position(|&b| b == b'#')?;
    if buf.len() < hash_pos + 3 {
        return None;
    }
    let payload = buf[1..hash_pos].to_vec();
    buf.drain(..hash_pos + 3);
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsp_packet_encode_and_extract_roundtrip() {
        let mut buf = b"+".to_vec();
        buf.extend_from_slice(&encode_rsp_packet(b"qHostInfo"));
        buf.extend_from_slice(&encode_rsp_packet(b"g"));
        assert_eq!(extract_packet(&mut buf).as_deref(), Some(&b"qHostInfo"[..]));
        assert_eq!(extract_packet(&mut buf).as_deref(), Some(&b"g"[..]));
        assert!(extract_packet(&mut buf).is_none());
    }

    #[test]
    fn parse_gdb_addr_supports_port_only_and_host_port() -> Result<()> {
        assert_eq!(
            GdbConfig::parse_addr("1234")?,
            SocketAddr::from(([127, 0, 0, 1], 1234))
        );
        assert_eq!(
            GdbConfig::parse_addr("127.0.0.1:2345")?,
            SocketAddr::from(([127, 0, 0, 1], 2345))
        );
        assert!(GdbConfig::parse_addr("0").is_err());
        Ok(())
    }

    #[test]
    fn register_info_and_binary_unescape_work() {
        assert!(register_info(0).starts_with("name:r0;"));
        assert!(register_info(15).contains("generic:pc;"));
        assert!(register_info(16).starts_with("name:cpsr;"));
        assert_eq!(register_info(17), "E45");
        assert_eq!(
            unescape_rsp_binary(&[0x41, b'}', b'$' ^ 0x20, b'}', b'#' ^ 0x20, 0x42]),
            vec![0x41, b'$', b'#', 0x42]
        );
    }

    #[test]
    fn xfer_target_xml_pages_cleanly() {
        let first = xfer_slice(TARGET_XML.as_bytes(), "0,20");
        assert!(first.starts_with('m'));
        assert_eq!(first.len(), 1 + 0x20);
        let rest = xfer_slice(TARGET_XML.as_bytes(), "20,4000");
        assert!(rest.starts_with('l'));
        let full = format!("{}{}", &first[1..], &rest[1..]);
        assert_eq!(full, TARGET_XML);
    }
}
