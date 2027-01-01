//! Multi-instance registry, lock-backed liveness tracking, conflict diagnostics,
//! and adaptive CPU/memory background concurrency governor for Alumina.
//!
//! Each running instance registers an advisory-locked descriptor under
//! `<storage_dir>/instances/<instance_id>.{lock,json}` so sibling instances,
//! the desktop UI, and `alumina-mcp` can accurately observe live vs stopped vs
//! crashed instances without polling PIDs blindly or cross-talking across
//! sockets, ports, logs, or user data volumes.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub instance_name: String,
    pub pid: u32,
    pub device: String,
    pub ios: String,
    pub build: String,
    pub profile_id: Option<String>,
    pub profile_name: Option<String>,
    pub mode: String, // "gui" or "headless"
    pub state: String, // "starting" | "running" | "stopping" | "stopped" | "error" | "crashed"
    pub foreground: bool,
    pub bg_workers: usize,
    pub control_socket: Option<String>,
    pub ssh_port: Option<u16>,
    pub gdb_addr: Option<String>,
    pub usbmuxd_socket: Option<String>,
    pub log_path: Option<String>,
    pub volume_dir: Option<String>,
    pub started_unix_ms: u64,
    pub updated_unix_ms: u64,
    pub exit_code: Option<i32>,
    pub last_error: Option<String>,
}

impl InstanceRecord {
    pub fn to_json(&self) -> Value {
        json!({
            "instance_id": self.instance_id,
            "instance_name": self.instance_name,
            "pid": self.pid,
            "device": self.device,
            "ios": self.ios,
            "build": self.build,
            "profile_id": self.profile_id,
            "profile_name": self.profile_name,
            "mode": self.mode,
            "state": self.state,
            "foreground": self.foreground,
            "bg_workers": self.bg_workers,
            "control_socket": self.control_socket,
            "ssh_port": self.ssh_port,
            "gdb_addr": self.gdb_addr,
            "usbmuxd_socket": self.usbmuxd_socket,
            "log_path": self.log_path,
            "volume_dir": self.volume_dir,
            "started_unix_ms": self.started_unix_ms,
            "updated_unix_ms": self.updated_unix_ms,
            "exit_code": self.exit_code,
            "last_error": self.last_error,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            instance_id: s("instance_id")?,
            instance_name: s("instance_name")?,
            pid: v.get("pid").and_then(Value::as_u64)? as u32,
            device: s("device")?,
            ios: s("ios")?,
            build: s("build").unwrap_or_default(),
            profile_id: s("profile_id"),
            profile_name: s("profile_name"),
            mode: s("mode").unwrap_or_else(|| "headless".into()),
            state: s("state").unwrap_or_else(|| "unknown".into()),
            foreground: v.get("foreground").and_then(Value::as_bool).unwrap_or(false),
            bg_workers: v.get("bg_workers").and_then(Value::as_u64).unwrap_or(1) as usize,
            control_socket: s("control_socket"),
            ssh_port: v
                .get("ssh_port")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok()),
            gdb_addr: s("gdb_addr"),
            usbmuxd_socket: s("usbmuxd_socket"),
            log_path: s("log_path"),
            volume_dir: s("volume_dir"),
            started_unix_ms: v.get("started_unix_ms").and_then(Value::as_u64).unwrap_or(0),
            updated_unix_ms: v.get("updated_unix_ms").and_then(Value::as_u64).unwrap_or(0),
            exit_code: v.get("exit_code").and_then(Value::as_i64).map(|n| n as i32),
            last_error: s("last_error"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredInstance {
    pub record: InstanceRecord,
    pub alive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostHeadroom {
    pub cpu_cores: usize,
    pub free_mem_mb: u64,
    pub total_mem_mb: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConcurrencyBudget {
    pub jit_workers: usize,
    pub translator_workers: usize,
    pub active_instances: usize,
    pub foreground: bool,
    pub headroom: HostHeadroom,
}

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn instances_dir(storage_dir: &Path) -> PathBuf {
    storage_dir.join("instances")
}

pub fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == ' ' || ch == '.' || ch == '/' || ch == ':') && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        format!("inst-{}", std::process::id())
    } else {
        trimmed
    }
}

pub fn allocate_instance_id(name: Option<&str>, device: &str, profile_id: Option<&str>) -> String {
    let pid = std::process::id();
    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{}-{pid}", sanitize_id(n));
    }
    if let Some(p) = profile_id.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{}-{pid}", sanitize_id(p));
    }
    format!("{}-{pid}", sanitize_id(device))
}

pub fn default_control_socket_path(storage_dir: &Path, instance_id: &str) -> PathBuf {
    instances_dir(storage_dir).join(format!("{}.control.sock", sanitize_id(instance_id)))
}

pub fn default_log_path(storage_dir: &Path, instance_id: &str) -> PathBuf {
    instances_dir(storage_dir).join(format!("{}.log", sanitize_id(instance_id)))
}

/// Probe whether a Unix domain socket path is actively served by a live process.
/// Returns `Ok(())` if the path does not exist or is a dead stale socket (and
/// removes the stale file). Returns an error if a live listener accepts a
/// connection, preventing a second instance from unlinking or hijacking it.
pub fn ensure_unix_socket_available(socket_path: &Path, label: &str) -> Result<()> {
    if !socket_path.exists() {
        return Ok(());
    }
    match UnixStream::connect(socket_path) {
        Ok(stream) => {
            drop(stream);
            anyhow::bail!(
                "{label} conflict: {} is already in use by a live Alumina instance; choose a distinct path per instance",
                socket_path.display()
            );
        }
        Err(_) => {
            // Stale socket file from an exited process; safe to remove.
            let _ = fs::remove_file(socket_path);
            Ok(())
        }
    }
}

/// Advisory-locked registry handle held for the lifetime of an instance.
pub struct InstanceRegistryHandle {
    dir: PathBuf,
    record: InstanceRecord,
    _lock: File,
}

impl InstanceRegistryHandle {
    pub fn register(storage_dir: &Path, mut record: InstanceRecord) -> Result<Self> {
        let dir = instances_dir(storage_dir);
        fs::create_dir_all(&dir)
            .with_context(|| format!("create instances dir {}", dir.display()))?;
        let id = sanitize_id(&record.instance_id);
        record.instance_id = id.clone();
        let lock_path = dir.join(format!("{id}.lock"));
        let mut lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("open instance lock {}", lock_path.display()))?;
        lock.try_lock().with_context(|| {
            format!(
                "instance id {id:?} is already active (lock held at {})",
                lock_path.display()
            )
        })?;
        let _ = lock.set_len(0);
        let _ = writeln!(lock, "pid={} id={} name={}", record.pid, record.instance_id, record.instance_name);
        let _ = lock.flush();

