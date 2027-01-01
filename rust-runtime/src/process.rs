use std::collections::BTreeMap;

// A snapshot stays cheap to publish from the scheduler. Mutations of ordinary
// process metadata detach it from readers, while explicit shared cells retain
// their XNU object lifetime (job control, nice, and suspension state).
#[derive(Clone)]
pub struct Process(std::rc::Rc<ProcessFields>);
impl std::ops::Deref for Process {
    type Target = ProcessFields;
    fn deref(&self) -> &Self::Target { &self.0 }
}
impl std::ops::DerefMut for Process {
    fn deref_mut(&mut self) -> &mut Self::Target { std::rc::Rc::make_mut(&mut self.0) }
}
#[derive(Clone)]
pub struct ProcessFields {
    pub pid: u32,
    pub image_version: u32,
    pub executable: Option<crate::pack::Node>,
    pub born: std::time::Duration,
    pub suspend_count: std::rc::Rc<std::cell::Cell<u32>>,
    pub job: std::rc::Rc<crate::signals::JobControl>,
    pub signing_id: Option<std::rc::Rc<str>>,
    pub entitlement_blob: Option<std::rc::Rc<[u8]>>,
    pub firmware_entitlements: Option<std::rc::Rc<[u8]>>,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
    pub uid: u32,
    pub real_uid:u32,pub saved_uid:u32,pub real_gid:u32,pub saved_gid:u32,
    pub cwd: String,
    pub umask: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
    pub login: String,
    pub limits: BTreeMap<u32, (u64, u64)>,
    pub actions: BTreeMap<u32, Vec<u8>>,
    pub jetsam: std::rc::Rc<Cell<crate::memory_status::JetsamProperties>>,
    pub tcc_profile: bool,
    pub resolver_profile: Option<crate::mdns_profile::ResolverProfile>,
    pub tcc_handles: BTreeMap<u64, String>,
    pub deny_attach: bool,
    pub traced: bool,
    pub io_policy: BTreeMap<u32, u32>,
    pub nice: std::rc::Rc<std::cell::Cell<i32>>,
    pub background: std::rc::Rc<std::cell::Cell<bool>>,
    pub dirty: std::rc::Rc<std::cell::Cell<u32>>,
    pub controlling_tty: Option<u32>,
}
impl Process {
    pub fn new(init: bool) -> Self {
        Self(std::rc::Rc::new(ProcessFields {
            pid: if init { 1 } else { 100 },
            image_version: 1,
            executable: None,
            born: Default::default(),
            suspend_count: Default::default(),
            job: Default::default(),
            firmware_entitlements: None,
            entitlement_blob: None,
            signing_id: None,
            parent: if init { 0 } else { 1 },
            group: if init { 0 } else { 100 },
            session: if init { 0 } else { 1 },
            uid: if init { 0 } else { 501 },real_uid:if init{0}else{501},saved_uid:if init{0}else{501},real_gid:if init{0}else{501},saved_gid:if init{0}else{501},
            cwd: "/".into(),
            umask: 0o22,
            gid: if init { 0 } else { 501 },
            groups: vec![if init { 0 } else { 501 }],
            login: if init { "root" } else { "mobile" }.into(),
            actions: Default::default(),
            limits: Default::default(),
            traced: false,
            jetsam: Default::default(),
            tcc_profile: false,
            resolver_profile: None,
            tcc_handles: Default::default(),
            deny_attach: false,
            io_policy: Default::default(),
            nice: Default::default(),
            background: Default::default(),
            dirty: Default::default(),
            controlling_tty: None,
        }))
    }
}
impl ProcessFields {
    pub fn set_ids(&mut self,call:i32,a:u32,b:u32)->Result<(),u32>{
        let is_group=matches!(call,127|181|182);let root=self.uid==0;let(real,effective,saved)=if is_group{(&mut self.real_gid,&mut self.gid,&mut self.saved_gid)}else{(&mut self.real_uid,&mut self.uid,&mut self.saved_uid)};
        let allowed=[*real,*effective,*saved];if matches!(call,126|127){if !root&&[a,b].into_iter().any(|x|x!=u32::MAX&&!allowed.contains(&x)){return Err(1);}if a==u32::MAX&&b==u32::MAX{return Ok(());}if a!=u32::MAX{*real=a;}if b!=u32::MAX{*effective=b;}if a!=*saved&&b!=*saved{*saved=*effective;}}
        else{if !root&&!allowed.contains(&a){return Err(1);}if root&&matches!(call,23|181){*real=a;*saved=a;}*effective=a;}
        if is_group && (!matches!(call,127)||b!=u32::MAX){if self.groups.is_empty(){self.groups.push(*effective);}else{self.groups[0]=*effective;}}Ok(())
    }
    pub fn setsid(&mut self) -> Result<u32, u32> {
        if self.group == self.pid {
            return Err(1);
        }
        self.group = self.pid;
        self.session = self.pid;
        self.controlling_tty = None;
        Ok(self.pid)
    }
    pub fn suspended(&self) -> bool {
        self.suspend_count.get() != 0 || self.job.stopped()
    }
    pub fn audit_token(&self) -> [u32; 8] {
        // Boot daemons inherit XNU's default audit user (-1) and session (0).
        [u32::MAX, self.uid, self.gid, self.real_uid, self.real_gid, self.pid, 0, self.image_version]
    }
    pub fn path(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("{}/{path}", self.cwd)
        }
    }
}
// A process's dirty-tracking state, as XNU keeps it in p_dirty. The bits a
// process and launchd set are kept apart, because GET only reports the
// process's own bit as PROC_DIRTY_IS_DIRTY.
pub const DIRTY_TRACKED: u32 = 1;
pub const DIRTY_ALLOWS_IDLE_EXIT: u32 = 2;
pub const DIRTY_BY_PROCESS: u32 = 4;
pub const DIRTY_FOR_SHUTDOWN: u32 = 8;
pub const DIRTY_TERMINATED: u32 = 16;

