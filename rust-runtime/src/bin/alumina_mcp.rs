#![recursion_limit = "256"]
//! Standard stdio Model Context Protocol (MCP) server for Alumina (`alumina-mcp`).
//!
//! Bridges MCP JSON-RPC 2.0 over stdin/stdout to Alumina's `--control-socket`
//! Unix-domain JSON-RPC server (supporting both visible GUI windows and headless
//! `--run /sbin/launchd` instances) plus P2 OpenSSH/SCP/app-install workflows.
//!
//! Zero extra external crates beyond `rust-runtime`'s existing lockfile.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::{net::UnixStream, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_STOP_TIMEOUT_S: f64 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopState {
    AlreadyStopped,
    ExitedCleanly,
    ExitedNonzero,
    TerminatedBySignal,
    TimedOut,
    Unconfirmed,
}

impl StopState {
    fn as_str(self) -> &'static str {
        match self {
            Self::AlreadyStopped => "already_stopped",
            Self::ExitedCleanly => "exited_cleanly",
            Self::ExitedNonzero => "exited_nonzero",
            Self::TerminatedBySignal => "terminated_by_signal",
            Self::TimedOut => "timed_out",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

#[derive(Clone, Debug)]
struct StopOutcome {
    state: StopState,
    pid: Option<u32>,
    managed: bool,
    stop_requested: bool,
    exited: bool,
    clean_exit: bool,
    exit_code: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    forced_signal: Option<&'static str>,
    graceful_timeout_s: f64,
    elapsed_ms: u64,
    note: Option<String>,
}

impl StopOutcome {
    fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "stopped": self.exited,
            "exited": self.exited,
            "clean_exit": self.clean_exit,
            "managed": self.managed,
            "pid": self.pid,
            "stop_requested": self.stop_requested,
            "rpc_stop_sent": self.stop_requested,
            "exit_code": self.exit_code,
            "signal": self.signal,
            "timed_out": self.timed_out,
            "forced_signal": self.forced_signal,
            "graceful_timeout_s": self.graceful_timeout_s,
            "elapsed_ms": self.elapsed_ms,
            "note": self.note,
        })
    }
}

fn classify_exit_status(
    status: ExitStatus,
    pid: u32,
    stop_requested: bool,
    timed_out: bool,
    forced_signal: Option<&'static str>,
    graceful_timeout_s: f64,
    elapsed_ms: u64,
) -> StopOutcome {
    let exit_code = status.code();
    let signal = status.signal();
    let (state, clean_exit) = if let Some(sig) = signal {
        let _ = sig;
        (StopState::TerminatedBySignal, false)
    } else if exit_code == Some(0) && !timed_out && forced_signal.is_none() {
        (StopState::ExitedCleanly, true)
    } else {
        (StopState::ExitedNonzero, false)
    };
    StopOutcome {
        state,
        pid: Some(pid),
        managed: true,
        stop_requested,
        exited: true,
        clean_exit,
        exit_code,
        signal,
        timed_out,
        forced_signal,
        graceful_timeout_s,
        elapsed_ms,
        note: None,
    }
}

const SERVER_NAME: &str = "alumina-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_INSTANCE_ID: &str = "default";

#[derive(Clone, Debug)]
struct BootConfig {
    instance_id: String,
    instance_name: Option<String>,
    profile: Option<String>,
    device: String,
    ios: String,
    headless: bool,
    background: bool,
    ssh: bool,
    ssh_port: Option<u16>,
    ssh_authorized_key: Option<PathBuf>,
    dev_overlay: Option<PathBuf>,
    home_dir: Option<PathBuf>,
    usbmuxd_socket: Option<PathBuf>,
    gdb: Option<String>,
    gdb_target: Option<String>,
    log_file: Option<PathBuf>,
    offline_baseband: bool,
    hactivate: Option<bool>,
    extra_args: Vec<String>,
}

#[derive(Clone, Debug)]
enum ManagedChildState {
    NoInstance,
    Running(#[allow(dead_code)] u32),
    Exited { pid: u32, status: ExitStatus },
    QueryFailed { pid: Option<u32>, error: String },
}

struct ManagedSession {
    instance_id: String,
    instance_name: String,
    child: Option<Child>,
    reaped_status: Option<(u32, ExitStatus)>,
    #[cfg(test)]
    injected_query_error: Option<(Option<u32>, String)>,
    socket_path: PathBuf,
    temp_dir: Option<PathBuf>,
    log_file: Option<PathBuf>,
    ssh_port: Option<u16>,
    ssh_key: Option<PathBuf>,
    gdb_addr: Option<String>,
    usbmuxd_socket: Option<PathBuf>,
    boot_config: Option<BootConfig>,
    attached: bool,
}

impl ManagedSession {
    fn new_attached(
        instance_id: String,
        socket_path: PathBuf,
        ssh_port: Option<u16>,
        ssh_key: Option<PathBuf>,
    ) -> Self {
        let instance_name = instance_id.clone();
        Self {
            instance_id,
            instance_name,
            child: None,
            reaped_status: None,
            #[cfg(test)]
            injected_query_error: None,
            socket_path,
            temp_dir: None,
            log_file: None,
            ssh_port,
            ssh_key,
            gdb_addr: None,
            usbmuxd_socket: None,
            boot_config: None,
            attached: true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new_managed(
        instance_id: String,
        instance_name: String,
        child: Child,
        socket_path: PathBuf,
        temp_dir: Option<PathBuf>,
        log_file: Option<PathBuf>,
        ssh_port: Option<u16>,
        ssh_key: Option<PathBuf>,
        gdb_addr: Option<String>,
        usbmuxd_socket: Option<PathBuf>,
        boot_config: Option<BootConfig>,
    ) -> Self {
        Self {
            instance_id,
            instance_name,
            child: Some(child),
            reaped_status: None,
            #[cfg(test)]
            injected_query_error: None,
            socket_path,
            temp_dir,
            log_file,
            ssh_port,
            ssh_key,
            gdb_addr,
            usbmuxd_socket,
            boot_config,
            attached: false,
        }
    }

    fn probe_child(&mut self) -> ManagedChildState {
        #[cfg(test)]
        if let Some((pid, err)) = &self.injected_query_error {
            return ManagedChildState::QueryFailed {
                pid: *pid,
                error: err.clone(),
            };
        }
        if let Some((pid, status)) = self.reaped_status {
            return ManagedChildState::Exited { pid, status };
        }
        let Some(child) = &mut self.child else {
            return ManagedChildState::NoInstance;
        };
        let pid = child.id();
        match child.try_wait() {
            Ok(None) => ManagedChildState::Running(pid),
            Ok(Some(status)) => {
                self.reaped_status = Some((pid, status));
                self.child = None;
                ManagedChildState::Exited { pid, status }
            }
            Err(e) => ManagedChildState::QueryFailed {
                pid: Some(pid),
                error: e.to_string(),
            },
        }
    }

    fn stop_child(&mut self, timeout_s: f64, force_kill_on_timeout: bool) -> Result<StopOutcome> {
        let started = Instant::now();
        let graceful_timeout_s = timeout_s.clamp(0.2, 120.0);

        if self.attached {
            let mut rpc_ok = false;
            if self.socket_path.exists()
                && control_rpc(&self.socket_path, "stop", json!({}), Duration::from_secs(5)).is_ok()
            {
                rpc_ok = true;
            }
            return Ok(StopOutcome {
                state: StopState::Unconfirmed,
                pid: None,
                managed: false,
                stop_requested: rpc_ok,
                exited: false,
                clean_exit: false,
                exit_code: None,
                signal: None,
                timed_out: false,
                forced_signal: None,
                graceful_timeout_s,
                elapsed_ms: started.elapsed().as_millis() as u64,
                note: Some(
                    "attached session does not own the runtime process; stop RPC was requested but process exit and volume flush cannot be confirmed".into(),
                ),
            });
        }

        match self.probe_child() {
            ManagedChildState::NoInstance => {
                self.cleanup_managed_files();
                return Ok(StopOutcome {
                    state: StopState::AlreadyStopped,
                    pid: None,
                    managed: true,
                    stop_requested: false,
                    exited: true,
                    clean_exit: true,
                    exit_code: None,
                    signal: None,
                    timed_out: false,
                    forced_signal: None,
                    graceful_timeout_s,
                    elapsed_ms: 0,
                    note: Some("managed child already stopped".into()),
                });
            }
            ManagedChildState::Exited { pid, status } => {
                self.reaped_status = None;
                self.cleanup_managed_files();
                return Ok(classify_exit_status(
                    status,
                    pid,
                    false,
                    false,
                    None,
                    graceful_timeout_s,
                    started.elapsed().as_millis() as u64,
                ));
            }
            ManagedChildState::QueryFailed { pid, error } => {
                return Ok(StopOutcome {
                    state: StopState::Unconfirmed,
                    pid,
                    managed: true,
                    stop_requested: false,
                    exited: false,
                    clean_exit: false,
                    exit_code: None,
                    signal: None,
                    timed_out: false,
                    forced_signal: None,
                    graceful_timeout_s,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    note: Some(format!("failed to query managed runtime status: {error}")),
                });
            }
            ManagedChildState::Running(_) => {}
        }

        let mut child = self.child.take().expect("Running state guarantees child handle");
        let pid = child.id();

        let mut rpc_ok = false;
        if self.socket_path.exists()
            && control_rpc(&self.socket_path, "stop", json!({}), Duration::from_secs(5)).is_ok()
        {
            rpc_ok = true;
        }

        let deadline = Instant::now() + Duration::from_secs_f64(graceful_timeout_s);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.cleanup_managed_files();
                    return Ok(classify_exit_status(
                        status,
                        pid,
                        rpc_ok,
                        false,
                        None,
                        graceful_timeout_s,
                        started.elapsed().as_millis() as u64,
                    ));
                }
                Ok(None) => {}
                Err(e) => {
                    self.child = Some(child);
                    return Ok(StopOutcome {
                        state: StopState::Unconfirmed,
                        pid: Some(pid),
                        managed: true,
                        stop_requested: rpc_ok,
                        exited: false,
                        clean_exit: false,
                        exit_code: None,
                        signal: None,
                        timed_out: false,
                        forced_signal: None,
                        graceful_timeout_s,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        note: Some(format!("failed to query managed runtime pid={pid} status: {e}")),
                    });
                }
            }
            thread::sleep(Duration::from_millis(50));
        }

        if !force_kill_on_timeout {
            // Keep child handle tracked so caller knows the runtime is still alive
            // and never writes to the user volume while the process may still be flushing.
            self.child = Some(child);
            return Ok(StopOutcome {
                state: StopState::TimedOut,
                pid: Some(pid),
                managed: true,
                stop_requested: rpc_ok,
                exited: false,
                clean_exit: false,
                exit_code: None,
                signal: None,
                timed_out: true,
                forced_signal: None,
                graceful_timeout_s,
                elapsed_ms: started.elapsed().as_millis() as u64,
                note: Some(format!(
                    "managed runtime pid={pid} did not exit within {graceful_timeout_s:.1}s; refusing to force-kill without force=true"
                )),
            });
        }