        let handle = Self {
            dir,
            record,
            _lock: lock,
        };
        handle.write_record()?;
        Ok(handle)
    }

    pub fn update_state(
        &mut self,
        state: &str,
        exit_code: Option<i32>,
        last_error: Option<String>,
    ) {
        self.record.state = state.to_owned();
        self.record.updated_unix_ms = unix_now_ms();
        if exit_code.is_some() {
            self.record.exit_code = exit_code;
        }
        if last_error.is_some() {
            self.record.last_error = last_error;
        }
        let _ = self.write_record();
    }

    pub fn update_endpoints(
        &mut self,
        control_socket: Option<String>,
        ssh_port: Option<u16>,
        gdb_addr: Option<String>,
        usbmuxd_socket: Option<String>,
        volume_dir: Option<String>,
        bg_workers: usize,
    ) {
        self.record.control_socket = control_socket;
        self.record.ssh_port = ssh_port;
        self.record.gdb_addr = gdb_addr;
        self.record.usbmuxd_socket = usbmuxd_socket;
        self.record.volume_dir = volume_dir;
        self.record.bg_workers = bg_workers;
        self.record.updated_unix_ms = unix_now_ms();
        let _ = self.write_record();
    }

    pub fn record(&self) -> &InstanceRecord {
        &self.record
    }

    fn write_record(&self) -> Result<()> {
        let json_path = self.dir.join(format!("{}.json", self.record.instance_id));
        let tmp_path = self
            .dir
            .join(format!("{}.{}.tmp", self.record.instance_id, std::process::id()));
        let bytes = serde_json::to_vec_pretty(&self.record.to_json())?;
        fs::write(&tmp_path, bytes)?;
        fs::rename(&tmp_path, &json_path)?;
        Ok(())
    }
}

impl Drop for InstanceRegistryHandle {
    fn drop(&mut self) {
        if self.record.state == "running" || self.record.state == "starting" || self.record.state == "stopping" {
            self.record.state = "stopped".to_owned();
            self.record.updated_unix_ms = unix_now_ms();
            let _ = self.write_record();
        }
    }
}

/// Probe whether `<storage_dir>/instances/<id>.lock` is currently held by a live process.
fn is_instance_lock_held(lock_path: &Path) -> bool {
    let Ok(file) = File::options().read(true).write(true).open(lock_path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            // We acquired it immediately => no live process holds it.
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

/// List all registered instances under `<storage_dir>/instances`, reconciling
/// liveness truthfully via each instance's advisory `.lock` file.
pub fn list_instances(storage_dir: &Path) -> Vec<DiscoveredInstance> {
    let dir = instances_dir(storage_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(mut record) = InstanceRecord::from_json(&val) else {
            continue;
        };
        let lock_path = dir.join(format!("{}.lock", record.instance_id));
        let alive = is_instance_lock_held(&lock_path);
        if !alive && matches!(record.state.as_str(), "starting" | "running" | "stopping") {
            record.state = "crashed".to_owned();
        }
        out.push(DiscoveredInstance { record, alive });
    }
    out.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.record.started_unix_ms.cmp(&a.record.started_unix_ms))
            .then_with(|| a.record.instance_id.cmp(&b.record.instance_id))
    });
    out
}

