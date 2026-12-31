//! Structured per-frame micro-stutter & input latency profiler (NDJSON / `.jsonl`).
//!
//! Zero-overhead when inactive (a single relaxed atomic load). Can be enabled
//! either via `ALUMINA_PERF_TRACE=/path/to/trace.jsonl` (or `ALUMINA_PERF_TRACE=auto`)
//! or toggled dynamically at runtime from the UI status bar.

use crate::display::ScreenSize;
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SWAP_NS: AtomicU64 = AtomicU64::new(0);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

struct Session {
    path: PathBuf,
    started: Instant,
    writer: BufWriter<File>,
    events: u64,
    frames: u64,
    hitches_50ms: u64,
    stalls: u64,
    last_flush: Instant,
}

#[derive(Clone, Debug)]
pub struct StopSummary {
    pub path: PathBuf,
    pub frames: u64,
    pub hitches_50ms: u64,
    pub stalls: u64,
    pub elapsed_secs: f32,
}

#[inline]
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[inline]
pub fn record_swap_ns(ns: u64) {
    if active() {
        SWAP_NS.fetch_add(ns, Ordering::Relaxed);
    }
}

pub fn swap_ns() -> u64 {
    SWAP_NS.load(Ordering::Relaxed)
}

pub fn default_profile_path(base_dir: Option<&Path>, device: &str, build: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let safe_device: String = device
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, ',' | '-' | '_' | '.') { c } else { '_' })
        .collect();
    let safe_build: String = build
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let dir = base_dir
        .map(|d| d.join("profiles"))
        .unwrap_or_else(|| std::env::temp_dir().join("alumina-profiles"));
    dir.join(format!("perf-{safe_device}-{safe_build}-{ts}.jsonl"))
}

pub fn init_from_env(base_dir: Option<&Path>, device: &str, build: &str, screen: ScreenSize) {
    let Ok(raw) = std::env::var("ALUMINA_PERF_TRACE") else {
        return;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return;
    }
    if active() {
        return;
    }
    let path = if trimmed == "1" || trimmed.eq_ignore_ascii_case("auto") {
        default_profile_path(base_dir, device, build)
    } else {
        PathBuf::from(trimmed)
    };
    match start(path, device, build, screen) {
        Ok(p) => eprintln!("perf-trace recording to {}", p.display()),
        Err(e) => eprintln!("perf-trace failed to start: {e:#}"),
    }
}

pub fn start(path: PathBuf, device: &str, build: &str, screen: ScreenSize) -> Result<PathBuf> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(&path)?;
    let now = Instant::now();
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut session = Session {
        path: path.clone(),
        started: now,
        writer: BufWriter::with_capacity(64 * 1024, file),
        events: 0,
        frames: 0,
        hitches_50ms: 0,
        stalls: 0,
        last_flush: now,
    };
    let meta = json!({
        "type": "meta",
        "version": 1,
        "device": device,
        "build": build,
        "screen_w": screen.width,
        "screen_h": screen.height,
        "points_w": screen.points().0,
        "points_h": screen.points().1,
        "arch": std::env::consts::ARCH,
        "os": std::env::consts::OS,
        "started_unix_ms": unix_ms,
    });
    writeln!(session.writer, "{meta}")?;
    session.writer.flush()?;
    session.events = 1;
    {
        let mut slot = SESSION.lock().unwrap();
        *slot = Some(session);
    }
    ACTIVE.store(true, Ordering::Release);
    icicle_vm::boot_profile::set_runtime_enabled(true);
    Ok(path)
}

pub fn stop() -> Option<StopSummary> {
    ACTIVE.store(false, Ordering::Release);
    icicle_vm::boot_profile::set_runtime_enabled(false);
    let mut slot = SESSION.lock().unwrap();
    let mut session = slot.take()?;
    let _ = session.writer.flush();
    Some(StopSummary {
        path: session.path,
        frames: session.frames,
        hitches_50ms: session.hitches_50ms,
        stalls: session.stalls,
        elapsed_secs: session.started.elapsed().as_secs_f32(),
    })
}