        #[cfg(unix)]
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let mut forced_signal = Some("SIGTERM");
        let grace = Instant::now() + Duration::from_secs(3);
        while Instant::now() < grace {
            if let Some(status) = child.try_wait()? {
                self.cleanup_managed_files();
                return Ok(classify_exit_status(
                    status,
                    pid,
                    rpc_ok,
                    true,
                    forced_signal,
                    graceful_timeout_s,
                    started.elapsed().as_millis() as u64,
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }

        let _ = child.kill();
        forced_signal = Some("SIGKILL");
        let kill_grace = Instant::now() + Duration::from_secs(3);
        while Instant::now() < kill_grace {
            if let Some(status) = child.try_wait()? {
                self.cleanup_managed_files();
                return Ok(classify_exit_status(
                    status,
                    pid,
                    rpc_ok,
                    true,
                    forced_signal,
                    graceful_timeout_s,
                    started.elapsed().as_millis() as u64,
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }

        self.child = Some(child);
        Ok(StopOutcome {
            state: StopState::Unconfirmed,
            pid: Some(pid),
            managed: true,
            stop_requested: rpc_ok,
            exited: false,
            clean_exit: false,
            exit_code: None,
            signal: None,
            timed_out: true,
            forced_signal,
            graceful_timeout_s,
            elapsed_ms: started.elapsed().as_millis() as u64,
            note: Some(format!("runtime pid={pid} did not reap after SIGKILL")),
        })
    }

    fn cleanup_managed_files(&mut self) {
        if !self.attached {
            let _ = fs::remove_file(&self.socket_path);
        }
        if let Some(tmp) = self.temp_dir.take() {
            let _ = fs::remove_dir_all(tmp);
        }
    }
}

struct Server {
    runtime_bin: PathBuf,
    default_socket: Option<PathBuf>,
    default_ssh_port: Option<u16>,
    default_ssh_key: Option<PathBuf>,
    sessions: BTreeMap<String, ManagedSession>,
    default_instance_id: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let keys: Vec<String> = self.sessions.keys().cloned().collect();
        for key in keys {
            if let Some(mut sess) = self.sessions.remove(&key)
                && !sess.attached
            {
                let _ = sess.stop_child(15.0, true);
            }
        }
    }
}

impl Server {
    fn new(
        runtime_bin: PathBuf,
        default_socket: Option<PathBuf>,
        default_ssh_port: Option<u16>,
        default_ssh_key: Option<PathBuf>,
    ) -> Self {
        let mut sessions = BTreeMap::new();
        if let Some(sock) = default_socket.as_ref() {
            sessions.insert(
                DEFAULT_INSTANCE_ID.to_owned(),
                ManagedSession::new_attached(
                    DEFAULT_INSTANCE_ID.to_owned(),
                    sock.clone(),
                    default_ssh_port,
                    default_ssh_key.clone(),
                ),
            );
        }
        Self {
            runtime_bin,
            default_socket,
            default_ssh_port,
            default_ssh_key,
            sessions,
            default_instance_id: DEFAULT_INSTANCE_ID.to_owned(),
        }
    }

    fn target_instance_id(&self, args: &Value) -> String {
        if let Some(id) = args
            .get("instance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return id.to_owned();
        }
        if self.sessions.contains_key(&self.default_instance_id) {
            return self.default_instance_id.clone();
        }
        if self.sessions.len() == 1
            && let Some(only) = self.sessions.keys().next()
        {
            return only.clone();
        }
        DEFAULT_INSTANCE_ID.to_owned()
    }

    fn active_socket(&mut self, instance_id: &str) -> Result<PathBuf> {
        if let Some(sess) = self.sessions.get_mut(instance_id) {
            if sess.attached {
                if sess.socket_path.exists() {
                    return Ok(sess.socket_path.clone());
                }
                bail!(
                    "attached control socket {} for instance {instance_id:?} does not exist",
                    sess.socket_path.display()
                );
            }
            match sess.probe_child() {
                ManagedChildState::Running(_) => return Ok(sess.socket_path.clone()),
                ManagedChildState::Exited { pid, status } => {
                    let out = classify_exit_status(status, pid, false, false, None, DEFAULT_STOP_TIMEOUT_S, 0);
                    bail!(
                        "managed Alumina instance {instance_id:?} pid={pid} already exited (state={}, exit_code={:?}, signal={:?})",
                        out.state.as_str(),
                        out.exit_code,
                        out.signal
                    );
                }
                ManagedChildState::QueryFailed { pid, error } => {
                    bail!(
                        "failed to query managed Alumina instance {instance_id:?} pid={pid:?} status: {error}"
                    );
                }
                ManagedChildState::NoInstance => {}
            }
        }
        if instance_id == DEFAULT_INSTANCE_ID
            && let Some(sock) = &self.default_socket
            && sock.exists()
        {
            return Ok(sock.clone());
        }
        bail!(
            "no active Alumina instance {instance_id:?}; call 'boot' first, pass a valid instance_id (see 'list_instances'), or attach with --socket"
        )
    }

    fn active_ssh(&self, instance_id: &str) -> Result<(u16, PathBuf)> {
        if let Some(sess) = self.sessions.get(instance_id)
            && let (Some(port), Some(key)) = (sess.ssh_port, sess.ssh_key.as_ref())
        {
            return Ok((port, key.clone()));
        }
        if instance_id == DEFAULT_INSTANCE_ID
            && let (Some(port), Some(key)) = (self.default_ssh_port, self.default_ssh_key.as_ref())
        {
            return Ok((port, key.clone()));
        }
        bail!(
            "SSH is not enabled on instance {instance_id:?}; boot with ssh=true or pass --ssh-port/--ssh-key"
        )
    }

    fn list_instances_snapshot(&mut self, storage_dir: Option<&Path>) -> Value {
        let mut managed = Vec::new();
        let keys: Vec<String> = self.sessions.keys().cloned().collect();
        for key in keys {
            let Some(sess) = self.sessions.get_mut(&key) else { continue };
            let (state, alive, pid, exit_code, signal, error) = if sess.attached {
                let exists = sess.socket_path.exists();
                (
                    if exists { "attached" } else { "detached" }.to_owned(),
                    exists,
                    None,
                    None,
                    None,
                    None,
                )
            } else {
                match sess.probe_child() {
                    ManagedChildState::Running(p) => ("running".to_owned(), true, Some(p), None, None, None),
                    ManagedChildState::NoInstance => ("no_instance".to_owned(), false, None, None, None, None),
                    ManagedChildState::Exited { pid, status } => {
                        let out = classify_exit_status(
                            status,
                            pid,
                            false,
                            false,
                            None,
                            DEFAULT_STOP_TIMEOUT_S,
                            0,
                        );
                        (
                            out.state.as_str().to_owned(),
                            false,
                            Some(pid),
                            out.exit_code,
                            out.signal,
                            None,
                        )
                    }
                    ManagedChildState::QueryFailed { pid, error } => {
                        ("query_failed".to_owned(), false, pid, None, None, Some(error))
                    }
                }
            };
            managed.push(json!({
                "instance_id": sess.instance_id,
                "instance_name": sess.instance_name,
                "managed": !sess.attached,
                "alive": alive,
                "state": state,
                "pid": pid,
                "exit_code": exit_code,
                "signal": signal,
                "error": error,
                "device": sess.boot_config.as_ref().map(|b| b.device.clone()),
                "ios": sess.boot_config.as_ref().map(|b| b.ios.clone()),
                "profile": sess.boot_config.as_ref().and_then(|b| b.profile.clone()),
                "mode": sess.boot_config.as_ref().map(|b| if b.headless { "headless" } else { "gui" }),
                "background": sess.boot_config.as_ref().map(|b| b.background).unwrap_or(false),
                "socket_path": sess.socket_path.display().to_string(),
                "ssh_port": sess.ssh_port,
                "gdb_addr": sess.gdb_addr,
                "usbmuxd_socket": sess.usbmuxd_socket.as_ref().map(|p| p.display().to_string()),
                "log_file": sess.log_file.as_ref().map(|p| p.display().to_string()),
            }));
        }
        let mut discovered = Vec::new();
        if let Some(root) = storage_dir {
            let dir = root.join("instances");
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let Ok(raw) = fs::read_to_string(&path) else { continue };
                    let Ok(mut rec) = serde_json::from_str::<Value>(&raw) else { continue };
                    let Some(id) = rec.get("instance_id").and_then(Value::as_str).map(str::to_owned) else {
                        continue;
                    };
                    let lock_path = dir.join(format!("{id}.lock"));
                    let alive = fs::File::options()
                        .read(true)
                        .write(true)
                        .open(&lock_path)
                        .ok()
                        .map(|f| match f.try_lock() {
                            Ok(()) => {
                                let _ = f.unlock();
                                false
                            }
                            Err(_) => true,
                        })
                        .unwrap_or(false);
                    if !alive
                        && matches!(
                            rec.get("state").and_then(Value::as_str),
                            Some("starting" | "running" | "stopping")
                        )
                    {
                        rec["state"] = Value::String("crashed".into());
                    }
                    rec["alive"] = Value::Bool(alive);
                    discovered.push(rec);
                }
            }
        }
        json!({
            "count": managed.len(),
            "default_instance_id": self.default_instance_id,
            "instances": managed,
            "discovered_registry": discovered,
        })
    }

    fn boot_instance(&mut self, cfg: BootConfig, wait_ready_s: f64, wait_frame: bool) -> Result<Value> {
        let target_id = cfg.instance_id.clone();
        if let Some(mut existing) = self.sessions.remove(&target_id) {
            if !existing.attached {
                match existing.probe_child() {
                    ManagedChildState::NoInstance => {
                        existing.cleanup_managed_files();
                    }
                    ManagedChildState::Exited { pid, status } => {
                        let outcome = classify_exit_status(
                            status,
                            pid,
                            false,
                            false,
                            None,
                            DEFAULT_STOP_TIMEOUT_S,
                            0,
                        );
                        if outcome.clean_exit {
                            existing.reaped_status = None;
                            existing.cleanup_managed_files();
                        } else {
                            self.sessions.insert(target_id.clone(), existing);
                            bail!(
                                "refusing replacement boot for instance {target_id:?}: previous managed runtime pid={pid} already exited abnormally (state={}, exit_code={:?}, signal={:?}); call 'stop' to acknowledge and clear the failed session before booting again",
                                outcome.state.as_str(),
                                outcome.exit_code,
                                outcome.signal
                            );
                        }
                    }
                    ManagedChildState::QueryFailed { pid, error } => {
                        self.sessions.insert(target_id.clone(), existing);
                        bail!(
                            "refusing replacement boot for instance {target_id:?}: failed to query previous managed runtime pid={pid:?} status ({error})"
                        );
                    }
                    ManagedChildState::Running(_) => {
                        let outcome = existing.stop_child(DEFAULT_STOP_TIMEOUT_S, false)?;
                        if !outcome.clean_exit {
                            if !outcome.exited {
                                self.sessions.insert(target_id.clone(), existing);
                            }
                            bail!(
                                "refusing replacement boot for instance {target_id:?}: previous managed runtime did not exit cleanly (state={}, exit_code={:?}, signal={:?}, timed_out={})",
                                outcome.state.as_str(),
                                outcome.exit_code,
                                outcome.signal,
                                outcome.timed_out
                            );
                        }
                    }
                }
            }
        }
        ensure!(
            self.runtime_bin.is_file(),
            "armv7-runtime binary not found at {}",
            self.runtime_bin.display()
        );

        let mut rand = [0u8; 6];
        let _ = getrandom::fill(&mut rand);
        let tag: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let temp_dir = std::env::temp_dir().join(format!("alumina-mcp-{tag}"));
        fs::create_dir_all(&temp_dir)?;
        let socket_path = temp_dir.join("control.sock");
        let inst_label = cfg
            .instance_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| target_id.clone());

        let mut cmd = Command::new(&self.runtime_bin);
        cmd.args(["--device", &cfg.device, "--ios", &cfg.ios]);
        cmd.arg("--control-socket").arg(&socket_path);
        cmd.arg("--instance").arg(&inst_label);
        if let Some(profile) = &cfg.profile {
            cmd.arg("--profile").arg(profile);
        }
        if cfg.background {
            cmd.arg("--background");
        }
        if let Some(usbmuxd) = &cfg.usbmuxd_socket {
            cmd.arg("--usbmuxd").arg(usbmuxd);
        }
        if let Some(gdb) = &cfg.gdb {
            cmd.arg("--gdb").arg(gdb);
            if let Some(target) = &cfg.gdb_target {
                cmd.arg("--gdb-target").arg(target);
            }
        }
        if let Some(log_file) = &cfg.log_file {
            cmd.arg("--log-file").arg(log_file);
        }
        if cfg.offline_baseband {
            cmd.arg("--offline-baseband");
        }
        match cfg.hactivate {
            Some(true) => {
                cmd.arg("--hactivate");
            }
            Some(false) => {
                cmd.arg("--no-hactivate");
            }
            None => {}
        }

        let mut active_ssh_port = None;
        let mut active_ssh_key = None;
        if cfg.ssh {
            let port = match cfg.ssh_port {
                Some(p) => p,
                None => pick_free_port()?,
            };
            let (priv_key, pub_key) = if let Some(pub_path) = &cfg.ssh_authorized_key {
                let priv_guess = pub_path.with_extension("");
                (priv_guess, pub_path.clone())
            } else {
                let key = temp_dir.join("id_ed25519");
                let status = Command::new("/usr/bin/ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(&key)
                    .status()
                    .context("run ssh-keygen for MCP ephemeral key")?;
                ensure!(status.success(), "ssh-keygen failed");
                (key.clone(), key.with_extension("pub"))
            };
            cmd.arg("--ssh")
                .arg("--ssh-port")
                .arg(port.to_string())
                .arg("--ssh-authorized-key")
                .arg(&pub_key);
            if let Some(overlay) = &cfg.dev_overlay {
                cmd.arg("--dev-overlay").arg(overlay);
            } else if let Ok(env_overlay) = std::env::var("ALUMINA_DEV_OVERLAY_DIR")
                && !env_overlay.is_empty()
            {
                cmd.arg("--dev-overlay").arg(env_overlay);
            }
            active_ssh_port = Some(port);
            active_ssh_key = Some(priv_key);
        }

        for extra in &cfg.extra_args {
            cmd.arg(extra);
        }
        if cfg.headless {
            cmd.args(["--run", "/sbin/launchd"]);
            cmd.env("ALUMINA_NO_DISPLAY", "1");
        }
        if let Some(home) = &cfg.home_dir {
            cmd.env("HOME", home);
        }

        let log_file_path = temp_dir.join("runtime.log");
        let log_file = fs::File::create(&log_file_path)?;
        let log_err = log_file.try_clone()?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn {}", self.runtime_bin.display()))?;
        let pid = child.id();

        let deadline = Instant::now() + Duration::from_secs_f64(wait_ready_s.clamp(5.0, 180.0));
        let mut status_val = None;
        while Instant::now() < deadline {
            if let Some(st) = child.try_wait()? {
                let tail = read_tail(&log_file_path, 2000);
                let _ = fs::remove_dir_all(&temp_dir);
                bail!(
                    "armv7-runtime exited prematurely ({st}) before control socket became ready.\n{tail}"
                );
            }
            if socket_path.exists() {
                if let Ok(st) = control_rpc(&socket_path, "status", json!({}), Duration::from_secs(3)) {
                    let has_frame = st.get("has_frame").and_then(Value::as_bool).unwrap_or(false);
                    if !wait_frame || has_frame {
                        status_val = Some(st);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(200));
        }

        let Some(status) = status_val else {
            let _ = child.kill();
            let _ = child.wait();
            let tail = read_tail(&log_file_path, 2000);
            let _ = fs::remove_dir_all(&temp_dir);
            bail!(
                "timed out waiting {}s for Alumina control socket (wait_frame={wait_frame}).\n{tail}",
                wait_ready_s
            );
        };

        let reported_log = cfg.log_file.clone().unwrap_or(log_file_path);
        self.sessions.insert(
            target_id.clone(),
            ManagedSession::new_managed(
                target_id.clone(),
                inst_label.clone(),
                child,
                socket_path.clone(),
                Some(temp_dir),
                Some(reported_log.clone()),
                active_ssh_port,
                active_ssh_key,
                cfg.gdb.clone(),
                cfg.usbmuxd_socket.clone(),
                Some(cfg.clone()),
            ),
        );
        if self.sessions.len() == 1 {
            self.default_instance_id = target_id.clone();
        }

        Ok(json!({
            "booted": true,
            "instance_id": target_id,
            "instance_name": inst_label,
            "pid": pid,
            "mode": if cfg.headless { "headless" } else { "gui" },
            "device": cfg.device,
            "ios": cfg.ios,
            "profile": cfg.profile,
            "background": cfg.background,
            "socket_path": socket_path.display().to_string(),
            "ssh_port": active_ssh_port,
            "gdb_addr": cfg.gdb,
            "usbmuxd_socket": cfg.usbmuxd_socket.as_ref().map(|p| p.display().to_string()),
            "log_file": reported_log.display().to_string(),
            "status": status,
        }))
    }

    fn call_tool(&mut self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "list_instances" => {
                let storage_dir = args
                    .get("storage_dir")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .or_else(|| {
                        args.get("home_dir")
                            .and_then(Value::as_str)
                            .map(|h| PathBuf::from(h).join("Library/Application Support/Alumina"))
                    });
                let snap = self.list_instances_snapshot(storage_dir.as_deref());
                Ok(text_result(&snap))
            }
            "boot" => {
                let instance_id = args
                    .get("instance_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_INSTANCE_ID)
                    .to_owned();
                let cfg = BootConfig {
                    instance_id,
                    instance_name: args
                        .get("instance_name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    profile: args
                        .get("profile")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    device: args
                        .get("device")
                        .and_then(Value::as_str)
                        .unwrap_or("iPod5,1")
                        .to_owned(),
                    ios: args
                        .get("ios")
                        .and_then(Value::as_str)
                        .unwrap_or("6.1.3")
                        .to_owned(),
                    headless: args.get("headless").and_then(Value::as_bool).unwrap_or(true),
                    background: args.get("background").and_then(Value::as_bool).unwrap_or(false),
                    ssh: args.get("ssh").and_then(Value::as_bool).unwrap_or(false),
                    ssh_port: args
                        .get("ssh_port")
                        .and_then(Value::as_u64)
                        .and_then(|n| u16::try_from(n).ok()),
                    ssh_authorized_key: args
                        .get("ssh_authorized_key")
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                    dev_overlay: args
                        .get("dev_overlay")
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                    home_dir: args
                        .get("home_dir")
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                    usbmuxd_socket: args
                        .get("usbmuxd_socket")
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                    gdb: args.get("gdb").and_then(Value::as_str).map(str::to_owned),
                    gdb_target: args
                        .get("gdb_target")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    log_file: args
                        .get("log_file")
                        .and_then(Value::as_str)
                        .map(PathBuf::from),
                    offline_baseband: args
                        .get("baseband_emulation")
                        .and_then(Value::as_bool)
                        .or_else(|| args.get("offline_baseband").and_then(Value::as_bool))
                        .unwrap_or(false),
                    hactivate: args.get("hactivate").and_then(Value::as_bool),
                    extra_args: args
                        .get("extra_args")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                let wait_ready_s = args.get("wait_ready_s").and_then(Value::as_f64).unwrap_or(60.0);
                let wait_frame = args.get("wait_frame").and_then(Value::as_bool).unwrap_or(false);
                let res = self.boot_instance(cfg, wait_ready_s, wait_frame)?;
                Ok(text_result(&res))
            }
            "stop" => {
                let timeout_s = args
                    .get("timeout_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(DEFAULT_STOP_TIMEOUT_S);
                let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
                let stop_all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
                if stop_all {
                    let keys: Vec<String> = self.sessions.keys().cloned().collect();
                    let mut results = serde_json::Map::new();
                    let mut any_err = false;
                    for key in keys {
                        if let Some(mut sess) = self.sessions.remove(&key) {
                            let outcome = sess.stop_child(timeout_s, force)?;
                            if (!outcome.exited && !sess.attached) || sess.attached {
                                self.sessions.insert(key.clone(), sess);
                            }
                            if outcome.state == StopState::TimedOut
                                || (outcome.managed && outcome.state == StopState::Unconfirmed)
                            {
                                any_err = true;
                            }
                            results.insert(key, outcome.to_json());
                        }
                    }
                    let payload = json!({
                        "all": true,
                        "results": results,
                    });
                    return Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&payload)?,
                        }],
                        "isError": any_err,
                    }));
                }
                let target_id = self.target_instance_id(args);
                if let Some(mut sess) = self.sessions.remove(&target_id) {
                    let outcome = sess.stop_child(timeout_s, force)?;
                    if !outcome.exited && !sess.attached {
                        // Still alive: keep tracking the managed child so future calls can retry or force-stop.
                        self.sessions.insert(target_id.clone(), sess);
                    } else if sess.attached {
                        self.sessions.insert(target_id.clone(), sess);
                    }
                    let mut payload = outcome.to_json();
                    payload["instance_id"] = Value::String(target_id);
                    if outcome.state == StopState::TimedOut
                        || (outcome.managed && outcome.state == StopState::Unconfirmed)
                    {
                        return Ok(json!({
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&payload)?,
                            }],
                            "isError": true,
                        }));
                    }
                    Ok(text_result(&payload))
                } else if target_id == DEFAULT_INSTANCE_ID
                    && let Some(sock) = &self.default_socket
                    && sock.exists()
                {
                    let rpc_ok = control_rpc(sock, "stop", json!({}), Duration::from_secs(5)).is_ok();
                    let outcome = StopOutcome {
                        state: StopState::Unconfirmed,
                        pid: None,
                        managed: false,
                        stop_requested: rpc_ok,
                        exited: false,
                        clean_exit: false,
                        exit_code: None,
                        signal: None,
                        timed_out: false,
                        forced_signal: None,
                        graceful_timeout_s: timeout_s.clamp(0.2, 120.0),
                        elapsed_ms: 0,
                        note: Some(
                            "attached session does not own the runtime process; stop RPC was requested but exit cannot be confirmed".into(),
                        ),
                    };
                    let mut payload = outcome.to_json();
                    payload["instance_id"] = Value::String(target_id);
                    Ok(text_result(&payload))
                } else {
                    let outcome = StopOutcome {
                        state: StopState::AlreadyStopped,
                        pid: None,
                        managed: true,
                        stop_requested: false,
                        exited: true,
                        clean_exit: true,
                        exit_code: None,
                        signal: None,
                        timed_out: false,
                        forced_signal: None,
                        graceful_timeout_s: timeout_s.clamp(0.2, 120.0),
                        elapsed_ms: 0,
                        note: Some(format!("no active instance {target_id:?}")),
                    };
                    let mut payload = outcome.to_json();
                    payload["instance_id"] = Value::String(target_id);
                    Ok(text_result(&payload))
                }
            }
            "reboot" => {
                let target_id = self.target_instance_id(args);
                let wait_ready_s = args.get("wait_ready_s").and_then(Value::as_f64).unwrap_or(60.0);
                let wait_frame = args.get("wait_frame").and_then(Value::as_bool).unwrap_or(false);
                let stop_timeout_s = args
                    .get("stop_timeout_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(DEFAULT_STOP_TIMEOUT_S);
                if let Some(sess) = self.sessions.get(&target_id)
                    && !sess.attached
                    && let Some(cfg) = sess.boot_config.clone()
                {
                    let mut old = self.sessions.remove(&target_id).unwrap();
                    let stop_outcome = match old.probe_child() {
                        ManagedChildState::QueryFailed { pid, error } => {
                            self.sessions.insert(target_id.clone(), old);
                            bail!(
                                "reboot aborted for instance {target_id:?}: failed to query managed runtime pid={pid:?} status ({error})"
                            );
                        }
                        ManagedChildState::Exited { pid, status } => {
                            let outcome = classify_exit_status(
                                status,
                                pid,
                                false,
                                false,
                                None,
                                stop_timeout_s,
                                0,
                            );
                            if !outcome.clean_exit {
                                self.sessions.insert(target_id.clone(), old);
                                bail!(
                                    "reboot aborted for instance {target_id:?}: managed runtime pid={pid} already exited abnormally (state={}, exit_code={:?}, signal={:?})",
                                    outcome.state.as_str(),
                                    outcome.exit_code,
                                    outcome.signal
                                );
                            }
                            old.reaped_status = None;
                            old.cleanup_managed_files();
                            outcome
                        }
                        ManagedChildState::NoInstance | ManagedChildState::Running(_) => {
                            let outcome = old.stop_child(stop_timeout_s, false)?;
                            if !outcome.clean_exit {
                                if !outcome.exited {
                                    self.sessions.insert(target_id.clone(), old);
                                }
                                bail!(
                                    "reboot aborted for instance {target_id:?}: managed runtime did not exit cleanly before restart (state={}, exit_code={:?}, signal={:?}, timed_out={})",
                                    outcome.state.as_str(),
                                    outcome.exit_code,
                                    outcome.signal,
                                    outcome.timed_out
                                );
                            }
                            outcome
                        }
                    };
                    let mut booted = self.boot_instance(cfg, wait_ready_s, wait_frame)?;
                    if let Some(obj) = booted.as_object_mut() {
                        obj.insert("previous_stop".into(), stop_outcome.to_json());
                    }
                    return Ok(text_result(&booted));
                }
                let sock = self.active_socket(&target_id)?;
                let rpc = control_rpc(&sock, "reboot", json!({}), Duration::from_secs(5))?;
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "reboot_requested": true,
                    "managed": false,
                    "state": "unconfirmed",
                    "rpc": rpc,
                    "note": "attached session requested in-process reboot via control socket; process lifecycle is externally managed",
                })))
            }
            "status" => {
                let target_id = self.target_instance_id(args);
                if let Some(sess) = self.sessions.get_mut(&target_id)
                    && !sess.attached
                {
                    match sess.probe_child() {
                        ManagedChildState::Running(_) => {}
                        ManagedChildState::NoInstance => {
                            return Ok(text_result(&json!({
                                "instance_id": target_id,
                                "running": false,
                                "state": "no_instance",
                                "runtime_bin": self.runtime_bin.display().to_string(),
                            })));
                        }
                        ManagedChildState::Exited { pid, status } => {
                            let out = classify_exit_status(
                                status,
                                pid,
                                false,
                                false,
                                None,
                                DEFAULT_STOP_TIMEOUT_S,
                                0,
                            );
                            return Ok(text_result(&json!({
                                "instance_id": target_id,
                                "running": false,
                                "state": out.state.as_str(),
                                "pid": pid,
                                "exit_code": out.exit_code,
                                "signal": out.signal,
                                "clean_exit": out.clean_exit,
                                "runtime_bin": self.runtime_bin.display().to_string(),
                            })));
                        }
                        ManagedChildState::QueryFailed { pid, error } => {
                            return Ok(text_result(&json!({
                                "instance_id": target_id,
                                "running": false,
                                "state": "query_failed",
                                "pid": pid,
                                "error": error,
                                "runtime_bin": self.runtime_bin.display().to_string(),
                            })));
                        }
                    }
                }
                let sock = match self.active_socket(&target_id) {
                    Ok(s) => s,
                    Err(_) => {
                        return Ok(text_result(&json!({
                            "instance_id": target_id,
                            "running": false,
                            "state": "no_instance",
                            "runtime_bin": self.runtime_bin.display().to_string(),
                        })));
                    }
                };
                match control_rpc(&sock, "status", json!({}), Duration::from_secs(5)) {
                    Ok(mut st) => {
                        st["mcp_instance_id"] = Value::String(target_id);
                        st["socket_path"] = Value::String(sock.display().to_string());
                        Ok(text_result(&st))
                    }
                    Err(e) => Ok(text_result(&json!({
                        "instance_id": target_id,
                        "running": false,
                        "socket_path": sock.display().to_string(),
                        "error": format!("{e:#}"),
                    }))),
                }
            }
            "screenshot" => {
                let target_id = self.target_instance_id(args);
                let sock = self.active_socket(&target_id)?;
                let save_path = args.get("save_path").and_then(Value::as_str);
                let include_image = args
                    .get("include_image")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let res = control_rpc(
                    &sock,
                    "screenshot",
                    json!({
                        "path": save_path,
                        "include_base64": include_image,
                    }),
                    Duration::from_secs(15),
                )?;
                let mut content = Vec::new();
                if include_image
                    && let Some(b64) = res.get("png_base64").and_then(Value::as_str)
                {
                    content.push(json!({
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png",
                    }));
                }
                let mut meta = res.clone();
                if let Some(obj) = meta.as_object_mut() {
                    obj.remove("png_base64");
                    obj.insert("instance_id".into(), Value::String(target_id));
                }
                content.push(json!({
                    "type": "text",
                    "text": serde_json::to_string_pretty(&meta)?,
                }));
                Ok(json!({ "content": content, "isError": false }))
            }
            "tap" | "long_press" | "swipe" | "type_text" | "button" | "logs" | "perf_snapshot"
            | "cellular_get" | "cellular_set" | "network_status"
            | "telephony_status" | "telephony_dial" | "telephony_answer" | "telephony_reject"
            | "telephony_hangup" | "telephony_mute" | "telephony_set_tone" | "telephony_send_sms" => {
                let target_id = self.target_instance_id(args);
                let sock = self.active_socket(&target_id)?;
                let mut res = control_rpc(&sock, name, args.clone(), Duration::from_secs(30))?;
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("instance_id".into(), Value::String(target_id));
                }
                Ok(text_result(&res))
            }
            "install_app" => {
                let target_id = self.target_instance_id(args);
                let app_path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .context("install_app requires string param 'path' (.app or .ipa)")?;
                let auto_reboot = args.get("auto_reboot").and_then(Value::as_bool).unwrap_or(false);
                let stop_timeout_s = args
                    .get("stop_timeout_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(DEFAULT_STOP_TIMEOUT_S);
                let wait_ready_s = args.get("wait_ready_s").and_then(Value::as_f64).unwrap_or(60.0);
                let wait_frame = args.get("wait_frame").and_then(Value::as_bool).unwrap_or(true);

                // Attached (--socket) sessions do not own the runtime process and cannot
                // guarantee clean shutdown / volume flush before writing user-volume.bin.
                if self.sessions.get(&target_id).is_some_and(|s| s.attached)
                    || (target_id == DEFAULT_INSTANCE_ID && self.default_socket.is_some())
                {
                    bail!(
                        "install_app (including auto_reboot={auto_reboot}) is rejected in --socket attach mode: attached client does not own the runtime lifecycle and cannot confirm clean process exit before writing the user volume; stop the runtime externally or use a managed alumina-mcp session"
                    );
                }

                let mut saved_boot: Option<BootConfig> = None;
                let mut stop_result = Value::Null;
                if let Some(mut existing) = self.sessions.remove(&target_id) {
                    match existing.probe_child() {
                        ManagedChildState::NoInstance => {
                            existing.cleanup_managed_files();
                        }
                        ManagedChildState::Running(_) => {
                            if auto_reboot {
                                let Some(cfg) = existing.boot_config.clone() else {
                                    self.sessions.insert(target_id.clone(), existing);
                                    bail!("cannot auto_reboot: missing boot configuration for instance {target_id:?}");
                                };
                                let outcome = existing.stop_child(stop_timeout_s, false)?;
                                if !outcome.clean_exit {
                                    if !outcome.exited {
                                        self.sessions.insert(target_id.clone(), existing);
                                    }
                                    bail!(
                                        "install_app auto_reboot aborted for instance {target_id:?} before writing user volume: managed runtime did not exit cleanly (state={}, exit_code={:?}, signal={:?}, timed_out={})",
                                        outcome.state.as_str(),
                                        outcome.exit_code,
                                        outcome.signal,
                                        outcome.timed_out
                                    );
                                }
                                stop_result = outcome.to_json();
                                saved_boot = Some(cfg);
                            } else {
                                self.sessions.insert(target_id.clone(), existing);
                                bail!(
                                    "cannot write user volume while instance {target_id:?} is running; stop first or pass auto_reboot=true"
                                );
                            }
                        }
                        ManagedChildState::Exited { pid, status } => {
                            let outcome = classify_exit_status(
                                status,
                                pid,
                                false,
                                false,
                                None,
                                stop_timeout_s,
                                0,
                            );
                            if !outcome.clean_exit {
                                self.sessions.insert(target_id.clone(), existing);
                                bail!(
                                    "install_app (auto_reboot={auto_reboot}) aborted for instance {target_id:?} before writing user volume: previous managed runtime pid={pid} already exited abnormally (state={}, exit_code={:?}, signal={:?}); call 'stop' to acknowledge and clear the failed session before modifying the volume",
                                    outcome.state.as_str(),
                                    outcome.exit_code,
                                    outcome.signal
                                );
                            }
                            if auto_reboot {
                                saved_boot = existing.boot_config.clone();
                            }
                            existing.reaped_status = None;
                            existing.cleanup_managed_files();
                            stop_result = outcome.to_json();
                        }
                        ManagedChildState::QueryFailed { pid, error } => {
                            self.sessions.insert(target_id.clone(), existing);
                            bail!(
                                "install_app (auto_reboot={auto_reboot}) aborted for instance {target_id:?} before writing user volume: failed to query managed runtime pid={pid:?} status ({error})"
                            );
                        }
                    }
                }
                let device = args
                    .get("device")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| saved_boot.as_ref().map(|b| b.device.clone()))
                    .unwrap_or_else(|| "iPod5,1".into());
                let ios = args
                    .get("ios")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| saved_boot.as_ref().map(|b| b.ios.clone()))
                    .unwrap_or_else(|| "6.1.3".into());
                let profile = args
                    .get("profile")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| saved_boot.as_ref().and_then(|b| b.profile.clone()));
                let home_dir = args
                    .get("home_dir")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .or_else(|| saved_boot.as_ref().and_then(|b| b.home_dir.clone()));

                let flag = if Path::new(app_path).is_dir() {
                    "--install-app"
                } else {
                    "--install-ipa"
                };
                let mut cmd = Command::new(&self.runtime_bin);
                cmd.args(["--device", &device, "--ios", &ios]);
                if let Some(prof) = &profile {
                    cmd.args(["--profile", prof]);
                }
                cmd.args([flag, app_path]);
                if let Some(home) = &home_dir {
                    cmd.env("HOME", home);
                }
                let output = cmd
                    .output()
                    .with_context(|| format!("run {} {flag} {app_path}", self.runtime_bin.display()))?;
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                if !output.status.success() {
                    bail!("install_app failed (exit {:?}): {stderr}", output.status.code());
                }
                let mut rebooted = Value::Null;
                if let Some(cfg) = saved_boot {
                    rebooted = self.boot_instance(cfg, wait_ready_s, wait_frame)?;
                }
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "installed": true,
                    "flag": flag,
                    "path": app_path,
                    "profile": profile,
                    "stdout": stdout,
                    "stderr": stderr,
                    "stop_result": stop_result,
                    "rebooted": rebooted,
                })))
            }
            "launch_app" => {
                let target_id = self.target_instance_id(args);
                let (port, key) = self.active_ssh(&target_id)?;
                let url = args.get("url").and_then(Value::as_str);
                let bundle_id = args.get("bundle_id").and_then(Value::as_str);
                let target_url = if let Some(u) = url {
                    u.to_owned()
                } else if let Some(bid) = bundle_id {
                    resolve_bundle_url(port, &key, bid)?
                } else {
                    bail!("launch_app requires either 'url' or 'bundle_id'");
                };
                let escaped = shell_single_quote(&target_url);
                let (rc, stdout, stderr) = run_ssh_exec(port, &key, &format!("/usr/bin/uiopen {escaped}"), 20)?;
                ensure!(rc == 0, "uiopen {target_url} failed (rc={rc}): {stderr}");
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "launched": true,
                    "url": target_url,
                    "bundle_id": bundle_id,
                    "exit_code": rc,
                    "stdout": stdout,
                    "stderr": stderr,
                })))
            }
            "exec" => {
                let target_id = self.target_instance_id(args);
                let command = args
                    .get("command")
                    .and_then(Value::as_str)
                    .context("exec requires string param 'command'")?;
                let timeout_s = args.get("timeout_s").and_then(Value::as_u64).unwrap_or(30).clamp(1, 300);
                let (port, key) = self.active_ssh(&target_id)?;
                let (rc, stdout, stderr) = run_ssh_exec(port, &key, command, timeout_s)?;
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "exit_code": rc,
                    "stdout": stdout,
                    "stderr": stderr,
                })))
            }
            "push_file" => {
                let target_id = self.target_instance_id(args);
                let local = args
                    .get("local_path")
                    .and_then(Value::as_str)
                    .context("push_file requires 'local_path'")?;
                let remote = args
                    .get("remote_path")
                    .and_then(Value::as_str)
                    .context("push_file requires 'remote_path'")?;
                let (port, key) = self.active_ssh(&target_id)?;
                let bytes = fs::read(local).with_context(|| format!("read {local}"))?;
                let sha = hex_lower(&Sha256::digest(&bytes));
                let out = Command::new("/usr/bin/scp")
                    .args([
                        "-O",
                        "-i",
                        key.to_str().context("non-UTF8 key path")?,
                        "-o",
                        "StrictHostKeyChecking=no",
                        "-o",
                        "UserKnownHostsFile=/dev/null",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "LogLevel=ERROR",
                        "-P",
                        &port.to_string(),
                        local,
                        &format!("root@127.0.0.1:{remote}"),
                    ])
                    .output()
                    .context("run scp upload")?;
                ensure!(
                    out.status.success(),
                    "scp push_file failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "pushed": true,
                    "local_path": local,
                    "remote_path": remote,
                    "bytes": bytes.len(),
                    "sha256": sha,
                })))
            }
            "pull_file" => {
                let target_id = self.target_instance_id(args);
                let remote = args
                    .get("remote_path")
                    .and_then(Value::as_str)
                    .context("pull_file requires 'remote_path'")?;
                let local = args
                    .get("local_path")
                    .and_then(Value::as_str)
                    .context("pull_file requires 'local_path'")?;
                let (port, key) = self.active_ssh(&target_id)?;
                if let Some(parent) = Path::new(local).parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                let out = Command::new("/usr/bin/scp")
                    .args([
                        "-O",
                        "-i",
                        key.to_str().context("non-UTF8 key path")?,
                        "-o",
                        "StrictHostKeyChecking=no",
                        "-o",
                        "UserKnownHostsFile=/dev/null",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "LogLevel=ERROR",
                        "-P",
                        &port.to_string(),
                        &format!("root@127.0.0.1:{remote}"),
                        local,
                    ])
                    .output()
                    .context("run scp download")?;
                ensure!(
                    out.status.success(),
                    "scp pull_file failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                let bytes = fs::read(local).with_context(|| format!("read downloaded {local}"))?;
                let sha = hex_lower(&Sha256::digest(&bytes));
                Ok(text_result(&json!({
                    "instance_id": target_id,
                    "pulled": true,
                    "remote_path": remote,
                    "local_path": local,
                    "bytes": bytes.len(),
                    "sha256": sha,
                })))
            }
            other => bail!("unknown MCP tool {other:?}"),
        }
    }
}