/// Count currently alive instances registered under `storage_dir`.
pub fn count_live_instances(storage_dir: &Path) -> usize {
    list_instances(storage_dir).into_iter().filter(|i| i.alive).count()
}

/// Query host CPU core count and available/total memory (MB).
pub fn probe_host_headroom() -> HostHeadroom {
    let cpu_cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4);
    let (free_mem_mb, total_mem_mb) = probe_host_memory_mb();
    HostHeadroom {
        cpu_cores,
        free_mem_mb,
        total_mem_mb,
    }
}

#[cfg(target_os = "macos")]
fn probe_host_memory_mb() -> (u64, u64) {
    use std::mem::{MaybeUninit, size_of};
    let mut total_bytes: u64 = 0;
    let mut len = size_of::<u64>();
    let mib = [libc::CTL_HW, libc::HW_MEMSIZE];
    unsafe {
        if libc::sysctl(
            mib.as_ptr() as *mut libc::c_int,
            2,
            &mut total_bytes as *mut u64 as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            total_bytes = 8 * 1024 * 1024 * 1024;
        }
    }
    let total_mb = total_bytes / (1024 * 1024);

    // Query Mach VM statistics for free + inactive + speculative pages.
    #[repr(C)]
    struct VmStat64 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }
    unsafe extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics64(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        fn host_page_size(host: u32, out_page_size: *mut usize) -> i32;
    }
    const HOST_VM_INFO64: i32 = 4;
    let mut page_size: usize = 16384;
    let mut stat = MaybeUninit::<VmStat64>::zeroed();
    let mut count = (size_of::<VmStat64>() / size_of::<i32>()) as u32;
    let free_mb = unsafe {
        let host = mach_host_self();
        let _ = host_page_size(host, &mut page_size);
        if host_statistics64(host, HOST_VM_INFO64, stat.as_mut_ptr() as *mut i32, &mut count) == 0 {
            let s = stat.assume_init();
            let avail_pages = u64::from(s.free_count)
                + u64::from(s.inactive_count)
                + u64::from(s.purgeable_count)
                + u64::from(s.speculative_count);
            (avail_pages.saturating_mul(page_size as u64)) / (1024 * 1024)
        } else {
            total_mb / 2
        }
    };
    (free_mb, total_mb)
}

#[cfg(not(target_os = "macos"))]
fn probe_host_memory_mb() -> (u64, u64) {
    (4096, 8192)
}

/// Compute adaptive background JIT & translator worker counts given actual
/// host CPU/memory headroom, total live instance count, and foreground priority.
///
/// Guarantees:
/// - Single foreground instance on normal hardware keeps full Tier-1 throughput.
/// - Multiple concurrent instances partition background workers cleanly so they
///   never oversubscribe CPU cores or starve interactive foreground frames.
/// - Low free RAM (< 4 GiB) scales background workers down aggressively.
pub fn compute_concurrency_budget(
    headroom: HostHeadroom,
    active_instances: usize,
    foreground: bool,
) -> ConcurrencyBudget {
    let instances = active_instances.max(1);
    let usable_cpus = headroom.cpu_cores.saturating_sub(2).max(1);

    // Memory cap: each Tier-1 JIT worker holds a Cranelift context (~64-96 MB).
    let mem_cap = if headroom.free_mem_mb < 1536 {
        1
    } else if headroom.free_mem_mb < 3072 {
        2
    } else if headroom.free_mem_mb < 6144 {
        4
    } else {
        12
    };

    let raw_jit = if instances == 1 {
        if foreground {
            usable_cpus.clamp(2, 12)
        } else {
            (usable_cpus / 2).clamp(1, 6)
        }
    } else if foreground {
        // Reserve ~60% of remaining worker pool for the interactive foreground instance.
        ((usable_cpus * 3) / (instances * 2 + 1)).clamp(2, 6)
    } else {
        // Background / headless peers share the remaining budget conservatively.
        (usable_cpus / (instances * 2)).clamp(1, 3)
    };
    let jit_workers = raw_jit.min(mem_cap).max(1);

    let raw_translator = if instances == 1 && foreground {
        headroom.cpu_cores.saturating_sub(1).clamp(1, 4)
    } else if foreground {
        (headroom.cpu_cores / (instances + 1)).clamp(1, 2)
    } else {
        1
    };
    let translator_workers = raw_translator.min(mem_cap).max(1);

    ConcurrencyBudget {
        jit_workers,
        translator_workers,
        active_instances: instances,
        foreground,
        headroom,
    }
}

