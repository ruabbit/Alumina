#![cfg_attr(windows, windows_subsystem = "windows")]
mod camera_frame;
mod camera_isp;
mod baseband;
mod cellular_net;
mod bplist;
mod aot;
mod app_install;
mod arm;
mod armv7s;
mod clock;
mod attributes;
#[cfg(unix)]
mod control_socket;
mod dev_overlay;
mod display;
mod events;
mod files;
#[cfg(target_os="macos")]
mod firmware;
mod device_export;
mod donor;
mod profiles;
#[cfg(target_os="macos")]
mod settings;
mod gli;
mod gdb_rsp;
mod inet;
#[cfg(unix)]
mod instances;
#[cfg(target_os="macos")]
mod host_net;
mod wireless;
mod wifi_config;
mod location_config;
mod location_sim;
#[cfg(test)]
mod isa_tests;
mod input;
#[cfg(target_os="macos")]
mod mac_input;
mod io_service;
#[cfg(target_os="macos")]
mod modular_power;
mod ios5_qmi_session;
mod modem_h5;
mod modem_ice3;
mod modem_mdm9615;
mod modem_phoenix;
mod modem_uart;
mod modem_usb;
#[cfg(unix)]
mod telephony_bus;
mod perf_trace;
mod port_forward;
#[cfg(unix)]
mod usbmuxd;
mod pty;
mod radio_query;
mod iokit;
mod kernel;
mod hactivate;
mod launch_cache;
mod mach;
mod ool;
mod cpu_config;
mod machine;
mod macho;
mod native_accel;
mod netinfo_trace;
mod neon;
mod pack;
mod process;
mod record_locks;
mod remap;
mod vm_region;
mod purgeable;
mod psynch;
mod shared;
mod signals;
mod containers;
mod signature;
mod tcc_profile;
mod mdns_profile;
mod memory_status;
mod sockets;
mod sysctl;
mod threads;
mod task_info;
mod startup;
#[cfg(not(windows))]
mod ui;
#[cfg(windows)]
#[path = "windows_ui.rs"]
mod ui;
use anyhow::{Context, Result, bail, ensure};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};
#[derive(Clone)]
struct Paths {
    pack: PathBuf,
    spec: PathBuf,
    #[cfg(target_os="macos")]
    config_dir: Option<PathBuf>,
    #[cfg(target_os="macos")]
    release: &'static firmware::Release,
    #[cfg(target_os="macos")]
    firmware_progress: firmware::Monitor,
    /// Choices made in the macOS interface; empty for a plain command line.
    #[cfg(target_os="macos")]
    settings: settings::Settings,
    /// Optional explicit `--profile <ID>` override for multi-instance isolation without mutating `settings.json`.
    #[cfg(target_os="macos")]
    profile_override: Option<String>,
    /// `--offline-baseband` forces the virtual modem on for this launch.
    #[cfg(target_os="macos")]
    baseband_switch: bool,
    /// Optional CLI override: `Some(true)` for `--hactivate`, `Some(false)` for `--no-hactivate`.
    hactivate_override: Option<bool>,
    /// Optional human-readable instance label (`--instance <NAME>`).
    #[cfg(unix)]
    instance_name: Option<String>,
    /// Optional isolated log file path (`--log-file <PATH>`).
    #[cfg(unix)]
    log_file: Option<PathBuf>,
    /// When true (`--background`), scale background JIT/translator workers conservatively
    /// so a foreground interactive instance keeps priority.
    background_priority: bool,
    /// Host-to-guest inbound TCP port forwards (`--forward [HOST:]HOST_PORT:GUEST_PORT`).
    port_forwards: Vec<port_forward::PortForwardSpec>,
    /// Isolated in-memory OpenSSH / CLI / Cydia developer overlay (`--ssh` / `--dev-overlay` / `--cydia`).
    dev_overlay: dev_overlay::DevOverlayConfig,
    /// User-space virtual `usbmuxd` Unix-domain socket (`--usbmuxd PATH`).
    #[cfg(unix)]
    usbmuxd_socket: Option<PathBuf>,
    /// Built-in GDB / LLDB RSP debugging stub (`--gdb [HOST:]PORT`).
    gdb: Option<gdb_rsp::GdbConfig>,
    /// Local Unix-domain JSON-RPC control socket (`--control-socket PATH`).
    #[cfg(unix)]
    control_socket: Option<PathBuf>,
    /// Launch mode label for control socket status (`"gui"` or `"headless"`).
    #[cfg(unix)]
    control_mode: &'static str,
    /// External lifecycle action requested over `--control-socket` (stop/quit or reboot).
    #[cfg(unix)]
    external_action: Arc<std::sync::atomic::AtomicU8>,
    /// Local Unix-domain telephony bus directory for inter-instance Voice/SMS (`--telephony-bus-dir`).
    #[cfg(unix)]
    telephony_bus_dir: Option<PathBuf>,
    /// Local simulated virtual phone number for this instance (`--virtual-number`).
    #[cfg(unix)]
    virtual_number: Option<String>,
}
impl Paths {
    fn identity(&self) -> Option<PathBuf> {
        #[cfg(target_os="macos")]
        if let Some(path) = self.settings.identity(self.release.device) { return Some(path.clone()); }
        #[cfg(not(target_os = "macos"))]
        let _ = self;
        std::env::var_os("ALUMINA_DEVICE_IDENTITY").map(PathBuf::from)
    }
    fn cydia_enabled(&self) -> bool {
        if self.dev_overlay.cydia {
            return true;
        }
        #[cfg(target_os = "macos")]
        {
            self.settings.cydia_overlay
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
    fn effective_dev_overlay(&self) -> dev_overlay::DevOverlayConfig {
        let mut cfg = self.dev_overlay.clone();
        if self.cydia_enabled() {
            cfg.cydia = true;
        }
        cfg
    }
}
#[cfg(target_os="macos")]
impl Paths {
    /// True when CLI switches or environment variables override profile selection.
    fn has_cli_or_env_override(&self) -> bool {
        self.hactivate_override.is_some()
            || sysctl::dev_board()
            || std::env::var_os("ALUMINA_DEVICE_IDENTITY").is_some()
            || std::env::var_os("ALUMINA_ACTIVATION_RECORDS").is_some()
    }
    /// Active managed profile for the selected device (when running from the packaged app).
    fn active_profile(&self) -> Option<profiles::Profile> {
        let dir = self.config_dir.as_deref()?;
        let device = self.release.device;
        if let Some(id) = self.profile_override.as_deref() {
            if let Ok(profile) = profiles::load(dir, id)
                && profile.device == device
            {
                return Some(profile);
            }
            return None;
        }
        if let Some(id) = self.settings.active_profile(device)
            && let Ok(profile) = profiles::load(dir, id)
            && profile.device == device
        {
            return Some(profile);
        }
        profiles::ensure_default_virtual(dir, device).ok()
    }
    /// Effective activation mode for this launch. Virtual Hactivation and Real
    /// Donor Dump are strictly mutually exclusive: CLI `--hactivate` forces
    /// virtual mode, while `--no-hactivate`, `--dev-board`, or donor env vars
    /// keep `lockdownd` unmodified for real/experiment paths.
    fn activation_mode(&self) -> settings::ActivationMode {
        match self.hactivate_override {
            Some(true) => return settings::ActivationMode::VirtualHactivate,
            Some(false) => return settings::ActivationMode::RealDonor,
            None => {}
        }
        if sysctl::dev_board()
            || std::env::var_os("ALUMINA_DEVICE_IDENTITY").is_some()
            || std::env::var_os("ALUMINA_ACTIVATION_RECORDS").is_some()
        {
            return settings::ActivationMode::RealDonor;
        }
        if let Some(profile) = self.active_profile() {
            return match profile.kind {
                profiles::ProfileKind::Virtual => settings::ActivationMode::VirtualHactivate,
                profiles::ProfileKind::Donor => settings::ActivationMode::RealDonor,
            };
        }
        self.settings.activation_mode(self.release.device)
    }
    fn virtual_identity(&self) -> Result<donor::VirtualIdentity> {
        let device = self.release.device;
        let Some(dir) = self.config_dir.as_deref() else {
            return donor::VirtualIdentity::generate(device);
        };
        let profile = match self.active_profile() {
            Some(p) if p.kind == profiles::ProfileKind::Virtual => p,
            _ => profiles::ensure_default_virtual(dir, device)?,
        };
        profiles::load_virtual_identity(dir, &profile.id, device)
            .or_else(|_| {
                let healed = profiles::regenerate_virtual(dir, &profile.id)?;
                profiles::load_virtual_identity(dir, &healed.id, device)
            })
    }
    fn active_donor_identity_path(&self) -> Option<PathBuf> {
        if let Some(env_path) = std::env::var_os("ALUMINA_DEVICE_IDENTITY") {
            return Some(PathBuf::from(env_path));
        }
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile())
            && profile.kind == profiles::ProfileKind::Donor
            && let Ok(path) = profiles::identity_path(dir, &profile.id)
            && path.is_file()
        {
            return Some(path);
        }
        self.settings.identity(self.release.device).cloned()
    }
    fn active_donor_records_path(&self) -> Option<PathBuf> {
        if let Some(env_path) = std::env::var_os("ALUMINA_ACTIVATION_RECORDS") {
            return Some(PathBuf::from(env_path));
        }
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile())
            && profile.kind == profiles::ProfileKind::Donor
        {
            return profiles::existing_records_dir(dir, &profile.id).ok().flatten();
        }
        self.settings.activation_records(self.release.device).cloned()
    }
    fn select(&mut self, release: &'static firmware::Release) {
        self.release = release;
        if let Some(storage) = self.storage_dir() {
            self.pack = release.system_dir(&storage);
        }
    }
    fn pack_dir(&self) -> PathBuf {
        self.storage_dir()
            .map(|root| self.release.system_dir(&root))
            .unwrap_or_else(|| self.pack.clone())
    }
    fn remember(&self) -> Result<()> {
        if let Some(root) = &self.config_dir {
            std::fs::create_dir_all(root)?;
            let pending = root.join(format!("selected-{}.tmp", std::process::id()));
            std::fs::write(&pending, self.release.selected_id())?;
            std::fs::rename(pending, root.join("selected-build"))?;
        }
        Ok(())
    }
    fn save_settings(&self) -> Result<()> {
        self.settings.save(self.config_dir.as_deref().context("interface options need the packaged app")?)
    }
    /// Effective Wi-Fi config for the active profile/environment (isolated per
    /// profile in `<profile>/wifi.json`, falling back to device settings when no
    /// profile exists; `ALUMINA_WIFI_CONFIG` env var overrides for headless tests).
    fn wifi_config(&self) -> wifi_config::WifiConfig {
        if let Some(raw) = std::env::var_os("ALUMINA_WIFI_CONFIG") {
            let s = raw.to_string_lossy();
            let trimmed = s.trim();
            let json_text = if trimmed.starts_with('{') {
                Some(trimmed.to_owned())
            } else {
                std::fs::read_to_string(trimmed).ok()
            };
            if let Some(text) = json_text
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
            {
                return wifi_config::WifiConfig::from_json(&val);
            }
        }
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile()) {
            return profiles::load_wifi_config(dir, &profile.id);
        }
        self.settings.wifi_config(self.release.device)
    }
    fn save_wifi_config(&mut self, cfg: &wifi_config::WifiConfig) -> Result<()> {
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile()) {
            profiles::save_wifi_config(dir, &profile.id, cfg)?;
            return Ok(());
        }
        self.settings.set_wifi_config(self.release.device, cfg.clone());
        self.save_settings()
    }
    /// Effective Location & GPS config for the active profile/environment
    /// (isolated per profile in `<profile>/location.json`, falling back to
    /// device settings; `ALUMINA_LOCATION_CONFIG` env var overrides for headless tests).
    fn location_config(&self) -> location_config::LocationConfig {
        let mut cfg = if let Some(raw) = std::env::var_os("ALUMINA_LOCATION_CONFIG") {
            let s = raw.to_string_lossy();
            let trimmed = s.trim();
            let json_text = if trimmed.starts_with('{') {
                Some(trimmed.to_owned())
            } else {
                std::fs::read_to_string(trimmed).ok()
            };
            json_text
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .map(|val| location_config::LocationConfig::from_json(&val))
                .unwrap_or_default()
        } else if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile()) {
            profiles::load_location_config(dir, &profile.id)
        } else {
            self.settings.location_config(self.release.device)
        };
        cfg.sanitize_for_device(self.release.device);
        cfg
    }
    fn save_location_config(&mut self, cfg: &location_config::LocationConfig) -> Result<()> {
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile()) {
            profiles::save_location_config(dir, &profile.id, cfg)?;
            return Ok(());
        }
        self.settings.set_location_config(self.release.device, cfg.clone());
        self.save_settings()
    }
    /// Effective Baseband & Cellular Data config for the active profile/environment
    /// (`ALUMINA_BASEBAND_CONFIG` env override -> `<profile>/baseband.json` -> device settings).
    fn baseband_config_for(&self, device: pack::Device) -> baseband::BasebandConfig {
        if let Some(raw) = std::env::var_os("ALUMINA_BASEBAND_CONFIG") {
            let s = raw.to_string_lossy();
            let trimmed = s.trim();
            let json_text = if trimmed.starts_with('{') {
                Some(trimmed.to_owned())
            } else {
                std::fs::read_to_string(trimmed).ok()
            };
            if let Some(text) = json_text
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
            {
                return baseband::BasebandConfig::from_json(&val, Some(device));
            }
        }
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile())
            && profile.device == device
            && let Some(cfg) = profiles::load_baseband_config(dir, &profile.id, device)
        {
            return cfg;
        }
        self.settings.baseband_config(device)
    }
    fn save_baseband_config(&mut self, device: pack::Device, cfg: &baseband::BasebandConfig) -> Result<()> {
        self.settings.set_baseband_config(device, cfg.clone());
        if let (Some(dir), Some(profile)) = (self.config_dir.as_deref(), self.active_profile())
            && profile.device == device
        {
            profiles::save_baseband_config(dir, &profile.id, cfg)?;
            let _ = self.save_settings();
            return Ok(());
        }
        self.save_settings()
    }
    fn storage_dir(&self) -> Option<PathBuf> {
        self.config_dir.as_ref().map(|default| {
            self.settings.storage_dir.clone().unwrap_or_else(|| default.clone())
        })
    }
    fn system_image(&self) -> Option<PathBuf> {
        self.storage_dir().map(|root| self.release.system_dir(&root).join("system.raw"))
    }
    /// The modem state a launch starts with: the command-line switch, then
    /// the interface option, then the selected system's own default.
    fn baseband_enabled(&self) -> bool {
        self.release.device.has_baseband()
            && (self.baseband_switch
                || self.settings.offline_baseband.unwrap_or_else(|| self.release.offline_baseband_default()))
    }
    fn activation_records(&self) -> Option<PathBuf> {
        self.active_donor_records_path()
    }
    /// Data volume directory for the current release and active profile.
    /// Managed profiles each own `volumes/<device>-<build>/<profile-id>/`,
    /// keeping apps and activation state strictly isolated across profiles.
    /// CLI/env override runs keep the flat `volumes/<device>-<build>/` path.
    fn active_volume_dir(&self) -> Option<PathBuf> {
        let root = self.storage_dir()?;
        if (self.profile_override.is_some() || !self.has_cli_or_env_override())
            && let Some(profile) = self.active_profile()
        {
            return Some(self.release.profile_volume_dir(&root, &profile.id));
        }
        Some(self.release.volume_dir(&root))
    }
    fn data_volume(&self) -> Option<PathBuf> {
        let dir = self.active_volume_dir()?;
        let direct = dir.join("user-volume.bin");
        if direct.is_file() {
            return Some(direct);
        }
        // Surface an unmigrated legacy flat volume until the first launch migrates it.
        if let Some(root) = self.storage_dir() {
            let legacy = self.release.volume_dir(&root).join("user-volume.bin");
            if legacy.is_file() {
                return Some(legacy);
            }
        }
        Some(direct)
    }
    fn erase_data_volume(&self) -> Result<()> {
        let path = self.data_volume().context("the data volume needs the packaged app")?;
        ensure!(path.is_file(), "this system has no saved data volume");
        std::fs::remove_file(&path).with_context(|| format!("erase {}", path.display()))
    }
    /// Why the interface refuses to launch: a donor record that belongs to
    /// another device can only boot to the activation screen.
    fn record_mismatch(&self) -> Option<String> {
        if self.activation_mode() == settings::ActivationMode::VirtualHactivate {
            return None;
        }
        let records = self.active_donor_records_path()?;
        let udid = donor::identity(&self.active_donor_identity_path()?).ok()?.udid?;
        matches!(donor::records(&records, Some(&udid)), Ok(donor::Records::Foreign))
            .then(|| "The activation record belongs to another device. Choose its device identity or clear the record.".to_owned())
    }
}
fn paths(pack: Option<PathBuf>) -> Result<Paths> {
    let exe = std::env::current_exe()?;
    let here = exe.parent().context("executable location missing")?;
    let mut candidates = vec![here.join("../Resources"), here.to_owned()];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.extend([cwd.join("rust-runtime"), cwd]);
    }
    let root = candidates
        .iter()
        .find(|p| p.join("resources/ARM/data/languages/ARM.ldefs").is_file())
        .context("ARM instruction definitions missing beside executable")?;
    let explicit = pack.or_else(|| std::env::var_os("ARMV7_PACK").map(PathBuf::from));
    #[cfg(target_os="macos")]
    if explicit.is_none() && here.ends_with("Contents/MacOS") && root.join("firmware-tools/dmg").is_file() {
        let config_dir = firmware::config_dir()?;
        firmware::migrate_legacy(&firmware::legacy_cache_dir()?, &config_dir)?;
        let saved = std::fs::read_to_string(config_dir.join("selected-build")).unwrap_or_default();
        let release = firmware::Release::find(saved.trim()).unwrap_or(&firmware::IOS_50);
        let mut settings = settings::Settings::load(&config_dir);
        if profiles::migrate_legacy_settings(&config_dir, &mut settings) {
            let _ = settings.save(&config_dir);
        }
        let storage = settings.storage_dir.as_deref().unwrap_or(&config_dir);
        return Ok(Paths {
            release, pack: release.system_dir(storage), spec: root.join("resources"),
            config_dir: Some(config_dir), firmware_progress: Default::default(),
            settings, profile_override: None, baseband_switch: false, hactivate_override: None,
            #[cfg(unix)]
            instance_name: None,
            #[cfg(unix)]
            log_file: None,
            background_priority: false,
            port_forwards: Vec::new(),
            dev_overlay: Default::default(),
            #[cfg(unix)]
            usbmuxd_socket: None,
            gdb: None,
            #[cfg(unix)]
            control_socket: None,
            #[cfg(unix)]
            control_mode: "gui",
            #[cfg(unix)]
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            #[cfg(unix)]
            telephony_bus_dir: None,
            #[cfg(unix)]
            virtual_number: None,
        });
    }
    let pack = explicit
        .or_else(|| {
            candidates
                .iter()
                .map(|d| d.join("pack"))
                .find(|p| p.join("pack.json").is_file())
        })
        .unwrap_or_else(|| root.join("pack"));
    Ok(Paths {
        pack,
        spec: root.join("resources"),
        #[cfg(target_os="macos")]
        config_dir: None,
        #[cfg(target_os="macos")]
        release: &firmware::IOS_50,
        #[cfg(target_os="macos")]
        firmware_progress: Default::default(),
        #[cfg(target_os="macos")]
        settings: Default::default(),
        #[cfg(target_os="macos")]
        profile_override: None,
        #[cfg(target_os="macos")]
        baseband_switch: false,
        hactivate_override: None,
        #[cfg(unix)]
        instance_name: None,
        #[cfg(unix)]
        log_file: None,
        background_priority: false,
        port_forwards: Vec::new(),
        dev_overlay: Default::default(),
        #[cfg(unix)]
        usbmuxd_socket: None,
        gdb: None,
        #[cfg(unix)]
        control_socket: None,
        #[cfg(unix)]
        control_mode: "gui",
        #[cfg(unix)]
        external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        #[cfg(unix)]
        telephony_bus_dir: None,
        #[cfg(unix)]
        virtual_number: None,
    })
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownStage {
    StoppingGuest,
    SavingVolume { written: usize, total: usize },
    SavingCache,
    Finalizing,
}