fn text_result(val: &Value) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string()),
        }],
        "isError": false,
    })
}

fn control_rpc(sock: &Path, method: &str, params: Value, timeout: Duration) -> Result<Value> {
    let mut stream = UnixStream::connect(sock)
        .with_context(|| format!("connect control socket {}", sock.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut req = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    }))?;
    req.push(b'\n');
    stream.write_all(&req)?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    ensure!(n > 0, "control socket closed without reply for {method}");
    let resp: Value = serde_json::from_str(line.trim()).context("parse control socket JSON reply")?;
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("control socket error");
        bail!("{msg}");
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

fn run_ssh_exec(port: u16, key: &Path, command: &str, timeout_s: u64) -> Result<(i32, String, String)> {
    let out = Command::new("/usr/bin/ssh")
        .args([
            "-i",
            key.to_str().context("non-UTF8 key path")?,
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "BatchMode=yes",
            "-o",
            &format!("ConnectTimeout={}", timeout_s.min(30)),
            "-o",
            "LogLevel=ERROR",
            "-p",
            &port.to_string(),
            "root@127.0.0.1",
            command,
        ])
        .output()
        .context("run ssh exec")?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn resolve_bundle_url(port: u16, key: &Path, bundle_id: &str) -> Result<String> {
    let known = match bundle_id {
        "com.apple.mobilesafari" => Some("http://about:blank"),
        "com.apple.Maps" => Some("maps://"),
        "com.apple.Preferences" => Some("prefs:root=General"),
        "com.apple.MobileSMS" => Some("sms://"),
        "com.apple.mobilemail" => Some("mailto:"),
        "com.apple.mobilenotes" => Some("mobilenotes://"),
        "com.apple.Music" => Some("music://"),
        "com.apple.stocks" => Some("stocks://"),
        "com.apple.weather" => Some("weather://"),
        "com.apple.mobilephone" => Some("tel://"),
        "com.apple.Passbook" => Some("shoebox://"),
        "com.apple.gamecenter" => Some("gamecenter://"),
        _ => None,
    };
    if let Some(u) = known {
        return Ok(u.to_owned());
    }
    // Check installed user apps' Info.plist for a declared CFBundleURLSchemes entry.
    let bid_q = shell_single_quote(bundle_id);
    let probe = format!(
        "for p in /private/var/mobile/Applications/*/*.app/Info.plist /Applications/*.app/Info.plist; do \
         [ -f \"$p\" ] && grep -q {bid_q} \"$p\" 2>/dev/null && cat \"$p\" && break; done"
    );
    let (rc, stdout, _) = run_ssh_exec(port, key, &probe, 15)?;
    if rc == 0 && !stdout.is_empty() {
        if let Some(scheme) = extract_first_xml_url_scheme(&stdout) {
            return Ok(format!("{scheme}://"));
        }
    }
    bail!(
        "no URL scheme found for bundle_id {bundle_id:?}; pass an explicit 'url' (or declare CFBundleURLSchemes in Info.plist, or tap its SpringBoard icon)"
    )
}

fn extract_first_xml_url_scheme(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .ok()?;
    for node in doc.descendants() {
        if node.has_tag_name("key") && node.text().map(str::trim) == Some("CFBundleURLSchemes") {
            let mut sib = node.next_sibling();
            while let Some(n) = sib {
                if n.is_element() {
                    if n.has_tag_name("array") {
                        for item in n.children().filter(|c| c.has_tag_name("string")) {
                            if let Some(s) = item.text().map(str::trim).filter(|s| !s.is_empty()) {
                                return Some(s.to_owned());
                            }
                        }
                    }
                    break;
                }
                sib = n.next_sibling();
            }
        }
    }
    None
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn pick_free_port() -> Result<u16> {
    let l = TcpListener::bind("127.0.0.1:0").context("allocate ephemeral localhost port")?;
    Ok(l.local_addr()?.port())
}

fn read_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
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

fn resolve_runtime_bin(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    if let Ok(env) = std::env::var("ALUMINA_RUNTIME_BIN")
        && !env.is_empty()
    {
        return PathBuf::from(env);
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name("armv7-runtime");
        if sibling.is_file() {
            return sibling;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let app = PathBuf::from(home).join("Applications/Alumina.app/Contents/MacOS/armv7-runtime");
        if app.is_file() {
            return app;
        }
    }
    PathBuf::from("armv7-runtime")
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_instances",
            "description": "List all Alumina instances managed or attached in this MCP server (plus optional lock-verified registry entries under storage_dir/home_dir) with Device, iOS, Profile, Instance Name, State, PID, ports, sockets, and log paths.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "storage_dir": { "type": "string", "description": "Optional Alumina storage directory to also scan for sibling registered instances." },
                    "home_dir": { "type": "string", "description": "Optional isolated HOME directory whose Library/Application Support/Alumina/instances registry should also be scanned." }
                }
            }
        },
        {
            "name": "boot",
            "description": "Boot an Alumina iOS instance (visible GUI window or headless) with isolated --control-socket, optional --profile, --instance, --usbmuxd, --gdb, --log-file, and OpenSSH dev overlay. Pass distinct instance_id values to run 2+ instances in parallel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Logical instance key for multi-instance orchestration (default 'default'). Distinct IDs run in parallel without stopping siblings." },
                    "instance_name": { "type": "string", "description": "Human-readable instance display name." },
                    "profile": { "type": "string", "description": "Explicit managed profile ID (--profile) so sibling instances use independent data volumes." },
                    "device": { "type": "string", "description": "Guest device model (default iPod5,1, e.g. iPhone4,1, iPhone5,1, iPod5,1)" },
                    "ios": { "type": "string", "description": "Guest iOS version (default 6.1.3)" },
                    "headless": { "type": "boolean", "description": "Run headless via --run /sbin/launchd (true) or open a visible GUI window (false). Default: true." },
                    "background": { "type": "boolean", "description": "Pass --background to scale background JIT/translator workers conservatively while a foreground instance runs." },
                    "ssh": { "type": "boolean", "description": "Enable isolated in-memory OpenSSH dev overlay for exec/push_file/pull_file/launch_app. Default: false." },
                    "ssh_port": { "type": "integer", "description": "Optional localhost TCP port for SSH (default: ephemeral free port when ssh=true)." },
                    "ssh_authorized_key": { "type": "string", "description": "Optional public key path (default: auto-generated ephemeral Ed25519 key)." },
                    "dev_overlay": { "type": "string", "description": "Optional directory containing openssh.tar.gz / openssl.tar.gz / freeze.tar.gz." },
                    "home_dir": { "type": "string", "description": "Optional isolated HOME directory so tests never touch user volumes." },
                    "usbmuxd_socket": { "type": "string", "description": "Optional isolated virtual usbmuxd Unix socket path (--usbmuxd)." },
                    "gdb": { "type": "string", "description": "Optional GDB RSP listen address [HOST:]PORT (--gdb)." },
                    "gdb_target": { "type": "string", "description": "Optional GDB process substring filter (--gdb-target)." },
                    "log_file": { "type": "string", "description": "Optional isolated log file path (--log-file)." },
                    "baseband_emulation": { "type": "boolean", "description": "Enable virtual baseband emulation (legacy alias: offline_baseband)." },
                    "offline_baseband": { "type": "boolean", "description": "Legacy alias for baseband_emulation." },
                    "hactivate": { "type": "boolean", "description": "Explicitly pass --hactivate (true) or --no-hactivate (false)." },
                    "extra_args": { "type": "array", "items": { "type": "string" }, "description": "Additional CLI arguments for armv7-runtime." },
                    "wait_ready_s": { "type": "number", "description": "Seconds to wait for control socket readiness (default 60)." },
                    "wait_frame": { "type": "boolean", "description": "Wait until the first framebuffer is rendered before returning (default false)." }
                }
            }
        },
        {
            "name": "stop",
            "description": "Cleanly stop one running Alumina instance (by instance_id, default 'default') or all managed instances (all=true), saving user volume and JIT cache without disturbing sibling instances.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "all": { "type": "boolean", "description": "Stop all managed instances tracked by this server (default false)." },
                    "timeout_s": { "type": "number", "description": "Graceful stop timeout in seconds (default 30)." },
                    "force": { "type": "boolean", "description": "If graceful timeout expires on a managed instance, send SIGTERM/SIGKILL and report terminated_by_signal (default false)." }
                }
            }
        },
        {
            "name": "reboot",
            "description": "Cleanly reboot the target Alumina instance (by instance_id) using its same device, profile, and options without disturbing sibling instances.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "wait_ready_s": { "type": "number", "description": "Seconds to wait after reboot (default 60)." },
                    "wait_frame": { "type": "boolean", "description": "Wait for first rendered frame after reboot (default false)." },
                    "stop_timeout_s": { "type": "number", "description": "Graceful stop timeout before relaunching (default 30)." }
                }
            }
        },
        {
            "name": "status",
            "description": "Query target instance status (running, pid, mode gui/headless, device, iOS/build, profile, instance_name, screen size, frame sequence, asleep, ssh_port, bg_workers, uptime).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." }
                }
            }
        },
        {
            "name": "screenshot",
            "description": "Capture the target instance's guest framebuffer as a PNG image (returns MCP image content block plus metadata, optionally saving to disk).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "save_path": { "type": "string", "description": "Optional host file path to save the PNG." },
                    "include_image": { "type": "boolean", "description": "Include base64 PNG image block in MCP response (default true)." }
                }
            }
        },
        {
            "name": "tap",
            "description": "Tap the target instance's guest screen at logical UIKit points (e.g. 320x568 on 4-inch, 320x480 on 3.5-inch).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "hold_ms": { "type": "integer", "description": "Touch hold duration in ms (default 80)." }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "long_press",
            "description": "Press and hold on the target instance's guest screen at logical UIKit points.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "duration_ms": { "type": "integer", "description": "Hold duration in ms (default 800)." }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "swipe",
            "description": "Swipe smoothly between two logical UIKit point coordinates on the target instance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "x1": { "type": "number" },
                    "y1": { "type": "number" },
                    "x2": { "type": "number" },
                    "y2": { "type": "number" },
                    "duration_ms": { "type": "integer", "description": "Total swipe duration in ms (default 300)." },
                    "steps": { "type": "integer", "description": "Interpolation steps (default auto)." }
                },
                "required": ["x1", "y1", "x2", "y2"]
            }
        },
        {
            "name": "type_text",
            "description": "Type text into the focused guest input field of the target instance via native /dev/tlinput keyboard events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "text": { "type": "string" },
                    "delay_ms": { "type": "integer", "description": "Per-character pacing in ms (default 35)." }
                },
                "required": ["text"]
            }
        },
        {
            "name": "button",
            "description": "Press a hardware button on the target instance (home, lock/power/sleep/wake).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "name": { "type": "string", "enum": ["home", "lock", "power", "sleep", "wake"] },
                    "hold_ms": { "type": "integer", "description": "Press duration in ms (default 120)." }
                },
                "required": ["name"]
            }
        },
        {
            "name": "install_app",
            "description": "Install an ARMv7 .app directory or .ipa archive into the target instance/profile's persistent user volume (rejected in --socket attach mode; requires stopped guest or auto_reboot=true on a managed session).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "path": { "type": "string", "description": "Host path to .app bundle directory or .ipa archive." },
                    "device": { "type": "string" },
                    "ios": { "type": "string" },
                    "profile": { "type": "string", "description": "Optional explicit managed profile ID (--profile)." },
                    "home_dir": { "type": "string" },
                    "auto_reboot": { "type": "boolean", "description": "If managed guest is running, confirm clean exit -> install -> reboot automatically (default false)." },
                    "stop_timeout_s": { "type": "number", "description": "Graceful stop timeout before writing volume when auto_reboot=true (default 30)." },
                    "wait_ready_s": { "type": "number", "description": "Seconds to wait after auto_reboot (default 60)." },
                    "wait_frame": { "type": "boolean", "description": "Wait for first rendered frame after auto_reboot (default true)." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "launch_app",
            "description": "Launch an app inside the target running instance via URL scheme or bundle ID (requires SSH dev overlay enabled).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "bundle_id": { "type": "string", "description": "App bundle identifier (e.g. dev.alumina.hello, com.apple.mobilesafari)." },
                    "url": { "type": "string", "description": "Explicit URL to open via uiopen (e.g. aluminahello://, maps://, prefs:root=General)." }
                }
            }
        },
        {
            "name": "exec",
            "description": "Execute a shell command inside the target instance over SSH (requires ssh=true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "command": { "type": "string" },
                    "timeout_s": { "type": "integer", "description": "Connect/command timeout in seconds (default 30)." }
                },
                "required": ["command"]
            }
        },
        {
            "name": "push_file",
            "description": "Upload a local host file into the target instance via SCP (requires ssh=true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "local_path": { "type": "string" },
                    "remote_path": { "type": "string" }
                },
                "required": ["local_path", "remote_path"]
            }
        },
        {
            "name": "pull_file",
            "description": "Download a file from the target instance to the host via SCP (requires ssh=true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "remote_path": { "type": "string" },
                    "local_path": { "type": "string" }
                },
                "required": ["remote_path", "local_path"]
            }
        },
        {
            "name": "logs",
            "description": "Read buffered guest console logs from the target instance's control socket.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "limit": { "type": "integer", "description": "Max lines to return (default 200)." },
                    "since_seq": { "type": "integer", "description": "Return lines with seq >= since_seq." },
                    "filter": { "type": "string", "description": "Optional substring filter." }
                }
            }
        },
        {
            "name": "perf_snapshot",
            "description": "Read live guest performance telemetry from the target instance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." }
                }
            }
        },
        {
            "name": "cellular_get",
            "description": "Read live cellular data plane status (pdp_ip0), simulated PS attach state, APN, RAT shaping, and TX/RX counters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." }
                }
            }
        },
        {
            "name": "cellular_set",
            "description": "Live-update cellular data settings (enabled, data_roaming, apn, registration, rat, downlink_kbps, uplink_kbps, latency_ms, shaping_enabled, reset_telemetry).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." },
                    "enabled": { "type": "boolean" },
                    "data_roaming": { "type": "boolean" },
                    "apn": { "type": "string" },
                    "registration": { "type": "string", "enum": ["registered", "searching", "no_service", "roaming"] },
                    "rat": { "type": "string", "enum": ["gsm", "gprs", "edge", "umts", "hspa", "cdma", "lte"] },
                    "downlink_kbps": { "type": ["integer", "null"] },
                    "uplink_kbps": { "type": ["integer", "null"] },
                    "latency_ms": { "type": ["integer", "null"] },
                    "shaping_enabled": { "type": "boolean" },
                    "reset_telemetry": { "type": "boolean" }
                }
            }
        },
        {
            "name": "network_status",
            "description": "Read unified Wi-Fi (en0) vs Cellular (pdp_ip0) active transport, failover count, and real socket byte telemetry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." }
                }
            }
        },
        {
            "name": "telephony_status",
            "description": "Read local simulated inter-instance Voice & SMS status (virtual number, peers, active call, bidirectional synthetic PCM audio telemetry, call/SMS history). Strictly local simulated instances only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string", "description": "Target instance ID (default 'default')." }
                }
            }
        },
        {
            "name": "telephony_dial",
            "description": "Dial another local simulated Alumina instance by its virtual number (e.g. '5550102'). Never dials real phone numbers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "number": { "type": "string", "description": "Target local simulated virtual number." },
                    "tone_hz": { "type": "number", "description": "Optional synthetic TX PCM sine-wave frequency (200..2000 Hz)." }
                },
                "required": ["number"]
            }
        },
        {
            "name": "telephony_answer",
            "description": "Answer an incoming local simulated call and start bidirectional synthetic 8 kHz PCM audio streaming (no host mic/speaker).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "call_id": { "type": "integer" },
                    "tone_hz": { "type": "number" }
                }
            }
        },
        {
            "name": "telephony_reject",
            "description": "Reject an incoming ringing local simulated call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "call_id": { "type": "integer" }
                }
            }
        },
        {
            "name": "telephony_hangup",
            "description": "Hang up an active, dialing, alerting, or incoming local simulated call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "call_id": { "type": "integer" }
                }
            }
        },
        {
            "name": "telephony_mute",
            "description": "Mute or unmute the synthetic TX PCM audio stream during a local simulated call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "muted": { "type": "boolean" }
                },
                "required": ["muted"]
            }
        },
        {
            "name": "telephony_set_tone",
            "description": "Set the synthetic TX PCM sine-wave tone frequency (200..2000 Hz) for local voice audio verification.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "tone_hz": { "type": "number" }
                },
                "required": ["tone_hz"]
            }
        },
        {
            "name": "telephony_send_sms",
            "description": "Send a local simulated SMS (ASCII GSM-7 or Unicode/Chinese UCS-2) to another local Alumina instance over the local telephony bus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_id": { "type": "string" },
                    "number": { "type": "string", "description": "Target local simulated virtual number." },
                    "text": { "type": "string", "description": "SMS body text." }
                },
                "required": ["number", "text"]
            }
        }
    ])
}