/// Remove stale non-alive instance records older than `max_age` (keeps active
/// and recent crashed/stopped records visible for inspection).
pub fn prune_stale_records(storage_dir: &Path, max_age: Duration) {
    let cutoff = unix_now_ms().saturating_sub(max_age.as_millis() as u64);
    let dir = instances_dir(storage_dir);
    for inst in list_instances(storage_dir) {
        if !inst.alive && inst.record.updated_unix_ms < cutoff {
            let _ = fs::remove_file(dir.join(format!("{}.json", inst.record.instance_id)));
            let _ = fs::remove_file(dir.join(format!("{}.lock", inst.record.instance_id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn concurrency_budget_prioritizes_foreground_and_scales_with_headroom() {
        let rich = HostHeadroom {
            cpu_cores: 14,
            free_mem_mb: 16384,
            total_mem_mb: 32768,
        };
        let single_fg = compute_concurrency_budget(rich, 1, true);
        assert_eq!(single_fg.jit_workers, 12);
        assert_eq!(single_fg.translator_workers, 4);

        let dual_fg = compute_concurrency_budget(rich, 2, true);
        let dual_bg = compute_concurrency_budget(rich, 2, false);
        assert!(dual_fg.jit_workers > dual_bg.jit_workers);
        assert!(dual_bg.jit_workers >= 1 && dual_bg.jit_workers <= 3);

        let low_ram = HostHeadroom {
            cpu_cores: 14,
            free_mem_mb: 1024,
            total_mem_mb: 8192,
        };
        let tight = compute_concurrency_budget(low_ram, 2, true);
        assert_eq!(tight.jit_workers, 1);
        assert_eq!(tight.translator_workers, 1);
    }

    #[test]
    fn registry_tracks_live_and_exited_instances_independently() {
        let tmp = std::env::temp_dir().join(format!(
            "alumina-inst-reg-test-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let rec_a = InstanceRecord {
            instance_id: "inst-a".into(),
            instance_name: "Alpha 4s".into(),
            pid: std::process::id(),
            device: "iPhone4,1".into(),
            ios: "6.1.3".into(),
            build: "10B329".into(),
            profile_id: Some("env-a".into()),
            profile_name: Some("Env A".into()),
            mode: "headless".into(),
            state: "running".into(),
            foreground: false,
            bg_workers: 2,
            control_socket: Some("/tmp/a.sock".into()),
            ssh_port: Some(2201),
            gdb_addr: None,
            usbmuxd_socket: None,
            log_path: Some("/tmp/a.log".into()),
            volume_dir: Some("/tmp/vol-a".into()),
            started_unix_ms: unix_now_ms(),
            updated_unix_ms: unix_now_ms(),
            exit_code: None,
            last_error: None,
        };
        let rec_b = InstanceRecord {
            instance_id: "inst-b".into(),
            instance_name: "Beta iPod".into(),
            device: "iPod5,1".into(),
            profile_id: Some("env-b".into()),
            profile_name: Some("Env B".into()),
            ssh_port: Some(2202),
            ..rec_a.clone()
        };

        let h_a = InstanceRegistryHandle::register(&tmp, rec_a).unwrap();
        let h_b = InstanceRegistryHandle::register(&tmp, rec_b).unwrap();

        // Duplicate registration of same instance_id must fail while lock is held.
        assert!(InstanceRegistryHandle::register(&tmp, h_a.record().clone()).is_err());

        let found = list_instances(&tmp);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|i| i.alive));

        drop(h_a);
        let after = list_instances(&tmp);
        let a = after.iter().find(|i| i.record.instance_id == "inst-a").unwrap();
        let b = after.iter().find(|i| i.record.instance_id == "inst-b").unwrap();
        assert!(!a.alive);
        assert_eq!(a.record.state, "stopped");
        assert!(b.alive);
        assert_eq!(b.record.state, "running");

        drop(h_b);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unix_socket_conflict_guard_rejects_live_listener_and_clears_stale_file() {
        let tmp = std::env::temp_dir().join(format!(
            "alumina-sock-guard-test-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let sock = tmp.join("live.sock");

        let listener = UnixListener::bind(&sock).unwrap();
        let err = ensure_unix_socket_available(&sock, "control socket")
            .expect_err("must reject active live socket");
        assert!(err.to_string().contains("already in use"));
        assert!(sock.exists(), "must never unlink live socket");

        drop(listener);
        ensure_unix_socket_available(&sock, "control socket")
            .expect("stale dead socket must be cleaned up");
        assert!(!sock.exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}