impl ShutdownStage {
    #[cfg(not(windows))]
    pub(crate) fn short_label(&self) -> String {
        match self {
            Self::StoppingGuest => "Stopping guest…".to_owned(),
            Self::SavingVolume { written, total } if *total > 0 => {
                let pct = ((*written as f64 / *total as f64) * 100.0).clamp(0.0, 100.0).round() as u32;
                format!("Saving volume {pct}%")
            }
            Self::SavingVolume { .. } => "Saving volume…".to_owned(),
            Self::SavingCache => "Saving cache…".to_owned(),
            Self::Finalizing => "Finalizing…".to_owned(),
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn detail_label(&self) -> String {
        match self {
            Self::StoppingGuest => "Stopping guest runtime…".to_owned(),
            Self::SavingVolume { written, total } if *total > 0 => {
                format!("Saving data volume ({written}/{total})…")
            }
            Self::SavingVolume { .. } => "Saving data volume…".to_owned(),
            Self::SavingCache => "Saving compiled JIT cache…".to_owned(),
            Self::Finalizing => "Finalizing shutdown…".to_owned(),
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn progress_fraction(&self) -> Option<f32> {
        match self {
            Self::SavingVolume { written, total } if *total > 0 => {
                Some((*written as f32 / *total as f32).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunOutcome {
    Exited(u32),
    Stopped,
}

#[allow(dead_code)]
fn run(
    paths: &Paths,
    guest: &str,
    jit: bool,
    limit: u64,
    stop: &Arc<AtomicBool>,
    input: input::Input,
    screen: display::Monitor,
    report: impl FnMut(String),
) -> Result<u32> {
    let trace_shutdown = std::env::var_os("ALUMINA_TRACE_SHUTDOWN").is_some();
    match run_with_lifecycle(paths, guest, jit, limit, stop, input, screen, report, |stage| {
        if trace_shutdown {
            eprintln!("shutdown-stage: {stage:?}");
        }
    })? {
        RunOutcome::Exited(code) => Ok(code),
        RunOutcome::Stopped => bail!("stopped"),
    }
}

fn run_with_lifecycle(
    paths: &Paths,
    guest: &str,
    jit: bool,
    limit: u64,
    stop: &Arc<AtomicBool>,
    input: input::Input,
    screen: display::Monitor,
    mut report: impl FnMut(String),
    mut on_stage: impl FnMut(ShutdownStage),
) -> Result<RunOutcome> {
    #[cfg(unix)]
    let control_logs = Arc::new(std::sync::Mutex::new(control_socket::LogRing::default()));
    #[cfg(unix)]
    let mut log_writer = if let Some(log_path) = &paths.log_file {
        if let Some(parent) = log_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create log directory {}", parent.display()))?;
        }
        let file = std::fs::File::options()
            .create(true)
            .truncate(true)
            .write(true)
            .open(log_path)
            .with_context(|| format!("open instance log file {}", log_path.display()))?;
        Some(std::io::BufWriter::new(file))
    } else {
        None
    };
    #[cfg(unix)]
    let mut report = |line: String| {
        if let Some(writer) = log_writer.as_mut() {
            use std::io::Write;
            let _ = writeln!(writer, "{}", line.trim_end());
            let _ = writer.flush();
        }
        control_logs.lock().unwrap().push(&line);
        report(line);
    };
    #[cfg(target_os="macos")]
    let storage = paths.storage_dir();
    #[cfg(target_os="macos")]
    let active_profile = paths.active_profile();
    #[cfg(target_os="macos")]
    let profile_id = active_profile.as_ref().map(|p| p.id.clone());
    #[cfg(target_os="macos")]
    let profile_name = active_profile.as_ref().map(|p| p.name.clone());
    #[cfg(not(target_os="macos"))]
    let profile_id: Option<String> = None;
    #[cfg(not(target_os="macos"))]
    let profile_name: Option<String> = None;
    #[cfg(target_os="macos")]
    let launch_device_name = paths.release.device.product_type().to_owned();
    #[cfg(not(target_os="macos"))]
    let launch_device_name = "iPhone4,1".to_owned();
    #[cfg(target_os="macos")]
    let launch_ios_version = paths.release.version.to_owned();
    #[cfg(not(target_os="macos"))]
    let launch_ios_version = "unknown".to_owned();
    #[cfg(target_os="macos")]
    let launch_build = paths.release.build.to_owned();
    #[cfg(not(target_os="macos"))]
    let launch_build = "unknown".to_owned();
    #[cfg(unix)]
    let instance_id = instances::allocate_instance_id(
        paths.instance_name.as_deref(),
        &launch_device_name,
        profile_id.as_deref(),
    );
    #[cfg(unix)]
    let instance_name = paths
        .instance_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if let Some(pname) = profile_name.as_deref() {
                format!("{pname} ({launch_ios_version})")
            } else {
                format!("{launch_device_name} ({launch_ios_version})")
            }
        });
    #[cfg(unix)]
    let active_peers = {
        #[cfg(target_os="macos")]
        {
            storage
                .as_deref()
                .map(instances::count_live_instances)
                .unwrap_or(0)
        }
        #[cfg(not(target_os="macos"))]
        {
            0usize
        }
    };
    #[cfg(unix)]
    let is_foreground = !paths.background_priority;
    #[cfg(unix)]
    let budget = instances::compute_concurrency_budget(
        instances::probe_host_headroom(),
        active_peers.saturating_add(1),
        is_foreground,
    );
    #[cfg(unix)]
    {
        icicle_vm::SharedLifts::set_jit_worker_limit(budget.jit_workers);
        startup::set_translator_worker_limit(budget.translator_workers);
    }
    let ssh_port_cfg = paths
        .port_forwards
        .iter()
        .find(|f| f.guest_port == 22)
        .map(|f| f.host_addr.port());
    let gdb_addr_cfg = paths.gdb.as_ref().map(|g| g.listen_addr.to_string());
    #[cfg(unix)]
    let usbmuxd_cfg = paths.usbmuxd_socket.as_ref().map(|p| p.display().to_string());
    #[cfg(unix)]
    let log_path_cfg = paths.log_file.as_ref().map(|p| p.display().to_string());
    #[cfg(target_os="macos")]
    let planned_vol_dir = storage
        .as_deref()
        .filter(|_| guest == "/sbin/launchd")
        .map(|root| {
            paths
                .active_volume_dir()
                .unwrap_or_else(|| paths.release.volume_dir(root))
        });
    #[cfg(not(target_os="macos"))]
    let planned_vol_dir: Option<PathBuf> = None;
    #[cfg(all(unix, target_os="macos"))]
    let mut instance_registry = if guest == "/sbin/launchd"
        && let Some(root) = storage.as_deref()
    {
        let now_ms = instances::unix_now_ms();
        let rec = instances::InstanceRecord {
            instance_id: instance_id.clone(),
            instance_name: instance_name.clone(),
            pid: std::process::id(),
            device: launch_device_name.clone(),
            ios: launch_ios_version.clone(),
            build: launch_build.clone(),
            profile_id: profile_id.clone(),
            profile_name: profile_name.clone(),
            mode: paths.control_mode.to_owned(),
            state: "starting".to_owned(),
            foreground: is_foreground,
            bg_workers: budget.jit_workers,
            control_socket: paths.control_socket.as_ref().map(|p| p.display().to_string()),
            ssh_port: ssh_port_cfg,
            gdb_addr: gdb_addr_cfg.clone(),
            usbmuxd_socket: usbmuxd_cfg.clone(),
            log_path: log_path_cfg.clone(),
            volume_dir: planned_vol_dir.as_ref().map(|p| p.display().to_string()),
            started_unix_ms: now_ms,
            updated_unix_ms: now_ms,
            exit_code: None,
            last_error: None,
        };
        instances::InstanceRegistryHandle::register(root, rec).ok()
    } else {
        None
    };
    #[cfg(unix)]
    if guest == "/sbin/launchd" {
        report(format!(
            "Instance launch: id={instance_id} name={instance_name:?} device={launch_device_name} ios={launch_ios_version} profile={} mode={} foreground={is_foreground} active_instances={} jit_workers={} translator_workers={} cpu={} free_mem_mb={}",
            profile_id.as_deref().unwrap_or("default"),
            paths.control_mode,
            budget.active_instances,
            budget.jit_workers,
            budget.translator_workers,
            budget.headroom.cpu_cores,
            budget.headroom.free_mem_mb,
        ));
    }
    report(format!("Loading {guest}"));
    let run_outcome = (|| -> Result<RunOutcome> {
    #[cfg(target_os="macos")]
    let image = match storage.as_deref().map(|storage| {
        let helper = paths.spec.with_file_name("firmware-tools").join("dmg");
        let installed = firmware::install(paths.release, storage, &helper, stop, &paths.firmware_progress, &mut report);
        paths.firmware_progress.clear();
        installed
    }).transpose() {
        Ok(image) => image,
        Err(e)
            if stop.load(std::sync::atomic::Ordering::Acquire)
                && e.to_string() == firmware::STOPPED_MESSAGE =>
        {
            on_stage(ShutdownStage::Finalizing);
            return Ok(RunOutcome::Stopped);
        }
        Err(e) => return Err(e),
    };
    #[cfg(not(target_os="macos"))]
    let image = None;
    // The pack consults the modem switch and Wi-Fi IP/DNS config while choosing
    // launch jobs and building /etc/resolv.conf + netconfig, so apply both
    // before opening the pack.
    #[cfg(target_os="macos")]
    {
        modem_usb::set_enabled(paths.baseband_enabled());
        let wifi_cfg = paths.wifi_config();
        wireless::set_config(wifi_cfg.clone());
        let loc_cfg = paths.location_config();
        location_sim::reset_runtime_snapshot(paths.release.device);
        location_sim::set_runtime_config(loc_cfg.clone());
        if guest == "/sbin/launchd" {
            let ip = wifi_cfg.effective_ipv4();
            let gw = wifi_cfg.effective_gateway();
            let dns = wifi_cfg
                .dns
                .as_deref()
                .unwrap_or("host");
            report(format!(
                "Wi-Fi launch: source={} state={} ssid={:?} bssid={} security={} rssi={} ch={} device_mac={} ip={}.{}.{}.{} gw={}.{}.{}.{} dns={}",
                wifi_cfg.source.as_str(),
                wifi_cfg.state.as_str(),
                wifi_cfg.ssid,
                wifi_cfg.bssid,
                wifi_cfg.security.as_str(),
                wifi_cfg.rssi_dbm,
                wifi_cfg.channel,
                wifi_cfg.device_mac.as_deref().unwrap_or("identity"),
                ip[0], ip[1], ip[2], ip[3],
                gw[0], gw[1], gw[2], gw[3],
                dns,
            ));
            report(format!(
                "Location launch: mode={} source={} resolved={} signal_lost={} lat={:.5} lon={:.5} alt={:.1} hacc={:.1} vacc={:.1} speed={:.1} course={:.1} gpx_pts={}",
                loc_cfg.mode.as_str(),
                loc_cfg.source.as_str(),
                loc_cfg.source.resolve(paths.release.device).as_str(),
                loc_cfg.signal_lost,
                loc_cfg.latitude,
                loc_cfg.longitude,
                loc_cfg.altitude,
                loc_cfg.horizontal_accuracy,
                loc_cfg.vertical_accuracy,
                loc_cfg.speed,
                loc_cfg.course,
                loc_cfg.gpx_points.len(),
            ));
        }
    }
    #[cfg(target_os="macos")]
    let virtual_mode = paths.activation_mode() == settings::ActivationMode::VirtualHactivate;
    #[cfg(not(target_os="macos"))]
    let virtual_mode = paths.hactivate_override == Some(true);
    hactivate::set_enabled(virtual_mode);
    #[cfg(target_os="macos")]
    let pack_dir = paths.pack_dir();
    #[cfg(not(target_os="macos"))]
    let pack_dir = paths.pack.clone();
    let (mut p, guest_udid) = if virtual_mode {
        #[cfg(target_os="macos")]
        let virtual_id = paths.virtual_identity()?;
        #[cfg(not(target_os="macos"))]
        let virtual_id = donor::VirtualIdentity::generate(pack::Device::IPhone4_1)?;
        let udid = virtual_id.udid();
        io_service::set_device_uuid(virtual_id.device_uuid);
        let p = pack::Pack::open_with_identity_source(&pack_dir, image, pack::IdentitySource::Virtual(&virtual_id))
            .with_context(|| format!("open system pack {}", pack_dir.display()))?;
        (p, udid)
    } else {
        io_service::set_device_uuid(io_service::DEVICE_UUID);
        #[cfg(target_os="macos")]
        let identity = paths.active_donor_identity_path();
        #[cfg(not(target_os="macos"))]
        let identity = paths.identity();
        let udid = identity
            .as_deref()
            .and_then(|path| donor::identity(path).ok())
            .and_then(|id| id.udid)
            .unwrap_or_else(|| "0000000000000000000000000000000000000001".to_owned());
        let p = pack::Pack::open_with_identity(&pack_dir, image, identity.as_deref())
            .with_context(|| format!("open system pack {}", pack_dir.display()))?;
        (p, udid)
    };
    #[cfg(target_os="macos")]
    let user_volume = planned_vol_dir
        .clone()
        .map(|vol_dir| -> Result<_> {
            let legacy_dir = paths.release.volume_dir(storage.as_deref().unwrap());
            if vol_dir != legacy_dir {
                let _ = profiles::migrate_legacy_volume_if_needed(&legacy_dir, &vol_dir);
            }
            pack::user_volume::UserVolume::open_with_owner(
                vol_dir,
                &p,
                Some(&instance_name),
                profile_id.as_deref(),
            )
        }).transpose()?;
    // A donor activation record belongs to the fresh data volume it is stitched
    // into, exactly like a record restored with the image. Virtual Hactivation
    // mode is strictly mutually exclusive and never injects donor records.
    #[cfg(target_os="macos")]
    if !virtual_mode
        && user_volume.as_ref().is_some_and(|volume| volume.fresh)
        && let Some(records) = paths.activation_records()
    {
        let prefix = pack::activation_prefix(&records)
            .with_context(|| format!("read activation records {}", records.display()))?;
        p.inject_files_at(&records, prefix)
            .with_context(|| format!("inject activation records {}", records.display()))?;
    }
    // A real-identity launch presents a SIM. A donor dump's
    // com.apple.commcenter.plist describes the card that was in the real
    // phone (carrier and ICCID); a dump without it gets the synthetic test
    // card, because an activated phone that reports "no SIM" makes iOS 6
    // show a "No SIM Card Installed" alert on every unlock that cannot be
    // dismissed, and that alert swallows every touch on the home screen.
    // Virtual (Hactivation) identities keep the recorded no-card behaviour,
    // except on iPhone 5: its modem only runs on request, and then comes with
    // the test card under either identity.
    #[cfg(target_os = "macos")]
    {
        let bb_cfg = paths.baseband_config_for(p.device);
        let (resolved_rat, rat_warning) = bb_cfg.resolved_rat(p.device);
        let mut bb_runtime = baseband::BasebandRuntime::from_config(p.device, &bb_cfg);
        if let Some(rat) = resolved_rat {
            bb_runtime.rat = rat;
        }
        let resolved_sim = if std::env::var_os("ALUMINA_SIM_ABSENT").is_some() {
            // Discriminating control for the iOS 5 Setup crash: a real identity
            // whose baseband reports no card at all.
            bb_runtime.sim_state = baseband::SimCardState::NotInserted;
            modem_usb::ResolvedSim {
                sim: None,
                source: modem_usb::SimSource::Absent,
                mode: paths.settings.sim_source_mode(p.device),
                donor_carrier: None,
                configured_carrier: bb_cfg.carrier.plmn(),
            }
        } else {
            let records = paths.activation_records().filter(|_| !virtual_mode);
            let default_has_card = guest == "/sbin/launchd"
                && modem_mdm9615::launch_has_card(
                    p.device,
                    virtual_mode,
                    paths.activation_records().is_some(),
                    modem_usb::enabled(),
                );
            modem_usb::resolve_sim_for_baseband(
                default_has_card,
                records.as_deref(),
                &bb_cfg,
            )
        };
        let effective_plmn = resolved_sim
            .sim
            .as_ref()
            .map(|s| s.carrier.clone())
            .unwrap_or_else(|| bb_cfg.carrier.plmn());
        modem_usb::set_profile(bb_runtime.clone());
        modem_usb::set_sim(resolved_sim.sim.clone());
        cellular_net::reset_telemetry();
        cellular_net::configure_runtime(p.device.has_baseband(), &effective_plmn, &bb_runtime.data);
        if guest == "/sbin/launchd" && p.device.has_baseband() && modem_usb::enabled() {
            let effective = resolved_sim
                .sim
                .as_ref()
                .map(|s| s.carrier.as_str())
                .unwrap_or("none");
            let network_desc = resolved_sim
                .sim
                .as_ref()
                .and_then(|s| bb_runtime.effective_long_name(s.qmi_network_desc()))
                .unwrap_or("");
            let donor = resolved_sim.donor_carrier.as_deref().unwrap_or("none");
            report(format!(
                "SIM launch: effective={effective} source={} mode={} configured={} donor={donor} network={network_desc:?}",
                resolved_sim.source.as_str(),
                resolved_sim.mode.as_str(),
                resolved_sim.configured_carrier,
            ));
            report(format!(
                "Baseband launch: device={} sim_source={} sim_state={} carrier={effective} rat={} reg={} bars={} rssi={} rscp={} ecio={} lac={:#06x} cid={:#010x} region={} data={} apn={:?} data_roaming={} ps_attached={}",
                p.device.product_type(),
                bb_cfg.sim_source.as_str(),
                bb_runtime.sim_state.as_str(),
                bb_runtime.rat.as_str(),
                bb_runtime.registration.as_str(),
                bb_runtime.signal.bars,
                bb_runtime.signal.rssi_dbm,
                bb_runtime.signal.rscp_dbm,
                bb_runtime.signal.ecio_db,
                bb_runtime.signal.lac,
                bb_runtime.signal.cell_id,
                bb_runtime.signal.region,
                bb_runtime.data.enabled,
                bb_runtime.data.apn,
                bb_runtime.data.data_roaming,
                bb_runtime.ps_attached(resolved_sim.sim.is_some()),
            ));
            let link = cellular_net::active_link_profile();
            let ip = cellular_net::ipv4_address();
            report(format!(
                "Cellular data launch: pdp_ip0_up={} ps_attached={} apn={:?} apn_valid={} rat={} dl_kbps={} ul_kbps={} rtt_ms={} shaping={} pdp_ip={}.{}.{}.{}",
                cellular_net::cellular_data_active(),
                cellular_net::simulated_ps_attached(),
                cellular_net::resolved_apn(),
                cellular_net::apn_valid(),
                link.rat.as_str(),
                link.downlink_kbps,
                link.uplink_kbps,
                link.rtt_ms,
                link.shaping_enabled,
                ip[0], ip[1], ip[2], ip[3],
            ));
            if let Some(warn) = rat_warning {
                report(format!("Baseband warning: {warn}"));
            }
        }
    }
    #[cfg(unix)]
    let _telephony_bus_guard: Option<telephony_bus::TelephonyBusGuard> = if guest == "/sbin/launchd"
        && p.device.has_baseband()
        && modem_usb::enabled()
    {
        let bus_dir = paths
            .telephony_bus_dir
            .clone()
            .or_else(|| std::env::var_os("ALUMINA_TELEPHONY_BUS_DIR").map(PathBuf::from))
            .unwrap_or_else(|| {
                #[cfg(target_os = "macos")]
                if let Some(root) = paths.storage_dir() {
                    return root.join("instances/telephony");
                }
                std::env::temp_dir().join("alumina-telephony")
            });
        #[cfg(target_os = "macos")]
        let cfg_vnum = paths.baseband_config_for(p.device).virtual_number;
        #[cfg(not(target_os = "macos"))]
        let cfg_vnum: Option<String> = None;
        let vnum = paths
            .virtual_number
            .clone()
            .or_else(|| std::env::var("ALUMINA_VIRTUAL_NUMBER").ok().filter(|s| !s.trim().is_empty()))
            .or(cfg_vnum)
            .unwrap_or_else(|| {
                let seed = format!(
                    "{}:{}:{}",
                    if instance_name.is_empty() { instance_id.as_str() } else { instance_name.as_str() },
                    profile_id.as_deref().unwrap_or("default"),
                    guest_udid
                );
                telephony_bus::default_virtual_number(&seed)
            });
        match telephony_bus::start(&bus_dir, &vnum) {
            Ok(bound_num) => {
                let snap = telephony_bus::snapshot();
                report(format!(
                    "Telephony bus launch: number={bound_num} bus_dir={} voice_sms_ready={} cellular_data_enabled={} tone_hz={:.0}",
                    bus_dir.display(),
                    snap.voice_sms_ready,
                    snap.cellular_data_enabled,
                    snap.tx_tone_hz,
                ));
                Some(telephony_bus::TelephonyBusGuard)
            }
            Err(err) => {
                report(format!("Telephony bus warning: {err}"));
                None
            }
        }
    } else {
        None
    };
    screen.lock().unwrap().size = Some(p.device.screen_size());
    let offline_modem = p.n94_snapshot && (p.device == pack::Device::IPhone4_1 || p.device.is_mdm9615_baseband()) && modem_usb::enabled();
    // Experiment hook (env-gated, default off): point the iOS 5 RadioBootController
    // at a BB firmware image so CommCenter's loadBBFirmware has a path to mmap.
    // Only the working HOME's overlay is touched; the master volume stays as is.
    if let Some(value) = std::env::var_os("ALUMINA_CSIDATA_PATH").filter(|_| guest == "/sbin/launchd") {
        p.seed_csidata_path(&value.to_string_lossy())?;
    }
    let effective_overlay = paths.effective_dev_overlay();
    if effective_overlay.any_enabled() {
        #[cfg(target_os = "macos")]
        let key_cache = storage.as_deref().map(|root| root.join("dev-ssh-keys"));
        #[cfg(not(target_os = "macos"))]
        let key_cache: Option<PathBuf> = None;
        let summary = dev_overlay::inject_openssh_overlay(&mut p, &effective_overlay, key_cache.as_deref())
            .context("inject developer overlay")?;
        report(format!(
            "Dev overlay ready: {} files, {} symlinks, {} authorized keys, cydia={} (source: {})",
            summary.files_injected,
            summary.symlinks_injected,
            summary.authorized_keys,
            summary.cydia_injected,
            summary.source_dir.display()
        ));
    }
    // If a volume was previously booted with Cydia (CLI --cydia or settings) and is now booted
    // without it, clear any stale com.saurik.Cydia cache entry so installd/SpringBoard stay clean.
    if !effective_overlay.cydia && p.stat("/Applications/Cydia.app").is_none() {
        const INSTALL_CACHE: &str =
            "/private/var/mobile/Library/Caches/com.apple.mobile.installation.plist";
        if let Ok(bytes) = p.file(INSTALL_CACHE)
            && bytes.windows(b"com.saurik.Cydia".len()).any(|w| w == b"com.saurik.Cydia")
        {
            let _ = p.unlink(INSTALL_CACHE, false);
        }
    }
    let mut forwarder = if !paths.port_forwards.is_empty() {
        let f = port_forward::PortForwarder::bind(&paths.port_forwards)
            .context("bind host-to-guest TCP port forwards")?;
        for (host_addr, guest_port) in f.summary() {
            report(format!("Port forward active: {host_addr} -> guest:{guest_port}"));
        }
        Some(f)
    } else {
        None
    };
    #[cfg(unix)]
    let _usbmuxd = if let Some(sock_path) = &paths.usbmuxd_socket {
        let dyn_queue = forwarder
            .get_or_insert_with(port_forward::PortForwarder::default)
            .enable_dynamic();
        let info = usbmuxd::VirtualDeviceInfo {
            udid: guest_udid.clone(),
            product_id: usbmuxd::VirtualDeviceInfo::product_id_for_device(p.device),
            product_type: p.device.product_type().to_owned(),
        };
        let srv = usbmuxd::VirtualUsbmuxd::start(sock_path, info, dyn_queue)?;
        report(format!(
            "Virtual usbmuxd active: {} (udid={guest_udid})",
            sock_path.display()
        ));
        Some(srv)
    } else {
        None
    };
    let gdb_stub = if let Some(cfg) = &paths.gdb {
        let stub = gdb_rsp::GdbStub::listen(cfg)?;
        report(format!(
            "GDB RSP stub listening on {} (target={})",
            stub.listen_addr,
            cfg.target_filter.as_deref().unwrap_or("<root>")
        ));
        Some(stub)
    } else {
        None
    };
    let spec = p.device.instruction_set(&paths.spec);
    let mut m = Box::new(machine::Machine::new(p, &spec, guest, jit)?);
    if let Some(f) = forwarder {
        *m.world.port_forwards.borrow_mut() = f;
    }
    if let Some(stub) = gdb_stub {
        m.world.gdb_enabled.set(true);
        *m.world.gdb.borrow_mut() = Some(stub);
    }
    #[cfg(target_os = "macos")]
    let jit_cache: Option<(PathBuf, String)> = if jit
        && guest == "/sbin/launchd"
        && !(m.pack.device == pack::Device::IPhone4_1 && m.pack.build == "9A334")
    {
        storage
            .as_deref()
            .map(|root| (paths.release.jit_cache_dir(root), paths.release.fingerprint()))
    } else {
        None
    };
    #[cfg(not(target_os = "macos"))]
    let jit_cache: Option<(PathBuf, String)> = if jit && guest == "/sbin/launchd" {
        std::env::var_os("ALUMINA_JIT_CACHE_DIR").map(|dir| {
            (
                PathBuf::from(dir),
                format!("{}-{}", m.pack.device.product_type(), m.pack.build),
            )
        })
    } else {
        None
    };
    if let Some((cache_dir, fp)) = jit_cache.as_ref() {
        if let Err(e) =
            startup::install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, cache_dir, fp)
        {
            eprintln!("jit-cache load skipped: {e:#}");
        }
    }
    report(format!(
        "{} at {:#010x}",
        if jit { "Native JIT" } else { "Interpreter" },
        m.vm.cpu.read_pc()
    ));
    std::rc::Rc::get_mut(&mut m.world).unwrap().input = input.clone();
    std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = offline_modem;
    // Offline experiment: model a retail boot where the baseband firmware is
    // already in NAND and the modem enumerated itself before CommCenter started.
    if offline_modem && std::env::var_os("ALUMINA_MODEM_PREBOOTED").is_some() {
        let world = std::rc::Rc::get_mut(&mut m.world).unwrap();
        world.pending_modem_boot.set(Some(std::time::Duration::ZERO));
        world.modem_sah_complete.set(true);
    }
    if offline_modem && std::env::var_os("ALUMINA_MODEM_PREBOOTED").is_some() {
        m.enumerate_offline_modem();
    }
    #[cfg(target_os="macos")]
    { std::rc::Rc::get_mut(&mut m.world).unwrap().user_volume = user_volume; }
    m.world.display.borrow_mut().monitor = screen.clone();
    #[cfg(unix)]
    let _control_server = if let Some(sock_path) = &paths.control_socket {
        let forwards: Vec<String> = paths
            .port_forwards
            .iter()
            .map(|f| format!("{}->{}", f.host_addr, f.guest_port))
            .collect();
        #[cfg(target_os = "macos")]
        let ios_version = paths.release.version.to_owned();
        #[cfg(not(target_os = "macos"))]
        let ios_version = m.pack.build.to_owned();
        let state = control_socket::ControlState {
            input: input.clone(),
            screen: screen.clone(),
            stop: stop.clone(),
            external_action: paths.external_action.clone(),
            logs: control_logs.clone(),
            meta: control_socket::RuntimeMeta {
                mode: paths.control_mode,
                device: m.pack.device.product_type().to_owned(),
                ios: ios_version,
                build: m.pack.build.to_owned(),
                instance_id: instance_id.clone(),
                instance_name: instance_name.clone(),
                profile_id: profile_id.clone(),
                profile_name: profile_name.clone(),
                volume_dir: planned_vol_dir.as_ref().map(|p| p.display().to_string()),
                log_path: log_path_cfg.clone(),
                ssh_port: ssh_port_cfg,
                gdb_addr: gdb_addr_cfg.clone(),
                usbmuxd_socket: usbmuxd_cfg.clone(),
                bg_workers: budget.jit_workers,
                port_forwards: forwards,
                started_unix_ms: control_socket::now_unix_ms(),
            },
            started: std::time::Instant::now(),
        };
        let srv = control_socket::ControlServer::start(sock_path, state)?;
        report(format!("Control socket active: {}", sock_path.display()));
        Some(srv)
    } else {
        None
    };
    #[cfg(all(unix, target_os="macos"))]
    if let Some(reg) = instance_registry.as_mut() {
        reg.update_state("running", None, None);
    }
    #[cfg(target_os = "macos")]
    let perf_base = paths.storage_dir();
    #[cfg(not(target_os = "macos"))]
    let perf_base: Option<PathBuf> = None;
    let env_perf = !perf_trace::active() && std::env::var_os("ALUMINA_PERF_TRACE").is_some();
    if env_perf {
        perf_trace::init_from_env(
            perf_base.as_deref(),
            m.pack.device.product_type(),
            &m.pack.build,
            m.screen_size(),
        );
    }
    let result = m.run(limit, stop, &mut report);
    if env_perf && let Some(summary) = perf_trace::stop() {
        eprintln!(
            "perf-trace saved {} ({} frames, {} hitches>=50ms, {} stalls, {:.1}s)",
            summary.path.display(),
            summary.frames,
            summary.hitches_50ms,
            summary.stalls,
            summary.elapsed_secs,
        );
    }
    let user_stopped = stop.load(std::sync::atomic::Ordering::Acquire)
        && result
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string() == "stopped");
    let clean_shutdown = result.is_ok() || user_stopped;
    if clean_shutdown {
        #[cfg(all(unix, target_os="macos"))]
        if let Some(reg) = instance_registry.as_mut() {
            reg.update_state("stopping", None, None);
        }
        if user_stopped {
            on_stage(ShutdownStage::StoppingGuest);
        }
        #[cfg(target_os="macos")]
        if let Some(volume) = &m.world.user_volume {
            volume
                .save_with_progress(&m.pack, |written, total| {
                    on_stage(ShutdownStage::SavingVolume { written, total });
                })
                .context("save iPhone data volume")?;
        }
        if let Some((cache_dir, fp)) = jit_cache.as_ref() {
            on_stage(ShutdownStage::SavingCache);
            if let Err(e) =
                startup::save_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, cache_dir, fp)
            {
                eprintln!("jit-cache save skipped: {e:#}");
            }
        }
        on_stage(ShutdownStage::Finalizing);
    }
    if user_stopped {
        return Ok(RunOutcome::Stopped);
    }
    result?;
    let exit_code = m.exit_code.context("missing exit code")?;
    Ok(RunOutcome::Exited(exit_code))
    })();
    #[cfg(all(unix, target_os="macos"))]
    if let Some(reg) = instance_registry.as_mut() {
        match &run_outcome {
            Ok(RunOutcome::Stopped) => reg.update_state("stopped", Some(0), None),
            Ok(RunOutcome::Exited(code)) => reg.update_state("stopped", Some(*code as i32), None),
            Err(err) => reg.update_state("error", Some(1), Some(format!("{err:#}"))),
        }
    }
    run_outcome
}

fn precompile_cache(
    paths: &Paths,
    cancel: &Arc<AtomicBool>,
    progress: &Arc<aot::Progress>,
    mut report: impl FnMut(String),
) -> Result<aot::Summary> {
    #[cfg(target_os = "macos")]
    let (image, cache_dir, fp) = {
        let storage = paths
            .storage_dir()
            .context("precompiling cache requires the packaged app storage directory")?;
        let helper = paths.spec.with_file_name("firmware-tools").join("dmg");
        progress.set_stage("Checking system image…");
        let image = firmware::install(
            paths.release,
            &storage,
            &helper,
            cancel,
            &paths.firmware_progress,
            &mut report,
        )?;
        paths.firmware_progress.clear();
        (
            Some(image),
            paths.release.jit_cache_dir(&storage),
            paths.release.fingerprint(),
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (image, cache_dir, _fp_unused) = {
        let _ = &mut report;
        let dir = std::env::var_os("ALUMINA_JIT_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.pack.join("jit-cache"));
        (None, dir, String::new())
    };
    #[cfg(target_os = "macos")]
    let pack_dir = paths.pack_dir();
    #[cfg(not(target_os = "macos"))]
    let pack_dir = paths.pack.clone();
    let mut p = pack::Pack::open_with_identity(&pack_dir, image, None)
        .with_context(|| format!("open system pack {}", pack_dir.display()))?;
    #[cfg(not(target_os = "macos"))]
    let fp = format!("{}-{}", p.device.product_type(), p.build);
    let spec = p.device.instruction_set(&paths.spec);
    aot::precompile_pack(&mut p, &spec, &cache_dir, &fp, cancel, progress)
}
fn start() -> Result<i32> {
    let mut args = std::env::args().skip(1);
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--expand-pack-initial")) {
        let mut paths = std::env::args_os().skip(2).map(PathBuf::from);
        let dir = paths.next().context("expected a system pack directory")?;
        let output = paths.next().context("expected an output file")?;
        ensure!(paths.next().is_none(), "unexpected pack expansion argument");
        pack::expand_initial(&dir, &output)?;
        return Ok(0);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--prepare-shared-cache")) {
        let mut paths = std::env::args_os().skip(2).map(PathBuf::from);
        let dir = paths.next().context("expected a system pack directory")?;
        let output = paths.next().context("expected an output file")?;
        ensure!(paths.next().is_none(), "unexpected shared-cache argument");
        println!("{}", pack::prepare_shared_cache(&dir, &output)?);
        return Ok(0);
    }
    if std::env::args().nth(1).as_deref()==Some("--relift-startup-image") {
        let output=args.nth(1).context("expected output file")?;
        crate::startup::relift(&paths(None)?.spec,std::path::Path::new(&output))?;
        return Ok(0);
    }
    if std::env::args().nth(1).as_deref()==Some("--compile-startup-image") {
        args.next();
        let output = args.next().context("expected output file")?;
        let reuse = match args.next().as_deref() {
            None => false,
            Some("--reuse-embedded") => true,
            Some(other) => bail!("unexpected image option {other}"),
        };
        ensure!(args.next().is_none(), "unexpected image argument");
        crate::startup::compile_image(&paths(None)?.spec, std::path::Path::new(&output), reuse)?;
        return Ok(0);
    }
    let (mut program, mut pack, mut gui_test) = (None, None, false);
    let mut precompile = false;
    let mut export_device: Option<Option<String>> = None;
    let mut ssh_password = "alpine".to_owned();
    #[cfg(target_os="macos")]
    let (mut cli_device, mut cli_ios) = (None::<pack::Device>, None::<String>);
    #[cfg(target_os="macos")]
    let mut cli_profile: Option<String> = None;
    #[cfg(target_os="macos")]
    let mut clone_profile: Option<String> = None;
    #[cfg(target_os="macos")]
    let mut clone_name: Option<String> = None;
    #[cfg(target_os="macos")]
    let mut copy_volume = false;
    #[cfg(unix)]
    let mut instance_name: Option<String> = None;
    #[cfg(unix)]
    let mut log_file: Option<PathBuf> = None;
    let mut background_priority = false;
    let mut check_display = None;
    let mut jit = true;
    let mut limit = None;
    let mut hactivate_override = None;
    let mut port_forwards: Vec<port_forward::PortForwardSpec> = Vec::new();
    let mut dev_overlay = dev_overlay::DevOverlayConfig::default();
    let mut ssh_host_port: Option<u16> = None;
    let mut install_app: Option<PathBuf> = None;
    #[cfg(unix)]
    let mut control_socket: Option<PathBuf> = None;
    #[cfg(unix)]
    let mut telephony_bus_dir: Option<PathBuf> = None;
    #[cfg(unix)]
    let mut virtual_number: Option<String> = None;
    #[cfg(unix)]
    let mut usbmuxd_socket: Option<PathBuf> = None;
    let mut gdb_addr: Option<std::net::SocketAddr> = None;
    let mut gdb_target: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            #[cfg(target_os="macos")]
            "--device" => {
                let name = args.next().context("--device needs a device identifier (e.g. iPhone4,1 or iPod4,1)")?;
                cli_device = Some(pack::Device::from_arg(&name).with_context(|| format!("unknown device {name}"))?);
            }
            #[cfg(target_os="macos")]
            "--ios" => {
                let version = args.next().context("--ios needs a version")?;
                cli_ios = Some(version);
            }
            "--baseband-emulation" | "--offline-baseband" => modem_usb::enable(),
            "--dev-board" => sysctl::set_dev_board(true),
            "--hactivate" => hactivate_override = Some(true),
            "--no-hactivate" => hactivate_override = Some(false),
            "--check-display" => {
                check_display = Some((
                    PathBuf::from(
                        args.next()
                            .context("--check-display needs a reference directory")?,
                    ),
                    PathBuf::from(
                        args.next()
                            .context("--check-display needs an evidence directory")?,
                    ),
                ))
            }
            "--run" => program = Some(args.next().context("--run needs a guest path")?),
            "--camera-frame" => {let path=args.next().context("--camera-frame needs a single-frame Y4M file")?;camera_frame::SOURCE.set(camera_frame::Source::open(std::path::Path::new(&path))?).map_err(|_| anyhow::anyhow!("camera frame already selected"))?;}
            "--pack" => {
                pack = Some(PathBuf::from(
                    args.next().context("--pack needs a directory")?,
                ))
            }
            "--interp" => jit = false,
            "--limit" => {
                limit = Some(
                    args.next()
                        .context("--limit needs an instruction count")?
                        .parse::<u64>()?,
                )
            }
            "--ui-smoke" => gui_test = true,
            "--precompile-cache" => precompile = true,
            "--export-device" => {
                export_device = Some(args.next().filter(|value| !value.starts_with("--")));
            }
            "--ssh-password" => {
                ssh_password = args.next().context("--ssh-password needs a password")?;
            }
            "--forward" => {
                let spec = args
                    .next()
                    .context("--forward needs [HOST:]HOST_PORT:GUEST_PORT (e.g. 2222:22)")?;
                port_forwards.push(port_forward::PortForwardSpec::parse(&spec)?);
            }
            "--ssh" => {
                dev_overlay.enabled = true;
            }
            "--ssh-port" => {
                let p: u16 = args
                    .next()
                    .context("--ssh-port needs a host TCP port")?
                    .parse()
                    .context("invalid --ssh-port")?;
                ensure!(p != 0, "--ssh-port must be non-zero");
                dev_overlay.enabled = true;
                ssh_host_port = Some(p);
            }
            "--ssh-authorized-key" => {
                let p = PathBuf::from(
                    args.next()
                        .context("--ssh-authorized-key needs a public key file path")?,
                );
                dev_overlay.enabled = true;
                dev_overlay.authorized_key_file = Some(p);
            }
            "--dev-overlay" => {
                let p = PathBuf::from(
                    args.next()
                        .context("--dev-overlay needs a directory containing openssh.tar.gz / openssl.tar.gz")?,
                );
                dev_overlay.enabled = true;
                dev_overlay.source_dir = Some(p);
            }
            "--cydia" => {
                dev_overlay.cydia = true;
            }
            #[cfg(unix)]
            "--usbmuxd" => {
                usbmuxd_socket = Some(PathBuf::from(
                    args.next()
                        .context("--usbmuxd needs a Unix domain socket path")?,
                ));
            }
            "--gdb" => {
                let spec = args
                    .next()
                    .context("--gdb needs [HOST:]PORT (e.g. 127.0.0.1:1234)")?;
                gdb_addr = Some(gdb_rsp::GdbConfig::parse_addr(&spec)?);
            }
            "--gdb-target" => {
                gdb_target = Some(
                    args.next()
                        .context("--gdb-target needs a process path substring")?,
                );
            }
            "--install-app" | "--install-ipa" => {
                install_app = Some(PathBuf::from(
                    args.next()
                        .context("--install-app needs a path to a .app bundle or .ipa archive")?,
                ));
            }
            #[cfg(unix)]
            "--control-socket" => {
                control_socket = Some(PathBuf::from(
                    args.next()
                        .context("--control-socket needs a Unix domain socket path")?,
                ));
            }
            #[cfg(unix)]
            "--telephony-bus-dir" => {
                telephony_bus_dir = Some(PathBuf::from(
                    args.next()
                        .context("--telephony-bus-dir needs a directory path")?,
                ));
            }
            #[cfg(unix)]
            "--virtual-number" => {
                virtual_number = Some(
                    args.next()
                        .context("--virtual-number needs a local simulated number (e.g. 5550101)")?,
                );
            }
            #[cfg(target_os="macos")]
            "--profile" => {
                cli_profile = Some(
                    args.next()
                        .context("--profile needs a profile identifier")?,
                );
            }
            #[cfg(unix)]
            "--instance" => {
                instance_name = Some(
                    args.next()
                        .context("--instance needs an instance name")?,
                );
            }
            #[cfg(unix)]
            "--log-file" => {
                log_file = Some(PathBuf::from(
                    args.next()
                        .context("--log-file needs a file path")?,
                ));
            }
            "--background" => {
                background_priority = true;
            }
            #[cfg(target_os="macos")]
            "--clone-profile" => {
                clone_profile = Some(
                    args.next()
                        .context("--clone-profile needs a source profile identifier")?,
                );
            }
            #[cfg(target_os="macos")]
            "--clone-name" => {
                clone_name = Some(
                    args.next()
                        .context("--clone-name needs a display name")?,
                );
            }
            #[cfg(target_os="macos")]
            "--copy-volume" => {
                copy_volume = true;
            }
            "--help" | "-h" => {
                println!(
                    "armv7-runtime [--pack DIRECTORY] [--device DEVICE] [--ios VERSION] [--profile PROFILE_ID] [--instance NAME] [--log-file PATH] [--background] [--clone-profile SOURCE_ID [--clone-name NAME] [--copy-volume]] [--baseband-emulation | --offline-baseband] [--hactivate | --no-hactivate] [--dev-board] [--ssh] [--ssh-port PORT] [--ssh-authorized-key PUBKEY] [--dev-overlay DIR] [--cydia] [--forward [HOST:]HOST_PORT:GUEST_PORT] [--usbmuxd PATH.sock] [--gdb [HOST:]PORT] [--gdb-target SUBSTR] [--control-socket PATH.sock] [--install-app PATH.app|PATH.ipa] [--run /guest/program] [--interp] [--limit INSTRUCTIONS]\nRun without --run to open the native desktop interface. Its toolbar and Device panel on macOS select the device (iPhone4,1 or iPod4,1), iOS version, activation mode (Virtual Hactivation or Real Donor Dump), baseband emulation, device identity and activation record.\n--profile ID selects a specific managed profile/environment for this instance without mutating shared settings.\n--instance NAME labels this instance in the instance registry, window title, volume lock, and control socket status.\n--log-file PATH writes an isolated per-instance console log file.\n--background lowers background JIT/translator worker concurrency so foreground interactive instances keep priority.\n--clone-profile ID creates a sibling environment under the same device identity (add --copy-volume to copy the last saved data volume snapshot).\n--hactivate activates offline on the retail board using a synthetic random identity.\n--no-hactivate disables Hactivation and keeps stock unmodified lockdownd.\n--dev-board reports the DEV board name, which lockdownd activates without an activation record.\n--ssh enables the isolated in-memory OpenSSH/CLI dev overlay and forwards 127.0.0.1:2222 -> guest:22 (override with --ssh-port or --forward).\n--cydia enables the optional Cydia.app / dpkg / apt developer overlay in memory (never modifies system.raw).\n--forward [HOST:]HOST_PORT:GUEST_PORT forwards inbound host TCP connections into the guest.\n--usbmuxd PATH exposes a user-space virtual usbmuxd Unix socket for libimobiledevice tools (USBMUXD_SOCKET_ADDRESS=UNIX:PATH).\n--gdb [HOST:]PORT starts the built-in ARMv7 GDB/LLDB RSP debugging stub (filter multi-process target with --gdb-target SUBSTR).\n--control-socket PATH exposes a local Unix-domain JSON-RPC 2.0 control server (screenshot, touch, keyboard, button, logs, perf_snapshot, stop/reboot) in both GUI and headless modes.\n--install-app PATH installs an ARMv7 .app bundle or .ipa archive into the active profile's persistent data volume.\n--check-display REFERENCE_DIR EVIDENCE_DIR verifies lock, sleep, wake and unlock without opening a window."
                );
                return Ok(0);
            }
            _ if arg.starts_with('/') && program.is_none() => program = Some(arg),
            _ => bail!("unknown option {arg}"),
        }
    }
    let mut paths = paths(pack)?;
    paths.hactivate_override = hactivate_override;
    if dev_overlay.enabled && !port_forwards.iter().any(|f| f.guest_port == 22) {
        let host_port = ssh_host_port.unwrap_or(2222);
        port_forwards.push(port_forward::PortForwardSpec::parse(&format!("{host_port}:22"))?);
    }
    paths.port_forwards = port_forwards;
    paths.dev_overlay = dev_overlay;
    if let Some(listen_addr) = gdb_addr {
        paths.gdb = Some(gdb_rsp::GdbConfig {
            listen_addr,
            target_filter: gdb_target,
        });
    } else if gdb_target.is_some() {
        bail!("--gdb-target requires --gdb [HOST:]PORT");
    }
    #[cfg(unix)]
    {
        paths.usbmuxd_socket = usbmuxd_socket;
        paths.control_socket = control_socket;
        paths.control_mode = if program.is_some() { "headless" } else { "gui" };
        paths.instance_name = instance_name;
        paths.log_file = log_file;
        paths.telephony_bus_dir = telephony_bus_dir;
        paths.virtual_number = virtual_number;
    }
    paths.background_priority = background_priority;
    #[cfg(target_os="macos")]
    {
        paths.baseband_switch = modem_usb::enabled();
        if let Some(profile_id) = cli_profile {
            let config_dir = paths
                .config_dir
                .as_deref()
                .context("--profile requires the packaged app storage")?;
            let profile = profiles::load(config_dir, &profile_id)
                .with_context(|| format!("load profile {profile_id:?}"))?;
            if let Some(dev) = cli_device {
                ensure!(
                    profile.device == dev,
                    "profile {profile_id:?} belongs to {}, not {}",
                    profile.device.product_type(),
                    dev.product_type()
                );
            } else {
                cli_device = Some(profile.device);
            }
            paths.profile_override = Some(profile_id);
        }
        if cli_device.is_some() || cli_ios.is_some() {
            ensure!(paths.config_dir.is_some(), "--device and --ios require the packaged installer");
            let device = cli_device.unwrap_or(pack::Device::IPhone4_1);
            let release = match cli_ios.as_deref() {
                Some(version) => firmware::Release::find_by_device_and_version(device, version)
                    .with_context(|| format!("unknown iOS version {version} for {}", device.product_type()))?,
                None => firmware::Release::default_for_device(device)
                    .with_context(|| format!("no iOS release for {}", device.product_type()))?,
            };
            paths.select(release);
        }
        if let Some(src_profile_id) = clone_profile {
            let config_dir = paths
                .config_dir
                .as_deref()
                .context("--clone-profile requires the packaged app storage")?;
            let src_profile = profiles::load(config_dir, &src_profile_id)
                .with_context(|| format!("load source profile {src_profile_id:?}"))?;
            let target_release = if cli_ios.is_some() || src_profile.device == paths.release.device {
                if paths.release.device == src_profile.device {
                    paths.release
                } else {
                    firmware::Release::find_by_device_and_version(
                        src_profile.device,
                        cli_ios.as_deref().unwrap_or(paths.release.version),
                    )
                    .or_else(|| firmware::Release::default_for_device(src_profile.device))
                    .with_context(|| format!("no iOS release for {}", src_profile.device.product_type()))?
                }
            } else {
                firmware::Release::default_for_device(src_profile.device)
                    .with_context(|| format!("no iOS release for {}", src_profile.device.product_type()))?
            };
            let res = profiles::clone_environment_with_volume(
                config_dir,
                paths.storage_dir().as_deref(),
                &src_profile_id,
                target_release,
                clone_name.as_deref(),
                copy_volume,
            )?;
            println!(
                "cloned profile={} name={:?} device={} ios={} volume_copied={} bytes={} source_locked={}",
                res.profile.id,
                res.profile.name,
                res.profile.device.product_type(),
                target_release.version,
                res.volume_copied,
                res.copied_volume_bytes,
                res.source_locked,
            );
            return Ok(0);
        }
    }
    if let Some((refs, evidence)) = check_display {
        display_acceptance::check(paths, refs, evidence)?;
        return Ok(0);
    }
    if let Some(app_path) = install_app {
        #[cfg(target_os = "macos")]
        {
            let storage = paths
                .storage_dir()
                .context("--install-app requires the packaged app storage directory")?;
            let helper = paths.spec.with_file_name("firmware-tools").join("dmg");
            let cancel = Arc::new(AtomicBool::new(false));
            let image = firmware::install(
                paths.release,
                &storage,
                &helper,
                &cancel,
                &paths.firmware_progress,
                &mut |s| eprintln!("{}", s.trim_end()),
            )?;
            paths.firmware_progress.clear();
            let pack_dir = paths.pack_dir();
            let mut p = pack::Pack::open_with_identity(&pack_dir, Some(image), None)
                .with_context(|| format!("open system pack {}", pack_dir.display()))?;
            let vol_dir = paths
                .active_volume_dir()
                .unwrap_or_else(|| paths.release.volume_dir(&storage));
            let legacy_dir = paths.release.volume_dir(&storage);
            if vol_dir != legacy_dir {
                let _ = profiles::migrate_legacy_volume_if_needed(&legacy_dir, &vol_dir);
            }
            let volume = pack::user_volume::UserVolume::open(vol_dir, &p)?;
            let outcome = app_install::install_app_into_pack(&mut p, &app_path)?;
            volume.save(&p).context("save iPhone data volume after app install")?;
            println!(
                "installed bundle_id={} name={:?} app={} uuid={} path={} replaced={} files={}",
                outcome.bundle_id,
                outcome.display_name,
                outcome.app_dir_name,
                outcome.uuid,
                outcome.guest_app_path,
                outcome.replaced_existing,
                outcome.files_installed
            );
            return Ok(0);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = app_path;
            bail!("--install-app is currently supported on macOS");
        }
    }
    if let Some(udid) = export_device {
        let config_dir = paths
            .config_dir
            .clone()
            .context("--export-device requires the packaged app storage")?;
        let request = crate::device_export::ExportRequest {
            udid: udid.unwrap_or_default(),
            password: ssh_password,
            config_dir,
            storage_dir: paths.storage_dir(),
            name: None,
        };
        match crate::device_export::export_from_device(&request, &|message| println!("{message}"))? {
            crate::device_export::ExportImportResult::Imported(outcome) => {
                println!(
                    "exported profile={} serial={} udid={} records={} mode={} bundle={}",
                    outcome.profile_id,
                    outcome.serial,
                    outcome.udid,
                    outcome.records,
                    outcome.mode,
                    outcome.bundle.display()
                );
            }
            crate::device_export::ExportImportResult::NeedsDuplicateDecision(pending) => {
                let ids: Vec<String> = pending
                    .inspection
                    .matching_environments
                    .iter()
                    .map(|e| e.profile.id.clone())
                    .collect();
                let serial = pending.serial.clone();
                crate::device_export::cancel_pending_usb_export(pending);
                anyhow::bail!(
                    "device identity ({serial}) already exists in profile library ({}); use Device Inspector to choose Reuse or Create new environment without overwriting existing data",
                    ids.join(", ")
                );
            }
        }
        return Ok(0);
    }
    if precompile {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(aot::Progress::default());
        let summary = precompile_cache(&paths, &cancel, &progress, |s| println!("{}", s.trim_end()))?;
        println!(
            "precompile complete: targets={} seeds={} compiled={}/{} saved={}/{} size={:.1} MB elapsed={:.2}s",
            summary.targets,
            summary.seeds,
            summary.compiled_groups,
            summary.compiled_native,
            summary.saved_groups,
            summary.saved_native,
            summary.bytes as f64 / 1e6,
            summary.elapsed_secs
        );
        return Ok(0);
    }
    #[cfg(unix)]
    let has_control = paths.control_socket.is_some() || paths.usbmuxd_socket.is_some();
    #[cfg(not(unix))]
    let has_control = false;
    let limit = limit.unwrap_or(
        if program.is_some()
            && !paths.dev_overlay.any_enabled()
            && paths.port_forwards.is_empty()
            && !has_control
            && paths.gdb.is_none()
        {
            2_000_000_000
        } else {
            u64::MAX
        },
    );
    ensure!(limit > 0, "empty instruction budget");
    if let Some(name) = program {
        ensure!(!gui_test, "--ui-smoke requires the desktop interface");
        loop {
            let stop = Arc::new(AtomicBool::new(false));
            let res = run(
                &paths,
                &name,
                jit,
                limit,
                &stop,
                Default::default(),
                Default::default(),
                |s| println!("{}", s.trim_end()),
            );
            #[cfg(unix)]
            let action = paths.external_action.swap(
                control_socket::ACTION_NONE,
                std::sync::atomic::Ordering::AcqRel,
            );
            match res {
                Ok(code) => {
                    #[cfg(unix)]
                    if action == control_socket::ACTION_REBOOT {
                        continue;
                    }
                    return Ok(code as i32);
                }
                Err(e)
                    if stop.load(std::sync::atomic::Ordering::Relaxed)
                        && e.to_string() == "stopped" =>
                {
                    #[cfg(unix)]
                    if action == control_socket::ACTION_REBOOT {
                        continue;
                    }
                    return Ok(0);
                }
                Err(e) => return Err(e),
            }
        }
    }
    ui::open(paths, jit, limit, gui_test);
    Ok(0)
}
fn main() {
    #[cfg(windows)]
    ui::attach_console();
    match start() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(1)
        }
    }
}

mod display_acceptance;