fn handle_mcp_request(server: &mut Server, line: &str) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("parse error: {e}") }
            }));
        }
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications have no "id" and must not receive a JSON-RPC response.
    if id.is_none() {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            let negotiated = match client_ver {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => client_ver,
                _ => "2024-11-05",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    }
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        })),
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": "tools/call missing tool 'name'" }
                }));
            };
            let tool_args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let res = match server.call_tool(tool_name, &tool_args) {
                Ok(ok) => ok,
                Err(e) => json!({
                    "content": [{ "type": "text", "text": format!("{e:#}") }],
                    "isError": true
                }),
            };
            Some(json!({ "jsonrpc": "2.0", "id": id, "result": res }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        })),
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut runtime_bin: Option<PathBuf> = None;
    let mut attach_socket: Option<PathBuf> = std::env::var_os("ALUMINA_CONTROL_SOCKET").map(PathBuf::from);
    let mut ssh_port: Option<u16> = std::env::var("ALUMINA_SSH_PORT").ok().and_then(|s| s.parse().ok());
    let mut ssh_key: Option<PathBuf> = std::env::var_os("ALUMINA_SSH_KEY").map(PathBuf::from);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runtime" => {
                runtime_bin = Some(PathBuf::from(args.next().context("--runtime needs a path")?));
            }
            "--socket" | "--control-socket" => {
                attach_socket = Some(PathBuf::from(args.next().context("--socket needs a path")?));
            }
            "--ssh-port" => {
                ssh_port = Some(args.next().context("--ssh-port needs a port")?.parse()?);
            }
            "--ssh-key" => {
                ssh_key = Some(PathBuf::from(args.next().context("--ssh-key needs a key path")?));
            }
            "--help" | "-h" => {
                println!(
                    "alumina-mcp [--runtime PATH] [--socket PATH.sock] [--ssh-port PORT] [--ssh-key PRIVKEY]\nStandard stdio Model Context Protocol (MCP) server for controlling Alumina (GUI or headless)."
                );
                return Ok(());
            }
            other => bail!("unknown option {other}"),
        }
    }

    let mut server = Server::new(resolve_runtime_bin(runtime_bin), attach_socket, ssh_port, ssh_key);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reply) = handle_mcp_request(&mut server, trimmed) {
            let mut bytes = serde_json::to_vec(&reply)?;
            bytes.push(b'\n');
            writer.write_all(&bytes)?;
            writer.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn mcp_initialize_and_tools_list_cover_all_18_tools() {
        let mut srv = Server::new(PathBuf::from("/nonexistent"), None, None, None);
        let init = handle_mcp_request(
            &mut srv,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "alumina-mcp");

        // Notification produces no reply.
        assert!(handle_mcp_request(&mut srv, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());

        let list = handle_mcp_request(&mut srv, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for expected in [
            "list_instances", "boot", "stop", "reboot", "status",
            "screenshot", "tap", "long_press", "swipe", "type_text", "button",
            "install_app", "launch_app", "exec", "push_file", "pull_file", "logs", "perf_snapshot",
            "cellular_get", "cellular_set", "network_status",
            "telephony_status", "telephony_dial", "telephony_answer", "telephony_reject",
            "telephony_hangup", "telephony_mute", "telephony_set_tone", "telephony_send_sms",
        ] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
        assert_eq!(names.len(), 29);
    }

    #[test]
    fn parses_url_scheme_from_xml_info_plist_with_dtd() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.alumina.hello</string>
  <key>CFBundleURLTypes</key><array><dict>
    <key>CFBundleURLSchemes</key><array><string>aluminahello</string></array>
  </dict></array>
</dict></plist>"#;
        assert_eq!(extract_first_xml_url_scheme(xml).as_deref(), Some("aluminahello"));
    }

    fn spawn_mock_control_socket(
        sock_path: &Path,
        on_stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> (Arc<std::sync::atomic::AtomicBool>, thread::JoinHandle<()>) {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::Ordering;
        let _ = fs::remove_file(sock_path);
        let listener = UnixListener::bind(sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sd = shutdown.clone();
        let handle = thread::spawn(move || {
            while !sd.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut writer = stream.try_clone().unwrap();
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) > 0 {
                            let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                            let id = req.get("id").cloned().unwrap_or(json!(1));
                            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                            if method == "stop" {
                                on_stop.store(true, Ordering::Release);
                            }
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "ok": true, "stopping": method == "stop" }
                            });
                            let mut out = serde_json::to_vec(&resp).unwrap();
                            out.push(b'\n');
                            let _ = writer.write_all(&out);
                            let _ = writer.flush();
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (shutdown, handle)
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let mut r = [0u8; 4];
        let _ = getrandom::fill(&mut r);
        let hex: String = r.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("alumina-mcp-unit-{tag}-{hex}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn dummy_boot_cfg() -> BootConfig {
        BootConfig {
            instance_id: DEFAULT_INSTANCE_ID.into(),
            instance_name: Some("Default Test".into()),
            profile: None,
            device: "iPod5,1".into(),
            ios: "6.1.3".into(),
            headless: true,
            background: false,
            ssh: false,
            ssh_port: None,
            ssh_authorized_key: None,
            dev_overlay: None,
            home_dir: None,
            usbmuxd_socket: None,
            gdb: None,
            gdb_target: None,
            log_file: None,
            offline_baseband: false,
            hactivate: None,
            extra_args: Vec::new(),
        }
    }

    fn insert_managed(srv: &mut Server, id: &str, child: Child, sock: PathBuf, cfg: BootConfig) {
        let name = cfg.instance_name.clone().unwrap_or_else(|| id.to_owned());
        srv.sessions.insert(
            id.to_owned(),
            ManagedSession::new_managed(
                id.to_owned(),
                name,
                child,
                sock,
                None,
                None,
                cfg.ssh_port,
                None,
                cfg.gdb.clone(),
                cfg.usbmuxd_socket.clone(),
                Some(cfg),
            ),
        );
    }

    #[test]
    fn stop_managed_clean_exit_reports_exited_cleanly() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp_test_dir("clean");
        let sock = dir.join("control.sock");
        let marker = dir.join("stop.flag");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (sd, handle) = spawn_mock_control_socket(&sock, stop_flag.clone());

        // Child exits 0 as soon as stop_flag flips (polled via marker written by helper thread).
        let marker_bg = marker.clone();
        let stop_bg = stop_flag.clone();
        let notifier = thread::spawn(move || {
            for _ in 0..200 {
                if stop_bg.load(Ordering::Acquire) {
                    let _ = fs::write(&marker_bg, b"stop");
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        let child = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("while [ ! -f '{}' ]; do sleep 0.02; done; exit 0", marker.display()),
            ])
            .spawn()
            .unwrap();
        let pid = child.id();

        let mut srv = Server::new(PathBuf::from("/nonexistent"), None, None, None);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child, sock.clone(), dummy_boot_cfg());

        let res = srv.call_tool("stop", &json!({ "timeout_s": 5.0 })).unwrap();
        assert_eq!(res["isError"], false);
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["state"], "exited_cleanly");
        assert_eq!(body["exit_code"], 0);
        assert_eq!(body["signal"], Value::Null);
        assert_eq!(body["exited"], true);
        assert_eq!(body["clean_exit"], true);
        assert_eq!(body["stopped"], true);
        assert_eq!(body["stop_requested"], true);
        assert_eq!(body["pid"], pid);

        sd.store(true, Ordering::Release);
        let _ = handle.join();
        let _ = notifier.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_managed_nonzero_exit_aborts_auto_reboot_install_and_reboot() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp_test_dir("nonzero");
        let sock = dir.join("control.sock");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (sd, handle) = spawn_mock_control_socket(&sock, stop_flag);

        // Child exits 7 immediately on launch/after short delay -> not a clean exit.
        let child = Command::new("/bin/sh")
            .args(["-c", "sleep 0.1; exit 7"])
            .spawn()
            .unwrap();
        let mut srv = Server::new(PathBuf::from("/nonexistent-runtime"), None, None, None);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child, sock.clone(), dummy_boot_cfg());

        // install_app(auto_reboot=true) MUST abort before touching the volume or running runtime_bin.
        let err = srv
            .call_tool(
                "install_app",
                &json!({ "path": "/tmp/fake.app", "auto_reboot": true, "stop_timeout_s": 3.0 }),
            )
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("exited_nonzero"), "unexpected error: {msg}");
        assert!(msg.contains("Some(7)"), "unexpected error: {msg}");

        // Same verification for reboot.
        let child2 = Command::new("/bin/sh")
            .args(["-c", "sleep 0.1; exit 9"])
            .spawn()
            .unwrap();
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child2, sock.clone(), dummy_boot_cfg());
        let err2 = srv
            .call_tool("reboot", &json!({ "stop_timeout_s": 3.0 }))
            .unwrap_err();
        let msg2 = format!("{err2:#}");
        assert!(msg2.contains("exited_nonzero"), "unexpected error: {msg2}");
        assert!(msg2.contains("Some(9)"), "unexpected error: {msg2}");

        sd.store(true, Ordering::Release);
        let _ = handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_managed_timeout_preserves_child_and_force_reports_signal() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp_test_dir("timeout");
        let sock = dir.join("control.sock");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (sd, handle) = spawn_mock_control_socket(&sock, stop_flag);

        // Child ignores stop RPC and keeps sleeping.
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id();

        let mut srv = Server::new(PathBuf::from("/nonexistent-runtime"), None, None, None);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child, sock.clone(), dummy_boot_cfg());

        // 1. Default force=false: MUST report timed_out, stopped=false, clean_exit=false, isError=true, and keep child alive.
        let res = srv
            .call_tool("stop", &json!({ "timeout_s": 0.25, "force": false }))
            .unwrap();
        assert_eq!(res["isError"], true);
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["state"], "timed_out");
        assert_eq!(body["timed_out"], true);
        assert_eq!(body["exited"], false);
        assert_eq!(body["clean_exit"], false);
        assert_eq!(body["stopped"], false);
        assert_eq!(body["pid"], pid);
        assert!(
            matches!(srv.sessions.get_mut(DEFAULT_INSTANCE_ID).unwrap().probe_child(), ManagedChildState::Running(_)),
            "timed-out child must remain tracked as Running"
        );

        // 2. auto_reboot install while timed out MUST abort without writing volume.
        let err = srv
            .call_tool(
                "install_app",
                &json!({ "path": "/tmp/fake.app", "auto_reboot": true, "stop_timeout_s": 0.25 }),
            )
            .unwrap_err();
        assert!(format!("{err:#}").contains("timed_out"), "unexpected error: {err:#}");
        assert!(matches!(
            srv.sessions.get_mut(DEFAULT_INSTANCE_ID).unwrap().probe_child(),
            ManagedChildState::Running(_)
        ));

        // 3. Explicit force=true: sends SIGTERM and reports terminated_by_signal (clean_exit=false).
        let res_force = srv
            .call_tool("stop", &json!({ "timeout_s": 0.25, "force": true }))
            .unwrap();
        assert_eq!(res_force["isError"], false);
        let fbody: Value = serde_json::from_str(res_force["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(fbody["state"], "terminated_by_signal");
        assert_eq!(fbody["exited"], true);
        assert_eq!(fbody["stopped"], true);
        assert_eq!(fbody["clean_exit"], false);
        assert_eq!(fbody["exit_code"], Value::Null);
        assert_eq!(fbody["signal"], libc::SIGTERM);
        assert_eq!(fbody["forced_signal"], "SIGTERM");

        sd.store(true, Ordering::Release);
        let _ = handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_mode_rejects_install_app_and_reports_unconfirmed_stop_without_killing_host() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp_test_dir("attach");
        let sock = dir.join("control.sock");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (sd, handle) = spawn_mock_control_socket(&sock, stop_flag.clone());

        {
            let mut srv = Server::new(PathBuf::from("/nonexistent"), Some(sock.clone()), None, None);

            // Attach mode MUST reject install_app both with and without auto_reboot.
            let err1 = srv
                .call_tool("install_app", &json!({ "path": "/tmp/fake.app", "auto_reboot": true }))
                .unwrap_err();
            assert!(format!("{err1:#}").contains("attach mode"), "unexpected error: {err1:#}");

            let err2 = srv
                .call_tool("install_app", &json!({ "path": "/tmp/fake.app", "auto_reboot": false }))
                .unwrap_err();
            assert!(format!("{err2:#}").contains("attach mode"), "unexpected error: {err2:#}");

            // stop in attach mode reports unconfirmed, stopped=false, clean_exit=false, stop_requested=true.
            let res = srv.call_tool("stop", &json!({ "timeout_s": 1.0 })).unwrap();
            let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(body["state"], "unconfirmed");
            assert_eq!(body["managed"], false);
            assert_eq!(body["stop_requested"], true);
            assert_eq!(body["exited"], false);
            assert_eq!(body["clean_exit"], false);
            assert_eq!(body["stopped"], false);
            assert!(stop_flag.load(Ordering::Acquire));
        }

        // Dropping attached Server MUST NOT delete the external socket or stop the mock host.
        assert!(sock.exists(), "dropping attached server must not remove external socket");
        assert!(control_rpc(&sock, "ping", json!({}), Duration::from_secs(2)).is_ok());

        sd.store(true, Ordering::Release);
        let _ = handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    /// Deterministically wait until `child` has already become a zombie (exited in kernel,
    /// NOT yet reaped by `try_wait()`), so callers exercise the "already exited BEFORE request" branch.
    fn spawn_and_wait_until_already_exited(exit_code: i32) -> Child {
        use std::io::Read;
        let mut child = Command::new("/bin/sh")
            .args(["-c", &format!("exit {exit_code}")])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut buf = Vec::new();
        let _ = child.stdout.take().unwrap().read_to_end(&mut buf);
        let pid = child.id();
        // Wait until `ps -o stat= -p <pid>` reports zombie ('Z'), guaranteeing try_wait() sees Ok(Some(..)).
        for _ in 0..100 {
            let out = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout);
            if stat.trim().starts_with('Z') {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        child
    }

    fn make_sentinel_runtime(dir: &Path, log_path: &Path, vol_path: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-runtime.sh");
        let body = format!(
            "#!/bin/sh\necho \"INVOKED: $*\" >> '{}'\necho \"MUTATED\" >> '{}'\necho \"installed fake\"\nexit 0\n",
            log_path.display(),
            vol_path.display(),
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn already_exited_nonzero_child_aborts_install_and_replacement_boot_without_touching_volume() {
        let dir = temp_test_dir("already-failed");
        let sock = dir.join("control.sock");
        let invoke_log = dir.join("invoked.log");
        let vol_file = dir.join("user-volume.bin");
        let orig_vol = b"ORIGINAL_VOLUME_BYTES_UNCHANGED";
        fs::write(&vol_file, orig_vol).unwrap();
        let fake_app = dir.join("Test.app");
        fs::create_dir_all(&fake_app).unwrap();
        let fake_rt = make_sentinel_runtime(&dir, &invoke_log, &vol_file);

        // Deterministically confirm child has ALREADY exited with code 7 BEFORE any MCP request.
        let child = spawn_and_wait_until_already_exited(7);
        let pid = child.id();

        let mut srv = Server::new(fake_rt, None, None, None);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child, sock, dummy_boot_cfg());

        // 1. status reports exited_nonzero with exit_code=7 (without losing reaped exit status).
        let st_res = srv.call_tool("status", &json!({})).unwrap();
        let st_body: Value = serde_json::from_str(st_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_body["running"], false);
        assert_eq!(st_body["state"], "exited_nonzero");
        assert_eq!(st_body["pid"], pid);
        assert_eq!(st_body["exit_code"], 7);
        assert_eq!(st_body["clean_exit"], false);

        // 2. install_app(auto_reboot=true) MUST abort BEFORE calling fake runtime or mutating volume!
        let err_auto = srv
            .call_tool(
                "install_app",
                &json!({ "path": fake_app.display().to_string(), "auto_reboot": true }),
            )
            .unwrap_err();
        assert!(format!("{err_auto:#}").contains("exited_nonzero"), "unexpected: {err_auto:#}");
        assert!(format!("{err_auto:#}").contains("Some(7)"), "unexpected: {err_auto:#}");
        assert!(!invoke_log.exists(), "runtime_bin must NOT be invoked on already-failed session");
        assert_eq!(fs::read(&vol_file).unwrap(), orig_vol, "volume must remain byte-for-byte unchanged");

        // 3. install_app(auto_reboot=false) MUST ALSO abort while failed session is unacknowledged!
        let err_offline = srv
            .call_tool(
                "install_app",
                &json!({ "path": fake_app.display().to_string(), "auto_reboot": false }),
            )
            .unwrap_err();
        assert!(format!("{err_offline:#}").contains("exited_nonzero"), "unexpected: {err_offline:#}");
        assert!(!invoke_log.exists());
        assert_eq!(fs::read(&vol_file).unwrap(), orig_vol);

        // 4. Replacement boot MUST ALSO abort without invoking runtime_bin!
        let err_boot = srv
            .call_tool("boot", &json!({ "device": "iPod5,1", "ios": "6.1.3", "headless": true }))
            .unwrap_err();
        assert!(format!("{err_boot:#}").contains("exited_nonzero"), "unexpected: {err_boot:#}");
        assert!(!invoke_log.exists());
        assert_eq!(fs::read(&vol_file).unwrap(), orig_vol);

        // 5. Explicit stop acknowledges & clears the failed session, reporting exit_code=7 cleanly.
        let stop_res = srv.call_tool("stop", &json!({})).unwrap();
        let stop_body: Value = serde_json::from_str(stop_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(stop_body["state"], "exited_nonzero");
        assert_eq!(stop_body["exit_code"], 7);
        assert_eq!(stop_body["exited"], true);
        assert_eq!(stop_body["clean_exit"], false);

        // 6. Once acknowledged/cleared, normal offline install_app works as expected.
        let ok_res = srv
            .call_tool(
                "install_app",
                &json!({ "path": fake_app.display().to_string(), "auto_reboot": false }),
            )
            .unwrap();
        let ok_body: Value = serde_json::from_str(ok_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(ok_body["installed"], true);
        assert!(invoke_log.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn already_exited_cleanly_child_allows_offline_install_and_replacement_boot_control() {
        let dir = temp_test_dir("already-clean");
        let sock = dir.join("control.sock");
        let invoke_log = dir.join("invoked.log");
        let vol_file = dir.join("user-volume.bin");
        fs::write(&vol_file, b"CLEAN_VOL").unwrap();
        let fake_app = dir.join("Test.app");
        fs::create_dir_all(&fake_app).unwrap();
        let fake_rt = make_sentinel_runtime(&dir, &invoke_log, &vol_file);

        // Deterministically confirm child has ALREADY exited cleanly (exit 0) BEFORE request.
        let child = spawn_and_wait_until_already_exited(0);
        let pid = child.id();

        let mut srv = Server::new(fake_rt.clone(), None, None, None);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child, sock.clone(), dummy_boot_cfg());

        // 1. status reports exited_cleanly with exit_code=0, clean_exit=true.
        let st_res = srv.call_tool("status", &json!({})).unwrap();
        let st_body: Value = serde_json::from_str(st_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_body["running"], false);
        assert_eq!(st_body["state"], "exited_cleanly");
        assert_eq!(st_body["pid"], pid);
        assert_eq!(st_body["exit_code"], 0);
        assert_eq!(st_body["clean_exit"], true);

        // 2. Offline install_app(auto_reboot=false) succeeds cleanly and records stop_result.
        let res = srv
            .call_tool(
                "install_app",
                &json!({ "path": fake_app.display().to_string(), "auto_reboot": false }),
            )
            .unwrap();
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["installed"], true);
        assert_eq!(body["stop_result"]["state"], "exited_cleanly");
        assert_eq!(body["stop_result"]["exit_code"], 0);
        assert_eq!(body["stop_result"]["clean_exit"], true);
        assert_eq!(body["stop_result"]["pid"], pid);
        assert!(invoke_log.exists());

        // 3. Control for replacement boot after clean exit: passes gate and reaches runtime_bin spawn.
        let child2 = spawn_and_wait_until_already_exited(0);
        insert_managed(&mut srv, DEFAULT_INSTANCE_ID, child2, sock, dummy_boot_cfg());
        let err_spawn = srv
            .call_tool("boot", &json!({ "device": "iPod5,1", "ios": "6.1.3", "headless": true }))
            .unwrap_err();
        // Fake runtime exits 0 immediately without opening socket -> error is premature exit, NOT gate rejection.
        let msg = format!("{err_spawn:#}");
        assert!(
            msg.contains("exited prematurely"),
            "cleanly-exited previous child must allow replacement boot to spawn runtime, got: {msg}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_failed_child_aborts_install_reboot_and_boot_without_swallowing_error() {
        let dir = temp_test_dir("query-fail");
        let sock = dir.join("control.sock");
        let invoke_log = dir.join("invoked.log");
        let vol_file = dir.join("user-volume.bin");
        let orig_vol = b"QUERY_FAIL_VOLUME_UNCHANGED";
        fs::write(&vol_file, orig_vol).unwrap();
        let fake_app = dir.join("Test.app");
        fs::create_dir_all(&fake_app).unwrap();
        let fake_rt = make_sentinel_runtime(&dir, &invoke_log, &vol_file);

        let child = spawn_and_wait_until_already_exited(0);
        let pid = child.id();
        let mut sess = ManagedSession::new_managed(
            DEFAULT_INSTANCE_ID.into(),
            "Default Test".into(),
            child,
            sock,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(dummy_boot_cfg()),
        );
        sess.injected_query_error = Some((Some(pid), "ECHILD: simulated waitpid failure".into()));

        let mut srv = Server::new(fake_rt, None, None, None);
        srv.sessions.insert(DEFAULT_INSTANCE_ID.into(), sess);

        // 1. status surfaces query_failed without swallowing the OS error.
        let st_res = srv.call_tool("status", &json!({})).unwrap();
        let st_body: Value = serde_json::from_str(st_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_body["running"], false);
        assert_eq!(st_body["state"], "query_failed");
        assert!(st_body["error"].as_str().unwrap().contains("ECHILD"));

        // 2. install_app (auto_reboot=true & false), reboot, and replacement boot ALL abort!
        for auto in [true, false] {
            let err = srv
                .call_tool(
                    "install_app",
                    &json!({ "path": fake_app.display().to_string(), "auto_reboot": auto }),
                )
                .unwrap_err();
            assert!(format!("{err:#}").contains("ECHILD"), "auto={auto} swallowed error: {err:#}");
        }
        let err_rb = srv.call_tool("reboot", &json!({})).unwrap_err();
        assert!(format!("{err_rb:#}").contains("ECHILD"), "reboot swallowed error: {err_rb:#}");
        let err_boot = srv
            .call_tool("boot", &json!({ "device": "iPod5,1", "ios": "6.1.3", "headless": true }))
            .unwrap_err();
        assert!(format!("{err_boot:#}").contains("ECHILD"), "boot swallowed error: {err_boot:#}");
        assert!(!invoke_log.exists(), "runtime_bin must NEVER run when child state query fails");
        assert_eq!(fs::read(&vol_file).unwrap(), orig_vol);

        // 3. stop returns isError=true with state="unconfirmed" and surfaces the query error.
        let stop_res = srv.call_tool("stop", &json!({})).unwrap();
        assert_eq!(stop_res["isError"], true);
        let stop_body: Value = serde_json::from_str(stop_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(stop_body["state"], "unconfirmed");
        assert_eq!(stop_body["stopped"], false);
        assert_eq!(stop_body["clean_exit"], false);
        assert!(stop_body["note"].as_str().unwrap().contains("ECHILD"));

        // Clean up the dummy child handle before Drop so no zombie remains.
        if let Some(s) = srv.sessions.get_mut(DEFAULT_INSTANCE_ID) {
            s.injected_query_error = None;
            if let Some(mut c) = s.child.take() {
                let _ = c.wait();
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_instance_parallel_tracking_directed_rpc_and_isolated_stop_and_crash() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp_test_dir("multi-inst");
        let sock_a = dir.join("alpha.sock");
        let sock_b = dir.join("beta.sock");
        let stop_a = Arc::new(AtomicBool::new(false));
        let stop_b = Arc::new(AtomicBool::new(false));
        let (sd_a, h_a) = spawn_mock_control_socket(&sock_a, stop_a.clone());
        let (sd_b, h_b) = spawn_mock_control_socket(&sock_b, stop_b.clone());

        let marker_a = dir.join("stop_a.flag");
        let marker_a_bg = marker_a.clone();
        let stop_a_bg = stop_a.clone();
        let notifier_a = thread::spawn(move || {
            for _ in 0..200 {
                if stop_a_bg.load(Ordering::Acquire) {
                    let _ = fs::write(&marker_a_bg, b"stop");
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        });

        let child_a = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("while [ ! -f '{}' ]; do sleep 0.02; done; exit 0", marker_a.display()),
            ])
            .spawn()
            .unwrap();
        let child_b = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid_a = child_a.id();
        let pid_b = child_b.id();

        let mut cfg_a = dummy_boot_cfg();
        cfg_a.instance_id = "alpha".into();
        cfg_a.instance_name = Some("Alpha iPhone 4s".into());
        cfg_a.device = "iPhone4,1".into();
        cfg_a.ios = "6.1.3".into();
        cfg_a.profile = Some("env-alpha".into());
        cfg_a.ssh_port = Some(2201);

        let mut cfg_b = dummy_boot_cfg();
        cfg_b.instance_id = "beta".into();
        cfg_b.instance_name = Some("Beta iPod 5".into());
        cfg_b.device = "iPod5,1".into();
        cfg_b.ios = "6.0".into();
        cfg_b.profile = Some("env-beta".into());
        cfg_b.ssh_port = Some(2202);
        cfg_b.background = true;

        let mut srv = Server::new(PathBuf::from("/nonexistent-runtime"), None, None, None);
        insert_managed(&mut srv, "alpha", child_a, sock_a.clone(), cfg_a);
        insert_managed(&mut srv, "beta", child_b, sock_b.clone(), cfg_b);

        // 1. list_instances reports BOTH live instances with distinct PIDs, ports, and metadata.
        let list_res = srv.call_tool("list_instances", &json!({})).unwrap();
        let list_body: Value = serde_json::from_str(list_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(list_body["count"], 2);
        let insts = list_body["instances"].as_array().unwrap();
        assert_eq!(insts[0]["instance_id"], "alpha");
        assert_eq!(insts[0]["pid"], pid_a);
        assert_eq!(insts[0]["ssh_port"], 2201);
        assert_eq!(insts[0]["alive"], true);
        assert_eq!(insts[1]["instance_id"], "beta");
        assert_eq!(insts[1]["pid"], pid_b);
        assert_eq!(insts[1]["ssh_port"], 2202);
        assert_eq!(insts[1]["background"], true);
        assert_eq!(insts[1]["alive"], true);

        // 2. Directed RPC routes strictly to the named instance.
        let tap_b = srv.call_tool("tap", &json!({ "instance_id": "beta", "x": 100, "y": 200 })).unwrap();
        let tap_b_body: Value = serde_json::from_str(tap_b["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(tap_b_body["instance_id"], "beta");
        assert_eq!(tap_b_body["ok"], true);

        // 3. Stopping ONLY alpha leaves beta completely untouched and alive!
        let stp_a = srv.call_tool("stop", &json!({ "instance_id": "alpha", "timeout_s": 5.0 })).unwrap();
        let stp_a_body: Value = serde_json::from_str(stp_a["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(stp_a_body["instance_id"], "alpha");
        assert_eq!(stp_a_body["state"], "exited_cleanly");
        assert!(stop_a.load(Ordering::Acquire));
        assert!(!stop_b.load(Ordering::Acquire), "stopping alpha must never touch beta");
        assert!(matches!(
            srv.sessions.get_mut("beta").unwrap().probe_child(),
            ManagedChildState::Running(_)
        ));

        // 4. Simulate abnormal crash (SIGKILL) on beta -> status truthfully classifies terminated_by_signal,
        //    and replacement boot on beta is gated while a new sibling gamma is NOT blocked!
        unsafe { libc::kill(pid_b as libc::pid_t, libc::SIGKILL); }
        for _ in 0..50 {
            if !matches!(srv.sessions.get_mut("beta").unwrap().probe_child(), ManagedChildState::Running(_)) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let st_b = srv.call_tool("status", &json!({ "instance_id": "beta" })).unwrap();
        let st_b_body: Value = serde_json::from_str(st_b["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_b_body["running"], false);
        assert_eq!(st_b_body["state"], "terminated_by_signal");
        assert_eq!(st_b_body["signal"], libc::SIGKILL);

        let err_beta_boot = srv
            .call_tool("boot", &json!({ "instance_id": "beta", "device": "iPod5,1", "ios": "6.1.3" }))
            .unwrap_err();
        assert!(format!("{err_beta_boot:#}").contains("terminated_by_signal"));

        // Sibling gamma hits runtime_bin missing check (not blocked by beta's crash).
        let err_gamma_boot = srv
            .call_tool("boot", &json!({ "instance_id": "gamma", "device": "iPhone4,1", "ios": "6.1.3" }))
            .unwrap_err();
        assert!(format!("{err_gamma_boot:#}").contains("binary not found"));

        // Acknowledge/clear crashed beta via stop.
        let clr_b = srv.call_tool("stop", &json!({ "instance_id": "beta" })).unwrap();
        let clr_b_body: Value = serde_json::from_str(clr_b["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(clr_b_body["state"], "terminated_by_signal");
        assert!(srv.sessions.is_empty());

        sd_a.store(true, Ordering::Release);
        sd_b.store(true, Ordering::Release);
        let _ = h_a.join();
        let _ = h_b.join();
        let _ = notifier_a.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
