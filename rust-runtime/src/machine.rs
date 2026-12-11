use crate::{
    macho::{self, copy_in, map},
    pack::Pack,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use icicle_vm::{
    Vm, VmExit,
    cpu::{Config, Cpu, ExceptionCode, ShadowStackState, ValueSource, mem::perm},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
pub struct Machine {
    pub usage: crate::task_info::CpuUsage,
    pub gli: crate::gli::Gli,
    pub template: std::sync::Arc<icicle_vm::VmTemplate>,
    pub regions: crate::vm_region::Regions,
    pub shared_maps: Vec<crate::shared::SharedMap>,
    pub siblings: Vec<Box<Machine>>,
    pub spec: std::path::PathBuf,
    pub world: std::rc::Rc<crate::process::World>,

    pub vm: Vm,
    pub pack: Pack,
    pub next_map: u32,
    pub stdout: Vec<u8>,
    pub exit_code: Option<u32>,
    pub termination_signal: Option<u32>,
    locationd_sample: Option<u128>,
    pub(crate) page_sample: Option<u128>,
    pub files: crate::files::Files,
    pub process: crate::process::Process,
    pub cache_mapped: bool,
    pub staged_cache: Option<icicle_vm::cpu::mem::VirtualMemoryMap>,
    pub tls: u32,
    pub program: String,
    pub purgeable: crate::purgeable::Purgeable,
    pub held: Option<crate::arm::Reservation>,
    pub rights: crate::mach::Ports,
    pub thread_registration: Option<(u32, u32, u32)>,
    pub base_priority: Option<u32>,
    pub threads: crate::threads::Threads,
    pub events: crate::events::Events,
}
const REGS: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "sp", "lr",
    "pc",
];
pub fn reg(cpu: &Cpu, i: usize) -> u32 {
    cpu.read_var(cpu.arch.sleigh.get_varnode(REGS[i]).unwrap())
}
// CommCenter second-stage (SAH) call-chain tracing. The addresses are the
// retail static addresses of the two iOS 6 builds; this guest has no slide.
fn bb_pc_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10A403" => &[
            (0x65A240, "hello_loop"),
            (0x65B000, "image_transfer"),
            (0x65A5E8, "done_exchange"),
            (0x62EEE0, "sah_command_send"),
            (0x62EF20, "sah_send_read_data"),
            (0x62EF54, "sah_command_receive"),
            (0x62F0C4, "sah_create_hello_response"),
            (0x62F400, "sah_parse_read_data"),
            (0x62F440, "sah_parse_end_of_image_transfer"),
            (0x62F474, "sah_create_done"),
            (0x62F48C, "sah_parse_done_response"),
            (0x65996C, "create_from_zip"),
            (0x658220, "member_loader"),
            (0x658EA8, "item_list_builder"),
            (0x666A20, "item_append"),
            (0x65BCE8, "programmer_vt88"),
            (0x65AEB0, "programmer_vt92"),
            (0x63A93C, "osbl_ctor"),
            (0x6349DC, "elf_ctor"),
            (0x63AE58, "osbl_read"),
            (0x634D00, "elf_read"),
            (0x657C3C, "osbl_size"),
            (0x657DDC, "elf_size"),
            (0x632000, "zip_data_source"),
            (0x645324, "zip_bind_member"),
            (0x6453DC, "zip_read"),
            (0x645400, "zip_size"),
        ],
        "10B329" => &[
            (0x6668F8, "hello_loop"),
            (0x6676B8, "image_transfer"),
            (0x666CA0, "done_exchange"),
            (0x63B4DC, "sah_command_send"),
            (0x63B51C, "sah_send_read_data"),
            (0x63B550, "sah_command_receive"),
            (0x63B6C0, "sah_create_hello_response"),
            (0x63B9FC, "sah_parse_read_data"),
            (0x63BA3C, "sah_parse_end_of_image_transfer"),
            (0x63BA70, "sah_create_done"),
            (0x63BA88, "sah_parse_done_response"),
            (0x666024, "create_from_zip"),
            (0x6648D8, "member_loader"),
            (0x665560, "item_list_builder"),
            (0x6730D8, "item_append"),
            (0x6683A0, "programmer_vt88"),
            (0x667568, "programmer_vt92"),
            (0x646F3C, "osbl_ctor"),
            (0x640FD8, "elf_ctor"),
            (0x647458, "osbl_read"),
            (0x6412FC, "elf_read"),
            (0x6642F4, "osbl_size"),
            (0x664494, "elf_size"),
            (0x63E5FC, "zip_data_source"),
            (0x651924, "zip_bind_member"),
            (0x6519DC, "zip_read"),
            (0x651A00, "zip_size"),
        ],
        _ => &[],
    }
}
// The USB write path is shared with the first stage, so these breakpoints are
// only armed once the SAH second stage is reached.
fn bb_pc_usb_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10A403" => &[
            (0x67B0C0, "usb_write"),
            (0x67B0F2, "usb_write_call"),
            (0x67B0F4, "usb_write_ret"),
            (0x67B156, "usb_write_err"),
            (0x67B068, "usb_abort"),
            (0x67B688, "usb_write_async"),
        ],
        "10B329" => &[
            (0x687BD0, "usb_write"),
            (0x687C02, "usb_write_call"),
            (0x687C04, "usb_write_ret"),
            (0x687C66, "usb_write_err"),
            (0x687B78, "usb_abort"),
            (0x6881A8, "usb_write_async"),
        ],
        _ => &[],
    }
}
// Radio reset and boot-timer paths. These tell which caller powers the
// baseband off when a QMI session goes quiet.
fn bb_pc_reset_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10A403" => &[
            (0x15BEF8, "etl_ping_failure_reset"),
            (0x15C150, "dload_ping"),
            (0x15CCEC, "transport_failure_reset"),
            (0x1693D0, "boot_controller_reset_modem"),
            (0x636B98, "bbu_powercycle"),
            (0x65F370, "powercycle_to_download"),
            (0x65DF24, "bbu_powercycle_2"),
            (0x13544C, "modem_bootup_failure"),
            (0x225770, "core_dump_reset"),
            (0x135084, "recover_after_ping"),
            (0x13863C, "reset_loop_check"),
            (0x134ED0, "set_event_sender"),
            (0x16BCE4, "handle_boot_up"),
            (0x16AFF0, "boot_start"),
            (0x1698B0, "boot_timer_block"),
            (0x142ED0, "temp_report"),
            (0x136EA0, "radio_reset"),
            (0x43F400, "fatal_error"),
            (0x136694, "crash_handler"),
            (0x1372D4, "reset_packet_interfaces"),
            (0x13735C, "reset_common"),
            (0x1382F8, "soft_reset_entry"),
            (0x1383FE, "soft_reset_timeout"),
            (0x13845C, "recover_callback"),
            (0x1385E0, "recover_resetting"),
        ],
        "10B329" => &[
            (0x15CFB8, "etl_ping_failure_reset"),
            (0x15D210, "dload_ping"),
            (0x15DDAC, "transport_failure_reset"),
            (0x16A4E8, "boot_controller_reset_modem"),
            (0x643194, "bbu_powercycle"),
            (0x66BA28, "powercycle_to_download"),
            (0x66A5DC, "bbu_powercycle_2"),
            (0x1363FC, "modem_bootup_failure"),
            (0x2296E0, "core_dump_reset"),
            (0x136034, "recover_after_ping"),
            (0x1395EC, "reset_loop_check"),
            (0x135E80, "set_event_sender"),
            (0x16CDFC, "handle_boot_up"),
            (0x16C108, "boot_start"),
            (0x16A9C8, "boot_timer_block"),
            (0x143ED8, "temp_report"),
            (0x137E50, "radio_reset"),
            (0x446DE8, "fatal_error"),
            (0x137644, "crash_handler"),
            (0x138284, "reset_packet_interfaces"),
            (0x13830C, "reset_common"),
            (0x1392A8, "soft_reset_entry"),
            (0x1393AE, "soft_reset_timeout"),
            (0x13940C, "recover_callback"),
            (0x139590, "recover_resetting"),
            (0x16D510, "handle_boot_up_completion"),
            // DMS operating-mode state machine (handoff after candidate 164).
            (0xFAB88, "dms_set_mode_resp"),
            (0xF3630, "dms_event_report_ind"),
            (0xFAD14, "dms_apply_mode"),
        ],
        _ => &[],
    }
}
const BB_PC_LIMIT: u32 = 64;
// locationd (10B329) PDS reset-timer path. Static addresses from the
// locationd analysis in work/baseband-study/glm-usb-qmi-handoff.md.
fn locationd_pc_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10B329" => &[
            (0x184840, "loc_send_reset"),
            (0x1843C0, "loc_reset_timer_start_stop"),
            (0x186CC4, "loc_pds_handle_response"),
            (0x18750E, "loc_pds_msg0_branch"),
            (0x1866A8, "loc_on_reset_timer"),
            (0x184230, "loc_pds_deregistered"),
            (0x1924B0, "loc_ping_callback"),
            (0x1929BC, "loc_pds_handle_error"),
            (0x170584, "loc_client_handle_error"),
            (0x170278, "loc_on_registered_timer"),
            // libdispatch 244.33 (corrected slice, handoff §5547) and ATCS dispatch stubs (10B329).
            (0x392A6C8C, "ld_queue_wakeup"),
            (0x392A6D98, "ld_do_invoke"),
            (0x392A6DF2, "ld_do_invoke_release"),
            (0x392A681C, "ld_serial_drain"),
            (0x392A7578, "ld_root_wake"),
            (0x392A6E40, "ld_drain_body"),
            (0x392A6ECA, "ld_call_block"),
            (0x382139FC, "atcs_dispatch_async"),
            (0x38213B9C, "atcs_dispatch_sync"),
            (0x381E547C, "atcs_qcallback_invoke"),
            (0x381F6598, "atcs_received_invoke"),
            // Block invoke functions observed at runtime in block+12 for the
            // dispatch_async calls above (candidate 153): handleReceivedData block,
            // its inner callback block, and the sendRequest block.
            (0x381F8438, "atcs_received_block"),
            (0x381F8878, "atcs_inner_block"),
            (0x381F7334, "atcs_send_block"),
            // QMIClient::State::handleReceivedData (block trampoline 0x381f8438 calls
            // 0x381f5a9c with {r1,r2,r3} = block+28..40) and its dispatch_async block.
            (0x381F5A9C, "atcs_handle_received_data"),
            (0x381F5ED0, "atcs_handle_received_block"),
            (0x381E7200, "atcs_state4_path"),
            // QMux receive chain (GLM handoff §5764 B1–B4).
            (0x381ECA68, "qmux_reader"),
            (0x381ED0A4, "qmux_handle_read_data"),
            (0x381ED25A, "qmux_msg_type"),
            (0x381ED112, "qmux_client_lookup"),
            // QMITransactionQueue::handleResponse / handleResponse_sync / lookup.
            (0x381E73DC, "atcs_txq_handle_response"),
            (0x381E63B0, "atcs_handle_response_sync"),
            (0x381E5410, "atcs_qcallback_operator"),
            // CLQmiMuxManager / CLQmiClientManager state machine (GLM handoff
            // "GLM reply after candidate 176"). These are the functions that
            // decide whether locationd ever opens interface 11 after the
            // late IOServiceFirstMatch notification drains its iterator.
            (0x1762CC, "loc_mux_manager_ctor"),
            (0x176728, "loc_mux_connect"),
            (0x1769F0, "loc_on_mux_error"),
            (0x176D0C, "loc_is_baseband_in_reset"),
            (0x176E4C, "loc_recover_qmux"),
            (0x1779F8, "loc_connect_usb"),
            (0x178350, "loc_telephony_baseband_get_reset"),
            (0x1785F0, "loc_mux_notify_clients"),
            (0x1786E0, "loc_trigger_qmux_error_recovery"),
            (0x178A20, "loc_release_qmux_and_driver"),
            (0x17932C, "loc_register_mux_error_callback"),
            (0x17B804, "loc_notifier_invoke_client"),
            (0x17B994, "loc_notifier_invoke_clients"),
            (0x17BBE8, "loc_notifier_notify_clients"),
            (0x16F578, "loc_client_connect"),
            (0x16F708, "loc_registered_timer_start_stop"),
            (0x16FE0C, "loc_client_registered"),
            (0x170208, "loc_client_registered_trampoline"),
            (0x170210, "loc_client_deregistered"),
            (0x170270, "loc_client_deregistered_trampoline"),
            (0x3497C, "loc_reset_invoker"),
        ],
        _ => &[],
    }
}
// libUSBControlDynamic.dylib (10B329, image base 0x387FC000) as mapped into
// locationd. The if11 IOServiceFirstMatch callback lives here, not in
// locationd, and the two silent-return paths after its drain loop are the
// remaining candidates for the intermittent "Mux Error" reset.
fn usbcontrol_pc_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10A403" => &[
            (0x35D2325C, "usb_connect_interface"),
            (0x35D236D8, "usb_interface_added"),
            (0x35D23798, "usb_post_drain_count"),
            (0x35D235F4, "usb_is_state_active"),
            (0x35D23D6C, "usb_stop_check_disconnect_timer"),
            (0x35D294B0, "usb_start_device_sleep_timer"),
            (0x35D23DF4, "usb_process_interface"),
            (0x35D245F4, "usb_clean_interface"),
            (0x35D33A24, "usb_create_plugin_interface"),
            (0x35D34154, "usb_fulock_lock"),
            (0x35D34164, "usb_fulock_trylock"),
            (0x35D34174, "usb_fulock_unlock"),
            (0x35D25FE4, "usb_get_interface_on_name"),
            (0x35D22790, "usb_create_control"),
            (0x35D227C8, "usb_notification_thread"),
            (0x35D2399C, "usb_interface_terminated"),
            (0x35D27158, "usb_engage"),
            (0x35D230C0, "usb_terminate_interface"),
            (0x35D25218, "usb_check_disconnect_timer_cb"),
            (0x35D2BD10, "usb_detect_missing_notification"),
            (0x35D2CFE4, "usb_trigger_device_recovery"),
        ],
        "10B329" => &[
            (0x387FE194, "usb_connect_interface"),
            (0x387FE610, "usb_interface_added"),
            (0x387FE6D0, "usb_post_drain_count"),
            (0x387FE52C, "usb_is_state_active"),
            (0x387FECA4, "usb_stop_check_disconnect_timer"),
            (0x38804410, "usb_start_device_sleep_timer"),
            (0x387FED2C, "usb_process_interface"),
            (0x387FF52C, "usb_clean_interface"),
            (0x3880EA8C, "usb_create_plugin_interface"),
            (0x3880F14C, "usb_fulock_lock"),
            (0x3880F15C, "usb_fulock_trylock"),
            (0x3880F16C, "usb_fulock_unlock"),
            (0x38800F1C, "usb_get_interface_on_name"),
            (0x387FD818, "usb_create_control"),
            (0x387FD6C8, "usb_notification_thread"),
            (0x387FE8D4, "usb_interface_terminated"),
            (0x388020C4, "usb_engage"),
            (0x387FDFF8, "usb_terminate_interface"),
            (0x387FE574, "usb_change_state"),
            (0x38806C70, "usb_detect_missing_notification"),
            (0x38807F44, "usb_trigger_device_recovery"),
        ],
        _ => &[],
    }
}
// CommCenter links the same libATCommandStudioDynamic.dylib as locationd
// (imports __ZNK13QMIServiceMsg6getTlvEh, __ZN9QMIClient16syncSendInternal...,
// measured from the 10B329 import table). The QMux receive chain and the
// transaction lookup therefore live at the same addresses. These breakpoints
// are logged only while a QMI service 0xe2 (226) frame is in flight, which is
// the service that carries the 0x7701/0x7702 temperature report exchange.
fn commcenter_atcs_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10B329" => &[
            (0x381ECA68, "qmux_reader"),
            (0x381ED0A4, "qmux_handle_read_data"),
            (0x381ED25A, "qmux_msg_type"),
            (0x381ED112, "qmux_client_lookup"),
            (0x381E73DC, "atcs_txq_handle_response"),
            (0x381E63B0, "atcs_handle_response_sync"),
            (0x381E5410, "atcs_qcallback_operator"),
        ],
        _ => &[],
    }
}
thread_local! {
    static BB_PC_HITS: std::cell::RefCell<std::collections::HashMap<u64, u32>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static BB_PC_DYNAMIC: std::cell::RefCell<std::collections::HashMap<u64, &'static str>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static BB_PDS_WINDOW: std::cell::Cell<bool> = std::cell::Cell::new(false);
    static BB_XPORT: std::cell::RefCell<Vec<(u32, u32)>> =
        std::cell::RefCell::new(Vec::new());
}
pub fn set(cpu: &mut Cpu, i: usize, value: u32) {
    cpu.write_var(cpu.arch.sleigh.get_varnode(REGS[i]).unwrap(), value)
}
impl Machine {
    pub fn new(pack: Pack, spec: &Path, program: &str, jit: bool) -> Result<Self> {
        let mut m = Self::empty(pack, spec, program, jit)?;
        if program == "/sbin/launchd" && m.pack.n94_snapshot {
            if let Some(tree) = std::rc::Rc::get_mut(&mut m.pack.tree) {
                // Preserve the restore tree's retail N94AP board identity and fill
                // guest-only adapter identities derived from the virtual board UUID.
                for (path, suffix) in [
                    ("IODeviceTree:/hsic/wlan", 1),
                    ("IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan", 1),
                    ("IODeviceTree:/arm-io/sdio", 1),
                    ("IODeviceTree:/arm-io/uart3/bluetooth", 2),
                    ("IODeviceTree:/arm-io/uart1/bluetooth", 2),
                ] {
                    tree.set_default_address(path, crate::wireless::adapter_address(suffix));
                }
                // A mirrored donor identity carries its own WLAN address; the
                // guest's en0 must publish the same one.
                let wlan = crate::io_service::Service::Wlan
                    .tree_path(tree)
                    .and_then(|path| tree.find(path))
                    .and_then(|node| tree.properties(node).get("local-mac-address"))
                    .and_then(|mac| <&[u8; 6]>::try_from(mac.as_slice()).ok().copied());
                if let Some(address) = wlan.filter(|mac| *mac != [0; 6]) {
                    crate::wireless::set_adapter_address(address);
                }
            }
            let world = std::rc::Rc::get_mut(&mut m.world).unwrap();
            world.n94_boot = true;
            if jit && m.pack.device == crate::pack::Device::IPhone4_1 && m.pack.build == "9A334" {
                crate::startup::install(&world.lifts, &m.vm.cpu, spec)?;
            }
            if jit && std::env::var_os("ALUMINA_DISABLE_ASYNC_JIT").is_none() {
                world
                    .lifts
                    .start_async_compiler(m.template.clone(), Self::cpu_config(true));
            }
            // The virtual board uses flash storage; its platform profile overrides
            // the rotational-disk sleep timer in the bundled desktop defaults.
            world.service_properties.borrow_mut().insert(
                (crate::io_service::Service::Power as u32, "SystemPowerProfileOverrideDict".into()),
                serde_json::json!({"Disk Sleep Timer": 0}),
            );
            let data: &[u8] = match (m.pack.device, m.pack.build) {
                (crate::pack::Device::IPhone4_1, _) => include_bytes!("../resources/n94-graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "10B329") => include_bytes!("../resources/iPod4,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "10A403") => include_bytes!("../resources/iPod4,1/10A403/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "9B206") => include_bytes!("../resources/iPod4,1/9B206/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "9A334") => include_bytes!("../resources/iPod4,1/9A334/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "8L1") => include_bytes!("../resources/iPod4,1/8L1/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "8B118") => include_bytes!("../resources/iPod4,1/8B118/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, _) => include_bytes!("../resources/iPod4,1/10B329/graphics-capabilities.bin"),
            };
            world.shms.borrow_mut().insert(
                "GSCapabilities".into(),
                crate::shared::Shm::new(0o444, data.to_vec()),
            );
        }
        m.install(program, &[program.into()], &[])?;
        Ok(m)
    }
    pub fn empty(pack: Pack, spec: &Path, program: &str, jit: bool) -> Result<Self> {
        let config = Self::cpu_config(jit);
        let template = std::sync::Arc::new(icicle_vm::VmTemplate::compile(&config, spec)?);
        Self::from_template(pack, spec, program, jit, template)
    }
    pub(crate) fn cpu_config(jit: bool) -> Config {
        Config {
            enable_jit: jit,
            optimize_block: false,
            shadow_stack: ShadowStackState::Disabled,
            ..Config::from_target_triple("armv7-none")
        }
    }
    pub fn from_template(
        pack: Pack,
        spec: &Path,
        program: &str,
        jit: bool,
        template: std::sync::Arc<icicle_vm::VmTemplate>,
    ) -> Result<Self> {
        let mut vm = template.instantiate(&Self::cpu_config(jit))?;
        crate::neon::install(&mut vm);
        vm.cpu.mem.allow_code_updates = true;
        vm.jit_warmup = 24;
        vm.enable_recompilation = false;
        let mut m = Self {
            usage: Default::default(),
            gli: Default::default(),
            template,
            vm,
            siblings: Vec::new(),
            regions: Default::default(),
            shared_maps: Vec::new(),
            spec: spec.to_owned(),
            world: Default::default(),
            pack,
            next_map: 0x50000000,
            stdout: Vec::new(),
            exit_code: None,
            termination_signal: None,
            locationd_sample: None,
            page_sample: None,
            files: Default::default(),
            cache_mapped: false,
            staged_cache: None,
            tls: 0,
            program: program.to_owned(),
            held: None,
            purgeable: Default::default(),
            rights: Default::default(),
            thread_registration: None,
            base_priority: None,
            threads: crate::threads::Threads::default(),
            events: Default::default(),
            process: crate::process::Process::new(program == "/sbin/launchd"),
        };
        std::rc::Rc::get_mut(&mut m.world).unwrap().clock = m.pack.clock.clone();
        *m.world.hostname.borrow_mut() = m.pack.device.hostname().into();
        m.threads.tid = 1000;
        for fd in 0..3 {
            m.files.open.insert(
                fd,
                std::rc::Rc::new(crate::files::OpenFile::new(
                    "/dev/console",
                    if fd == 0 { 0 } else { 1 },
                )),
            );
        }
        Ok(m)
    }
    pub fn install(&mut self, program: &str, argv: &[String], env: &[String]) -> Result<()> {
        let m = self;
        let file = m.pack.file(program)?;
        let image = macho::load(&mut m.vm.cpu, &file)?;
        let is_iphone4s = m.pack.device == crate::pack::Device::IPhone4_1;
        if is_iphone4s && program.ends_with("/lockdownd") && m.pack.build == "10A403" && crate::sysctl::dev_board() {
            crate::hactivate::install(m, &file, &image)?;
        }
        if is_iphone4s && program.ends_with("/DataMigrator") && std::env::var_os("ALUMINA_TRACE_MIGRATION_THROW").is_some() {
            if let Some(pc) = match m.pack.build { "10A403" => Some(0x31647498), "10B329" => Some(0x388d9498), _ => None } {
                m.vm.add_breakpoint(pc);
            }
        }
        if is_iphone4s && program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
            for (addr, _) in bb_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            for (addr, _) in bb_pc_reset_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        if is_iphone4s && program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
            for (addr, _) in locationd_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            for (addr, _) in usbcontrol_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        if is_iphone4s && program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_ATCS").is_some() {
            for (addr, _) in commcenter_atcs_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        if program.ends_with("/configd") && m.pack.build == "10B329" && crate::netinfo_trace::enabled() {
            for (addr, _) in crate::netinfo_trace::table() {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        m.process.executable = m.pack.node(program);
        m.process.firmware_entitlements = crate::signature::firmware_entitlements(&file);
        m.process.signing_id = m.process.firmware_entitlements.as_ref().and_then(|_| crate::signature::signing_id(&file));
        m.process.entitlement_blob = m.process.firmware_entitlements.as_ref().filter(|xml| !xml.is_empty())
            .and_then(|_| crate::signature::entitlement_blob(&file));
        if let Some((addr, size)) = image.text {
            m.vm.share_text(u64::from(addr)..u64::from(addr) + size, &m.world.lifts);
        }
        let loader = match &image.dyld {
            Some(d) => {
                let file = m.pack.file(d)?;
                macho::load(&mut m.vm.cpu, &file)?
            }
            None => macho::Image {
                header: image.header,
                entry: image.entry,
                flags: image.flags,
                minimum_ios: image.minimum_ios,
                dyld: None,
                text: None,
            },
        };
        // Every dynamically linked process runs the same loader text at the same address
        // before it reaches the shared cache, so let processes reuse its translations too.
        if let (Some(_), Some((addr, size))) = (&image.dyld, loader.text) {
            m.vm
                .share_text(u64::from(addr)..u64::from(addr) + size, &m.world.lifts);
        }
        let cpu = &mut m.vm.cpu;
        (cpu.arch.on_boot)(cpu, (loader.entry | ((loader.flags >> 5) & 1)) as u64);
        let commpage = if loader.minimum_ios >= 0x0005_0100 { 0xffff1000 } else { 0x40000000 };
        map(cpu, commpage, 4096, 1)?;
        copy_in(cpu, commpage, b"commpage 32-bit", perm::NONE)?;
        if commpage == 0xffff1000 {
            // ARMv7: two CPUs, 32-byte cache lines, NEON and VFP.
            copy_in(cpu, commpage + 0x20, &0x0002_0510u32.to_le_bytes(), perm::NONE)?;
            copy_in(cpu, commpage + 0x26, &32u16.to_le_bytes(), perm::NONE)?;
            // libdispatch reads active, physical and logical CPU counts directly.
            copy_in(cpu, commpage + 0x34, &[2, 2, 2], perm::NONE)?;
        }
        let top = 0x2e000000;
        map(cpu, top - 0x100000, 0x100000, 3)?;
        m.regions.record(commpage.into(), 4096, 0, 1, 1, false);
        m.regions.record(u64::from(top-0x100000), 0x100000, 0, 7, 1, false);
        let mut cursor = top;
        let mut put_string = |s: &str| -> Result<u32> {
            let bytes = [s.as_bytes(), &[0]].concat();
            cursor = cursor
                .checked_sub(bytes.len() as u32)
                .context("argument list too long")?;
            copy_in(cpu, cursor, &bytes, perm::WRITE)?;
            Ok(cursor)
        };
        let apple = put_string(program)?;
        let mut words = Vec::new();
        if image.dyld.is_some() {
            words.push(image.header)
        }
        words.push(argv.len() as u32);
        for s in argv {
            words.push(put_string(s)?)
        }
        words.push(0);
        for s in env {
            words.push(put_string(s)?)
        }
        words.extend([0, apple, 0]);
        let sp = (cursor - words.len() as u32 * 4) & !15;
        for (i, v) in words.iter().enumerate() {
            copy_in(cpu, sp + i as u32 * 4, &v.to_le_bytes(), perm::WRITE)?
        }
        set(cpu, 13, sp);
        Ok(())
    }
    pub fn read(&mut self, a: u32, n: usize) -> Result<Vec<u8>> {
        ensure!(n <= 256 << 20, "oversized guest read");
        let mut b = vec![0; n];
        self.vm
            .cpu
            .mem
            .read_bytes(a.into(), &mut b, perm::READ)
            .map_err(|e| anyhow!("guest read {a:#010x}: {e:?}"))?;
        Ok(b)
    }
    /// Finds the load address of a guest image by the LC_UUID bytes in its
    /// header page. Only resident pages hold a mapped file header.
    fn find_image_base(&mut self, uuid: &[u8; 16]) -> Option<u32> {
        const MAGIC: [u8; 4] = [0xce, 0xfa, 0xed, 0xfe];
        let pages: Vec<u32> = self
            .vm
            .cpu
            .mem
            .mapping
            .iter()
            .filter(|(_, _, mapping)| matches!(mapping, icicle_vm::cpu::mem::MemoryMapping::Physical(_)))
            .flat_map(|(lo, hi, _)| (lo & !0xfff..=hi).step_by(0x1000))
            .filter_map(|page| u32::try_from(page).ok())
            .collect();
        for page in pages {
            let Ok(magic) = self.read(page, 4) else {
                continue;
            };
            if magic != MAGIC {
                continue;
            }
            let Ok(header) = self.read(page, 0x1000) else {
                continue;
            };
            if header.windows(uuid.len()).any(|window| window == uuid) {
                return Some(page);
            }
        }
        None
    }
    /// CaptiveNetworkSupport is mapped by the guest loader long after
    /// `install`, so its trace breakpoints are armed once its header page
    /// can be found in memory.
    fn install_cns_trace(&mut self) {
        if crate::netinfo_trace::cns_base(self.process.pid) != 0 {
            return;
        }
        let Some(base) = self.find_image_base(&crate::netinfo_trace::CNS_UUID) else {
            return;
        };
        eprintln!("netd-trace cns base={base:#x} pid={}", self.process.pid);
        crate::netinfo_trace::set_cns_base(self.process.pid, base);
        for (addr, _) in crate::netinfo_trace::cns_table() {
            self.vm.add_breakpoint(u64::from(base.wrapping_add(*addr)));
        }
    }
    pub fn string(&mut self, a: u32) -> Result<String> {
        let mut data = Vec::new();
        for off in 0..4096 {
            let mut b = [0];
            self.vm
                .cpu
                .mem
                .read_bytes(a.wrapping_add(off).into(), &mut b, perm::READ)
                .map_err(|e| anyhow!("guest string {a:#x}: {e:?}"))?;
            if b[0] == 0 {
                return Ok(String::from_utf8(data)?);
            }
            data.push(b[0])
        }
        bail!("unterminated guest path")
    }
    pub fn u32(&mut self, a: u32) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read(a, 4)?.try_into().unwrap()))
    }
    pub fn put(&mut self, a: u32, b: &[u8]) -> Result<()> {
        copy_in(&mut self.vm.cpu, a, b, perm::WRITE)
    }
    pub fn allocate(&mut self, size: u32, prot: u32) -> Result<u32> {
        let n = (size as u64).max(1).next_multiple_of(4096);
        let layout = |hint| icicle_vm::cpu::mem::AllocLayout {
            addr: Some(hint),
            size: n,
            align: 4096,
        };
        let free = |hint| {
            self.vm
                .cpu
                .mem
                .find_free_memory(layout(hint))
                .ok()
                .filter(|addr| addr + n < 1 << 32)
        };
        let addr = free(self.next_map.into())
            .or_else(|| free(0x10000000))
            .context("guest address space exhausted")?;
        let a = addr as u32;
        map(&mut self.vm.cpu, a, n, prot)?;
        self.regions.record(addr, n, 0, 7, 1, false);
        self.next_map = u32::try_from(a as u64 + n)?;
        Ok(a)
    }
    pub(crate) fn trace_stack(&mut self) {
        let mut fp = reg(&self.vm.cpu, 7);
        let mut callers = vec![reg(&self.vm.cpu, 14)];
        for _ in 0..28 {
            let Ok(data) = self.vm.cpu.mem.read::<8>(u64::from(fp), perm::READ) else {
                break;
            };
            let next = u32::from_le_bytes(data[..4].try_into().unwrap());
            callers.push(u32::from_le_bytes(data[4..].try_into().unwrap()));
            if next <= fp || next - fp > 0x10000 {
                break;
            }
            fp = next;
        }
        eprintln!("pid={} guest stack={callers:x?}", self.process.pid);
    }
    pub fn run(
        self: &mut Box<Self>,
        limit: u64,
        cancel: &Arc<AtomicBool>,
        mut event: impl FnMut(String),
    ) -> Result<()> {
        let root = self.process.pid;
        // Each process owns its VM at a stable address. Only pointers rotate between slices.
        let mut ready: std::collections::VecDeque<Box<Self>> = Default::default();
        let mut total = 0;
        let mut quiet_tasks = 0;
        let mut calls = 0;
        let trace = std::env::var_os("ARMV7_TRACE_STATE").is_some();
        let mut next_dump = Instant::now() + std::time::Duration::from_secs(30);
        while total < limit {
            if trace && Instant::now() >= next_dump {
                self.report_threads();
                for m in &mut ready {
                    m.report_threads();
                }
                next_dump = Instant::now() + std::time::Duration::from_secs(30);
            }

            if cancel.load(Ordering::Relaxed) {
                bail!("stopped")
            }
            self.world.records.borrow_mut().insert(
                self.process.pid,
                (self.process.clone(), self.program.clone()),
            );
            let count = self.vm.cpu.icount;
            let quantum = if self.rights.defer_for_pointer_event() { 4096 } else { 32768 };
            let quota = (limit - total).min(quantum);
            if let Some(pool) = self.world.compiler.get() { pool.collect(&self.world.lifts); }
            self.world.lifts.collect_async_compiled();
            let slice_start = Instant::now();
            self.slice(count + quota, &mut calls, &mut event)
                .with_context(|| format!("PID {} {}", self.process.pid, self.program))?;
            let used = self.vm.cpu.icount - count;
            if used == 0 && (self.threads.idle || self.process.suspended()) && self.exit_code.is_none() && self.siblings.is_empty() {
                quiet_tasks += 1;
            } else {
                quiet_tasks = 0;
            }
            if !self.world.clock.interactive.get() && self.world.display.borrow().monitor.lock().unwrap().sequence != 0 {
                self.world.clock.interactive.set(true);
            }
            let elapsed = self.world.clock.ran(used, slice_start.elapsed());
            self.usage.finish(used, elapsed);
            total += used;
            // Periodic locationd thread sample: shows whether its run loop
            // or a dispatch worker is running, blocked, or starving while a
            // QMI reply sits in the ATCS queues.
            if self.program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
                let sample = self.world.clock.elapsed().as_millis() / 500;
                if self.locationd_sample != Some(sample) {
                    self.locationd_sample = Some(sample);
                    let (ready, blocked, waits) = self.sample_summary();
                    eprintln!(
                        "loc-sample guest_ms={} tid={} pc={:#x} idle={} ready={ready} blocked={blocked} waits={waits:?} used={used}",
                        self.world.clock.elapsed().as_millis(),
                        self.threads.tid,
                        self.vm.cpu.read_pc(),
                        self.threads.idle,
                    );
                }
            }
            for child in self.siblings.drain(..) {
                event(format!(
                    "PID {} forked PID {}",
                    self.process.pid, child.process.pid
                ));
                ready.push_back(child)
            }
            if !self.world.task_queries.borrow().is_empty() { self.answer_task_queries(&ready); }
            if !self.world.remaps.borrow().is_empty() { self.answer_remaps(&mut ready); }
            if let Some(code) = self.exit_code {
                if self.process.pid == root {
                    event(format!(
                        "Guest exited with status {code} · {total} instructions · {calls} syscalls"
                    ));
                    return Ok(());
                }
                self.world.proc_events.borrow_mut().entry(self.process.pid).or_default().exited = true;
                self.rights.release_receive_rights(self.process.pid);
                for file in self.files.open.values() {crate::record_locks::RecordLock::release(file,self.process.pid);}
                let status = self.termination_signal.unwrap_or(code << 8);
                self.world.exits.borrow_mut().insert(self.process.pid, status);
                let mut resources = self.resource_usage();
                resources.add(self.usage.children);
                self.world
                    .zombies
                    .borrow_mut()
                    .insert(self.process.pid, (self.process.parent, status, resources));
                event(format!(
                    "PID {} {} exited {code}",
                    self.process.pid, self.program
                ));
                *self = ready.pop_front().context("missing root process")?;
            } else {
                // A message sent during a slice can wake a task that was idle on
                // its previous turn. Poll a full round before sleeping.
                if quiet_tasks > ready.len() {
                    quiet_tasks = 0;
                    let idle = Instant::now();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    self.world.clock.advance(idle.elapsed());
                }
                if let Some(mut next) = ready.pop_front() {
                    self.clear_reservation();
                    std::mem::swap(self, &mut next);
                    ready.push_back(next)
                }
            }
        }
        if trace {
            self.report_threads();
            for m in &mut ready {
                m.report_threads();
            }
        }
        bail!(
            "instruction limit {limit} at {:#010x}",
            self.vm.cpu.read_pc()
        )
    }
    fn slice(&mut self, limit: u64, calls: &mut u64, event: &mut impl FnMut(String)) -> Result<()> {
        if self.process.suspended() {
            if self.world.signals.borrow().get(&self.process.pid).is_some_and(|queue| queue.iter().any(|&(_, sig)| sig == 9)) {
                self.terminate_by_signal(9);
            }
            return Ok(());
        }
        if self.threads.idle {
            self.switch_thread()?;
            if self.threads.idle {
                return Ok(());
            }
        }
        while self.vm.cpu.icount < limit {
            self.handle_signals()?;
            if self.exit_code.is_some() || self.process.suspended() {
                return Ok(());
            }
            let start = self.vm.cpu.icount;
            let exit = self.vm.step((limit - start).min(100000));
            self.usage.record(self.threads.tid, self.vm.cpu.icount - start);
            match exit {
                VmExit::Breakpoint if self.program.ends_with("/DataMigrator") && std::env::var_os("ALUMINA_TRACE_MIGRATION_THROW").is_some() => {
                    let pc = self.vm.cpu.read_pc();
                    ensure!(self.vm.remove_breakpoint(pc), "unexpected migration breakpoint at {pc:#x}");
                    let object = reg(&self.vm.cpu, 0);
                    eprintln!("migration throw pc={pc:#x} object={object:#x}");
                    self.trace_stack();
                    continue;
                }
                VmExit::Breakpoint if crate::netinfo_trace::enabled()
                    && self.program.ends_with("/configd")
                    && crate::netinfo_trace::known(self.vm.cpu.read_pc() as u32, self.process.pid)
                    =>
                {
                    let pc = self.vm.cpu.read_pc();
                    let mut regs = [0u32; 16];
                    for (i, slot) in regs.iter_mut().enumerate() {
                        *slot = reg(&self.vm.cpu, i);
                    }
                    let ms = self.world.clock.elapsed().as_millis();
                    let mut hit = crate::netinfo_trace::Hit {
                        pc: pc as u32,
                        regs,
                        ms,
                        read: &mut |addr: u32, len: usize| self.read(addr, len).ok(),
                    };
                    crate::netinfo_trace::hit(&mut hit);
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
                    self.install_cns_trace();
                    continue;
                }
                // A block lifted while another process had a breakpoint can
                // surface that address here without a breakpoint in this
                // process. The instruction has not run yet, so run it.
                VmExit::Breakpoint if crate::netinfo_trace::enabled()
                    && !self.vm.breakpoints().contains(&self.vm.cpu.read_pc()) =>
                {
                    let pc = self.vm.cpu.read_pc();
                    eprintln!("netd-trace stray breakpoint program={} pc={pc:#x}", self.program);
                    self.vm.step(1);
                    continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_ATCS").is_some() && commcenter_atcs_table(&self.pack.build).iter().any(|(addr, _)| u64::from(*addr) == self.vm.cpu.read_pc()) => {
                    let pc = self.vm.cpu.read_pc();
                    let name = commcenter_atcs_table(&self.pack.build)
                        .iter()
                        .find(|(addr, _)| u64::from(*addr) == pc)
                        .map(|(_, name)| *name)
                        .unwrap_or("?");
                    let (r0, r1, r2, r3) = (reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3));
                    // The wire frame is R1 at the reader entry and R2 inside
                    // handleReadData; the parsed QMuxHeader (R3 at the msgType
                    // compare) carries the service at +5 and the transaction id
                    // at +0xc. Service 0xe2 (thermal) and 2 (DMS) frames are
                    // logged; the latter shows whether the EVENT_REPORT
                    // indication reaches QMux::handleReadData as type 2 (IND).
                    let (wire, parsed) = match name {
                        "qmux_reader" => (Some(r1), None),
                        "qmux_handle_read_data" | "qmux_client_lookup" => (Some(r2), Some(r1)),
                        "qmux_msg_type" => (None, Some(r3)),
                        _ => (None, None),
                    };
                    let wire_dump = wire.and_then(|p| self.read(p, 24).ok());
                    let parsed_dump = parsed.and_then(|p| self.read(p, 24).ok());
                    let service = parsed_dump.as_ref().and_then(|b| b.get(5).copied())
                        .or_else(|| wire_dump.as_ref().and_then(|b| b.get(4).copied()));
                    if !matches!(name, "atcs_txq_handle_response" | "atcs_handle_response_sync" | "atcs_qcallback_operator") && !matches!(service, Some(0xe2) | Some(2)) {
                        let _ = self.vm.remove_breakpoint(pc);
                        self.vm.step(1);
                        self.vm.add_breakpoint(pc);
                        continue;
                    }
                    let msg_type = parsed_dump.as_ref().and_then(|b| b.get(8..12)).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                    let txid = parsed_dump.as_ref().and_then(|b| b.get(12..14)).and_then(|b| b.try_into().ok()).map(u16::from_le_bytes);
                    // handleResponse_sync(a1 = transaction queue, a2 = txid, a3 = msg):
                    // dump the list head region so the inflight transaction ids
                    // (tx+0x14) can be read offline.
                    let txq_dump = if name == "atcs_handle_response_sync" { self.read(r0.wrapping_add(40), 32).ok() } else { None };
                    let msg_dump = if name == "atcs_qcallback_operator" { self.read(r2, 24).ok() } else { None };
                    eprintln!(
                        "cc-atcs guest_ms={} {name} tid={} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x} service={service:?} msg_type={msg_type:?} txid={txid:?} wire={wire_dump:?} parsed={parsed_dump:?} txq+40={txq_dump:?} msg={msg_dump:?}",
                        self.world.clock.elapsed().as_millis(),
                        self.threads.tid,
                    );
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
                }
                VmExit::Breakpoint if (self.program.ends_with("/CommCenter") || self.program.ends_with("/locationd")) && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() => {
                    let pc = self.vm.cpu.read_pc();
                    let table = bb_pc_table(&self.pack.build);
                    let usb = bb_pc_usb_table(&self.pack.build);
                    let reset = bb_pc_reset_table(&self.pack.build);
                    let locationd = locationd_pc_table(&self.pack.build);
                    let usbcontrol = usbcontrol_pc_table(&self.pack.build);
                    let name = table
                        .iter()
                        .chain(usb.iter())
                        .chain(reset.iter())
                        .chain(locationd.iter())
                        .chain(usbcontrol.iter())
                        .find(|(addr, _)| u64::from(*addr) == pc)
                        .map(|(_, name)| *name)
                        .or_else(|| BB_PC_DYNAMIC.with(|dynamic| dynamic.borrow().get(&(pc & !1)).copied()))
                        .unwrap_or("?");
                    let hit = BB_PC_HITS.with(|hits| {
                        let mut hits = hits.borrow_mut();
                        let hit = hits.entry(pc).or_insert(0);
                        *hit += 1;
                        *hit
                    });
                    // libdispatch internals fire for every queue in the process. Until the
                    // PDS RESET is sent, only ATCS queues are logged, so the per-breakpoint
                    // budget lasts into the stall that follows the PDS RESET reply.
                    let libdispatch_internal = matches!(
                        name,
                        "ld_queue_wakeup" | "ld_do_invoke" | "ld_do_invoke_release" | "ld_serial_drain" | "ld_drain_body" | "ld_root_wake" | "ld_call_block"
                    );
                    let label_is_atcs = if libdispatch_internal {
                        let dq = reg(&self.vm.cpu, 0);
                        self.read(dq.wrapping_add(0x38), 5).ok().is_some_and(|b| b == b"ATCS.")
                    } else {
                        true
                    };
                    let in_pds_window = BB_PDS_WINDOW.with(|w| w.get());
                    if libdispatch_internal && !label_is_atcs && !in_pds_window {
                        let _ = self.vm.remove_breakpoint(pc);
                        self.vm.step(1);
                        self.vm.add_breakpoint(pc);
                        continue;
                    }
                    let unbudgeted = libdispatch_internal && (label_is_atcs || in_pds_window)
                        || matches!(
                            name,
                            "loc_pds_handle_response" | "atcs_received_invoke" | "atcs_qcallback_invoke" | "loc_pds_msg0_branch"
                                | "atcs_received_block" | "atcs_inner_block" | "atcs_send_block" | "atcs_txq_handle_response"
                                | "atcs_handle_response_sync" | "atcs_qcallback_operator" | "atcs_handle_received_data"
                                | "atcs_handle_received_block" | "atcs_state4_path"
                                | "qmux_reader" | "qmux_handle_read_data" | "qmux_msg_type" | "qmux_client_lookup"
                                | "loc_mux_manager_ctor" | "loc_mux_connect" | "loc_on_mux_error" | "loc_is_baseband_in_reset"
                                | "loc_recover_qmux" | "loc_connect_usb" | "loc_telephony_baseband_get_reset"
                                | "loc_mux_notify_clients" | "loc_trigger_qmux_error_recovery" | "loc_release_qmux_and_driver"
                                | "loc_register_mux_error_callback" | "loc_notifier_invoke_client" | "loc_notifier_invoke_clients"
                                | "loc_notifier_notify_clients" | "loc_client_connect" | "loc_registered_timer_start_stop"
                                | "loc_client_registered" | "loc_client_registered_trampoline" | "loc_client_deregistered"
                                | "loc_client_deregistered_trampoline" | "loc_reset_invoker"
                                | "usb_connect_interface" | "usb_interface_added" | "usb_post_drain_count"
                                | "usb_is_state_active" | "usb_stop_check_disconnect_timer" | "usb_start_device_sleep_timer"
                                | "usb_process_interface" | "usb_clean_interface" | "usb_create_plugin_interface"
                                | "usb_fulock_lock" | "usb_fulock_trylock" | "usb_fulock_unlock"
                                | "usb_get_interface_on_name" | "usb_create_control" | "usb_notification_thread"
                                | "usb_interface_terminated" | "usb_engage"
                        );
                    let budgeted = hit <= BB_PC_LIMIT || unbudgeted;
                    if budgeted {
                        eprintln!(
                            "bb-pc guest_ms={} hit={hit} {name} pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x} lr={:#x}",
                            self.world.clock.elapsed().as_millis(),
                            reg(&self.vm.cpu, 0),
                            reg(&self.vm.cpu, 1),
                            reg(&self.vm.cpu, 2),
                            reg(&self.vm.cpu, 3),
                            reg(&self.vm.cpu, 14),
                        );
                    }
                    match name {
                        "loc_send_reset" => {
                            BB_PDS_WINDOW.with(|w| w.set(true));
                        }
                        "sah_command_send" | "sah_send_read_data" => {
                            let transport = reg(&self.vm.cpu, 0);
                            let write = self.read(transport, 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            if let Some(write) = write {
                                eprintln!("bb-xport transport={transport:#x} write_fn={write:#x}");
                                BB_PC_DYNAMIC.with(|dynamic| dynamic.borrow_mut().insert(u64::from(write) & !1, "xport_write_fn"));
                                self.vm.add_breakpoint(u64::from(write) & !1);
                            }
                            for (addr, _) in bb_pc_usb_table(&self.pack.build) {
                                self.vm.add_breakpoint(u64::from(*addr));
                            }
                        }
                        "xport_write_fn" => {
                            let written = reg(&self.vm.cpu, 3);
                            let len = reg(&self.vm.cpu, 2);
                            let ret = u64::from(reg(&self.vm.cpu, 14)) & !1;
                            let stack = self.read(reg(&self.vm.cpu, 13), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            eprintln!(
                                "bb-xport fn transport={:#x} buf={:#x} len={len} written_ptr={written:#x} arg5={stack:?}",
                                reg(&self.vm.cpu, 0),
                                reg(&self.vm.cpu, 1),
                            );
                            BB_XPORT.with(|calls| calls.borrow_mut().push((written, len)));
                            BB_PC_DYNAMIC.with(|dynamic| dynamic.borrow_mut().insert(ret, "xport_write_fn_ret"));
                            self.vm.add_breakpoint(ret);
                        }
                        "xport_write_fn_ret" => {
                            let call = BB_XPORT.with(|calls| calls.borrow_mut().pop());
                            if let Some((written, len)) = call {
                                let value = self.read(written, 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                                eprintln!(
                                    "bb-xport fn_ret r0={:#x} written={value:?} len={len}",
                                    reg(&self.vm.cpu, 0),
                                );
                            }
                        }
                        "atcs_dispatch_async" | "atcs_dispatch_sync" | "ld_queue_wakeup" | "ld_do_invoke"
                        | "ld_do_invoke_release" | "ld_serial_drain" | "ld_drain_body" => {
                            // dispatch_queue_s (libdispatch 244.33): +0x1C do_suspend_cnt (bit 0 =
                            // queue object on its target), +0x20 dq_running, +0x24 dq_width,
                            // +0x28 dq_items_tail, +0x2C dq_items_head.
                            let dq = reg(&self.vm.cpu, 0);
                            let mut words = [None; 5];
                            for (i, off) in [0x1cu32, 0x20, 0x24, 0x28, 0x2c].into_iter().enumerate() {
                                words[i] = self.read(dq.wrapping_add(off), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            }
                            let label = self.read(dq.wrapping_add(0x38), 40).ok().map(|b| {
                                b.iter().take_while(|c| **c != 0).map(|c| *c as char).collect::<String>()
                            });
                            let invoke = if matches!(name, "atcs_dispatch_async" | "atcs_dispatch_sync" | "ld_serial_drain" | "ld_drain_body") {
                                self.read(reg(&self.vm.cpu, 1).wrapping_add(12), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
                                    .map(|v| format!("{:#x}", v & !1))
                            } else {
                                None
                            };
                            eprintln!(
                                "ld-q guest_ms={} {name} dq={dq:#x} suspend={:?} running={:?} width={:?} tail={:?} head={:?} label={label:?} invoke={invoke:?} r1={:#x}",
                                self.world.clock.elapsed().as_millis(),
                                words[0],
                                words[1],
                                words[2],
                                words[3],
                                words[4],
                                reg(&self.vm.cpu, 1),
                            );
                        }
                        "ld_call_block" => {
                            // _dispatch_client_callout(ctxt, func): R0 = block context,
                            // R1 = invoke function. R4 still holds dq inside sub_392A6E40.
                            let dq = reg(&self.vm.cpu, 4);
                            let label = self.read(dq.wrapping_add(0x38), 40).ok().map(|b| {
                                b.iter().take_while(|c| **c != 0).map(|c| *c as char).collect::<String>()
                            });
                            let head = self.read(dq.wrapping_add(0x2c), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let item = self.read(head.unwrap_or(0), 16).ok();
                            let ctxt = reg(&self.vm.cpu, 0);
                            let block = self.read(ctxt, 20).ok();
                            eprintln!(
                                "ld-call guest_ms={} tid={} dq={dq:#x} label={label:?} head={head:?} item={item:?} ctxt={ctxt:#x} block={block:?} func={:#x}",
                                self.world.clock.elapsed().as_millis(),
                                self.threads.tid,
                                reg(&self.vm.cpu, 1),
                            );
                        }
                        "loc_on_mux_error" | "loc_is_baseband_in_reset" | "loc_connect_usb" | "loc_mux_connect"
                        | "loc_recover_qmux" | "loc_release_qmux_and_driver" | "loc_trigger_qmux_error_recovery"
                        | "loc_mux_notify_clients" | "loc_telephony_baseband_get_reset" | "loc_mux_manager_ctor"
                        | "loc_register_mux_error_callback" | "loc_notifier_notify_clients" | "loc_notifier_invoke_clients"
                        | "loc_notifier_invoke_client" => {
                            // CLQmiMuxManager layout (GLM handoff "GLM reply after candidate 176"):
                            // +496 ATCSUSBIPCDriver, +500 interface handle, +504 error gate,
                            // +512 "QMux started", +516 pending-connect flag, +520 USBQMIInterface,
                            // +524 USB controller, +532 "USB interface engaged".
                            let base = if name == "loc_on_mux_error" { reg(&self.vm.cpu, 3) } else { reg(&self.vm.cpu, 0) };
                            let mut fields = [None; 8];
                            for (slot, off) in fields.iter_mut().zip([496u32, 500, 504, 512, 516, 520, 524, 532]) {
                                *slot = self
                                    .read(base.wrapping_add(off), 4)
                                    .ok()
                                    .and_then(|b| b.try_into().ok())
                                    .map(u32::from_le_bytes);
                            }
                            let now = self.world.clock.elapsed().as_millis();
                            let tid = self.threads.tid;
                            let (r1, r2) = (reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2));
                            eprintln!(
                                "loc-mux guest_ms={now} {name} tid={tid} base={base:#x} driver={:?} handle={:?} gate504={:?} qmux512={:?} pending516={:?} usbqmi520={:?} ctrl524={:?} engaged532={:?} r1={r1:#x} r2={r2:#x}",
                                fields[0],
                                fields[1],
                                fields[2],
                                fields[3],
                                fields[4],
                                fields[5],
                                fields[6],
                                fields[7],
                            );
                        }
                        "loc_client_connect" | "loc_client_registered" | "loc_client_deregistered"
                        | "loc_registered_timer_start_stop" | "loc_client_registered_trampoline"
                        | "loc_client_deregistered_trampoline" | "loc_reset_invoker" => {
                            // CLQmiClientManager: this[21] = expected service type, this[34] = retry
                            // count, this[35] = CFRunLoopTimer, this[49] = "registration timeout" flag.
                            let base = reg(&self.vm.cpu, 0);
                            let mut fields = [None; 4];
                            for (slot, off) in fields.iter_mut().zip([84u32, 136, 140, 196]) {
                                *slot = self
                                    .read(base.wrapping_add(off), 4)
                                    .ok()
                                    .and_then(|b| b.try_into().ok())
                                    .map(u32::from_le_bytes);
                            }
                            let now = self.world.clock.elapsed().as_millis();
                            let tid = self.threads.tid;
                            let (r1, r2) = (reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2));
                            eprintln!(
                                "loc-client guest_ms={now} {name} tid={tid} base={base:#x} service21={:?} retries34={:?} timer35={:?} timeout49={:?} r1={r1:#x} r2={r2:#x}",
                                fields[0],
                                fields[1],
                                fields[2],
                                fields[3],
                            );
                        }
                        "usb_connect_interface" | "usb_interface_added" | "usb_post_drain_count"
                        | "usb_is_state_active" | "usb_stop_check_disconnect_timer" | "usb_start_device_sleep_timer"
                        | "usb_process_interface" | "usb_clean_interface" | "usb_create_plugin_interface"
                        | "usb_fulock_lock" | "usb_fulock_trylock" | "usb_fulock_unlock"
                        | "usb_get_interface_on_name" | "usb_create_control" | "usb_notification_thread"
                        | "usb_interface_terminated" | "usb_engage" => {
                            // USBQMIControl (libUSBControl): +0x1C = state byte
                            // (isStateActive tests bit 1), +0x6C = fConnectCount
                            // (silent return when it lands on 0), +0x14 = the
                            // USBQMIDevice, +0x3 = the if11 iterator.
                            let base = reg(&self.vm.cpu, 0);
                            let state = self.read(base.wrapping_add(0x1c), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let connect_count = self.read(base.wrapping_add(0x6c), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let device = self.read(base.wrapping_add(0x14), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let iterator = self.read(base.wrapping_add(0x0c), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let now = self.world.clock.elapsed().as_millis();
                            let tid = self.threads.tid;
                            let (r1, r2, r3) = (reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3));
                            eprintln!(
                                "usb-ctl guest_ms={now} {name} tid={tid} base={base:#x} state1c={state:?} connect_count6c={connect_count:?} device14={device:?} iter0c={iterator:?} r1={r1:#x} r2={r2:#x} r3={r3:#x}",
                            );
                        }
                        "qmux_reader" | "qmux_handle_read_data" | "qmux_msg_type" | "qmux_client_lookup" => {
                            let (r0, r1, r2, r3, r4) = (reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3), reg(&self.vm.cpu, 4));
                            let dump0 = self.read(r0, 24).ok();
                            let dump1 = if matches!(name, "qmux_reader" | "qmux_handle_read_data") { self.read(r1, 24).ok() } else { None };
                            let main_state = if name == "qmux_reader" { self.read(r0.wrapping_add(0x58), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) } else { None };
                            let msg_type = if name == "qmux_msg_type" { self.read(r3.wrapping_add(8), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) } else { None };
                            let txid = if name == "qmux_msg_type" { self.read(r3.wrapping_add(0xc), 2).ok().and_then(|b| b.try_into().ok()).map(u16::from_le_bytes) } else { None };
                            // Only the anomalies matter: a QMux main state outside 1..4, a
                            // message type that is neither RESPONSE(1) nor IND(2), or a
                            // missing client registration.
                            let anomaly = match name {
                                "qmux_reader" => main_state.is_some_and(|s| s == 0 || s == 5),
                                "qmux_msg_type" => msg_type.is_some_and(|t| t != 1 && t != 2),
                                "qmux_client_lookup" => r0 == 0,
                                _ => false,
                            };
                            if !anomaly && !in_pds_window {
                                let _ = self.vm.remove_breakpoint(pc);
                                self.vm.step(1);
                                self.vm.add_breakpoint(pc);
                                continue;
                            }
                            let client_found = if name == "qmux_client_lookup" { Some(r0 != 0) } else { None };
                            eprintln!(
                                "qmux guest_ms={} {name} tid={} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x} r4={r4:#x} main_state={main_state:?} msg_type={msg_type:?} txid={txid:?} client_nonnull={client_found:?} r0dump={dump0:?} r1dump={dump1:?}",
                                self.world.clock.elapsed().as_millis(),
                                self.threads.tid,
                            );
                        }
                        "loc_pds_handle_response" | "atcs_received_invoke" | "atcs_qcallback_invoke" | "atcs_received_block"
                        | "atcs_inner_block" | "atcs_send_block" | "atcs_txq_handle_response" | "atcs_handle_response_sync"
                        | "atcs_qcallback_operator" | "atcs_handle_received_data" | "atcs_handle_received_block" | "atcs_state4_path" => {
                            if !in_pds_window {
                                let _ = self.vm.remove_breakpoint(pc);
                                self.vm.step(1);
                                self.vm.add_breakpoint(pc);
                                continue;
                            }
                            let msg = reg(&self.vm.cpu, matches!(name, "loc_pds_handle_response" | "atcs_qcallback_invoke" | "atcs_qcallback_operator" | "atcs_handle_received_data").then_some(1).unwrap_or(0));
                            let header = self.read(msg, 32).ok();
                            let stack = self.read(reg(&self.vm.cpu, 13), 24).ok();
                            // QMIClient::State: +0x2c is the state word tested against 4 in
                            // handleReceivedData; +0x34 is the client dispatch queue.
                            let state = reg(&self.vm.cpu, 0);
                            let state_words = if matches!(name, "atcs_handle_received_data" | "atcs_state4_path") {
                                self.read(state.wrapping_add(0x28), 16).ok()
                            } else {
                                None
                            };
                            eprintln!(
                                "loc-msg guest_ms={} {name} tid={} r0={:#x} r1={:#x} r2={:#x} r3={:#x} header={header:?} state+28={state_words:?} stack={stack:?}",
                                self.world.clock.elapsed().as_millis(),
                                self.threads.tid,
                                reg(&self.vm.cpu, 0),
                                reg(&self.vm.cpu, 1),
                                reg(&self.vm.cpu, 2),
                                reg(&self.vm.cpu, 3),
                            );
                        }
                        "temp_report" => {
                            // QMIServiceMsg layout (libATCommandStudioDynamic 10B329 sub_381E43BC):
                            // +8 u16 msg length, +12/+16 Tlv* vector begin/end. Each Tlv is
                            // {u8 type; u16 length; u8* data; u16 reader offset}.
                            let message = reg(&self.vm.cpu, 1);
                            let le32 = |b: Vec<u8>| <[u8; 4]>::try_from(b.as_slice()).ok().map(|b| u32::from_le_bytes(b));
                            let le16 = |b: Vec<u8>| <[u8; 2]>::try_from(b.as_slice()).ok().map(|b| u16::from_le_bytes(b));
                            let begin = self.read(message.wrapping_add(12), 4).ok().and_then(le32);
                            let end = self.read(message.wrapping_add(16), 4).ok().and_then(le32);
                            let msg_len = self.read(message.wrapping_add(10), 2).ok().and_then(le16);
                            let mut tlvs = Vec::new();
                            if let (Some(mut cursor), Some(end)) = (begin, end) {
                                while cursor < end && tlvs.len() < 16 {
                                    let entry = self.read(cursor, 4).ok().and_then(le32);
                                    let kind = match entry {
                                        Some(entry) => self.read(entry, 1).ok().and_then(|b| b.first().copied()),
                                        None => None,
                                    };
                                    let length = match entry {
                                        Some(entry) => self.read(entry.wrapping_add(2), 2).ok().and_then(le16),
                                        None => None,
                                    };
                                    let data_ptr = match entry {
                                        Some(entry) => self.read(entry.wrapping_add(4), 4).ok().and_then(le32),
                                        None => None,
                                    };
                                    let count = length.unwrap_or(0).min(24) as usize;
                                    let data = match (data_ptr, count) {
                                        (Some(data), count) if count > 0 => self.read(data, count).ok().map(|bytes| {
                                            bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" ")
                                        }),
                                        _ => None,
                                    };
                                    tlvs.push(format!("tlv@{cursor:#x}={{type={kind:?} len={length:?} data={data:?}}}"));
                                    cursor = cursor.wrapping_add(4);
                                }
                            }
                            let raw = begin
                                .and_then(|begin| self.read(begin, 4).ok().and_then(le32))
                                .and_then(|entry| self.read(entry.wrapping_add(4), 4).ok().and_then(le32))
                                .and_then(|data| self.read(data.wrapping_sub(16), 28).ok())
                                .map(|bytes| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" "));
                            eprintln!(
                                "bb-temp message={message:#x} msgid={:?} msg_len={msg_len:?} vector=({begin:#x?},{end:#x?}) raw={raw:?} {}",
                                self.read(message.wrapping_add(8), 2).ok().and_then(le16),
                                tlvs.join(" "),
                            );
                        }
                        "fatal_error" | "radio_reset" => {
                            // triggerFatalError_nl(this, std::string reason), or
                            // GsmRadioModule::reset(this, reason, kind). The
                            // caller reached it through a EURRouterIPCDriver vtable
                            // thunk that tail-calls, so lr is the real call site.
                            let reason = reg(&self.vm.cpu, 1);
                            let le32 = |b: &[u8]| <[u8; 4]>::try_from(b).ok().map(|b| u32::from_le_bytes(b));
                            let hex = |b: &[u8]| b.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" ");
                            let text = |b: &[u8]| String::from_utf8_lossy(b).chars().map(|c| if c.is_control() { '.' } else { c }).collect::<String>();
                            let object = self.read(reason, 64).ok();
                            // libc++ std::string: long form when the low bit of the
                            // first word is set (capacity | 1); data pointer is word 2.
                            let long = object.as_ref().and_then(|b| b.get(..4)).and_then(le32).map(|w| w & 1 == 1);
                            let pointer = object.as_ref().and_then(|b| b.get(8..12)).and_then(le32);
                            let indirect = match (long, pointer) {
                                (Some(true), Some(pointer)) => self.read(pointer, 512).ok(),
                                _ => None,
                            };
                            let inline = object.as_ref().and_then(|b| b.get(1..24));
                            // libc++ short form stores the size in byte 0 as
                            // size << 1 (the low bit is the long flag).
                            let short_size = object.as_ref().and_then(|b| b.first()).map(|b| usize::from(b >> 1));
                            // The whole reason, terminated at the first NUL. The
                            // short form keeps the text in bytes 1..24 (a 23-byte
                            // string puts its NUL in byte 24, so read past the
                            // inline buffer) and the long form behind the pointer.
                            let full = match (&long, &pointer) {
                                (Some(true), Some(pointer)) => indirect.as_deref(),
                                _ => object.as_ref().and_then(|b| b.get(1..)),
                            }
                            .and_then(|b| b.iter().position(|&byte| byte == 0).map(|end| &b[..end]))
                            .and_then(|b| std::str::from_utf8(b).ok());
                            eprintln!(
                                "bb-fatal this={:#x} reason_obj={reason:#x} lr={:#x} long={long:?} short_size={short_size:?} ptr={pointer:#x?} full={full:?} inline={:?} indirect={:?}",
                                reg(&self.vm.cpu, 0),
                                reg(&self.vm.cpu, 14),
                                inline.map(|b| (text(b), hex(b))),
                                indirect.as_deref().map(|b| (text(b), hex(&b[..24.min(b.len())]))),
                            );
                        }
                        "usb_write" => {
                            let obj = reg(&self.vm.cpu, 0);
                            let field = self.read(obj.wrapping_add(0xd8), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes).map(|v| format!("{v:#x}"));
                            let pipe = self.read(obj.wrapping_add(0x68), 1).ok().and_then(|b| b.first().copied());
                            eprintln!(
                                "bb-usb obj={obj:#x} field_d8={field:?} pipe={pipe:?} buf={:#x} len={:#x} timeout={:#x}",
                                reg(&self.vm.cpu, 1),
                                reg(&self.vm.cpu, 2),
                                reg(&self.vm.cpu, 3),
                            );
                        }
                        "usb_write_call" => {
                            eprintln!(
                                "bb-usb call method={:#x} target={:#x} pipe={:#x} buf={:#x} len={:#x}",
                                reg(&self.vm.cpu, 6),
                                reg(&self.vm.cpu, 0),
                                reg(&self.vm.cpu, 1),
                                reg(&self.vm.cpu, 2),
                                reg(&self.vm.cpu, 3),
                            );
                        }
                        "usb_write_ret" => {
                            eprintln!("bb-usb plugin_return={:#x}", reg(&self.vm.cpu, 0));
                        }
                        "usb_write_err" => {
                            eprintln!("bb-usb error_path status={:#x}", reg(&self.vm.cpu, 6));
                        }
                        "osbl_size" => {
                            // imageSize(item 0) = *(obj+0x18) + 40, and obj+0x18 is
                            // either memberSize-40 or whatever the 40-byte header
                            // read left at obj+0x18. Log the raw fields so the
                            // requested ReadData length can match the guest.
                            let obj = reg(&self.vm.cpu, 0);
                            let header0 = self.read(obj.wrapping_add(0x8), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let field = self.read(obj.wrapping_add(0x18), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            eprintln!(
                                "bb-img osbl_size obj={obj:#x} header0={header0:?} obj+0x18={field:?} image_size={:?}",
                                field.map(|v| v.wrapping_add(40)),
                            );
                        }
                        "elf_size" => {
                            // imageSize(item 1) is the data source's own member size.
                            let obj = reg(&self.vm.cpu, 0);
                            let source = self.read(obj.wrapping_add(0x4), 4).ok().and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
                            let member = source
                                .and_then(|s| self.read(s.wrapping_add(0x8), 4).ok())
                                .and_then(|b| b.try_into().ok())
                                .map(u32::from_le_bytes);
                            eprintln!("bb-img elf_size obj={obj:#x} source={source:?} member_size={member:?}");
                        }
                        "dms_apply_mode" => {
                            // sub_FAD14(this, mode): +585 pending flag, +588
                            // requested mode, +592/+600 current mode, +596
                            // pending state (9 while a Set Operating Mode is in
                            // flight). r1 is the mode the indication carried.
                            let this = reg(&self.vm.cpu, 0);
                            let words = self.read(this.wrapping_add(584), 20).ok();
                            eprintln!(
                                "bb-dms this={this:#x} mode={} flags={words:?}",
                                reg(&self.vm.cpu, 1),
                            );
                        }
                        _ => {}
                    }
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    if hit < BB_PC_LIMIT || unbudgeted {
                        self.vm.add_breakpoint(pc);
                    }
                    continue;
                }
                VmExit::InstructionLimit => self.switch_thread()?,
                VmExit::UnhandledException((ExceptionCode::Syscall, 0xfe000001))
                    if self.exclusive()? => {}
                VmExit::UnhandledException((ExceptionCode::Syscall, _)) => {
                    let ip = reg(&self.vm.cpu, 12);
                    if let Some((slot, export)) = self.gli.slot(self.vm.cpu.read_pc() as u32, ip) {
                        self.vm.cpu.exception = Default::default();
                        let logged = self.stdout.len();
                        let mut gli = std::mem::take(&mut self.gli);
                        let result = gli.call(self, slot);
                        self.gli = gli;
                        if self.stdout.len() > logged {
                            event(String::from_utf8_lossy(&self.stdout[logged..]).into_owned());
                        }
                        set(
                            &mut self.vm.cpu,
                            0,
                            result.with_context(|| format!("GLD slot {slot}"))?,
                        );
                        let next = if export {
                            let lr = reg(&self.vm.cpu, 14);
                            self.vm.cpu.set_isa_mode((lr & 1) as u8);
                            u64::from(lr & !1)
                        } else {
                            self.vm.cpu.read_var(self.vm.cpu.arch.reg_next_pc)
                        };
                        self.vm.cpu.write_pc(next);
                        continue;
                    }
                    let id = ip as i32;
                    let prev = self.stdout.len();
                    if std::env::var_os("ARMV7_TRACE").is_some() {
                        eprintln!(
                            "pid={} svc {id} pc={:08x} r0..r5={:x?}",
                            self.process.pid,
                            self.vm.cpu.read_pc(),
                            (0..6).map(|i| reg(&self.vm.cpu, i)).collect::<Vec<_>>()
                        );
                    }
                    self.vm.cpu.exception = Default::default();
                    let pc = self.vm.cpu.read_pc();
                    let next: u64 = self.vm.cpu.read_var(self.vm.cpu.arch.reg_next_pc);
                    self.vm.cpu.write_pc(next);
                    self.syscall(id)
                        .with_context(|| format!("syscall {id} at {pc:#010x}"))?;
                    if self.stdout.len() > prev
                        && std::env::var_os("ARMV7_TRACE_STATE").is_some()
                        && self.stdout[prev..].windows(6).any(|s| s == b"malloc")
                    {
                        self.trace_stack();
                    }
                    *calls += 1;
                    if self.threads.yield_now || self.threads.wait.is_some() {
                        self.switch_thread()?
                    }
                    if self.stdout.len() > prev {
                        event(String::from_utf8_lossy(&self.stdout[prev..]).into_owned())
                    }
                    if self.exit_code.is_some() || !self.siblings.is_empty() || self.threads.idle || self.process.suspended() {
                        return Ok(());
                    }
                }
                other => {
                    if let VmExit::UnhandledException((kind, address)) = other
                        && let Some((signal, reason)) = self.memory_fault(kind, address)
                    {
                        event(format!(
                            "PID {} {} thread {} {kind:?} at {address:#010x}, pc={:#010x} lr={:#010x} r0={:#010x} r1={:#010x}, signal {signal}",
                            self.process.pid, self.program, self.threads.tid, self.vm.cpu.read_pc(),
                            reg(&self.vm.cpu, 14), reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1),
                        ));
                        if std::env::var_os("ARMV7_TRACE_STATE").is_some() { self.trace_stack(); }
                        self.vm.cpu.exception = Default::default();
                        self.deliver_signal(signal, Some((reason, address as u32)))?;
                        if self.exit_code.is_some() { return Ok(()); }
                        continue;
                    }
                    if matches!(
                        other,
                        VmExit::UnhandledException((
                            ExceptionCode::InvalidInstruction
                                | ExceptionCode::UnimplementedOp
                                | ExceptionCode::InvalidOpSize
                                | ExceptionCode::InvalidFloatSize,
                            _
                        ))
                    ) && self.assist_instruction()?
                    {
                        continue;
                    }
                    let pc = self.vm.cpu.read_pc();
                    if std::env::var_os("ARMV7_TRACE_STATE").is_some() {
                        self.trace_stack();
                    }
                    let thumb = self.vm.cpu.isa_mode() != 0;
                    let bytes = self.read(pc as u32, 4).unwrap_or_default();
                    bail!(
                        "{other:?} at {pc:#010x} Thumb={thumb} bytes={bytes:02x?} after {} instructions ({calls} syscalls)",
                        self.vm.cpu.icount
                    )
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Result<Machine> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            true,
        )?;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        Ok(m)
    }
    fn instruction(m: &mut Machine, pc: u32, encoding: u32) -> Result<()> {
        m.put(pc, &encoding.to_le_bytes())?;
        m.vm.cpu.write_pc(u64::from(pc));
        let next = m.vm.cpu.arch.reg_next_pc;
        m.vm.cpu.write_var(next, u64::from(pc + 4));
        Ok(())
    }
    #[test]
    fn stale_disassembly_before_first_instruction_is_retranslated() -> Result<()> {
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            instruction(&mut m, 0x1000, 0xe3a0_002a)?; // mov r0, #42
            m.put(0x1004, &0xeaff_fffeu32.to_le_bytes())?;
            let key = m.vm.cpu.get_block_key(0x1000);
            m.vm.code.disasm.insert(key, "stale instruction".into());
            assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu, 0), 42);
        }
        Ok(())
    }
    #[test]
    fn thread_identity_get_set_and_revert() -> Result<()> {
        let mut m = fixture()?;
        let mut call = |id, a, b| -> Result<(u32, bool)> {
            set(&mut m.vm.cpu, 0, a);
            set(&mut m.vm.cpu, 1, b);
            m.syscall(id)?;
            let carry = m.vm.cpu.arch.sleigh.get_varnode("CY").unwrap();
            Ok((reg(&m.vm.cpu, 0), m.vm.cpu.read_var::<u8>(carry) != 0))
        };
        assert_eq!(call(286, 0, 0)?, (3, true));
        assert_eq!(call(285, 42, 43)?, (1, true));
        m.process.uid = 0;
        set(&mut m.vm.cpu, 0, 42);
        set(&mut m.vm.cpu, 1, 43);
        m.syscall(285)?;
        assert_eq!(m.threads.identity, Some((42, 43)));
        set(&mut m.vm.cpu, 0, 0x2000);
        set(&mut m.vm.cpu, 1, 0x2004);
        m.syscall(286)?;
        assert_eq!((m.u32(0x2000)?, m.u32(0x2004)?), (42, 43));
        set(&mut m.vm.cpu, 0, u32::MAX - 100);
        m.syscall(285)?;
        assert_eq!(m.threads.identity, None);
        Ok(())
    }
    #[test]
    fn imageio_aligned_vld4_replicates_four_words_and_writes_back() -> Result<()> {
        let mut m = fixture()?;
        let words = [1u32, 0xabcd0123, 0xfedcba98, 0x76543210];
        for (i, value) in words.iter().enumerate() { m.put(0x2000 + 4 * i as u32, &value.to_le_bytes())?; }
        for (code, first, stride, updated) in [(0xf4a14fdf, 4, 1, 0x2000), (0xf4e10fdd, 16, 1, 0x2010), (0xf4a14ff2, 4, 2, 0x2020)] {
            instruction(&mut m, 0x1000, code)?;
            set(&mut m.vm.cpu, 1, 0x2000);
            set(&mut m.vm.cpu, 2, 32);
            assert!(m.assist_instruction()?);
            assert_eq!(reg(&m.vm.cpu, 1), updated);
            for (i, value) in words.iter().enumerate() {
                let register = m.vm.cpu.arch.sleigh.get_varnode(&format!("d{}", first + i * stride)).unwrap();
                assert_eq!(m.vm.cpu.read_var::<u64>(register), u64::from(*value) * 0x100000001);
            }
        }
        Ok(())
    }
    #[test]
    fn arm_uqsub8_saturates_each_lane_and_honors_condition() -> Result<()> {
        let mut m = fixture()?;
        for (condition, expected) in [(14, 0x0001_00ff), (0, 0x0103_00ff)] {
            set(&mut m.vm.cpu, 3, 0x0103_00ff);
            set(&mut m.vm.cpu, 1, 0x0202_0100);
            let zero = m.vm.cpu.arch.sleigh.get_varnode("ZR").unwrap();
            m.vm.cpu.write_var(zero, 0u8);
            instruction(&mut m, 0x1000, condition << 28 | 0x0663_3ff1)?;
            assert!(m.assist_instruction()?);
            assert_eq!(reg(&m.vm.cpu, 3), expected);
            assert_eq!(m.vm.cpu.read_var::<u8>(zero), 0);
        }
        Ok(())
    }
    #[test]
    fn writable_code_changes_take_effect_at_the_next_instruction() -> Result<()> {
        for native in [false,true] {
            let mut m=fixture()?;m.vm.enable_jit=native;m.vm.jit_warmup=0;
            let code=[0xe5812000u32,0xe3a00001,0xeafffffe]; // str r2,[r1]; mov r0,#1; loop
            m.put(0x1000,&code.map(u32::to_le_bytes).concat())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1004);
            assert_eq!(m.vm.step(1),VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu,0),1);
            m.vm.cpu.write_pc(0x1000);set(&mut m.vm.cpu,1,0x1004);set(&mut m.vm.cpu,2,0xe3a00007);
            assert_eq!(m.vm.step(2),VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu,0),7);
            m.protect_pages(0x1000,4096,5,false).unwrap();
            m.vm.cpu.write_pc(0x1000);set(&mut m.vm.cpu,2,0xe3a00009);
            assert!(matches!(m.vm.step(2),VmExit::UnhandledException((ExceptionCode::WritePerm,0x1004))));
        }Ok(())
    }
    #[test]
    fn stopped_task_executes_no_instructions_and_remains_killable() -> Result<()> {
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            instruction(&mut m, 0x1000, 0xeafffffe)?; // b .
            let pid = m.process.pid;
            m.post_signal(pid, 0, 17);
            m.slice(10, &mut 0, &mut |_| {})?;
            assert_eq!(m.vm.cpu.icount, 0);
            m.post_signal(pid, 0, 19);
            m.slice(10, &mut 0, &mut |_| {})?;
            assert_eq!(m.vm.cpu.icount, 10);
            m.post_signal(pid, 0, 17);
            m.post_signal(pid, 0, 9);
            m.slice(20, &mut 0, &mut |_| {})?;
            assert_eq!(m.termination_signal, Some(9));
            assert_eq!(m.vm.cpu.icount, 10);
        }
        Ok(())
    }
    #[test]
    fn yield_hint_preserves_registers_and_resumes_in_each_mode() -> Result<()> {
        for jit in [false, true] {
            for thumb in [false, true] {
                let mut m = fixture()?;
                m.vm.enable_jit = jit;
                m.vm.jit_warmup = 0;
                let code = if thumb {
                    [0xbf10u16, 0x3001, 0xe7fe].map(u16::to_le_bytes).concat()
                } else {
                    [0xe320f001u32, 0xe2800001, 0xeafffffe].map(u32::to_le_bytes).concat()
                };
                m.put(0x1000, &code)?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                set(&mut m.vm.cpu, 0, 42);
                assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
                assert_eq!(reg(&m.vm.cpu, 0), 42);
                assert_eq!(m.vm.cpu.read_pc(), if thumb { 0x1002 } else { 0x1004 });
                assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
                assert_eq!(reg(&m.vm.cpu, 0), 43);
            }
        }
        Ok(())
    }
    #[test]
    fn arm_doubleword_literals_use_pc_relative_address() -> Result<()> {
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            m.put(0x1040, &[0xe14f22d0u32, 0xe1cf41d8, 0xeafffffe].map(u32::to_le_bytes).concat())?;
            m.put(0x1028, &[0x40900000u32, 0x89abcdef].map(u32::to_le_bytes).concat())?;
            m.put(0x1064, &[0xfeedfaceu32, 0x76543210].map(u32::to_le_bytes).concat())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1040);
            assert_eq!(m.vm.step(6), VmExit::InstructionLimit);
            assert_eq!([2,3,4,5].map(|r| reg(&m.vm.cpu, r)), [0x40900000,0x89abcdef,0xfeedface,0x76543210]);
        }
        Ok(())
    }

    #[test]
    fn neon_shift_long_widens_each_lane_before_shifting() -> Result<()> {
        for jit in [false, true] {
            for (instruction, thumb, src, dst, input, expected) in [
                (0xf3e58a16u32, false, "d6", "q12", 0xffffffff_80000001u64, 0x1fffffffe0_0000001000000020u128),
                (0xf2922a13, false, "d3", "q1", 0x8000_ffff_7fff_0001, 0xfffe0000_fffffffc_0001fffc_00000004),
                (0x2a13ef92, true, "d3", "q1", 0x8000_ffff_7fff_0001, 0xfffe0000_fffffffc_0001fffc_00000004),
                (0xf3b24304, false, "d4", "q2", 0x80ff0102_03faab11, 0x8000ff00_01000200_0300fa00_ab001100),
            ] {
                let mut m = fixture()?;
                m.vm.enable_jit = jit;
                m.vm.jit_warmup = 0;
                m.put(0x1000, &instruction.to_le_bytes())?;
                m.put(0x1004, &if thumb {0xe7fee7feu32} else {0xeafffffeu32}.to_le_bytes())?;
                let source = m.vm.cpu.arch.sleigh.get_varnode(src).unwrap();
                let dest = m.vm.cpu.arch.sleigh.get_varnode(dst).unwrap();
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                m.vm.cpu.write_var(source, input);
                assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_var::<u128>(dest), expected);
            }
        }
        Ok(())
    }

    #[test]
    fn media_pairwise_float_add_reads_both_sources_before_writing() -> Result<()> {
        for jit in [false, true] {
            for (thumb, opcode) in [(false, [0xa4, 0x4d, 0x45, 0xf3]), (true, [0x45, 0xff, 0xa4, 0x4d])] {
                let mut m = fixture()?;
                m.vm.enable_jit = jit;
                m.vm.jit_warmup = 0;
                m.put(0x1000, &opcode)?;
                m.put(0x1004, &if thumb { 0xe7fee7feu32 } else { 0xeafffffeu32 }.to_le_bytes())?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                let d20 = m.vm.cpu.arch.sleigh.get_varnode("d20").unwrap();
                let d21 = m.vm.cpu.arch.sleigh.get_varnode("d21").unwrap();
                let fpscr = m.vm.cpu.arch.sleigh.get_varnode("fpscr").unwrap();
                let pair = |a: f32, b: f32| u64::from(a.to_bits()) | (u64::from(b.to_bits()) << 32);
                m.vm.cpu.write_var(d20, pair(f32::INFINITY, f32::NEG_INFINITY));
                m.vm.cpu.write_var(d21, pair(1.5, -4.0));
                assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_var::<u64>(d20), pair(-2.5, f32::from_bits(0x7fc00000)));
                assert_ne!(m.vm.cpu.read_var::<u32>(fpscr) & 1, 0);
            }
        }
        Ok(())
    }
    #[test]
    fn audio_codec_scalar_saturation_preserves_sticky_q() -> Result<()> {
        for thumb in [false, true] {
            for jit in [false, true] {
                let instructions = [
                    ([0x55, 0x50, 0x00, 0xe1], [0x80, 0xfa, 0x85, 0xf5], false, false),
                    ([0x55, 0x50, 0x20, 0xe1], [0x80, 0xfa, 0xa5, 0xf5], true, false),
                    ([0x55, 0x50, 0x40, 0xe1], [0x80, 0xfa, 0x95, 0xf5], false, true),
                    ([0x55, 0x50, 0x60, 0xe1], [0x80, 0xfa, 0xb5, 0xf5], true, true),
                ];
                for (arm, compressed, subtract, double) in instructions {
                    let mut m = fixture()?;
                    m.vm.enable_jit = jit;
                    m.vm.jit_warmup = 0;
                    m.put(0x1000, &if thumb { compressed } else { arm })?;
                    m.put(0x1004, &if thumb { 0xe7fee7feu32 } else { 0xeafffffeu32 }.to_le_bytes())?;
                    let q = m.vm.cpu.arch.sleigh.get_varnode("Q").unwrap();
                    for (lhs, rhs, sticky) in [(7i32, 3i32, 0u8), (7, 3, 1), (i32::MAX, 9, 0),
                        (i32::MIN, 3, 0), (-8, i32::MAX, 0), (9, i32::MIN, 0)] {
                        let (right, overflow) = if double { (rhs.saturating_mul(2), rhs.checked_mul(2).is_none()) } else { (rhs, false) };
                        let (result, clipped) = if subtract { (lhs.saturating_sub(right), lhs.checked_sub(right).is_none()) }
                            else { (lhs.saturating_add(right), lhs.checked_add(right).is_none()) };
                        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                        set(&mut m.vm.cpu, 5, lhs as u32);
                        set(&mut m.vm.cpu, 0, rhs as u32);
                        m.vm.cpu.write_var(q, sticky);
                        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
                        assert_eq!(reg(&m.vm.cpu, 5), result as u32);
                        assert_eq!(m.vm.cpu.read_var::<u8>(q), sticky | u8::from(overflow || clipped));
                    }
                }
            }
        }
        Ok(())
    }
    #[test]
    fn audio_codec_vectors_match_armv7_reference() -> Result<()> {
        // First two fields are ARM and Thumb instruction bytes. Remaining fields hold
        // Q1, Q2, the expected Q2/FPSCR from Unicorn, and the instruction mnemonic.
        for row in include_str!("../tests/audio-neon.txt").lines() {
            let fields: Vec<_> = row.split_whitespace().collect();
            let source = u128::from_str_radix(fields[2], 16)?;
            let destination = u128::from_str_radix(fields[3], 16)?;
            for thumb in [false, true] {
                let bytes = u32::from_str_radix(fields[usize::from(thumb)], 16)?.to_be_bytes();
                for jit in [false, true] {
                    let mut m = fixture()?;
                    m.vm.enable_jit = jit;
                    m.vm.jit_warmup = 0;
                    m.put(0x1000, &bytes)?;
                    m.put(0x1004, &if thumb { 0xe7fee7feu32 } else { 0xeafffffeu32 }.to_le_bytes())?;
                    (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                    let reg = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
                    let (q1, q2, fpscr) = (reg("q1"), reg("q2"), reg("fpscr"));
                    m.vm.cpu.write_var(q1, source);
                    m.vm.cpu.write_var(q2, destination);
                    assert_eq!(m.vm.step(4), VmExit::InstructionLimit, "{row}");
                    assert_eq!(m.vm.cpu.read_var::<u128>(q2), u128::from_str_radix(fields[4], 16)?, "{row}");
                    assert_eq!(m.vm.cpu.read_var::<u32>(fpscr), u32::from_str_radix(fields[5], 16)?, "{row}");
                }
            }
        }
        Ok(())
    }
    #[test]
    fn media_pairwise_extrema_preserve_lane_order_and_fpscr() -> Result<()> {
        let pair = |a: u32, b: u32| u64::from(a) | u64::from(b) << 32;
        for jit in [false, true] {
            for thumb in [false, true] {
                for min in [false, true] {
                    let mut m = fixture()?;
                    m.vm.enable_jit = jit;
                    m.vm.jit_warmup = 0;
                    let selector = if min { 0x60 } else { 0x40 };
                    let opcode = if thumb { [selector, 0xff, 0xa1, 0x0f] }
                        else { [0xa1, 0x0f, selector, 0xf3] };
                    m.put(0x1000, &opcode)?;
                    m.put(0x1004, &if thumb { 0xe7fee7feu32 } else { 0xeafffffeu32 }.to_le_bytes())?;
                    let reg = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
                    let (d16, d17, fpscr) = (reg("d16"), reg("d17"), reg("fpscr"));
                    for (left, right, expected, flags) in [
                        (pair(0, 0x80000000), pair(0x7f800001, 1), pair(if min { 0x80000000 } else { 0 }, 0x7fc00000), 0x81),
                        (pair(1f32.to_bits(), 3f32.to_bits()), pair(8f32.to_bits(), 6f32.to_bits()),
                            if min { pair(1f32.to_bits(), 6f32.to_bits()) } else { pair(3f32.to_bits(), 8f32.to_bits()) }, 0),
                    ] {
                        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                        m.vm.cpu.write_var(d16, left);
                        m.vm.cpu.write_var(d17, right);
                        m.vm.cpu.write_var(fpscr, 0x10u32);
                        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
                        assert_eq!(m.vm.cpu.read_var::<u64>(d16), expected);
                        assert_eq!(m.vm.cpu.read_var::<u64>(d17), right);
                        assert_eq!(m.vm.cpu.read_var::<u32>(fpscr), 0x10 | flags);
                    }
                }
            }
        }
        Ok(())
    }
    #[test]
    fn media_multiply_accumulates_use_the_selected_single_precision_lane() -> Result<()> {
        let packed = |a: f32, b: f32| u64::from(a.to_bits()) | u64::from(b.to_bits()) << 32;
        for jit in [false, true] {
            for thumb in [false, true] {
                let mut m = fixture()?;
                m.vm.enable_jit = jit;
                m.vm.jit_warmup = 0;
                let instruction = if thumb { [0xaa, 0xef, 0x40, 0x21] } else { [0x60, 0x25, 0xaa, 0xf3] };
                m.put(0x1000, &instruction)?;
                m.put(0x1004, &if thumb { 0xe7fee7feu32 } else { 0xeafffffeu32 }.to_le_bytes())?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000 + u64::from(thumb));
                let d = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
                let (d0, d2, d3, d10, d11) = (d("d0"), d("d2"), d("d3"), d("d10"), d("d11"));
                m.vm.cpu.write_var(d0, packed(3.0, 5.0));
                m.vm.cpu.write_var(d2, packed(1.0, 2.0));
                m.vm.cpu.write_var(d3, packed(3.0, 4.0));
                m.vm.cpu.write_var(d10, packed(2.0, -3.0));
                m.vm.cpu.write_var(d11, packed(4.0, -5.0));
                assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
                let expected = if thumb { (packed(7.0, -7.0), packed(3.0, 4.0)) }
                    else { (packed(-9.0, 17.0), packed(-17.0, 29.0)) };
                assert_eq!((m.vm.cpu.read_var::<u64>(d2), m.vm.cpu.read_var::<u64>(d3)), expected);
            }
        }
        Ok(())
    }
    #[test]
    fn checksum_vector_instructions_preserve_wide_products_and_pair_order() -> Result<()> {
        for jit in [true,false] {
            let mut m = fixture()?;
            m.vm.enable_jit=jit; m.vm.jit_warmup=0;
            let instructions=[0xf3a64a63u32, 0xf2a46443, 0xf2110b12, 0xeafffffe];
            m.put(0x1000,&instructions.map(u32::to_le_bytes).concat())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1000);
            let d=|name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            let (d0,d1,d2,d3,q2,d4,d6)=(d("d0"),d("d1"),d("d2"),d("d3"),d("q2"),d("d4"),d("d6"));
            m.vm.cpu.write_var(d6,0x30000000bu64);m.vm.cpu.write_var(d3,0xffffffff_00000005u64);
            assert_eq!(m.vm.step(1),VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(q2),0x2fffffffd_0000000afffffff5u128);
            m.vm.cpu.write_var(d4,0x200000003u64);
            assert_eq!(m.vm.step(1),VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u64>(d6),0xfffffff9_fffffffcu64);
            m.vm.cpu.write_var(d1,0x0004000300020001u64);m.vm.cpu.write_var(d2,0x0008000700060005u64);
            assert_eq!(m.vm.step(4),VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u64>(d0),0x000f000b00070003);
        }
        Ok(())
    }
    #[test]
    fn remapped_executable_page_uses_its_new_bytes() -> Result<()> {
        for jit in [false,true] {
            let mut m=fixture()?;m.vm.enable_jit=jit;m.vm.jit_warmup=0;
            for immediate in [7,9] {
                if immediate==9 {assert!(m.vm.cpu.mem.unmap_memory_len(0x1000,4096));map(&mut m.vm.cpu,0x1000,4096,7)?;}
                m.put(0x1000,&[0xe3a00000u32|immediate,0xeafffffe].map(u32::to_le_bytes).concat())?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1000);
                assert_eq!(m.vm.step(3),VmExit::InstructionLimit);
                assert_eq!(reg(&m.vm.cpu,0),immediate);
            }
        }Ok(())
    }
    #[test]
    fn archive_preserves_thumb_it_through_instruction_budget_exits() -> Result<()> {
        let spec=Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let start=0x37ac0f36u32;
        for value in [0,10,33] {
            let mut scalar=fixture()?;scalar.vm.enable_jit=false;
            let mut native=fixture()?;native.vm.jit_warmup=0;
            crate::startup::install(&native.world.lifts,&native.vm.cpu,&spec)?;
            native.vm.share_text(0x37ac0000..0x37ac2000,&native.world.lifts);
            for m in [&mut scalar,&mut native] {
                map(&mut m.vm.cpu,0x37ac0000,8192,7)?;
                m.put(start,&[0x2000u16,0xf013,0x0fff,0xbf1c,0xfa5f,0xfc83,0xf1bc,0x0f0a,0xf000,0x814e,0xe7fe].map(u16::to_le_bytes).concat())?;
                m.put(0x37ac11e6,&0xe7feu16.to_le_bytes())?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,u64::from(start|1));set(&mut m.vm.cpu,3,value);set(&mut m.vm.cpu,12,0xdead);
            }
            for step in [1,3,1,8] {
                assert_eq!(scalar.vm.step(step),VmExit::InstructionLimit);
                assert_eq!(native.vm.step(step),VmExit::InstructionLimit);
                for i in 0..16 {assert_eq!(reg(&scalar.vm.cpu,i),reg(&native.vm.cpu,i));}
                for flag in ["NG","ZR","CY","OV"] { let r=native.vm.cpu.arch.sleigh.get_varnode(flag).unwrap();assert_eq!(native.vm.cpu.read_var::<u8>(r),scalar.vm.cpu.read_var::<u8>(r)); }
            }
            if crate::startup::has_bundled_archive() { assert!(native.vm.shared_lift_reuses>0); }
            if icicle_vm::NativeImage::available() {assert!(native.vm.shared_jit_reuses>0);}
        }Ok(())
    }
    #[test]
    fn thumb_simd_obeys_it_and_preserves_interleaved_pixels() -> Result<()> {
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            let code = [
                0x4288u16, 0xbfc2, 0xed92, 0x0a00, 0xef21, 0x0d00, 0xed82, 0x0a01, 0xf920, 0x000d,
                0xffb2, 0x0002, 0xf901, 0x000d,
            ];
            m.put(0x1000, &code.map(u16::to_le_bytes).concat())?;
            let s0 = m.vm.cpu.arch.sleigh.get_varnode("s0").unwrap();
            let s2 = m.vm.cpu.arch.sleigh.get_varnode("s2").unwrap();
            for (lhs, expected) in [(0, 9.0f32), (1, 4.0f32)] {
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
                set(&mut m.vm.cpu, 0, lhs);
                set(&mut m.vm.cpu, 1, 0);
                set(&mut m.vm.cpu, 2, 0x2000);
                m.vm.cpu.write_var(s0, 9.0f32.to_bits());
                m.vm.cpu.write_var(s2, 6.0f32.to_bits());
                m.put(0x2000, &[2.0f32, 9.0].map(f32::to_le_bytes).concat())?;
                assert_eq!(m.vm.step(5), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_var::<u32>(s0), expected.to_bits());
                assert_eq!(m.read(0x2004, 4)?, expected.to_le_bytes());
            }
            let source: Vec<u8> = (0..32).collect();
            let expected: Vec<u8> = source
                .chunks_exact(4)
                .flat_map(|p| [p[2], p[1], p[0], p[3]])
                .collect();
            m.put(0x2040, &source)?;
            set(&mut m.vm.cpu, 0, 0x2040);
            set(&mut m.vm.cpu, 1, 0x2080);
            assert_eq!(m.vm.step(3), VmExit::InstructionLimit);
            assert_eq!(m.read(0x2080, 32)?, expected);
            assert_eq!((reg(&m.vm.cpu, 0), reg(&m.vm.cpu, 1)), (0x2060, 0x20a0));
        }
        Ok(())
    }
    #[test]
    fn coregraphics_thumb_mask_blend() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        let code = [
            0x6caff9e3u32,
            0x90ff961u32,
            0x61a7fff2u32,
            0x48e6ff4au32,
            0xcca6ff8cu32,
            0xeca6ff8du32,
            0xca4ffc0u32,
            0x2ca4ffc2u32,
            0xc15cff98u32,
            0xe15eff98u32,
            0x170ffd8u32,
            0x2172ffd8u32,
            0xc868ef1cu32,
            0xe868ef1eu32,
            0xe420efccu32,
            0xf422efceu32,
            0xe80ff941u32,
        ];
        m.put(0x1000, &code.map(u32::to_le_bytes).concat())?;
        m.put(0x1044, &[0xfe, 0xe7])?;
        for jit in [false, true] {
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            let mask = [2u8, 127, 191, 240];
            m.put(0x2000, &mask)?;
            m.put(0x2100, &[15u8; 16])?;
            set(&mut m.vm.cpu, 3, 0x2000);
            set(&mut m.vm.cpu, 1, 0x2100);
            for (name, value) in [
                ("q12", u128::MAX / 0xffff * 128),
                ("q13", u128::MAX),
                ("q14", u128::MAX / 255 * 85),
            ] {
                let r = m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
                m.vm.cpu.write_var(r, value);
            }
            for n in 0..code.len() {
                let exit = m.vm.step(1);
                assert_eq!(
                    exit,
                    VmExit::InstructionLimit,
                    "instruction {n} {:?} pc={:x}",
                    code[n],
                    m.vm.cpu.read_pc()
                );
            }
            let mut expected = vec![];
            for alpha in mask {
                let f = 85 * u32::from(alpha);
                let b = 15 * u32::from(255 - alpha);
                let v = ((f + (f >> 8) + 128 + b + (b >> 8)) >> 8) as u8;
                expected.extend([v; 4]);
            }
            assert_eq!(m.read(0x2100, 16)?, expected);
        }
        Ok(())
    }
    #[test]
    fn springboard_round_shift_right_at_store_reopen() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.put(0x1000, &[0xdc,0xff,0x74,0x42, 0x88,0xef,0x12,0x12, 0x80,0xff,0x94,0x32, 0xfe,0xe7])?;
        let [q10,d1,d2,d3,d4] = ["q10","d1","d2","d3","d4"].map(|s| m.vm.cpu.arch.sleigh.get_varnode(s).unwrap());
        for jit in [false,true] {
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(q10, 0xffff_fff7_8000_0018_0017_0008_0007_0000u128);
            m.vm.cpu.write_var(d2, 0x7f80_01ff_4081_007eu64);
            m.vm.cpu.write_var(d4, u64::MAX);
            assert_eq!(m.vm.step(3), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(q10), 0x1000_0fff_0800_0002_0001_0001_0000_0000);
            assert_eq!(m.vm.cpu.read_var::<u64>(d1), 0);
            assert_eq!(m.vm.cpu.read_var::<u64>(d3), 1);
        }
        Ok(())
    }
    #[test]
    fn springboard_neon_table_lookup_and_extension() -> Result<()> {
        for (pc, code) in [(0x1001, [0xb0,0xff,0x2c,0x29,0xf0,0xff,0xec,0x0b,0xfe,0xe7,0,0]),
                           (0x1000, [0x2c,0x29,0xb0,0xf3,0xec,0x0b,0xf0,0xf3,0xfe,0xff,0xff,0xea])] {
            let mut m = fixture()?;
            m.put(0x1000, &code)?;
            m.vm.jit_warmup = 0;
            let regs = [0,1,2,16,17,18,19,28].map(|n| m.vm.cpu.arch.sleigh.get_varnode(&format!("d{n}")).unwrap());
            for jit in [false,true] {
                m.vm.enable_jit = jit;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, pc);
                for (n, index) in [0,1,3,4,5,6].into_iter().enumerate() {
                    let bytes = std::array::from_fn(|i| (n * 8 + i + 1) as u8);
                    m.vm.cpu.write_var(regs[index], u64::from_le_bytes(bytes));
                }
                m.vm.cpu.write_var(regs[7], u64::from_le_bytes([0,8,15,7,16,31,32,255]));
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_var::<u64>(regs[2]).to_le_bytes(), [1,9,16,8,0,0,0,0]);
                assert_eq!(m.vm.cpu.read_var::<u64>(regs[3]).to_le_bytes(), [17,25,32,24,33,48,23,24]);
            }
        }
        Ok(())
    }
    #[test]
    fn assetsd_jpeg_halving_add_preserves_signed_lanes() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.put(0x1000, &[0x52, 0xef, 0xc2, 0x20, 0xfe, 0xe7])?;
        let lhs = m.vm.cpu.arch.sleigh.get_varnode("q9").unwrap();
        let rhs = m.vm.cpu.arch.sleigh.get_varnode("q1").unwrap();
        for jit in [false,true] {
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(lhs, 0x7fff_8000_ffff_0000_0001_8000_7fff_0002u128);
            m.vm.cpu.write_var(rhs, 0x7fff_8000_0000_ffff_0002_7fff_8000_0004u128);
            assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(lhs), 0x7fff_8000_ffff_ffff_0001_ffff_ffff_0003);
        }
        Ok(())
    }
    #[test]
    fn springboard_scalar_rounding_multiply_saturates_all_lanes() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.put(0x1000, &[0x94, 0xff, 0x41, 0x4d, 0xfe, 0xe7])?;
        let q2 = m.vm.cpu.arch.sleigh.get_varnode("q2").unwrap();
        let d1 = m.vm.cpu.arch.sleigh.get_varnode("d1").unwrap();
        let fpscr = m.vm.cpu.arch.sleigh.get_varnode("fpscr").unwrap();
        let repeat = u128::MAX / 0xffff;
        for jit in [false, true] {
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(d1, 0x1234_2345_3456_8000u64);
            m.vm.cpu.write_var(q2, repeat * 0x8000);
            m.vm.cpu.write_var(fpscr, 0u32);
            assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(q2), repeat * 0x7fff);
            assert_ne!(m.vm.cpu.read_var::<u32>(fpscr) & (1 << 27), 0);
        }
        Ok(())
    }
    #[test]
    fn imageio_thumb_neon_widens_and_saturates_each_lane() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.put(
            0x1000,
            &[
                0xc4, 0xff, 0xa2, 0x61, 0x50, 0xef, 0xf6, 0xc2, 0xd2, 0xef, 0x70, 0x07, 0x5e, 0xef,
                0xfa, 0xa5, 0xfe, 0xe7,
            ],
        )?;
        let reg = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
        let (q8, q9, q10, q11, q13, q14, q15, fpscr) = (
            reg("q8"),
            reg("q9"),
            reg("q10"),
            reg("q11"),
            reg("q13"),
            reg("q14"),
            reg("q15"),
            reg("fpscr"),
        );
        let repeat = |lane: u16| u128::from(lane) * (u128::MAX / 0xffff);
        for jit in [false, true] {
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(q8, repeat(0x8001));
            m.vm.cpu.write_var(q9, u128::MAX);
            m.vm.cpu.write_var(q10, repeat(1));
            m.vm.cpu.write_var(q13, repeat(3));
            m.vm.cpu.write_var(q15, repeat(0xffff));
            m.vm.cpu.write_var(fpscr, 0u32);
            assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(q11), repeat(256));
            assert_eq!(m.vm.cpu.read_var::<u128>(q14), repeat(0x8000));
            assert_eq!(m.vm.cpu.read_var::<u128>(q8), repeat(0x8000));
            assert_eq!(m.vm.cpu.read_var::<u128>(q13), repeat(2));
            assert_ne!(m.vm.cpu.read_var::<u32>(fpscr) & (1 << 27), 0);
        }
        Ok(())
    }
    #[test]
    fn neon_shift_immediates_do_not_cross_lanes() -> Result<()> {
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.put(
            0x1000,
            &[0xf2e18570u32, 0xf3e10070, 0xeafffffe]
                .map(u32::to_le_bytes)
                .concat(),
        )?;
        for jit in [false, true] {
            m.vm.enable_jit = jit;
            m.vm.cpu.write_pc(0x1000);
            m.vm.cpu.set_isa_mode(0);
            let q8 = m.vm.cpu.arch.sleigh.get_varnode("q8").unwrap();
            let q12 = m.vm.cpu.arch.sleigh.get_varnode("q12").unwrap();
            let source = 0x80000000_7fffffff_ffffffff_00000001u128;
            m.vm.cpu.write_var(q8, source);
            let exit = m.vm.step(2);
            assert_eq!(
                exit,
                VmExit::InstructionLimit,
                "{}",
                icicle_vm::debug::dump_semantics(&m.vm)?
            );
            assert_eq!(
                m.vm.cpu.read_var::<u128>(q8),
                0x00000001_00000000_00000001_00000000
            );
            assert_eq!(
                m.vm.cpu.read_var::<u128>(q12),
                0x00000000_fffffffe_fffffffe_00000002
            );
        }
        Ok(())
    }
    #[test]
    fn cached_arm_return_decodes_new_thumb_target() -> Result<()> {
        let mut m = fixture()?;
        for jit in [false, true] {
            m.vm.reset();
            map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
            m.put(
                0x1000,
                &[
                    0x00, 0xbf, 0x88, 0x47, 0x00, 0xb9, 0x01, 0x22, 0x2a, 0x22, 0xfe, 0xe7,
                ],
            )?;
            m.put(0x1100, &0xe12fff1eu32.to_le_bytes())?;
            m.vm.enable_jit = jit;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1100);
            m.vm.lift(0x1100).map_err(|e| anyhow!("{e:?}"))?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            set(&mut m.vm.cpu, 0, 0xfffffffe);
            set(&mut m.vm.cpu, 1, 0x1100);
            assert_eq!(m.vm.step(5), VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu, 2), 42);
            assert_eq!(m.vm.cpu.read_pc(), 0x100a);
        }
        Ok(())
    }
    #[test]
    fn shared_text_reuses_lifts_and_native_code_between_processes() -> Result<()> {
        // mov r0,#0; mov r1,#5; loop: add r0,r0,r1; subs r1,r1,#1; addne r3,r3,#1; bne loop;
        // str r0,[r2]; b .
        let code = [
            0xe3a00000u32,
            0xe3a01005,
            0xe0800001,
            0xe2511001,
            0x12833001,
            0x1afffffb,
            0xe5820000,
            0xeafffffe,
        ];
        let lifts = icicle_vm::SharedLifts::default();
        for process in 0..3 {
            let mut m = fixture()?;
            m.vm.jit_warmup = if process == 2 { 24 } else { 0 };
            m.vm.share_text(0x1000..0x1100, &lifts);
            m.put(0x1000, &code.map(u32::to_le_bytes).concat())?;
            if process != 0 {
                // Private code lifted first gives the shared text different block ids here.
                m.put(0x1800, &0xe12fff1eu32.to_le_bytes())?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1800);
                m.vm.lift(0x1800).map_err(|e| anyhow!("{e:?}"))?;
            }
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
            set(&mut m.vm.cpu, 2, 0x2000);
            set(&mut m.vm.cpu, 3, 0);
            // Stopping inside the loop makes the interpreter resume from the block id that the
            // native code reported.
            assert_eq!(m.vm.step(9), VmExit::InstructionLimit);
            assert_eq!(m.vm.step(14), VmExit::InstructionLimit);
            assert_eq!((reg(&m.vm.cpu, 0), reg(&m.vm.cpu, 3)), (15, 4));
            assert_eq!(m.u32(0x2000)?, 15);
            assert_eq!(m.vm.shared_lift_reuses > 0, process != 0);
            assert_eq!(m.vm.shared_jit_reuses > 0, process != 0);
        }
        // Different bytes at a cached address are lifted again instead of reusing the cache.
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        m.vm.share_text(0x1000..0x1100, &lifts);
        let mut patched = code;
        patched[1] = 0xe3a01003; // mov r1,#3
        m.put(0x1000, &patched.map(u32::to_le_bytes).concat())?;
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
        set(&mut m.vm.cpu, 2, 0x2000);
        assert_eq!(m.vm.step(15), VmExit::InstructionLimit);
        assert_eq!(m.u32(0x2000)?, 6);
        for (variant, expected) in [(&code,5),(&patched,3),(&code,5)] {
            let mut next = fixture()?;
            next.vm.jit_warmup = 0;
            next.vm.share_text(0x1000..0x1100,&lifts);
            next.put(0x1000,&variant.map(u32::to_le_bytes).concat())?;
            (next.vm.cpu.arch.on_boot)(&mut next.vm.cpu,0x1000);
            assert_eq!(next.vm.step(2), VmExit::InstructionLimit);
            assert_eq!(reg(&next.vm.cpu,1),expected);
            assert!(next.vm.shared_lift_reuses>0);
        }
        Ok(())
    }
    #[test]
    fn shared_jit_preserves_fault_state_and_clears_entries_on_reset() -> Result<()> {
        // add r0,r0,#1; ldr r1,[r2]; add r0,r0,#2; b .
        let code = [0xe2800001u32, 0xe5921000, 0xe2800002, 0xeafffffe];
        let bytes = code.map(u32::to_le_bytes).concat();
        let cache = icicle_vm::SharedLifts::default();
        let mut first = fixture()?;
        first.vm.share_text(0x1000..0x1100, &cache);
        first.vm.jit_warmup = 0;
        first.put(0x1000, &bytes)?;
        (first.vm.cpu.arch.on_boot)(&mut first.vm.cpu, 0x1000);
        set(&mut first.vm.cpu, 2, 0x2000);
        assert_eq!(first.vm.step(8), VmExit::InstructionLimit);
        drop(first);

        let mut outcomes = Vec::new();
        for native in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = native;
            m.vm.share_text(0x1000..0x1100, &cache);
            m.put(0x1000, &bytes)?;
            m.put(0x1800, &0xe12fff1eu32.to_le_bytes())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1800);
            m.vm.lift(0x1800).map_err(|e| anyhow!("{e:?}"))?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
            set(&mut m.vm.cpu, 0, 9);
            set(&mut m.vm.cpu, 2, 0x4000); // Unmapped in this process.
            let exit = m.vm.step(8);
            assert!(matches!(exit, VmExit::UnhandledException(_)), "{exit:?}");
            assert_eq!(reg(&m.vm.cpu, 0), 10);
            outcomes.push((exit, m.vm.cpu.read_pc(), m.vm.cpu.icount, reg(&m.vm.cpu, 1)));
            if native {
                assert!(m.vm.shared_jit_reuses > 0);
                m.vm.enable_jit = false;
                m.vm.reset();
                assert!(m.vm.jit.entry_points.is_empty());
            }
        }
        assert_eq!(outcomes[0], outcomes[1]);
        Ok(())
    }
    #[test]
    fn arm_and_thumb_exclusive_instructions_preserve_the_monitor() -> Result<()> {
        for jit in [false,true] {
            for thumb in [false,true] {
                for conflict in [false,true] {
                    let mut m=fixture()?;
                    m.vm.enable_jit=jit;
                    m.vm.jit_warmup=0;
                    let code=if thumb {
                        [0xe850u16,0x2f00,0xe840,0x1300,0xe7fe].map(u16::to_le_bytes).concat()
                    } else {
                        [0xe1902f9fu32,0xe1803f91,0xeafffffe].map(u32::to_le_bytes).concat()
                    };
                    m.put(0x1000,&code)?;
                    (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1000+u64::from(thumb));
                    set(&mut m.vm.cpu,0,0x2000);
                    set(&mut m.vm.cpu,1,42);
                    m.put(0x2000,&9u32.to_le_bytes())?;
                    assert_eq!(m.vm.step(1),VmExit::InstructionLimit);
                    assert_eq!(reg(&m.vm.cpu,2),9);
                    // A same-value store in the same eight-byte reservation granule still breaks it.
                    m.put(if conflict {0x2004}else{0x2010}, &[0])?;
                    assert_eq!(m.vm.step(1),VmExit::InstructionLimit);
                    assert_eq!(reg(&m.vm.cpu,3),u32::from(conflict));
                    assert_eq!(m.u32(0x2000)?,if conflict{9}else{42});
                }
            }
        }
        Ok(())
    }
    #[test]
    fn exclusive_faults_report_the_address_without_storing() -> Result<()> {
        for jit in [false,true] {
            for (insn,error) in [(0xe1902f9fu32,ExceptionCode::ReadUnaligned),(0xe1803f91,ExceptionCode::WriteUnaligned)] {
                let mut m=fixture()?;m.vm.enable_jit=jit;m.vm.jit_warmup=0;
                let code=[insn,0xeafffffe].map(u32::to_le_bytes).concat();m.put(0x1000,&code)?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1000);
                set(&mut m.vm.cpu,0,0x2001);
                assert_eq!(m.vm.step(1),VmExit::UnhandledException((error,0x2001)));
                assert_eq!(m.u32(0x2000)?,0);
            }
        }
        Ok(())
    }
    #[test]
    fn exclusive_access_observes_conflicting_writes() -> Result<()> {
        let mut m = fixture()?;
        set(&mut m.vm.cpu, 0, 0x2000);
        set(&mut m.vm.cpu, 1, 42);
        m.put(0x2000, &9u32.to_le_bytes())?;
        instruction(&mut m, 0x1000, 0xe1902f9f)?;
        assert!(m.exclusive()?);
        assert_eq!(reg(&m.vm.cpu, 2), 9);
        instruction(&mut m, 0x1004, 0xe1803f91)?;
        assert!(m.exclusive()?);
        assert_eq!(reg(&m.vm.cpu, 3), 0);
        assert_eq!(m.u32(0x2000)?, 42);
        instruction(&mut m, 0x1000, 0xe1902f9f)?;
        assert!(m.exclusive()?);
        m.put(0x2000, &7u32.to_le_bytes())?;
        instruction(&mut m, 0x1004, 0xe1803f91)?;
        assert!(m.exclusive()?);
        assert_eq!(reg(&m.vm.cpu, 3), 1);
        assert_eq!(m.u32(0x2000)?, 7);
        Ok(())
    }
    #[test]
    fn extended_vfp_stack_frame_round_trip() -> Result<()> {
        let mut m = fixture()?;
        set(&mut m.vm.cpu, 0, 0x2000);
        let d = m.vm.cpu.arch.sleigh.get_varnode("d8").unwrap();
        let bits = std::f64::consts::PI.to_bits();
        m.vm.cpu.write_var(d, bits);
        instruction(&mut m, 0x1000, 0xec808b11)?;
        assert!(m.assist_instruction()?);
        assert_eq!(m.read(0x2000, 8)?, bits.to_le_bytes());
        m.vm.cpu.write_var(d, 0u64);
        instruction(&mut m, 0x1004, 0xec908b11)?;
        assert!(m.assist_instruction()?);
        assert_eq!(m.vm.cpu.read_var::<u64>(d), bits);
        Ok(())
    }
    #[test]
    fn fork_separates_memory_and_shares_the_file_offset() -> Result<()> {
        let mut m = fixture()?;
        m.put(0x2000, b"parent")?;
        let f = std::rc::Rc::new(crate::files::OpenFile::new("/guest", 0));
        let fd = m.files.insert(f, 3).unwrap();
        let pid = m.fork_process()?;
        let mut child = m.siblings.pop().unwrap();
        assert_eq!(child.process.pid, pid);
        assert_eq!(child.process.parent, m.process.pid);
        assert_eq!(reg(&child.vm.cpu, 1), 1);
        child.put(0x2000, b"child!")?;
        assert_eq!(m.read(0x2000, 6)?, b"parent");
        child.files.open[&fd].pos.set(9);
        assert_eq!(m.files.open[&fd].pos.get(), 9);
        Ok(())
    }
    #[test]
    fn vcmpe_nan_sets_unordered_flags_and_takes_bhi() -> Result<()> {
        let program: [u32; 7] = [
            0xeeb4_0ae0, // vcmpe.f32 s0, s1
            0xeef1_fa10, // vmrs APSR_nzcv, fpscr
            0x8a00_0001, // bhi +12 (0x1014)
            0xe3a0_0001, // mov r0, #1
            0xea00_0000, // b 0x1018
            0xe3a0_0002, // mov r0, #2
            0xeaff_fffe, // b .
        ];
        for jit in [false, true] {
            for (a, b, expected_nzcv, expected_r0) in [
                (f32::NAN.to_bits(), 0.0f32.to_bits(), 0b0011u32, 2u32),
                (1.0f32.to_bits(), 2.0f32.to_bits(), 0b1000u32, 1u32),
                (2.0f32.to_bits(), 1.0f32.to_bits(), 0b0010u32, 2u32),
                (1.0f32.to_bits(), 1.0f32.to_bits(), 0b0110u32, 1u32),
            ] {
                let mut m = fixture()?;
                m.vm.enable_jit = jit;
                for (i, word) in program.iter().enumerate() {
                    m.put(0x1000 + (i as u32) * 4, &word.to_le_bytes())?;
                }
                m.vm.cpu.write_pc(0x1000);
                let next = m.vm.cpu.arch.reg_next_pc;
                m.vm.cpu.write_var(next, 0x1004u64);
                let d0 = m.vm.cpu.arch.sleigh.get_varnode("d0").unwrap();
                let fpscr = m.vm.cpu.arch.sleigh.get_varnode("fpscr").unwrap();
                m.vm.cpu.write_var(d0, u64::from(a) | (u64::from(b) << 32));
                m.vm.cpu.write_var(fpscr, 0u32);
                set(&mut m.vm.cpu, 0, 0);
                assert_eq!(m.vm.step(5), VmExit::InstructionLimit);
                let got_nzcv = m.vm.cpu.read_var::<u32>(fpscr) >> 28;
                assert_eq!(got_nzcv, expected_nzcv, "jit={jit} a={a:#x} b={b:#x}");
                assert_eq!(reg(&m.vm.cpu, 0), expected_r0, "jit={jit} a={a:#x} b={b:#x}");
            }
        }
        Ok(())
    }
}
