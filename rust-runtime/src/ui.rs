use crate::{Paths, run};
use egui::{CentralPanel, Color32, ScrollArea, SidePanel, TopBottomPanel};
use miniquad as mq;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::Instant,
};

static UI_ACTIVE: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

pub fn request_redraw() {
    if !UI_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    if !WAKE_PENDING.swap(true, Ordering::AcqRel) {
        mq::window::schedule_update();
        #[cfg(target_os = "macos")]
        crate::mac_input::wake_event_loop();
    }
}

struct Desktop {
    texture:Option<egui::TextureHandle>,last_frame:u64,touch:Option<(f32,f32)>,
    uploaded_pixels: Option<Arc<[u8]>>,
    display_percent: f32,
    splitter: DisplaySplitter,
    traced_viewport: Option<[i32; 7]>,
    graphics: Box<dyn mq::RenderingBackend>,
    ui: egui_miniquad::EguiMq,
    paths: Paths,
    guest: String,
    jit: bool,
    limit: u64,
    messages: Option<Receiver<Event>>,
    input: crate::input::Input,
    screen: crate::display::Monitor,
    stop: Arc<AtomicBool>,
    log: ConsoleLog,
    status: String,
    started: Instant,
    smoke: bool,
    quit_after_stop: bool,
    device_panel: bool,
    confirm_erase: bool,
    #[cfg(target_os = "macos")]
    precompile: Option<PrecompileJob>,
    #[cfg(target_os = "macos")]
    cache_status: Option<(String, crate::startup::DiskCacheStatus)>,
}
#[cfg(target_os = "macos")]
struct PrecompileJob {
    rx: Receiver<Result<crate::aot::Summary, String>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<crate::aot::Progress>,
}
#[cfg(target_os = "macos")]
enum CacheAction {
    None,
    Start,
    Cancel,
}
#[derive(Default)]
struct DisplaySplitter {
    edge: Option<egui::Rect>,
    drag: Option<(f32, f32)>,
}
impl DisplaySplitter {
    fn begin(&mut self, pos: egui::Pos2, percent: f32) -> bool {
        if self.edge.is_some_and(|rect| rect.contains(pos)) {
            self.drag = Some((pos.x, percent));
        }
        self.drag.is_some()
    }

    fn percent_at(&self, x: f32) -> Option<f32> {
        self.drag.map(|(origin, percent)| {
            percent + (x - origin) * 100. / crate::display::WIDTH as f32
        })
    }
}
enum Event {
    Text(String),
    Finished(Result<u32, String>),
}
#[derive(Debug)]
struct LogRow {
    text: String,
    count: usize,
    missing_tables: Vec<String>,
}

