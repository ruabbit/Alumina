#![cfg_attr(windows, windows_subsystem = "windows")]
mod camera_frame;
mod camera_isp;
mod aot;
mod arm;
mod clock;
mod attributes;
mod display;
mod events;
mod files;
#[cfg(target_os="macos")]
mod firmware;
#[cfg(target_os="macos")]
mod donor;
#[cfg(target_os="macos")]
mod settings;
mod gli;
mod inet;
#[cfg(target_os="macos")]
mod host_net;
mod wireless;
#[cfg(test)]
mod isa_tests;
mod input;
#[cfg(target_os="macos")]
mod mac_input;
mod io_service;
#[cfg(target_os="macos")]
mod modular_power;
mod ios5_qmi_session;
mod modem_usb;
mod radio_query;
mod iokit;
mod kernel;
#[cfg(target_os = "macos")]
mod hactivate;
mod launch_cache;
mod mach;
mod ool;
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
    /// `--offline-baseband` forces the virtual modem on for this launch.
    #[cfg(target_os="macos")]
    baseband_switch: bool,
}
impl Paths {
    fn identity(&self) -> Option<PathBuf> {
        #[cfg(target_os="macos")]
        if let Some(path) = self.settings.identity(self.release.device) { return Some(path.clone()); }
        #[cfg(not(target_os = "macos"))]
        let _ = self;
        std::env::var_os("ALUMINA_DEVICE_IDENTITY").map(PathBuf::from)
    }
}
#[cfg(target_os="macos")]
impl Paths {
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
        self.settings.activation_records(self.release.device).cloned()
            .or_else(|| std::env::var_os("ALUMINA_ACTIVATION_RECORDS").map(PathBuf::from))
    }
    fn data_volume(&self) -> Option<PathBuf> {
        self.storage_dir().map(|root| self.release.volume_dir(&root).join("user-volume.bin"))
    }
    fn erase_data_volume(&self) -> Result<()> {
        let path = self.data_volume().context("the data volume needs the packaged app")?;
        ensure!(path.is_file(), "this system has no saved data volume");
        std::fs::remove_file(&path).with_context(|| format!("erase {}", path.display()))
    }
    /// Why the interface refuses to launch: a record chosen in the panel
    /// that belongs to another device can only boot to the activation screen.
    /// Records named on the command line keep their experimental behaviour.
    fn record_mismatch(&self) -> Option<String> {
        let records = self.settings.activation_records(self.release.device)?;
        let udid = donor::identity(&self.identity()?).ok()?.udid?;
        matches!(donor::records(records, Some(&udid)), Ok(donor::Records::Foreign))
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
        let settings = settings::Settings::load(&config_dir);
        let storage = settings.storage_dir.as_deref().unwrap_or(&config_dir);
        return Ok(Paths {
            release, pack: release.system_dir(storage), spec: root.join("resources"),
            config_dir: Some(config_dir), firmware_progress: Default::default(),
            settings, baseband_switch: false,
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
        baseband_switch: false,
    })
}
fn run(
    paths: &Paths,
    guest: &str,
    jit: bool,
    limit: u64,
    stop: &Arc<AtomicBool>,
    input: input::Input,
    screen: display::Monitor,
    mut report: impl FnMut(String),
) -> Result<u32> {
    report(format!("Loading {guest}"));
    #[cfg(target_os="macos")]
    let storage = paths.storage_dir();
    #[cfg(target_os="macos")]
    let image = storage.as_deref().map(|storage| {
        let helper = paths.spec.with_file_name("firmware-tools").join("dmg");
        let installed = firmware::install(paths.release, storage, &helper, stop, &paths.firmware_progress, &mut report);
        paths.firmware_progress.clear();
        installed
    }).transpose()?;
    #[cfg(not(target_os="macos"))]
    let image = None;
    // The pack consults the modem switch while it chooses launch jobs, so the
    // interface option has to be in effect before the pack opens.
    #[cfg(target_os="macos")]
    modem_usb::set_enabled(paths.baseband_enabled());
    let identity = paths.identity();
    #[cfg(target_os="macos")]
    let pack_dir = paths.pack_dir();
    #[cfg(not(target_os="macos"))]
    let pack_dir = paths.pack.clone();
    let mut p = pack::Pack::open_with_identity(&pack_dir, image, identity.as_deref())
        .with_context(|| format!("open system pack {}", pack_dir.display()))?;
    #[cfg(target_os="macos")]
    let user_volume = storage.as_deref().filter(|_| guest == "/sbin/launchd")
        .map(|root| pack::user_volume::UserVolume::open(paths.release.volume_dir(root), &p)).transpose()?;
    // A donor activation record belongs to the fresh data volume it is stitched
    // into, exactly like a record restored with the image. Later boots must keep
    // whatever lockdownd itself did with the record, so they never re-inject it.
    #[cfg(target_os="macos")]
    if user_volume.as_ref().is_some_and(|volume| volume.fresh)
        && let Some(records) = paths.activation_records()
    {
        let prefix = pack::activation_prefix(&records)
            .with_context(|| format!("read activation records {}", records.display()))?;
        p.inject_files_at(&records, prefix)
            .with_context(|| format!("inject activation records {}", records.display()))?;
    }
    let offline_modem = p.n94_snapshot && p.device.has_baseband() && modem_usb::enabled();
    let mut m = Box::new(machine::Machine::new(p, &paths.spec, guest, jit)?);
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
            startup::install_disk_cache(&m.world.lifts, &m.vm.cpu, &paths.spec, cache_dir, fp)
        {
            eprintln!("jit-cache load skipped: {e:#}");
        }
    }
    report(format!(
        "{} at {:#010x}",
        if jit { "Native JIT" } else { "Interpreter" },
        m.vm.cpu.read_pc()
    ));
    std::rc::Rc::get_mut(&mut m.world).unwrap().input = input;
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
    m.world.display.borrow_mut().monitor = screen;
    let result = m.run(limit, stop, &mut report);
    #[cfg(target_os="macos")]
    if let Some(volume) = &m.world.user_volume && (result.is_ok() || stop.load(std::sync::atomic::Ordering::Relaxed)) {
        volume.save(&m.pack).context("save iPhone data volume")?;
    }
    if let Some((cache_dir, fp)) = jit_cache.as_ref()
        && (result.is_ok() || stop.load(std::sync::atomic::Ordering::Relaxed))
    {
        if let Err(e) =
            startup::save_disk_cache(&m.world.lifts, &m.vm.cpu, &paths.spec, cache_dir, fp)
        {
            eprintln!("jit-cache save skipped: {e:#}");
        }
    }
    result?;
    m.exit_code.context("missing exit code")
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
    aot::precompile_pack(&mut p, &paths.spec, &cache_dir, &fp, cancel, progress)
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
    #[cfg(target_os="macos")]
    let (mut cli_device, mut cli_ios) = (None::<pack::Device>, None::<String>);
    let mut check_display = None;
    let mut jit = true;
    let mut limit = None;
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
            "--offline-baseband" => modem_usb::enable(),
            "--dev-board" => sysctl::set_dev_board(true),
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
            "--help" | "-h" => {
                println!(
                    "armv7-runtime [--pack DIRECTORY] [--device DEVICE] [--ios VERSION] [--offline-baseband] [--dev-board] [--run /guest/program] [--interp] [--limit INSTRUCTIONS]\nRun without --run to open the native desktop interface. Its toolbar and Device panel on macOS select the device (iPhone4,1 or iPod4,1), iOS version, offline baseband, device identity and activation record.\n--dev-board reports the DEV board name, which lockdownd activates without an activation record.\n--check-display REFERENCE_DIR EVIDENCE_DIR verifies lock, sleep, wake and unlock without opening a window."
                );
                return Ok(0);
            }
            _ if arg.starts_with('/') && program.is_none() => program = Some(arg),
            _ => bail!("unknown option {arg}"),
        }
    }
    let mut paths = paths(pack)?;
    #[cfg(target_os="macos")]
    {
        paths.baseband_switch = modem_usb::enabled();
        if cli_device.is_some() || cli_ios.is_some() {
            ensure!(paths.config_dir.is_some(), "--device and --ios require the packaged installer");
            let device = cli_device.unwrap_or(pack::Device::IPhone4_1);
            let release = match cli_ios.as_deref() {
                Some(version) => firmware::Release::find_by_device_and_version(device, version)
                    .with_context(|| format!("unknown iOS version {version} for {}", device.product_type()))?,
                None => firmware::Release::default_for_device(device),
            };
            paths.select(release);
        }
    }
    if let Some((refs, evidence)) = check_display {
        display_acceptance::check(paths, refs, evidence)?;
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
    let limit = limit.unwrap_or(if program.is_some() {
        2_000_000_000
    } else {
        u64::MAX
    });
    ensure!(limit > 0, "empty instruction budget");
    if let Some(name) = program {
        ensure!(!gui_test, "--ui-smoke requires the desktop interface");
        return Ok(run(
            &paths,
            &name,
            jit,
            limit,
            &Arc::new(AtomicBool::new(false)),
            Default::default(),
            Default::default(),
            |s| println!("{}", s.trim_end()),
        )? as i32);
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