pub fn elapsed_secs() -> Option<f32> {
    if !active() {
        return None;
    }
    let slot = SESSION.lock().unwrap();
    slot.as_ref().map(|s| s.started.elapsed().as_secs_f32())
}

pub fn current_stats() -> Option<(PathBuf, u64, u64, u64, f32)> {
    if !active() {
        return None;
    }
    let slot = SESSION.lock().unwrap();
    slot.as_ref().map(|s| {
        (
            s.path.clone(),
            s.frames,
            s.hitches_50ms,
            s.stalls,
            s.started.elapsed().as_secs_f32(),
        )
    })
}

fn write_record(mut record: Value, is_frame: bool, is_hitch: bool, is_stall: bool, force_flush: bool) {
    if !active() {
        return;
    }
    let mut slot = SESSION.lock().unwrap();
    let Some(session) = slot.as_mut() else {
        return;
    };
    let t_ms = round2(session.started.elapsed().as_secs_f64() * 1000.0);
    if let Some(obj) = record.as_object_mut() {
        obj.entry("t_ms".to_string()).or_insert_with(|| json!(t_ms));
    }
    if writeln!(session.writer, "{record}").is_ok() {
        session.events += 1;
        if is_frame {
            session.frames += 1;
        }
        if is_hitch {
            session.hitches_50ms += 1;
        }
        if is_stall {
            session.stalls += 1;
        }
        if force_flush || session.last_flush.elapsed() >= Duration::from_millis(500) {
            let _ = session.writer.flush();
            session.last_flush = Instant::now();
        }
    }
}

pub fn record_input(phase: &str, source: &str, kind: u32, x: f32, y: f32, qlen: usize) {
    if !active() {
        return;
    }
    write_record(
        json!({
            "type": "input",
            "phase": phase,
            "source": source,
            "kind": kind,
            "x": round1(f64::from(x)),
            "y": round1(f64::from(y)),
            "qlen": qlen,
        }),
        false,
        false,
        false,
        false,
    );
}

pub fn record_display(asleep: bool, guest_ms: f64, pid: u32, program: &str) {
    if !active() {
        return;
    }
    write_record(
        json!({
            "type": "display",
            "asleep": asleep,
            "guest_ms": round2(guest_ms),
            "pid": pid,
            "program": program,
        }),
        false,
        false,
        false,
        true,
    );
}

pub fn record_ui_frame(
    seq: u64,
    present_to_ui_ms: f64,
    diff_ms: f64,
    upload_ms: f64,
    rows: usize,
    total_rows: usize,
    egui_ms: f64,
) {
    if !active() {
        return;
    }
    write_record(
        json!({
            "type": "ui_frame",
            "seq": seq,
            "present_to_ui_ms": round2(present_to_ui_ms),
            "diff_ms": round2(diff_ms),
            "upload_ms": round2(upload_ms),
            "rows": rows,
            "total_rows": total_rows,
            "egui_ms": round2(egui_ms),
        }),
        false,
        false,
        false,
        false,
    );
}

#[inline]
fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn ns_to_ms(ns: u64) -> f64 {
    round2(ns as f64 / 1e6)
}

#[derive(Default)]
struct ProcAcc {
    name: String,
    wall_ns: u64,
    vm_ns: u64,
    sys_ns: u64,
    gl_ns: u64,
    icount: u64,
}

/// Emulation-thread-local per-frame & stall accumulator.
/// Holds zero locks during slices and only emits JSON on frame boundaries or >100 ms active stalls.
pub struct FrameTracker {
    synced: bool,
    window_start: Instant,
    last_seq: u64,
    last_guest: Duration,
    last_total: u64,
    last_calls: u64,
    last_vm: (u64, u64, u64, u64),
    last_pbo_ns: u64,
    last_gl_counts: (u64, u64),
    last_swap_ns: u64,
    last_lifts: (u64, u64, usize, usize, usize),
    // Per-window accumulators
    step_ns: u64,
    mach_ns: u64,
    bsd_ns: u64,
    exec_fork_ns: u64,
    gl_ns: u64,
    idle_ns: u64,
    collect_ns: u64,
    loop_ns: u64,
    assist_ns: u64,
    assist_cnt: u64,
    exclusive_ns: u64,
    exclusive_cnt: u64,
    switch_ns: u64,
    busy_slices_ns: u64,
    procs: HashMap<u32, ProcAcc>,
    gl_slots: HashMap<u32, (u64, u32)>,
    syscalls: HashMap<i32, (u64, u32)>,
    pcs: HashMap<(u32, u32, u32), u32>,
    known_procs: HashMap<u32, String>,
    execs: Vec<(u32, String)>,
}