// What the caller is allowed to do to the target process. XNU lets a process,
// its parent and root start tracking, and root or a same-uid process change the
// dirty bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyCaller {
    pub root: bool,
    pub same_user: bool,
    pub target_is_self: bool,
    pub target_is_child: bool,
}

// PROC_INFO_CALL_DIRTYCONTROL (XNU bsd/kern/proc_info.c). A job that supports
// idle exit starts tracking itself with TRACK, marks itself dirty or clean
// with SET while it works, and launchd reads the result with GET when the job
// exits or marks it for shutdown with SET. The returned flag says XNU would
// deliver SIGKILL, which happens when launchd withdraws the shutdown mark
// from a job that is otherwise clean.
pub fn dirty_control(
    flags: &Cell<u32>,
    caller: DirtyCaller,
    flavor: u32,
    argument: u32,
) -> Result<(u32, bool), u32> {
    match flavor {
        1 => { // PROC_DIRTYCONTROL_TRACK
            if !caller.root && !caller.target_is_self && !caller.target_is_child {
                return Err(1);
            }
            // Idle exit needs tracking, the start of the deferral grace period
            // needs idle exit, and a job already marked for exit cannot start.
            let invalid = argument & 3 == 2
                || argument & 4 != 0 && argument & 2 == 0
                || flags.get() & DIRTY_TERMINATED != 0;
            if invalid {
                return Err(22);
            }
            flags.set(flags.get() | (argument & 3));
            Ok((0, false))
        }
        2 => { // PROC_DIRTYCONTROL_SET
            if !caller.root && !caller.same_user {
                return Err(1);
            }
            let state = flags.get();
            if state & DIRTY_TRACKED == 0 {
                return Err(22);
            }
            if argument != 0 && state & DIRTY_TERMINATED != 0 {
                return Err(16);
            }
            let bit = if caller.target_is_self {
                DIRTY_BY_PROCESS
            } else {
                DIRTY_FOR_SHUTDOWN
            };
            if argument != 0 && state & bit == 0 {
                flags.set(state | bit);
                Ok((0, false))
            } else if argument == 0 && state & bit != 0 {
                let mut kill = false;
                if bit == DIRTY_FOR_SHUTDOWN {
                    if state & DIRTY_BY_PROCESS == 0 {
                        flags.set(state | DIRTY_TERMINATED);
                        kill = true;
                    }
                } else if state & DIRTY_TERMINATED != 0 {
                    kill = true;
                }
                flags.set(flags.get() & !bit);
                Ok((0, kill))
            } else {
                Err(150) // EALREADY: the bit already has the requested value.
            }
        }
        3 => { // PROC_DIRTYCONTROL_GET
            let state = flags.get();
            let value = if state & DIRTY_TRACKED == 0 {
                0
            } else {
                DIRTY_TRACKED | (state & DIRTY_ALLOWS_IDLE_EXIT)
                    | if state & DIRTY_BY_PROCESS != 0 { 4 } else { 0 }
            };
            Ok((value, false))
        }
        // The XNU of this era has no other flavor and leaves the process alone.
        _ => Ok((0, false)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creates_a_session_once() {
        let mut p = Process::new(true);
        assert_eq!(p.setsid(), Ok(1));
        assert_eq!((p.group, p.session), (1, 1));
        assert_eq!(p.setsid(), Err(1));
    }
    const SELF: DirtyCaller = DirtyCaller {
        root: false,
        same_user: true,
        target_is_self: true,
        target_is_child: false,
    };
    const LAUNCHD: DirtyCaller = DirtyCaller {
        root: true,
        same_user: false,
        target_is_self: false,
        target_is_child: true,
    };
    const STRANGER: DirtyCaller = DirtyCaller {
        root: false,
        same_user: false,
        target_is_self: false,
        target_is_child: false,
    };

    #[test]
    fn a_tracked_job_reports_clean_exit_until_it_marks_itself_dirty() {
        let flags = Cell::new(0);
        // Deferral only grants a grace period, so a newly tracked job is clean.
        assert_eq!(dirty_control(&flags, SELF, 1, 1 | 2 | 4), Ok((0, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 3, 0), Ok((1 | 2, false)));
        assert_eq!(dirty_control(&flags, SELF, 2, 1), Ok((0, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 3, 0), Ok((1 | 2 | 4, false)));
        // Repeating a change reports EALREADY, as the job's own logging expects.
        assert_eq!(dirty_control(&flags, SELF, 2, 1), Err(150));
        assert_eq!(dirty_control(&flags, SELF, 2, 0), Ok((0, false)));
        assert_eq!(dirty_control(&flags, SELF, 2, 0), Err(150));
        assert_eq!(dirty_control(&flags, LAUNCHD, 3, 0), Ok((1 | 2, false)));
        // Tracking bits are cumulative, and the other validation rules of XNU.
        assert_eq!(dirty_control(&flags, SELF, 1, 1 | 2), Ok((0, false)));
        assert_eq!(flags.get(), 1 | 2);
        // Idle exit cannot be requested without tracking.
        assert_eq!(dirty_control(&flags, SELF, 1, 2), Err(22));
        assert_eq!(dirty_control(&flags, SELF, 1, 1 | 4), Err(22));
        assert_eq!(dirty_control(&flags, SELF, 1, 1 | 2 | 4), Ok((0, false)));
        // An untracked job cannot be marked, and unknown flavors are a no-op.
        let untracked = Cell::new(0);
        assert_eq!(dirty_control(&untracked, LAUNCHD, 2, 1), Err(22));
        assert_eq!(dirty_control(&untracked, LAUNCHD, 3, 0), Ok((0, false)));
        assert_eq!(dirty_control(&untracked, LAUNCHD, 4, 0), Ok((0, false)));
    }

    #[test]
    fn launchd_withdrawing_the_shutdown_mark_kills_only_a_clean_job() {
        let flags = Cell::new(0);
        assert_eq!(dirty_control(&flags, SELF, 1, 1 | 2), Ok((0, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 2, 1), Ok((0, false)));
        // The shutdown mark itself is not reported as the job being dirty.
        assert_eq!(dirty_control(&flags, LAUNCHD, 3, 0), Ok((1 | 2, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 2, 1), Err(150));
        // A job busy with its own work survives the withdrawal.
        assert_eq!(dirty_control(&flags, SELF, 2, 1), Ok((0, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 2, 0), Ok((0, false)));
        assert_eq!(flags.get(), 1 | 2 | DIRTY_BY_PROCESS);
        // The idle one is killed, and stays marked as terminated.
        assert_eq!(dirty_control(&flags, LAUNCHD, 2, 1), Ok((0, false)));
        assert_eq!(dirty_control(&flags, SELF, 2, 0), Ok((0, false)));
        assert_eq!(dirty_control(&flags, LAUNCHD, 2, 0), Ok((0, true)));
        assert_eq!(flags.get(), 1 | 2 | DIRTY_TERMINATED);
        assert_eq!(dirty_control(&flags, SELF, 2, 1), Err(16));
        // Clearing the job's own dirty bit on a terminated job kills again.
        flags.set(flags.get() | DIRTY_BY_PROCESS);
        assert_eq!(dirty_control(&flags, SELF, 2, 0), Ok((0, true)));
    }

    #[test]
    fn dirty_control_checks_who_the_caller_is() {
        let flags = Cell::new(0);
        // A stranger may read the state, nothing else.
        assert_eq!(dirty_control(&flags, STRANGER, 3, 0), Ok((0, false)));
        assert_eq!(dirty_control(&flags, STRANGER, 1, 1), Err(1));
        assert_eq!(dirty_control(&flags, STRANGER, 2, 1), Err(1));
        assert_eq!(flags.get(), 0);
        // A same-uid process may set the bits but not start tracking.
        let sibling = DirtyCaller { same_user: true, ..STRANGER };
        assert_eq!(dirty_control(&flags, sibling, 1, 1), Err(1));
        flags.set(DIRTY_TRACKED);
        assert_eq!(dirty_control(&flags, sibling, 2, 1), Ok((0, false)));
        assert_eq!(flags.get(), DIRTY_TRACKED | DIRTY_FOR_SHUTDOWN);
        // A parent that is not root may start tracking its child.
        let parent = DirtyCaller { target_is_child: true, ..STRANGER };
        assert_eq!(dirty_control(&flags, parent, 1, 1), Ok((0, false)));
    }
}

use crate::{
    machine::{Machine, set},
    threads::Threads,
};
use anyhow::{Context, ensure};
use std::cell::{Cell, RefCell};
pub struct World {
    #[cfg(target_os="macos")] pub user_volume: Option<crate::pack::user_volume::UserVolume>,
    #[cfg(target_os="macos")] pub net_adapter:std::cell::OnceCell<crate::wireless::guest::Adapter>,
    #[cfg(target_os="macos")] pub wifi_power:Cell<bool>,
    #[cfg(target_os="macos")] pub bluetooth_power:Cell<bool>,
    pub event_id: Cell<u32>,
    pub event_sockets: RefCell<Vec<std::rc::Weak<crate::files::OpenFile>>>,
    #[cfg(target_os = "macos")]
    pub wifi_scan: RefCell<std::collections::VecDeque<[u8; 140]>>,
    // Whether the kernel LINK_CHANGED event for the current association has been
    // delivered, and the RSSI last reported to the guest with RSSI_CHANGED.
    #[cfg(target_os = "macos")]
    pub wifi_link_reported: Cell<bool>,
    // Sockets that received that LINK_CHANGED; a restarted wifid opens a new one.
    #[cfg(target_os = "macos")]
    pub wifi_link_sinks: RefCell<Vec<std::rc::Weak<crate::files::OpenFile>>>,
    #[cfg(target_os = "macos")]
    pub wifi_rssi_reported: Cell<Option<i32>>,
    #[cfg(target_os = "macos")]
    pub wifi_associated_key: RefCell<Option<(String, String)>>,
    #[cfg(target_os = "macos")]
    pub wifi_config_gen: Cell<u64>,
    pub location_sim: RefCell<crate::location_sim::LocationSimBridge>,
    pub compiler: std::cell::OnceCell<crate::startup::Pool>,
    pub task_queries: RefCell<Vec<crate::task_info::TaskQuery>>,
    pub remaps: RefCell<Vec<crate::remap::RemoteRequest>>,
    pub clock:std::rc::Rc<crate::clock::GuestClock>,
    pub lifts: icicle_vm::SharedLifts,
    pub tcc_tokens: RefCell<BTreeMap<String, String>>,
    pub container_paths: RefCell<BTreeMap<String, String>>,
    pub service_properties: RefCell<BTreeMap<(u32,String),serde_json::Value>>,
    pub host_ports: RefCell<BTreeMap<u32, u32>>,
    pub calendar_notifications: RefCell<BTreeMap<u32, u32>>,
    pub package_extensions: RefCell<Vec<Vec<u8>>>,
    pub missing_calls: RefCell<std::collections::BTreeSet<(String,i32)>>,
    // A new power cycle supersedes a pending offline modem boot.
    pub usb_interface_owners: RefCell<BTreeMap<u32,std::rc::Weak<()>>>,
    pub pending_modem_boot: std::cell::Cell<Option<std::time::Duration>>,
    pub radio_check: Option<RefCell<crate::radio_query::Query>>,
    pub modem_download_mode: std::cell::Cell<bool>,
    // The second-stage SAH transfer finished, so the target has left the
    // download function and enumerates as the QMI modem instead.
    pub modem_sah_complete: std::cell::Cell<bool>,
    /// iOS 5.1.1 experiment: Sahara rounds whose last DONE reply has been delivered.
    pub modem_sah_rounds: std::cell::Cell<u32>,
    /// iOS 5.1.1 experiment: interface 0's bulk IN stream, shared by every reader.
    pub modem_at_in: RefCell<std::collections::VecDeque<Vec<u8>>>,
    /// iOS 5.1.1 experiment: interface 0's Sahara stage finished; later opens
    /// of the AT function queue nothing.
    pub modem_at_sahara_done: std::cell::Cell<bool>,
    // A successful first-stage GO makes the download-mode USB functions
    // disappear and reappear for newly created CommCenter monitors.
    pub modem_reenumeration_pending: std::cell::Cell<bool>,
    pub modem_usb_generation: std::cell::Cell<u32>,
    /// iOS 5.1.1 (loader switch): guest time at which the programmed baseband
    /// has rebooted and enumerates as the AT/QMI modem (it is absent until then).
    pub modem_apps_reboot_at: std::cell::Cell<Option<std::time::Duration>>,
    /// Deferred asynchronous Phoenix SPI-QMUX indications (e.g. BSP `0xe2/0xa001` EFS commit).
    pub phoenix_pending_writes: RefCell<Vec<(std::time::Duration, std::rc::Weak<crate::files::Endpoint>, Vec<u8>)>>,
    pub offline_modem: bool,
    pub modem_uart: RefCell<crate::modem_uart::Uart>,
    /// Non-volatile MDM9615 EFS PRI revision (major, minor, release) committed via BSP 0xe2/0xa000.
    pub modem_pri: std::cell::Cell<Option<(u8, u8, u16)>>,
    pub n94_boot:bool,
    pub inet:RefCell<BTreeMap<(u32,u32,u16),std::rc::Weak<crate::files::OpenFile>>>,
    pub port_forwards: RefCell<crate::port_forward::PortForwarder>,
    pub gdb_enabled: Cell<bool>,
    pub gdb: RefCell<Option<crate::gdb_rsp::GdbStub>>,
    pub ptys: RefCell<crate::pty::PtyTable>,
    pub gl_exports:std::cell::OnceCell<Vec<crate::gli::ExportSite>>,
    pub native_accel: std::cell::OnceCell<Vec<(icicle_vm::cpu::lifter::BlockKey, icicle_vm::JitFunction)>>,
    pub display: std::cell::RefCell<crate::display::Display>,
    pub input: crate::input::Input,
    pub signals: RefCell<BTreeMap<u32, Vec<(u32, u32)>>>,
    pub semaphores: RefCell<BTreeMap<String, std::rc::Rc<crate::files::NamedSemaphore>>>,
    pub shms: RefCell<BTreeMap<String, std::rc::Rc<crate::shared::Shm>>>,
    pub shared_cache: RefCell<Option<icicle_vm::cpu::mem::Snapshot>>,
    pub sockets: RefCell<BTreeMap<String, std::rc::Weak<crate::files::OpenFile>>>,
    next_pid: Cell<u32>,
    pub hostname: RefCell<String>,
    pub loop_flags: Cell<u16>,
    pub loop_addresses: RefCell<BTreeMap<(u32, Vec<u8>), (Vec<u8>,Vec<u8>)>>,
    pub proc_events: RefCell<BTreeMap<u32,crate::events::ProcessEvents>>,
    pub zombies: RefCell<BTreeMap<u32, (u32, u32, crate::task_info::ResourceUsage)>>,
    pub records: RefCell<BTreeMap<u32, (Process, String)>>,
    pub exits: RefCell<BTreeMap<u32, u32>>,
    pub parents: RefCell<BTreeMap<u32, u32>>,
}
impl Default for World {
    fn default() -> Self {
        Self {
            #[cfg(target_os="macos")] net_adapter:Default::default(),
            #[cfg(target_os="macos")] user_volume:None,
            #[cfg(target_os="macos")] wifi_power:Cell::new(true),
            #[cfg(target_os="macos")] bluetooth_power:Cell::new(false),
            clock: Default::default(),
            event_id: Default::default(),
            event_sockets: Default::default(),
            #[cfg(target_os = "macos")] wifi_scan: Default::default(),
            #[cfg(target_os = "macos")] wifi_link_reported: Cell::new(false),
            #[cfg(target_os = "macos")] wifi_link_sinks: Default::default(),
            #[cfg(target_os = "macos")] wifi_rssi_reported: Cell::new(None),
            #[cfg(target_os = "macos")] wifi_associated_key: RefCell::new(None),
            #[cfg(target_os = "macos")] wifi_config_gen: Cell::new(0),
            location_sim: Default::default(),
            compiler: Default::default(),
            task_queries: Default::default(),
            remaps: Default::default(),
            lifts: Default::default(),
            tcc_tokens: Default::default(),
            container_paths: Default::default(),
            service_properties:Default::default(),
            radio_check: std::env::var_os("ARMV7_CHECK_RADIO").map(|_| Default::default()),
            modem_download_mode: Default::default(),
            modem_sah_complete: Default::default(),
            modem_sah_rounds: Default::default(),
            modem_at_in: Default::default(),
            modem_at_sahara_done: Default::default(),
            modem_reenumeration_pending: Default::default(),
            modem_usb_generation: Default::default(),
            modem_apps_reboot_at: Default::default(),
            phoenix_pending_writes: Default::default(),
            modem_uart: Default::default(),
            modem_pri: Default::default(),
            offline_modem: false,
            pending_modem_boot:Default::default(),
            usb_interface_owners:Default::default(),
            host_ports: Default::default(),
            calendar_notifications: Default::default(),
            package_extensions: Default::default(), missing_calls:Default::default(),
            next_pid: Cell::new(100),n94_boot:false,inet:Default::default(),
            port_forwards: Default::default(),
            gdb_enabled: Cell::new(false),
            gdb: RefCell::new(None),
            ptys: Default::default(),
            gl_exports:Default::default(),
            native_accel: Default::default(),
            display: Default::default(),
            input: Default::default(),
            signals: Default::default(),
            shared_cache: Default::default(),
            semaphores: Default::default(),
            shms: Default::default(),
            sockets: Default::default(),
            hostname: RefCell::new("iPhone".into()),
            loop_flags: Cell::new(0x8049),
            loop_addresses: Default::default(),
            proc_events: Default::default(),
            zombies: Default::default(),
            parents: Default::default(),
            records: Default::default(),
            exits: Default::default(),
        }
    }
}
impl World {
    pub fn poll_port_forwards(&self) -> usize {
        let forwards = self.port_forwards.borrow();
        if forwards.is_empty() {
            return 0;
        }
        forwards.poll(&self.inet.borrow())
    }
}
impl Machine {
    pub fn fork_process(&mut self) -> anyhow::Result<u32> {
        let mut pid = self.world.next_pid.get();
        if pid == self.process.pid {
            pid += 1;
        }
        self.world
            .next_pid
            .set(pid.checked_add(1).context("PID overflow")?);
        let mut child = Self::from_template(
            self.pack.clone(),
            &self.spec,
            &self.program,
            self.vm.enable_jit,
            self.template.clone(),
        )?;
        self.clear_reservation();
        let mut snap = self.vm.snapshot();
        snap.cpu.block_id = u64::MAX;
        snap.cpu.block_offset = 0;
        child.vm.cpu.mem.set_capacity(131072);
        child.regions = self.regions.clone();
        child.shared_maps = self.shared_maps.clone();
        for map in &child.shared_maps {
            child.vm.cpu.mem.register_io_handler(map.clone());
        }
        child.vm.restore(&snap);
        child.apply_fork_inheritance()?;
        child.vm.shared_text = self.vm.shared_text.clone();
        child.purgeable = self.purgeable.clone();
        child.next_map = self.next_map;
        child.gli=self.gli.clone();
        child.cache_mapped = self.cache_mapped;
        child.staged_cache = self.staged_cache.clone();
        child.process = self.process.clone();
        child.process.suspend_count = Default::default();
        child.process.jetsam = Default::default();
        child.process.job = Default::default();
        child.process.nice = std::rc::Rc::new(Cell::new(self.process.nice.get()));
        child.process.background = std::rc::Rc::new(Cell::new(self.process.background.get()));
        child.process.dirty = Default::default();
        child.process.deny_attach = false;
        child.process.traced = false;
        child.process.parent = self.process.pid;
        child.process.pid = pid;
        child.process.born = self.world.clock.elapsed();
        child.process.image_version = 1;
        child.world = self.world.clone();
        child.files = self.files.clone();
        child.files.open.retain(|_, f| f.name != "kqueue" && f.guard.is_none());
        child
            .files
            .cloexec
            .retain(|fd| child.files.open.contains_key(fd));
        child.tls = self.tls;
        child.thread_registration = self.thread_registration;
        child.threads.sigmask = self.threads.sigmask;
        child.threads.tid = pid * 1024;
        child.rights = self.rights.forked(pid);
        child.bsd_return(0, false);
        set(&mut child.vm.cpu, 1, 1);
        set(&mut self.vm.cpu, 1, 0);
        self.world
            .parents
            .borrow_mut()
            .insert(pid, self.process.pid);
        self.world.proc_events.borrow_mut().entry(self.process.pid).or_default().forks += 1;
        crate::threads::bump_wake_epoch();
        self.world.records.borrow_mut().insert(pid, (child.process.clone(), child.program.clone()));
        self.siblings.push(Box::new(child));
        Ok(pid)
    }
    pub fn exec_args(&mut self, ptr: u32) -> anyhow::Result<Vec<String>> {
        let mut strings = Vec::new();
        if ptr == 0 {
            return Ok(strings);
        }
        let mut len = 0;
        for i in 0..4096 {
            let value = self.u32(ptr + i * 4)?;
            if value == 0 {
                return Ok(strings);
            }
            let arg = self.string(value)?;
            len += arg.len() + 1;
            ensure!(len <= 262144, "argument list too long");
            strings.push(arg);
        }
        anyhow::bail!("unterminated exec arguments")
    }
    pub fn exec_guest(
        &mut self,
        path: &str,
        args: &[String],
        env: &[String],
    ) -> anyhow::Result<()> {
        // Support POSIX `#!interpreter [optional-arg]` scripts (e.g. `#!/bin/sh`).
        let mut exec_path = path.to_owned();
        let mut exec_args: Vec<String> = args.to_vec();
        if let Ok(raw) = self.pack.file(&exec_path)
            && raw.starts_with(b"#!")
        {
            let first_line = raw[2..]
                .split(|&b| b == b'\n')
                .next()
                .unwrap_or_default();
            let line = std::str::from_utf8(&first_line[..first_line.len().min(256)])
                .unwrap_or("")
                .trim_end_matches('\r')
                .trim();
            let mut parts = line.split_whitespace();
            if let Some(interp) = parts.next() {
                let resolved = self.pack.resolve(interp)?;
                let mut new_args = vec![interp.to_owned()];
                let rest = line[interp.len()..].trim();
                if !rest.is_empty() {
                    new_args.push(rest.to_owned());
                }
                new_args.push(exec_path.clone());
                if exec_args.len() > 1 {
                    new_args.extend_from_slice(&exec_args[1..]);
                }
                exec_path = resolved;
                exec_args = new_args;
            }
        }
        let path = exec_path.as_str();
        let args = exec_args.as_slice();
        let image_version = self.process.image_version.checked_add(1).context("process image version overflow")?;
        let mut next = Self::from_template(
            self.pack.clone(),
            &self.spec,
            path,
            self.vm.enable_jit,
            self.template.clone(),
        )?;
        // `install` registers the loader's text with this world's translation cache.
        next.world = self.world.clone();
        if let Some(cache) = self.world.shared_cache.borrow().as_ref() {
            next.vm.cpu.mem.set_capacity(131072);
            next.vm.cpu.mem.restore(cache.clone());
            next.staged_cache = Some(next.vm.cpu.mem.take_virtual_mapping());
        }
        next.install(path, args, env)?;
        self.clear_reservation();
        let counter = self.vm.cpu.icount;
        self.vm = next.vm;
        self.purgeable = next.purgeable;
        self.gli=Default::default();
        self.regions = next.regions;
        self.rights.devices.surface_maps=Default::default();
        self.shared_maps = next.shared_maps;
        self.vm.cpu.icount = counter;
        self.next_map = next.next_map;
        self.cache_mapped = false;
        self.staged_cache = next.staged_cache;
        self.program = path.to_owned();
        if self.program.ends_with("/locationd") {
            self.world.location_sim.borrow_mut().note_locationd_exec(self.process.pid);
        }
        self.process.executable = next.process.executable.clone();
        self.process.firmware_entitlements = next.process.firmware_entitlements.clone();
        self.process.signing_id = next.process.signing_id.clone();
        self.process.entitlement_blob = next.process.entitlement_blob.clone();
        self.process.image_version = image_version;
        self.world.proc_events.borrow_mut().entry(self.process.pid).or_default().execs += 1;
        crate::threads::bump_wake_epoch();
        self.world.records.borrow_mut().insert(self.process.pid, (self.process.clone(), self.program.clone()));
        self.tls = 0;
        self.thread_registration = None;
        self.base_priority = None;
        let tid = self.threads.tid;
        let mask = self.threads.sigmask;
        self.usage.exec(tid);
        self.threads = Threads::default();
        self.threads.tid = tid;
        self.threads.sigmask = mask;
        self.events = Default::default();
        self.process
            .actions
            .retain(|_, v| v[..4] == 1u32.to_le_bytes());
        for fd in std::mem::take(&mut self.files.cloexec) {
            self.files.close_for(fd,self.process.pid);
        }
        self.stdout
            .extend_from_slice(format!("PID {} exec {path}\n", self.process.pid).as_bytes());
        Ok(())
    }
}