fn missing_drop_table(line: &str) -> Option<&str> {
    let (table, missing) = line.strip_prefix("Could not prepare statement DROP TABLE ")?
        .split_once(", error code = 1, error message = no such table: ")?;
    (!table.is_empty() && table == missing && table.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(table)
}

impl LogRow {
    fn label(&self) -> String {
        if self.missing_tables.len() > 1 {
            format!("DROP TABLE: no such table  ×{}", self.missing_tables.len())
        } else if self.count == 1 {
            self.text.clone()
        } else {
            format!("{}  ×{}", self.text, self.count)
        }
    }
}
#[derive(Default)]
struct ConsoleLog {
    rows: Vec<LogRow>,
    metrics: Option<(f32, f32, egui::FontId, f32)>,
    ends: Vec<f32>,
}
impl ConsoleLog {
    fn append(&mut self, message: &str) {
        // Events delimit console entries, and a single write can contain multiple lines.
        for line in message.lines().chain(message.is_empty().then_some("")) {
            let missing = missing_drop_table(line);
            if let Some(last) = self.rows.last_mut()
                && (last.text == line || (missing.is_some() && !last.missing_tables.is_empty()))
            {
                if let Some(table) = missing { last.missing_tables.push(table.to_owned()); }
                last.count += 1;
                // The new count can wrap the label onto another line.
                self.ends.truncate(self.rows.len() - 1);
            } else {
                self.rows.push(LogRow { text: line.to_owned(), count: 1, missing_tables: missing.into_iter().map(str::to_owned).collect() });
            }
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        let log = &self.rows;
        ScrollArea::vertical().stick_to_bottom(true).show_viewport(ui, |ui, viewport| {
            let width = ui.available_width().max(1.);
            let spacing = ui.spacing().item_spacing.y;
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let metrics = (width, ui.ctx().pixels_per_point(), font.clone(), spacing);
            if self.metrics.as_ref() != Some(&metrics) {
                self.metrics = Some(metrics);
                self.ends.clear();
            }
            let layout = |ui: &egui::Ui, row: &LogRow| {
                ui.painter().layout(row.label(), font.clone(), Color32::from_gray(214), width)
            };
            let mut height = self.ends.last().copied().unwrap_or(0.);
            for entry in &log[self.ends.len()..] {
                height += layout(ui, entry).size().y + spacing;
                self.ends.push(height);
            }
            ui.set_height((height - spacing).max(0.));
            let first = self.ends.partition_point(|&end| end <= viewport.min.y);
            let end = (self.ends.partition_point(|&end| end < viewport.max.y) + 1).min(log.len());
            let top = ui.max_rect().top();
            let offset = if first == 0 {0.} else {self.ends[first-1]};
            let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top+offset..=top+height);
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |visible| {
                visible.skip_ahead_auto_ids(first);
                for entry in &log[first..end] {
                    let response = visible.label(layout(visible, entry));
                    if entry.missing_tables.len() > 1 {
                        response.on_hover_ui(|ui| { ui.label(entry.missing_tables.join(", ")); });
                    }
                }
            });
        });
    }
}
impl Desktop {
    fn new(paths: Paths, jit: bool, limit: u64, smoke: bool) -> Self {
        let mut graphics = mq::window::new_rendering_backend();
        let ui = egui_miniquad::EguiMq::new(&mut *graphics);
        ui.egui_ctx().set_visuals(egui::Visuals::dark());
        UI_ACTIVE.store(true, Ordering::Release);
        let guest = if smoke {
            "/Developer/host/hello_static_arm"
        } else {
            "/sbin/launchd"
        }
        .to_owned();
        let mut app = Self {
            texture:None,last_frame:0,touch:None,uploaded_pixels:None,traced_viewport:None,display_percent:if cfg!(target_os="macos") {75.0} else {50.0},
            splitter: Default::default(),
            graphics,
            ui,
            paths,
            guest,
            jit,
            limit,
            messages: None,
            input: Default::default(),
            screen:Default::default(),
            stop: Arc::new(AtomicBool::new(false)),
            log: Default::default(),
            status: String::new(),
            started: Instant::now(),
            smoke,
            quit_after_stop: false,
            device_panel: false,
            confirm_erase: false,
            #[cfg(target_os = "macos")]
            precompile: None,
            #[cfg(target_os = "macos")]
            cache_status: None,
        };
        #[cfg(target_os="macos")]
        let auto_start = app.paths.system_image().is_none_or(|path| path.is_file()) || smoke;
        #[cfg(not(target_os="macos"))]
        let auto_start = true;
        if auto_start { app.launch(); }
        #[cfg(target_os="macos")]
        if let Some(directory)=std::env::var_os("ARMV7_QA_WINDOW_MOTION") {
            let (screen,input)=(app.screen.clone(),app.input.clone());
            thread::spawn(move || {
                let result=crate::display_acceptance::measure_window_motion(screen,input,directory.into());
                if let Err(e)=result {eprintln!("Window motion check failed: {e:#}");std::process::exit(1);}
                std::process::exit(0);
            });
        }

        app
    }
    fn launch(&mut self) {
        if self.messages.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.precompile.is_some() {
            return;
        }
        #[cfg(target_os="macos")]
        if let Some(reason) = self.paths.record_mismatch() { self.status = reason; return; }
        #[cfg(target_os="macos")]
        if let Err(error) = self.paths.remember() { self.status=error.to_string(); return; }
        let (tx, rx) = mpsc::channel();
        self.messages = Some(rx);
        self.stop = Arc::new(AtomicBool::new(false));
        self.log = ConsoleLog::default();
        self.started = Instant::now();
        self.status = "Running".into();
        let (paths, guest, jit, limit, stop) = (
            self.paths.clone(),
            self.guest.clone(),
            self.jit,
            self.limit,
            self.stop.clone(),
        );
        self.input = Default::default();
        let input = self.input.clone();
        self.last_frame=0;self.texture=None;self.uploaded_pixels=None;self.touch=None;self.screen=Default::default(); let screen=self.screen.clone();
        thread::spawn(move || {
            let notify = |ev| {
                let _ = tx.send(ev);
                request_redraw();
            };
            let res = run(&paths, &guest, jit, limit, &stop, input, screen, |s| {
                notify(Event::Text(s))
            })
            .map_err(|e| format!("{e:#}"));
            notify(Event::Finished(res));
        });
    }
    fn collect(&mut self) {
        if let Some(rx) = &self.messages {
            let mut done = false;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    Event::Text(s) => self.log.append(&s),
                    Event::Finished(result) => {
                        done = true;
                        self.status = match &result {
                            Ok(n) => format!("Exited · {n}"),
                            Err(_) if self.stop.load(Ordering::Relaxed) => "Stopped".into(),
                            Err(_) => "Stopped on guest error".into(),
                        };
                        if let Err(e) = &result {
                            self.log.append(e)
                        }
                        if self.smoke {
                            if matches!(result, Ok(42))
                                && self
                                    .log
                                    .rows
                                    .iter()
                                    .any(|row| row.text == "hello from armv7 (static, arm)")
                            {
                                mq::window::schedule_update()
                            } else {
                                eprintln!("Native window smoke failed: {:?}", self.log.rows);
                                std::process::exit(1)
                            }
                        }
                    }
                }
            }
            if done {
                self.messages = None;
                #[cfg(target_os = "macos")]
                {
                    self.cache_status = None;
                }
                if self.quit_after_stop {
                    mq::window::quit();
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(job) = &self.precompile
            && let Ok(result) = job.rx.try_recv()
        {
            let cancelled = job.cancel.load(Ordering::Relaxed);
            self.precompile = None;
            self.cache_status = None;
            match result {
                Ok(summary) => {
                    let msg = format!(
                        "Precompiled {} native blocks ({:.1} MB) in {:.1}s",
                        summary.saved_native,
                        summary.bytes as f64 / 1e6,
                        summary.elapsed_secs
                    );
                    self.log.append(&msg);
                    self.status = msg;
                }
                Err(_) if cancelled => {
                    self.status = "Cache precompile cancelled".into();
                }
                Err(err) => {
                    self.log.append(&err);
                    self.status = "Cache precompile failed".into();
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn start_precompile(&mut self) {
        if self.messages.is_some() || self.precompile.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(crate::aot::Progress::with_notifier(Arc::new(request_redraw)));
        self.status = format!(
            "Precompiling {} iOS {}…",
            self.paths.release.device.display_name(),
            self.paths.release.version
        );
        self.precompile = Some(PrecompileJob {
            rx,
            cancel: cancel.clone(),
            progress: progress.clone(),
        });
        let paths = self.paths.clone();
        thread::spawn(move || {
            let result = crate::precompile_cache(&paths, &cancel, &progress, |msg| {
                progress.set_stage(msg);
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            request_redraw();
        });
    }
}
/// Options that used to exist only as command-line switches. Every change is
/// saved with the firmware cache and applies to the next launch.
#[cfg(target_os = "macos")]
fn device_panel(
    ui: &mut egui::Ui,
    paths: &mut Paths,
    status: &mut String,
    confirm_erase: &mut bool,
    active: bool,
    precompile: Option<&PrecompileJob>,
    cache_status: &mut Option<(String, crate::startup::DiskCacheStatus)>,
) -> CacheAction {
    fn saved(paths: &Paths, status: &mut String) {
        *status = paths.save_settings().err().map(|error| format!("{error:#}")).unwrap_or_else(|| "Options saved".into());
    }
    let busy = active || precompile.is_some();
    let mut cache_action = CacheAction::None;
    ui.add_enabled_ui(!busy, |ui| {
    ui.add_space(6.);
    ui.heading("Device");
    ui.add_space(4.);
    if paths.release.device.has_baseband() {
        let mut baseband = paths.baseband_enabled();
        if ui.checkbox(&mut baseband, "Offline baseband").changed() {
            paths.settings.offline_baseband = Some(baseband);
            saved(paths, status);
        }
        ui.add(egui::Label::new("The packaged iPhone 4s modem with no SIM inserted.").wrap());
        if paths.release.offline_baseband_default() && !baseband {
            ui.colored_label(Color32::LIGHT_RED, "iOS 6 cannot report its baseband version or SIM status while this is off.");
        }
    } else {
        ui.weak(format!("No cellular baseband on {}.", paths.release.device.display_name()));
    }

    let device = paths.release.device;
    ui.add_space(8.);
    ui.label("Device identity");
    match paths.settings.identity(device) {
        Some(path) => {
            ui.add(egui::Label::new(path.display().to_string()).wrap());
            match crate::donor::identity(path) {
                Ok(identity) => {
                    match &identity.udid {
                        Some(udid) => { ui.label(format!("{} · {}", identity.serial, udid)); }
                        None => { ui.colored_label(Color32::LIGHT_RED, format!("Incomplete: missing {}", identity.missing.join(", "))); }
                    }
                }
                Err(error) => { ui.colored_label(Color32::LIGHT_RED, format!("{error:#}")); }
            }
        }
        None => { ui.weak(format!("Default virtual {}", device.short_name())); }
    }
    ui.horizontal(|ui| {
        if ui.button("Choose…").clicked() && let Some(path) = crate::settings::choose_path(false) {
            paths.settings.set_identity(device, Some(path));
            saved(paths, status);
        }
        if paths.settings.identity(device).is_some() && ui.button("Clear").clicked() {
            paths.settings.set_identity(device, None);
            saved(paths, status);
        }
    });

    ui.add_space(8.);
    ui.label("Activation record");
    ui.weak("Copied into the data volume when it is first created.");
    if let Some(path) = paths.settings.activation_records(device) {
        ui.add(egui::Label::new(path.display().to_string()).wrap());
        let udid = paths.identity().and_then(|path| crate::donor::identity(&path).ok()).and_then(|identity| identity.udid);
        let (color, text) = match crate::pack::activation_prefix(path)
            .and_then(|_| crate::donor::records(path, udid.as_deref()))
        {
            Ok(crate::donor::Records::Matching(count)) => (Color32::LIGHT_GREEN, format!("Matches this device · {count}")),
            Ok(crate::donor::Records::Foreign) => (Color32::LIGHT_RED, "Belongs to another device".to_owned()),
            Ok(crate::donor::Records::Unverified) => (Color32::YELLOW, "Cannot tell which device it belongs to".to_owned()),
            Ok(crate::donor::Records::Missing) => (Color32::LIGHT_RED, "No activation record found".to_owned()),
            Err(error) => (Color32::LIGHT_RED, format!("{error:#}")),
        };
        ui.colored_label(color, text);
    } else {
        ui.weak("None");
    }
    ui.horizontal(|ui| {
        if ui.button("Choose…").clicked() && let Some(path) = crate::settings::choose_path(true) {
            paths.settings.set_activation_records(device, Some(path));
            saved(paths, status);
        }
        if paths.settings.activation_records(device).is_some() && ui.button("Clear").clicked() {
            paths.settings.set_activation_records(device, None);
            saved(paths, status);
        }
    });

    ui.add_space(8.);
    ui.label("Data volume");
    let volume = paths.data_volume().filter(|path| path.is_file());
    let megabytes = volume.as_ref().and_then(|path| std::fs::metadata(path).ok()).map_or(0., |meta| meta.len() as f64 / 1e6);
    ui.weak(match (&volume, active) {
        (Some(_), _) => format!("Saved · {megabytes:.1} MB"),
        (None, true) => "New · this run saves it on stop".to_owned(),
        (None, false) => "New · created by the next launch".to_owned(),
    });
    if volume.is_some() {
        if *confirm_erase {
            ui.colored_label(Color32::YELLOW, "Erase apps, settings and the activation state?");
            ui.horizontal(|ui| {
                if ui.button("Erase").clicked() {
                    *status = paths.erase_data_volume().err().map(|error| format!("{error:#}")).unwrap_or_else(|| "Data volume erased".into());
                    *confirm_erase = false;
                }
                if ui.button("Cancel").clicked() { *confirm_erase = false; }
            });
        } else if ui.button("Erase data volume…").clicked() {
            *confirm_erase = true;
        }
    }

    ui.add_space(8.);
    ui.label("Storage");
    ui.weak("Keeps downloaded IPSWs, system images and data volumes.");
    if let Some(storage) = paths.storage_dir() {
        ui.add(egui::Label::new(storage.display().to_string()).wrap());
        if paths.settings.storage_dir.is_none() {
            ui.weak("Default location");
        }
        let system_state = if paths.release.has_system_image(&storage) {
            "Installed"
        } else {
            "Not installed"
        };
        let ipsw_state = if paths.release.has_cached_ipsw(&storage) {
            "Cached"
        } else {
            "None"
        };
        ui.weak(format!(
            "{} · iOS {}: system {system_state} · IPSW {ipsw_state}",
            paths.release.device.display_name(),
            paths.release.version
        ));
    }
    ui.horizontal(|ui| {
        if ui.button("Choose…").clicked() && let Some(path) = crate::settings::choose_path(true) {
            paths.settings.storage_dir = if paths.config_dir.as_deref() == Some(path.as_path()) {
                None
            } else {
                Some(path)
            };
            *confirm_erase = false;
            *cache_status = None;
            saved(paths, status);
        }
        if paths.settings.storage_dir.is_some() && ui.button("Use default").clicked() {
            paths.settings.storage_dir = None;
            *confirm_erase = false;
            *cache_status = None;
            saved(paths, status);
        }
    });
    });

    ui.add_space(8.);
    ui.label("Compiled cache");
    let bundled = paths.release.device == crate::pack::Device::IPhone4_1 && paths.release.build == "9A334";
    if bundled {
        ui.weak("Built-in · bundled native cache");
    } else if let Some(job) = precompile {
        let (done, total, groups, native, stage) = job.progress.snapshot();
        ui.add(egui::Label::new(stage).wrap());
        let frac = if total > 0 { (done as f32 / total as f32).clamp(0., 1.) } else { 0. };
        ui.add(egui::ProgressBar::new(frac).show_percentage());
        if groups > 0 {
            ui.weak(format!("{native} native / {groups} blocks · {done}/{total} functions"));
        }
        if ui.button("Cancel").clicked() {
            cache_action = CacheAction::Cancel;
        }
    } else if let Some(storage) = paths.storage_dir() {
        let key = format!("{}:{}", storage.display(), paths.release.fingerprint());
        if cache_status.as_ref().is_none_or(|(k, _)| k != &key) {
            let inspected = crate::startup::inspect_disk_cache(
                &paths.release.jit_cache_dir(&storage),
                &paths.release.fingerprint(),
            );
            *cache_status = Some((key, inspected));
        }
        let info = &cache_status.as_ref().unwrap().1;
        if info.valid {
            let mb = info.bytes as f64 / 1e6;
            if info.precompiled {
                ui.colored_label(
                    Color32::LIGHT_GREEN,
                    format!("Precompiled · {} native blocks · {mb:.1} MB", info.native),
                );
            } else {
                ui.weak(format!("Warm · {} native blocks · {mb:.1} MB", info.native));
            }
        } else {
            ui.weak("Not built · precompile for faster first boot and swiping");
        }
        let label = if info.valid && info.precompiled {
            "Rebuild cache"
        } else {
            "Precompile cache"
        };
        if ui.add_enabled(!active, egui::Button::new(label)).clicked() {
            cache_action = CacheAction::Start;
        }
    }
    cache_action
}
impl mq::EventHandler for Desktop {
    fn update(&mut self) {
        WAKE_PENDING.store(false, Ordering::Release);
        self.collect()
    }
    fn draw(&mut self) {
        let previous_frame=self.last_frame;
        self.graphics
            .begin_default_pass(mq::PassAction::clear_color(0.07, 0.08, 0.09, 1.));
        self.graphics.end_render_pass();
        let mut start = false;
        let active = self.messages.is_some();
        #[cfg(target_os = "macos")]
        let precompiling = self.precompile.is_some();
        #[cfg(not(target_os = "macos"))]
        let precompiling = false;
        let busy = active || precompiling;
        #[cfg(target_os = "macos")]
        let mut cache_action = CacheAction::None;
        self.ui.run(&mut *self.graphics, |_, ctx| {
            if self.smoke && !active {
                let dpi = mq::window::dpi_scale();
                let (width, height) = mq::window::screen_size();
                let px = ctx.screen_rect().size() * ctx.pixels_per_point();
                assert_eq!(ctx.native_pixels_per_point(), Some(dpi));
                assert!((px.x - width).abs() <= 1.0 && (px.y - height).abs() <= 1.0);
                println!("Native window scale {dpi}, framebuffer {width} × {height}, viewport {} × {} points", ctx.screen_rect().width(), ctx.screen_rect().height());
            }
            #[cfg(target_os = "macos")]
            let mut selected_zoom = None;
            TopBottomPanel::top("controls").show(ctx, |ui| {
                ui.add_space(8.);
                ui.horizontal_wrapped(|u| {
                    #[cfg(target_os="macos")]
                    if self.paths.config_dir.is_some() {
                        u.add_enabled_ui(!busy, |u| {
                            egui::ComboBox::from_id_salt("device-model")
                                .selected_text(self.paths.release.device.display_name())
                                .show_ui(u, |u| {
                                    for device in crate::pack::Device::ALL {
                                        if u.selectable_label(self.paths.release.device == device, device.display_name()).clicked()
                                            && self.paths.release.device != device
                                        {
                                            let next = crate::firmware::Release::find_by_device_and_version(device, self.paths.release.version)
                                                .unwrap_or_else(|| crate::firmware::Release::default_for_device(device));
                                            self.paths.select(next);
                                            self.confirm_erase = false;
                                            self.cache_status = None;
                                        }
                                    }
                                });
                            egui::ComboBox::from_id_salt("ios-version")
                                .selected_text(format!("iOS {}",self.paths.release.version))
                                .show_ui(u,|u| { for release in crate::firmware::Release::for_device(self.paths.release.device) {
                                    if u.selectable_label(std::ptr::eq(self.paths.release, release), format!("iOS {} ({})",release.version,release.build)).clicked() {
                                        self.paths.select(release);
                                        self.confirm_erase = false;
                                        self.cache_status = None;
                                    }
                                }});
                        });
                    }
                    u.label("Guest program");
                    u.add_enabled_ui(!busy, |u| {
                        egui::ComboBox::from_id_salt("program")
                            .selected_text(&self.guest)
                            .width(245.)
                            .show_ui(u, |u| {
                                for name in [
                                    "/sbin/launchd",
                                    "/Developer/host/hello_dyn",
                                    "/Developer/host/gles2",
                                    "/Developer/host/procs",
                                    "/Developer/host/machipc",
                                    "/Developer/host/hello_static_arm",
                                    "/Developer/host/hello_static_thumb",
                                ] {
                                    u.selectable_value(&mut self.guest, name.into(), name);
                                }
                            });
                        u.checkbox(&mut self.jit, "JIT");
                        if u.button("Run").clicked() {
                            start = true
                        }
                    });
                    if active && self.guest == "/sbin/launchd" {
                        for (label, kind) in [("Home", 4), ("Sleep / Wake", 6)] {
                            if u.button(label).clicked() {
                                crate::input::enqueue(&self.input, kind, 0., 0.);
                                crate::input::enqueue(&self.input, kind + 1, 0., 0.);
                            }
                        }
                    }
                    #[cfg(target_os="macos")]
                    egui::ComboBox::from_id_salt("guest-display-scale")
                        .selected_text(format!("{}%", (self.display_percent * 10.).round() / 10.))
                        .width(64.)
                        .show_ui(u, |u| {
                            for percent in [50., 75., 100.] {
                                if u.selectable_label((self.display_percent - percent).abs() < 0.05,
                                    format!("{percent}%")).clicked() { selected_zoom = Some(percent); }
                            }
                        });
                    #[cfg(target_os="macos")]
                    if self.paths.config_dir.is_some()
                        && u.add(egui::Button::new("Device").selected(self.device_panel)).clicked()
                    {
                        self.device_panel = !self.device_panel;
                    }
                    #[cfg(target_os="macos")]
                    u.menu_button("Network", |u| {
                        let wifi=crate::wireless::snapshot();
                        u.label(if wifi.simulated {"Simulated Wi-Fi"} else {"Mac Wi-Fi"});
                        if wifi.simulated && u.button("Use Mac Wi-Fi names…").clicked() {
                            crate::wireless::request_access();
                        }
                        if !wifi.simulated && wifi.current.is_none() {u.label("Mac Wi-Fi disconnected");}
                        for (name,ap) in &wifi.networks {let connected=wifi.current.as_ref()==Some(name);u.label(format!("{name}  {} dBm{}",ap.rssi,if connected {" (connected)"} else {""}));}
                    });
                    if u.add_enabled(active, egui::Button::new("Stop")).clicked() {
                        self.stop.store(true, Ordering::Relaxed)
                    }
                });
                ui.add_space(8.);
            });
            TopBottomPanel::bottom("status").show(ctx, |u| {
                u.horizontal(|u| {
                    u.label(&self.status);
                    u.separator();
                    u.label(self.paths.pack.display().to_string());
                    #[cfg(target_os="macos")]
                    if self.paths.config_dir.is_some() && self.paths.release.device.has_baseband() {
                        u.separator();
                        u.label(format!("Offline baseband {}", if self.paths.baseband_enabled() {"on"} else {"off"}));
                    }
                });
            });
            let frame=self.screen.lock().unwrap().clone();
            #[cfg(target_os="macos")]
            if let Some(percent) = selected_zoom { self.display_percent = percent; }
            if self.last_frame!=frame.sequence {
                self.last_frame=frame.sequence;
                if let Some(pixels)=&frame.pixels {
                    let width = crate::display::WIDTH;
                    let stride = width * 4;
                    if let (Some(texture), Some(previous)) = (&mut self.texture, &self.uploaded_pixels) {
                        if let Some(rows) = changed_rows(previous, pixels, stride) {
                            let region = &pixels[rows.start * stride..rows.end * stride];
                            let image = egui::ColorImage::from_rgba_premultiplied([width, rows.len()], region);
                            texture.set_partial([0, rows.start], image, egui::TextureOptions::LINEAR);
                            if crate::display::trace_time().is_some() { eprintln!("window-upload {} {}", frame.sequence, region.len()); }
                        }
                    } else {
                        let image = egui::ColorImage::from_rgba_premultiplied([width, crate::display::HEIGHT], pixels);
                        self.texture = Some(ctx.load_texture("Guest display", image, egui::TextureOptions::LINEAR));
                        if crate::display::trace_time().is_some() { eprintln!("window-upload {} {}", frame.sequence, pixels.len()); }
                    }
                    self.uploaded_pixels = Some(pixels.clone());
                }
            }
            // The panel is laid out before the guest presents its first frame, so
            // the window keeps one shape from Run to the first image.
            {
                let texture = self.texture.clone();
                let panel_frame = egui::Frame::side_top_panel(&ctx.style());
                let requested_width = crate::display::WIDTH as f32 * self.display_percent / 100.;
                let panel_width = requested_width + panel_frame.inner_margin.sum().x;
                let panel = egui::SidePanel::left("display").frame(panel_frame.clone());
                let panel = panel.default_width(panel_width).resizable(true);
                #[cfg(target_os="macos")]
                let panel = panel.resizable(false).exact_width(panel_width.clamp(
                    160. + panel_frame.inner_margin.sum().x, (ctx.available_rect().width() - 100.).max(200.)
                ));
                let mut draw_guest = |u: &mut egui::Ui, w: f32| {
                    let (rect,_)=u.allocate_exact_size(egui::vec2(w,w*1.5),egui::Sense::drag());
                    #[cfg(target_os="macos")]
                    crate::mac_input::update(&self.input, rect, u.clip_rect(), active && self.guest=="/sbin/launchd" && !ctx.memory(|m| m.any_popup_open()), ctx.pixels_per_point()/mq::window::dpi_scale());
                    if std::env::var_os("ARMV7_TRACE_UI_INPUT").is_some() {
                        let scale=ctx.pixels_per_point();
                        let size=ctx.screen_rect().size();
                        let viewport=[size.x,size.y,rect.min.x,rect.min.y,rect.width(),rect.height(),scale]
                            .map(|v|(v*100.).round() as i32);
                        if self.traced_viewport!=Some(viewport) {
                            eprintln!("guest-viewport {viewport:?}");
                            self.traced_viewport=Some(viewport);
                        }
                    }
                    if let (false, Some(tex)) = (frame.asleep, texture.as_ref()) {u.painter().image(tex.id(),rect,egui::Rect::from_min_max(egui::pos2(0.,0.),egui::pos2(1.,1.)),Color32::WHITE);}else{u.painter().rect_filled(rect,0.,Color32::BLACK);}
                    let events=ctx.input(|i|i.events.clone());
                    for ev in events {match ev {
                        egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,..} if (pressed && rect.intersect(u.clip_rect()).contains(pos)) || (!pressed && self.touch.is_some())=>{
                            let (x,y)=((pos.x-rect.min.x)*320./w,(pos.y-rect.min.y)*320./w);
                            if std::env::var_os("ARMV7_TRACE_UI_INPUT").is_some() {
                                eprintln!("touch pressed={pressed} xy={x:.1},{y:.1} frame={} t={:.3}",frame.sequence,self.started.elapsed().as_secs_f64());
                            }
                            if !pressed && self.touch.is_some_and(|last| last != (x, y)) {
                                // AppKit may coalesce motion before mouse-up. UIKit
                                // needs the final moved sample while the contact is down.
                                crate::input::enqueue(&self.input,2,x,y);
                            }
                            crate::input::enqueue(&self.input,if pressed{1}else{3},x,y);self.touch=pressed.then_some((x,y));
                        },egui::Event::PointerMoved(pos) if self.touch.is_some()=>{let x=(pos.x-rect.min.x)*320./w;let y=(pos.y-rect.min.y)*320./w;crate::input::enqueue(&self.input,2,x,y);self.touch=Some((x,y));},
                        egui::Event::PointerGone=>{if let Some((x,y))=self.touch.take(){crate::input::enqueue(&self.input,3,x,y);}},_=>{} }}
                };
                let shown = panel.show(ctx, |u| {
                    if cfg!(target_os="macos") {
                        let width = u.available_width().max(1.);
                        self.display_percent = 100. * width / crate::display::WIDTH as f32;
                        ScrollArea::vertical().drag_to_scroll(false).show(u, |u| draw_guest(u, width));
                    } else {
                        let width = u.available_width().min(u.available_height()*2./3.).max(1.);
                        draw_guest(u, width);
                    }
                });
                if cfg!(target_os="macos") {
                    let panel = shown.response.rect;
                    let edge = egui::Rect::from_x_y_ranges(panel.right()-5. ..=panel.right()+5., panel.y_range());
                    self.splitter.edge = Some(edge);
                    if self.splitter.drag.is_some() || ctx.pointer_hover_pos().is_some_and(|p| edge.contains(p)) {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                }
            }
            #[cfg(target_os = "macos")]
            if self.device_panel {
                let (paths, status, confirm_erase, precompile, cache_status) = (
                    &mut self.paths,
                    &mut self.status,
                    &mut self.confirm_erase,
                    self.precompile.as_ref(),
                    &mut self.cache_status,
                );
                SidePanel::right("device").resizable(false).default_width(330.).show(ctx, |u| {
                    ScrollArea::vertical().show(u, |u| {
                        cache_action = device_panel(u, paths, status, confirm_erase, active, precompile, cache_status);
                    });
                });
            }
            CentralPanel::default().show(ctx, |u| {
                #[cfg(target_os="macos")]
                if let Some(progress) = self.paths.firmware_progress.snapshot() {
                    u.heading(format!("{} · iOS {}", self.paths.release.device.display_name(), self.paths.release.version));
                    u.horizontal(|u| {
                        if progress.total.is_none() { u.spinner(); }
                        u.label(progress.stage);
                    });
                    if let Some(total) = progress.total {
                        let fraction = (progress.completed as f64 / total as f64).clamp(0., 1.);
                        let label = format!("{:.1}%  ·  {:.1} / {:.1} MB", fraction * 100., progress.completed as f64 / 1e6, total as f64 / 1e6);
                        u.add(egui::ProgressBar::new(fraction as f32).text(label));
                    }
                    u.separator();
                }
                u.heading("Guest console");
                u.add_space(6.);
                self.log.show(u);
            });
        });
        self.ui.draw(&mut *self.graphics);
        self.graphics.commit_frame();
        if self.last_frame!=previous_frame && let Some(time)=crate::display::trace_time() {
            eprintln!("window-frame {time:.6} {}", self.last_frame);
        }
        if self.smoke && self.messages.is_none() && self.status == "Exited · 42" {
            println!("Native window submitted guest stdout and exit status in the final frame");
            mq::window::quit();
        }
        if start {
            self.launch();
            mq::window::schedule_update();
        }
        #[cfg(target_os = "macos")]
        match cache_action {
            CacheAction::Start => {
                self.start_precompile();
                mq::window::schedule_update();
            }
            CacheAction::Cancel => {
                if let Some(job) = &self.precompile {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                mq::window::schedule_update();
            }
            CacheAction::None => {}
        }
        if self.ui.egui_ctx().has_requested_repaint() {
            mq::window::schedule_update();
        }
    }
    fn resize_event(&mut self, _: f32, _: f32) {
        mq::window::schedule_update()
    }
    fn mouse_motion_event(&mut self, x: f32, y: f32) {
        if let Some(percent) = self.splitter.percent_at(x / self.ui.egui_ctx().pixels_per_point()) {
            self.display_percent = percent;
        } else {
            self.ui.mouse_motion_event(x, y);
        }
        mq::window::schedule_update()
    }
    fn mouse_wheel_event(&mut self, x: f32, y: f32) {
        self.ui.mouse_wheel_event(x, y);
        mq::window::schedule_update()
    }
    fn mouse_button_down_event(&mut self, b: mq::MouseButton, x: f32, y: f32) {
        let pos = egui::pos2(x, y) / self.ui.egui_ctx().pixels_per_point();
        if b != mq::MouseButton::Left || !self.splitter.begin(pos, self.display_percent) {
            self.ui.mouse_button_down_event(b, x, y);
        }
        mq::window::schedule_update()
    }
    fn mouse_button_up_event(&mut self, b: mq::MouseButton, x: f32, y: f32) {
        if b == mq::MouseButton::Left
            && let Some(percent) = self.splitter.percent_at(x / self.ui.egui_ctx().pixels_per_point())
        {
            self.display_percent = percent;
            self.splitter.drag = None;
            self.ui.mouse_motion_event(x, y);
        } else {
            self.ui.mouse_button_up_event(b, x, y);
        }
        mq::window::schedule_update()
    }
    fn key_down_event(&mut self, k: mq::KeyCode, m: mq::KeyMods, _: bool) {
        self.ui.key_down_event(k, m);
        mq::window::schedule_update()
    }
    fn key_up_event(&mut self, k: mq::KeyCode, m: mq::KeyMods) {
        self.ui.key_up_event(k, m);
        mq::window::schedule_update()
    }
    fn char_event(&mut self, c: char, _: mq::KeyMods, _: bool) {
        self.ui.char_event(c);
        mq::window::schedule_update()
    }
    fn quit_requested_event(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        if let Some(job) = &self.precompile {
            job.cancel.store(true, Ordering::Relaxed);
        }
        #[cfg(target_os = "macos")]
        if self.paths.config_dir.is_some() && self.messages.is_some() {
            // Let an in-progress installer stop its child and unmount the read-only volume.
            self.quit_after_stop = true;
            mq::window::cancel_quit();
        }
    }
}
fn changed_rows(previous: &[u8], current: &[u8], stride: usize) -> Option<std::ops::Range<usize>> {
    let mut rows = previous.chunks_exact(stride).zip(current.chunks_exact(stride)).enumerate();
    let (first, _) = rows.find(|(_, (a, b))| a != b)?;
    let last = rows.rfind(|(_, (a, b))| a != b).map_or(first, |(index, _)| index);
    Some(first..last + 1)
}

#[cfg(test)]
#[test]
fn console_paints_consecutive_counts_across_frames() {
    let ctx = egui::Context::default();
    let mut log = ConsoleLog::default();
    let paint = |log: &mut ConsoleLog| {
        let frame = ctx.run(Default::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| log.show(ui));
        });
        frame.shapes.into_iter().filter_map(|shape| match shape.shape {
            egui::Shape::Text(label) => Some(label.galley.text().to_owned()),
            _ => None,
        }).collect::<Vec<_>>()
    };
    log.append("A\r\n");
    assert_eq!(paint(&mut log), ["A"]);
    log.append("A\nA\nB\nA\n");
    assert!(log.ends.is_empty());
    assert_eq!(paint(&mut log), ["A  ×3", "B", "A"]);
    log.append("A ");
    log.append("\n\n");
    assert_eq!(paint(&mut log), ["A  ×3", "B", "A", "A ", "  ×2"]);
    log = ConsoleLog::default();
    log.append("Could not prepare statement DROP TABLE Cell, error code = 1, error message = no such table: Cell");
    log.append("Could not prepare statement DROP TABLE Wifi, error code = 1, error message = no such table: Wifi");
    log.append("database disk image is malformed");
    assert_eq!(paint(&mut log), ["DROP TABLE: no such table  ×2", "database disk image is malformed"]);
    assert_eq!(log.rows[0].missing_tables, ["Cell", "Wifi"]);
    log = ConsoleLog::default();
    log.append("A");
    assert_eq!(paint(&mut log), ["A"]);
}

#[cfg(test)]
#[test]
fn texture_upload_covers_all_changed_rows() {
    let original = [0; 16];
    let mut next = original;
    assert_eq!(changed_rows(&original, &next, 4), None);
    next[15] = 1;
    assert_eq!(changed_rows(&original, &next, 4), Some(3..4));
    next[0] = 1;
    assert_eq!(changed_rows(&original, &next, 4), Some(0..4));
}
pub fn open(paths: Paths, jit: bool, limit: u64, smoke: bool) {
    mq::start(
        mq::conf::Conf {
            window_title: "Alumina".into(),
            window_width: if cfg!(target_os="macos") { 1120 } else { 780 },
            window_height: if cfg!(target_os="macos") { 790 } else { 570 },
            high_dpi: true,
            platform: mq::conf::Platform {
                blocking_event_loop: cfg!(target_os = "macos"),
                ..Default::default()
            },
            ..Default::default()
        },
        move || Box::new(Desktop::new(paths, jit, limit, smoke)),
    )
}