impl FrameTracker {
    pub fn new() -> Self {
        Self {
            synced: false,
            window_start: Instant::now(),
            last_seq: 0,
            last_guest: Duration::ZERO,
            last_total: 0,
            last_calls: 0,
            last_vm: (0, 0, 0, 0),
            last_pbo_ns: 0,
            last_gl_counts: (0, 0),
            last_swap_ns: 0,
            last_lifts: (0, 0, 0, 0, 0),
            step_ns: 0,
            mach_ns: 0,
            bsd_ns: 0,
            exec_fork_ns: 0,
            gl_ns: 0,
            idle_ns: 0,
            collect_ns: 0,
            loop_ns: 0,
            assist_ns: 0,
            assist_cnt: 0,
            exclusive_ns: 0,
            exclusive_cnt: 0,
            switch_ns: 0,
            busy_slices_ns: 0,
            procs: HashMap::new(),
            gl_slots: HashMap::new(),
            syscalls: HashMap::new(),
            pcs: HashMap::new(),
            known_procs: HashMap::new(),
            execs: Vec::new(),
        }
    }

    pub fn reset_if_inactive(&mut self) {
        if self.synced {
            self.synced = false;
            self.clear_accumulators();
        }
    }

    fn clear_accumulators(&mut self) {
        self.step_ns = 0;
        self.mach_ns = 0;
        self.bsd_ns = 0;
        self.exec_fork_ns = 0;
        self.gl_ns = 0;
        self.idle_ns = 0;
        self.collect_ns = 0;
        self.loop_ns = 0;
        self.assist_ns = 0;
        self.assist_cnt = 0;
        self.exclusive_ns = 0;
        self.exclusive_cnt = 0;
        self.switch_ns = 0;
        self.busy_slices_ns = 0;
        self.procs.clear();
        self.gl_slots.clear();
        self.syscalls.clear();
        self.pcs.clear();
        self.execs.clear();
    }

    fn sync_baselines(
        &mut self,
        seq: u64,
        guest: Duration,
        total: u64,
        calls: u64,
        lifts: &icicle_vm::SharedLifts,
    ) {
        self.synced = true;
        self.window_start = Instant::now();
        self.last_seq = seq;
        self.last_guest = guest;
        self.last_total = total;
        self.last_calls = calls;
        self.last_vm = icicle_vm::boot_profile::snapshot();
        #[cfg(target_os = "macos")]
        {
            self.last_pbo_ns = crate::gli::readback::pbo_copy_ns();
            self.last_gl_counts = crate::gli::readback::counts();
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.last_pbo_ns = 0;
            self.last_gl_counts = (0, 0);
        }
        self.last_swap_ns = swap_ns();
        self.last_lifts = lifts.cache_hit_stats();
        self.clear_accumulators();
    }

    #[inline]
    pub fn record_gl(&mut self, slot: u32, ns: u64) {
        if !self.synced {
            return;
        }
        self.gl_ns += ns;
        let e = self.gl_slots.entry(slot).or_default();
        e.0 += ns;
        e.1 += 1;
    }

    #[inline]
    pub fn record_syscall(&mut self, id: i32, ns: u64) {
        if !self.synced {
            return;
        }
        if id < 0 {
            self.mach_ns += ns;
        } else if matches!(id, 2 | 59 | 244) {
            self.exec_fork_ns += ns;
        } else {
            self.bsd_ns += ns;
        }
        let e = self.syscalls.entry(id).or_default();
        e.0 += ns;
        e.1 += 1;
    }

    #[inline]
    pub fn record_step(&mut self, ns: u64) {
        if self.synced {
            self.step_ns += ns;
        }
    }

    #[inline]
    pub fn record_idle(&mut self, ns: u64) {
        if self.synced {
            self.idle_ns += ns;
        }
    }

    #[inline]
    pub fn record_collect(&mut self, ns: u64) {
        if self.synced {
            self.collect_ns += ns;
        }
    }

    #[inline]
    pub fn record_loop_overhead(&mut self, ns: u64) {
        if self.synced {
            self.loop_ns += ns;
        }
    }

    #[inline]
    pub fn record_assist(&mut self, ns: u64) {
        if self.synced {
            self.assist_ns += ns;
            self.assist_cnt += 1;
        }
    }

    #[inline]
    pub fn record_exclusive(&mut self, ns: u64) {
        if self.synced {
            self.exclusive_ns += ns;
            self.exclusive_cnt += 1;
        }
    }

    #[inline]
    pub fn record_switch(&mut self, ns: u64) {
        if self.synced {
            self.switch_ns += ns;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn after_slice(
        &mut self,
        pid: u32,
        program: &str,
        used: u64,
        slice_wall_ns: u64,
        vm_delta_ns: u64,
        sys_delta_ns: u64,
        gl_delta_ns: u64,
        pc: u32,
        lr: u32,
        seq: u64,
        guest: Duration,
        total: u64,
        calls: u64,
        lifts: &icicle_vm::SharedLifts,
    ) {
        if !active() {
            self.reset_if_inactive();
            return;
        }
        if !self.synced {
            self.sync_baselines(seq, guest, total, calls, lifts);
            return;
        }
        self.busy_slices_ns += slice_wall_ns;
        let short_name = program.rsplit('/').next().unwrap_or(program);
        let changed = self.known_procs.get(&pid).is_none_or(|n| n != short_name);
        if changed {
            self.known_procs.insert(pid, short_name.to_string());
            if self.execs.len() < 16 {
                self.execs.push((pid, short_name.to_string()));
            }
        }
        let proc_acc = self.procs.entry(pid).or_default();
        if proc_acc.name.is_empty() || proc_acc.name != short_name {
            proc_acc.name = short_name.to_string();
        }
        proc_acc.wall_ns += slice_wall_ns;
        proc_acc.vm_ns += vm_delta_ns;
        proc_acc.sys_ns += sys_delta_ns;
        proc_acc.gl_ns += gl_delta_ns;
        proc_acc.icount += used;
        if used > 0 {
            *self.pcs.entry((pid, pc & !0xff, lr & !0xff)).or_default() += 1;
        }

        if seq != self.last_seq {
            self.emit("frame", seq, guest, total, calls, lifts);
        } else if self.window_start.elapsed() >= Duration::from_millis(250)
            && self.busy_slices_ns >= 150_000_000
        {
            // Active stall (>150 ms of busy host work with zero guest frames in 250 ms).
            self.emit("stall", seq, guest, total, calls, lifts);
        } else if self.window_start.elapsed() >= Duration::from_secs(2) && self.busy_slices_ns < 50_000_000 {
            // Long quiet idle period on static screen: roll baseline so the next frame's
            // breakdown isn't inflated by seconds of sleeping idle time.
            self.sync_baselines(seq, guest, total, calls, lifts);
        }
    }

    fn emit(
        &mut self,
        kind: &str,
        seq: u64,
        guest: Duration,
        total: u64,
        calls: u64,
        lifts: &icicle_vm::SharedLifts,
    ) {
        let wall_ns = self.window_start.elapsed().as_nanos() as u64;
        let wall_ms = wall_ns as f64 / 1e6;
        let guest_ms = guest.saturating_sub(self.last_guest).as_secs_f64() * 1e3;
        let d_icount = total.saturating_sub(self.last_total);
        let d_calls = calls.saturating_sub(self.last_calls);

        let vm_now = icicle_vm::boot_profile::snapshot();
        let lift_ns = vm_now.0.saturating_sub(self.last_vm.0);
        let restore_ns = vm_now.1.saturating_sub(self.last_vm.1);
        let jit_compile_ns = vm_now.2.saturating_sub(self.last_vm.2);
        let jit_link_ns = vm_now.3.saturating_sub(self.last_vm.3);
        let translate_ns = lift_ns + restore_ns + jit_compile_ns + jit_link_ns;
        let pure_vm_ns = self.step_ns.saturating_sub(translate_ns);

        #[cfg(target_os = "macos")]
        let (pbo_now, gl_counts_now) = (crate::gli::readback::pbo_copy_ns(), crate::gli::readback::counts());
        #[cfg(not(target_os = "macos"))]
        let (pbo_now, gl_counts_now) = (0u64, (0u64, 0u64));
        let pbo_ns = pbo_now.saturating_sub(self.last_pbo_ns);
        let gl_draws = gl_counts_now.0.saturating_sub(self.last_gl_counts.0);
        let gl_reads = gl_counts_now.1.saturating_sub(self.last_gl_counts.1);

        let swap_now = swap_ns();
        let d_swap_ns = swap_now.saturating_sub(self.last_swap_ns);

        let lifts_now = lifts.cache_hit_stats();
        let d_lift_hits = lifts_now.0.saturating_sub(self.last_lifts.0);
        let d_lift_misses = lifts_now.1.saturating_sub(self.last_lifts.1);
        let d_sync_compiles = lifts_now.4.saturating_sub(self.last_lifts.4);

        let accounted_ns = self.step_ns
            + self.gl_ns
            + self.mach_ns
            + self.bsd_ns
            + self.exec_fork_ns
            + self.assist_ns
            + self.exclusive_ns
            + self.switch_ns
            + self.collect_ns
            + self.loop_ns
            + self.idle_ns;
        let other_ns = wall_ns.saturating_sub(accounted_ns);

        let detailed = kind == "stall" || wall_ms >= 25.0;

        let mut procs: Vec<_> = self.procs.iter().collect();
        procs.sort_by(|a, b| b.1.wall_ns.cmp(&a.1.wall_ns));
        let procs_json: Vec<Value> = procs
            .into_iter()
            .take(if detailed { 6 } else { 3 })
            .map(|(&pid, p)| {
                json!({
                    "pid": pid,
                    "name": p.name,
                    "ms": ns_to_ms(p.wall_ns),
                    "vm_ms": ns_to_ms(p.vm_ns),
                    "sys_ms": ns_to_ms(p.sys_ns),
                    "gl_ms": ns_to_ms(p.gl_ns),
                    "icount": p.icount,
                })
            })
            .collect();

        let mut gl_slots: Vec<_> = self.gl_slots.iter().collect();
        gl_slots.sort_by(|a, b| b.1.0.cmp(&a.1.0));
        let gl_json: Vec<Value> = gl_slots
            .into_iter()
            .take(if detailed { 6 } else { 3 })
            .map(|(&slot, &(ns, cnt))| json!([slot, ns_to_ms(ns), cnt]))
            .collect();

        let mut obj = serde_json::Map::new();
        obj.insert("type".into(), json!(kind));
        obj.insert("seq".into(), json!(seq));
        obj.insert("wall_ms".into(), json!(round2(wall_ms)));
        obj.insert("guest_ms".into(), json!(round2(guest_ms)));
        obj.insert("icount".into(), json!(d_icount));
        obj.insert("syscalls".into(), json!(d_calls));
        obj.insert("vm_ms".into(), json!(ns_to_ms(pure_vm_ns)));
        obj.insert("lift_ms".into(), json!(ns_to_ms(lift_ns)));
        obj.insert("jit_compile_ms".into(), json!(ns_to_ms(jit_compile_ns)));
        obj.insert("jit_link_ms".into(), json!(ns_to_ms(jit_link_ns)));
        obj.insert("restore_ms".into(), json!(ns_to_ms(restore_ns)));
        obj.insert("gl_ms".into(), json!(ns_to_ms(self.gl_ns)));
        obj.insert("pbo_copy_ms".into(), json!(ns_to_ms(pbo_ns)));
        obj.insert("gl_draws".into(), json!(gl_draws));
        obj.insert("gl_reads".into(), json!(gl_reads));
        obj.insert("swap_ms".into(), json!(ns_to_ms(d_swap_ns)));
        obj.insert("mach_ms".into(), json!(ns_to_ms(self.mach_ns)));
        obj.insert("bsd_ms".into(), json!(ns_to_ms(self.bsd_ns)));
        obj.insert("exec_fork_ms".into(), json!(ns_to_ms(self.exec_fork_ns)));
        obj.insert("assist_ms".into(), json!(ns_to_ms(self.assist_ns)));
        obj.insert("assist_cnt".into(), json!(self.assist_cnt));
        obj.insert("exclusive_ms".into(), json!(ns_to_ms(self.exclusive_ns)));
        obj.insert("exclusive_cnt".into(), json!(self.exclusive_cnt));
        obj.insert("switch_ms".into(), json!(ns_to_ms(self.switch_ns)));
        obj.insert("loop_ms".into(), json!(ns_to_ms(self.loop_ns)));
        obj.insert("collect_ms".into(), json!(ns_to_ms(self.collect_ns)));
        obj.insert("idle_ms".into(), json!(ns_to_ms(self.idle_ns)));
        obj.insert("other_ms".into(), json!(ns_to_ms(other_ns)));
        obj.insert("lift_hits".into(), json!(d_lift_hits));
        obj.insert("lift_misses".into(), json!(d_lift_misses));
        obj.insert("sync_compiles".into(), json!(d_sync_compiles));
        obj.insert("procs".into(), Value::Array(procs_json));
        if !gl_json.is_empty() {
            obj.insert("gl_slots".into(), Value::Array(gl_json));
        }

        if detailed {
            let mut sc: Vec<_> = self.syscalls.iter().collect();
            sc.sort_by(|a, b| b.1.0.cmp(&a.1.0));
            let sc_json: Vec<Value> = sc
                .into_iter()
                .take(6)
                .map(|(&id, &(ns, cnt))| json!([id, ns_to_ms(ns), cnt]))
                .collect();
            if !sc_json.is_empty() {
                obj.insert("syscalls_top".into(), Value::Array(sc_json));
            }
            let mut pcs: Vec<_> = self.pcs.iter().collect();
            pcs.sort_by(|a, b| b.1.cmp(a.1));
            let pc_json: Vec<Value> = pcs
                .into_iter()
                .take(8)
                .map(|(&(pid, pc, lr), &cnt)| json!([pid, format!("{pc:08x}"), format!("{lr:08x}"), cnt]))
                .collect();
            if !pc_json.is_empty() {
                obj.insert("pcs".into(), Value::Array(pc_json));
            }
        }
        if !self.execs.is_empty() {
            let ex_json: Vec<Value> = self.execs.iter().map(|(pid, n)| json!([pid, n])).collect();
            obj.insert("execs".into(), Value::Array(ex_json));
        }

        let is_frame = kind == "frame";
        let is_stall = kind == "stall";
        let is_hitch = is_frame && wall_ms >= 50.0 && (wall_ms - (self.idle_ns as f64 / 1e6)) >= 30.0;
        write_record(Value::Object(obj), is_frame, is_hitch, is_stall, is_stall);

        self.sync_baselines(seq, guest, total, calls, lifts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_record_and_stop_writes_valid_ndjson() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("alumina-perf-trace-test-{}", std::process::id()));
        let path = dir.join("trace.jsonl");
        let _ = fs::remove_dir_all(&dir);

        start(path.clone(), "iPod5,1", "10B329", ScreenSize::RETINA_4)?;
        assert!(active());
        record_input("queued", "mouse", 1, 160.5, 380.2, 1);
        record_ui_frame(7, 2.34, 0.45, 1.12, 320, 1136, 4.10);
        let summary = stop().expect("summary");
        assert!(!active());
        assert_eq!(summary.path, path);

        let lines: Vec<Value> = fs::read_to_string(&path)?
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["type"], "meta");
        assert_eq!(lines[0]["device"], "iPod5,1");
        assert_eq!(lines[0]["screen_h"], 1136);
        assert_eq!(lines[1]["type"], "input");
        assert_eq!(lines[1]["x"], 160.5);
        assert_eq!(lines[2]["type"], "ui_frame");
        assert_eq!(lines[2]["seq"], 7);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
