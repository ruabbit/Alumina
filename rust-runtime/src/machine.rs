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
    // Pending (return address, method, entry) triples for the Setup.app path trace.
    pub setup_returns: Vec<(u32, &'static str, u32)>,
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
        "9B206" => &[
            (0x1443a4, "loc9_mux_ctor"),
            (0x145a9c, "loc9_mux_alloc"),
            (0x145b6c, "loc9_mux_shared"),
            (0x13d988, "loc9_qmi_register"),
            (0x13c5e0, "loc9_qmi_start"),
            (0x15b3d0, "loc9_clientmgr_ctor"),
            (0x15aa24, "loc9_entry_a"),
            (0x13d6bc, "loc9_entry_b"),
            (0x1468ac, "loc9_reset_baseband"),
            (0x13d310, "loc9_reg_timer"),
            (0x144d24, "loc9_is_ready"),
        ],
        _ => &[],
    }
}
// libUSBControlDynamic.dylib (10B329, image base 0x387FC000) as mapped into
// locationd. The if11 IOServiceFirstMatch callback lives here, not in
// locationd, and the two silent-return paths after its drain loop are the
// remaining candidates for the intermittent "Mux Error" reset.
// SpringBoard's SIM lock manager and alert item (10B329), traced with
// ALUMINA_TRACE_SB_PC while investigating the "No SIM Card Installed"
// alert that ignores its OK button on a real-identity launch without a card.
fn springboard_pc_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "10B329" => &[
            (0x912CC, "simlock_lock_entry_alert_dismissed"),
            (0x91300, "simlock_alert_item_dismissed"),
            (0x91318, "simlock_should_suppress_alert"),
            (0x913B4, "simlock_setup_app_activation_state_changed"),
            (0x91454, "simlock_repop_alert"),
            (0x91590, "simlock_update_to_status"),
            (0x919A4, "simlock_try_to_update_status"),
            (0x91AEC, "simlock_update_sim_status"),
            (0x91C04, "simlock_external_sim_status_changed"),
            (0x91C4C, "simlock_initial_update"),
            (0x91C90, "simlock_activation_did_change"),
            (0x91D28, "simlock_telephony_did_restart"),
            (0x91D3C, "simlock_postponement_did_change"),
            (0x91DD4, "simlock_register_for_alerts"),
            (0x9281C, "simlock_alert_item_clicked_button"),
            (0x92BA0, "simlock_alert_item_reappears_after_unlock"),
            (0x92C14, "simlock_alert_item_reappears_after_lock"),
        ],
        _ => &[],
    }
}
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
// Setup.app on iOS 5 dies with an uncaught C++ exception under a real-device
// profile. Both addresses are shared-cache exports (libc++abi __cxa_throw and
// libstdc++ std::terminate); the guest has no slide, so they are absolute.
fn setup_throw_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "9A334" => &[(0x36B35724, "cxa_throw"), (0x332ABE48, "terminate")],
        "9B206" => &[(0x3574A724, "cxa_throw"), (0x342A8E48, "terminate")],
        _ => &[],
    }
}
// iOS 5 launchd (/sbin/launchd, vmaddr 0x1000): job_keepalive decision points.
fn launchd_keepalive_table() -> &'static [(u32, &'static str)] {
    &[
        (0xF262, "keepalive.enter"),
        (0xF2A2, "keepalive.run_at_load"),
        (0xF2C2, "keepalive.on_demand"),
    ]
}
// Setup.app's own methods (mapped at vmaddr 0x1000, no slide) on the path to
// the MobileBackup request: the three decisions that pick the branch.
fn setup_path_table(build: &str) -> &'static [(u32, &'static str)] {
    match build {
        "9B206" => &[
            (0x2C25, "isBackInBuddyForActivationOnly"),
            (0x12461, "isBricked"),
            (0x8110, "createNavInAirplaneMode"),
            (0x838A, "createNav.branch"),
            (0x83E2, "createNav.r6"),
            (0x83F8, "createNav.callRestore"),
            (0x5948, "restoreFromBackupJustFinished"),
            (0x5998, "restoreInfo.call"),
            (0x35276F21, "liblaunch.bootstrap_look_up3"),
            (0x352790A5, "liblaunch.launchd_msg_send"),
            (0x31F9D6F5, "libxpc.xpc_connection_create_mach_service"),
            (0x31F9DB61, "libxpc.bootstrap_look_up_slow"),
            (0x353413E1, "foundation.NSXPCConnection.sendMessage"),
            (0x781D, "setupControllerRun"),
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
            // CommCenter's own text (mapped at its vmaddr, no slide): the NAS
            // response handlers that are known to run, the indication
            // handlers and the registration model (10B329).
            (0x1C3518, "nas_resp_home_network"),     // handleNASGetHomeNetworkResp
            (0x1C21A0, "nas_resp_sysinfo"),         // handleNASGetSysInfoResp
            (0x1C2388, "nas_resp_serving_system"),  // handleNASGetServingSystemResp
            (0x1C1D4C, "nas_resp_sys_sel_pref"),    // handleNASGetSystemSelectionPrefResp
            (0x1C2740, "nas_resp_plmn_mode_bit"),   // handleNASGetPlmnModeBitResp
            (0x414F4C, "nas_resp_signal_strength"), // handleNASGetSignalStrengthResp
            (0x1C17A0, "nas_resp_ind_register"),    // handleNASIndRegisterResp
            (0x1C1818, "nas_resp_set_event"),       // handleNASSetEventResp
            (0x413FC0, "nas_send_signal_strength"), // sender, runs every second
            (0x1BDFB0, "nas_send_register"),        // IndicationRegister sender
            (0x1BE214, "nas_send_set_event"),       // SetEventReport sender
            (0x1BE130, "nas_send_sys_sel_pref"),    // GetSystemSelectionPreference sender
            (0x1BE3B0, "nas_send_plmn_mode_bit"),   // GetPlmnModeBit sender
            (0x1BC5F0, "nas_send_serving_system"), // GetServingSystem sender
            (0x1C3414, "nas_send_home_network"),    // GetHomeNetwork sender
            (0x1BCDA0, "nas_ind_serving_system"),

            (0x1BCDA0, "nas_ind_serving_system"),   // "Serving System update received"
            (0x1BCBC8, "nas_ind_plmn_name"),        // "Current PLMN Name indication received"
            (0x1BCCF0, "nas_ind_sysinfo"),          // indication 0x4E handler
            (0x1BC9A0, "nas_ind_sysinfo_update"),   // "Serving System Info update received"
            (0x1BFB6C, "nas_ind_event_report"),     // handleNASEventReportInd_sync
            (0x1C5584, "nas_reg_state_update"),     // sub_1C5584 (QMI_NAS_REGISTERED path)
            (0x1C5CA0, "nas_serving_plmn_update"),  // "SERVING PLMN: MCC=%d, MNC=%d"
            (0x1C3B74, "nas_registered_changed"),   // "registered %s, was registered %s"
            (0x1BCDE0, "nas_ind_serving_logged"),  // after "Serving System update received"
            (0x1BC642, "nas_gate_baseband_online"), // tst fBasebandOnline before GetServingSystem
            (0x1BF4E8, "nas_opmode_evaluate"),     // operating mode evaluation (r1 -> reason bits)
            (0x1BF5C8, "nas_opmode_set_online"),   // branch that sends SetOperatingMode
            (0x1C7976, "nas_resp_opmode_result"),  // handleDMSSetOperatingModeResp result check
            (0x1C56FE, "nas_reg_not_registered"),  // "QMI_NAS_NOT_REGISTERED" path
            (0x1C5752, "nas_reg_registered"),      // "QMI_NAS_REGISTERED" path
            (0x1C5758, "nas_reg_registered_sim"),  // r0 = sim readable check result
            (0x1C57AA, "nas_reg_sim_unreadable"),  // "SIM is not readable" path
            (0x1C580C, "nas_reg_searching"),       // "QMI_NAS_NOT_REGISTERED_SEARCHING"
            (0x1C583E, "nas_reg_denied"),          // "QMI_NAS_REGISTRATION_DENIED"
            (0x1C587E, "nas_reg_unknown"),          // "QMI_NAS_REGISTRATION_UNKNOWN"
            (0x1B2510, "nas_set_reg_status"),       // "Changing registration status": r1 = status
            (0x1C3BD4, "nas_reg_changed_logged"),  // "registered %s, was registered %s"
            (0x1C575E, "nas_reg_registered_flag"), // r0 = [sp+0x18] compare operand

            (0x1C5624, "nas_sim_state_slot1"),   // after vcall11(1): r0 = state
            (0x1C5632, "nas_sim_state_slot0"),   // after vcall11(0): r0 = state
            (0x1C5774, "nas_reg_sim_gate"),      // [sp+0x10] must be 1 for the registered path
            (0x1C55F8, "nas_reg_before_simcheck"), // before sim readable check

            (0x1C0410, "nas_ss_block"),             // serving system dispatched block
            (0x1C0524, "nas_ss_process"),           // block body: -> 0x1c2a50, 0x1c3cf4, 0x1c3b74
            (0x1C2A50, "nas_ss_2a50"),
            (0x1C3CF4, "nas_ss_rat_translate"),     // "Translation from Current RAT" fn
            (0x1C3AF8, "nas_ss_early_exit"),        // "Early exit initiated!"
            (0x1C3B18, "nas_ss_rat_failed"),        // "Translation ... has failed"
            (0x1C392E, "nas_ss_cdma_mcc"),          // "Baseband is sending CDMA derived MCC"
            (0x1C3828, "nas_ss_3828"),               // -> 0x1c5ca0 serving PLMN update
            (0x1C5CA0, "nas_serving_plmn_update"),
            (0x1C0718, "nas_ss_send_rat_state"),    // "Sending out RAT and data mode states"
            (0x4A4FE, "nas_new_serving_network"),    // "kNewServingNetwork sent"
            (0x1C5E48, "nas_plmn_status_6"),         // bl set_status(6) in PLMN update
            (0x1BA998, "nas_ss_ba998"),
            (0x1B221C, "nas_ss_b221c"),

            (0x1BC654, "nas_gate_client_valid"),  // after QMIClient::isValid: r0 = 1 when valid

            (0x202AF4, "act_model_update"),        // activation/postponement model update
            (0x202DCE, "act_bb_activated"),        // "Baseband has moved to activated state, notifying card provisioned state"
            (0x202E2C, "act_no_sim_go_online"),    // "BB activated, but there is no SIM, making the BB go online"
            (0x202F10, "act_not_activated_go_online"), // "BB is not activated, ticket is not available, making the BB go online"
            (0x202FC4, "act_ticket_present"),      // "Ticket is present, notifying lockdown now"
            (0x203036, "act_no_ticket_unreadable"), // "Ticket is not present, but we have an unreadable SIM"
            (0x20308E, "act_default_carrier_info"), // "Ticket is not present, sending kDefaultCarrierActivationInfoAvailable"
            (0x203218, "act_sim_state_event"),     // "Got sim state event (%s) for card type (%s)..."
            (0x20353E, "act_unreadable_go_online"), // "Making the BB go online due to unreadable SIM"
            (0x1BB838, "reg_set_baseband_online"), // registration model setter
            (0xF3630, "dms_event_report_ind"),     // handleDMSEventReportInd
            (0xFAD14, "dms_opmode_model"),         // sub_FAD14(mode)
            (0x1F4B98, "sig_emit_bool"),           // signal<void(bool)> emit (bring-up online)
            (0x381F5B14, "qmiclient_register_unsolicited"), // QMIClient::State::registerUnsolicitedHandler_sync(this, msg, cb)
            (0x8D604, "reg_get_signal_strength"),   // kRegistrationGetProperty(kRegistrationSignalStrength) handler: r0=out, r1=graded, r2=raw
            (0x8D634, "reg_ss_model_getter"),       // r0 = model object (0 if the dictionary has no entry), vtable[0x14] = RSSI
            (0x8D674, "reg_ss_raw_written"),        // r0 = raw RSSI after clamp, [sp+4] graded
            (0x415B44, "nas_ss_parse_tlv"),        // handleNASGetSignalStrengthResp TLV parser: r1=msg, r2=type, r3=dest
            (0x415BA4, "nas_find_tlv"),           // qmi findTlvValue wrapper: r0=msg, r1=type, r2=out
            (0x41634C, "nas_ss_rssilist"),        // handleNASGetSignalStrengthResp TLV 0x11 RssiList: r0=msg, r1=type, r2=dest
            (0x41647C, "nas_ss_vec_decode"),      // r0=data ptr, r1=len, r2=vector out
            (0x416514, "nas_ss_item_decode"),     // r0=in ptr, r1=out item, r2=in ptr ptr, r3=remaining
            (0x4152D0, "nas_ss_inputs_ready"),    // r0 = Inputs; [r0+0x14] != 0 required for the signal emit at 0x4152f8
            (0x415114, "nas_ss_after_rssilist"),  // sp+0xb0 = Request<0x11> after the TLV parse; sp+0xc8 = shared_ptr copied into Inputs+4
            (0x4163FC, "nas_ss_vec_returned"),   // r0 = vector decode result; sp+0x18 -> in ptr; sp+0x14 = err; sp+0x48 = Request
            (0x416404, "nas_ss_before_free"),    // 0x416394 success path: [sp+0x18] -> ptr that gets operator delete; [sp+4] = Request
            (0x4152F8, "nas_ss_emit"),           // signal<void(shared_ptr<Inputs>) emit: r0 = &sp[0x1c] (the Inputs shared_ptr)
            (0x4152D4, "nas_ss_gate_passed"),    // after cbz [Inputs+0x14]: the emit path is taken
            (0x3B9CFA, "ss_signal_slots"),         // signal::emit: r4 = slot list head (0 = no subscriber), r0 = signal object
            (0x3AAB0C, "ss_gw_ctor"),                 // 10B329 EURTrekGW constructor: lr = caller (the model factory)
            (0x1B4CD0, "ss_ctrl_handle_input"),    // Controller::handleInput(this, shared_ptr<Inputs>)
            (0x1B4DCC, "ss_ctrl_accept_result"),  // r0 = 0x14de00 result (Inputs accepted?)
            (0x1B4E02, "ss_ctrl_accepted"),        // branch taken when accepted
            (0x1B4E5C, "ss_ctrl_rejected"),        // 'Inputs not accepted' log
            (0x1B4EC8, "ss_ctrl_block"),              // __handleInput_block_invoke(block, type, double value): r0 = block, r1 = type, r2/r3 = value
            (0x415302, "nas_ss_gate_skipped"),   // the emit was skipped
            (0x415BEC, "nas_ss_read_byte"),        // reads one RSSI byte: r1=data ptr, r2=len, r3=dest

            (0x2A030C, "act_bsp_status_resp"),    // 0xB003 response handler (functor target)
            (0x2A0B74, "act_bsp_postp_resp"),    // 0xB001 response handler in the activation flow
            (0x2A0E84, "act_bsp_dispatch"),       // handler -> model event
            (0x202C1E, "act_upd_set_state"),      // setState(Activated) before the gates
            (0x202C58, "act_upd_ota"),            // r0 = OTA assertions active
            (0x202CF4, "act_upd_info_gate"),      // r0/r1 = sub+0x21/+0x22 (TLV 0x04 present)
            (0x202D06, "act_upd_imsi_gate"),      // r0 = sub+0x98 (TLV 0x11 present)
            (0x202D18, "act_upd_sim_state"),      // r0 = SIM state
            (0x202D24, "act_upd_prov_detect"),    // r0 = provisioned detection started
            (0x202D42, "act_upd_provisioned"),    // r0 = SIM provisioned
            (0x202DA6, "act_upd_2a5e38"),         // r0 = 4119b8 flag, r4 = 2a5e38
            (0x2F4154, "act_notify_provisioned"), // notify card provisioned state
            (0x202E64, "act_upd_exit"),
            (0x203130, "act_upd_return"),
            (0x203F08, "act_upd_setup_default"),
            (0x202938, "act_bsp_resp_handler"),   // "Ticket rejected" / "Missing activation status" handler
            (0x2029C2, "act_ticket_rejected"),     // "Ticket rejected"
            (0x202A2E, "act_missing_status"),      // "Missing activation/provisioning status"
            (0x2A0A9C, "act_ask_postponement"),   // "Asking baseband for postponement state"
            (0xF2E92, "dms_bind_event_report"),   // bind handleDMSEventReportInd

            (0x381ECA68, "qmux_reader"),
            (0x381ED0A4, "qmux_handle_read_data"),
            (0x381ED25A, "qmux_msg_type"),
            (0x381ED112, "qmux_client_lookup"),
            (0x381E73DC, "atcs_txq_handle_response"),
            (0x381E63B0, "atcs_handle_response_sync"),
            (0x381E5410, "atcs_qcallback_operator"),
        ],
        // 10A403 (iOS 6.0): the signal strength path matches 10B329's
        // (handleNASGetSignalStrengthResp reads Apple TLV 0x11 RssiList;
        // the Controller block gates on the model's +8 field). Addresses
        // from /tmp/cc603 (iPhone4,1-10A403 CommCenter).
        "10A403" => &[
            (0x40D8F8, "nas_resp_signal_strength"),  // handleNASGetSignalStrengthResp
            (0x40ECF8, "nas_ss_rssilist"),           // TLV 0x11 RssiList parser
            (0x1B24A4, "ss_ctrl_block"),             // __handleInput_block_invoke
            // The four "New link quality is: %d" handlers, one per signal
            // model (10A403). Whichever fires is the model the Controller
            // activated; the GW one is 0x3A4ECC (10B329: 0x3AB608).
            (0x39447C, "ss_model_lq_a"),
            (0x3A4ECC, "ss_model_lq_gw"),
            (0x3B3144, "ss_model_lq_c"),
            (0x41EBBC, "ss_model_lq_d"),
            (0x3A535C, "ss_model_dispatch"),         // link-quality fan-out: r6 = manager, [r6+0xd3] read above, [r6+0x38] = model list
            (0x3A43D4, "ss_gw_ctor"),                 // EURTrekGW constructor (10A403): r0 = this, r1 = Controller
            (0x8C694, "reg_get_signal_strength_603"),  // kRegistrationGetProperty(kRegistrationSignalStrength): r0 = model from the dictionary (0 = empty)
            (0x8C6A4, "reg_ss_model_getter_603"),     // r0 = model object, vtable[0x14] = RSSI getter
            (0x8C6B0, "reg_ss_raw_written_603"),      // r0 = raw RSSI after the getter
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
#[derive(Default)]
struct BootProfile {
    env_enabled: bool,
    enabled: bool,
    step_ns: u64,
    mach_ns: u64,
    exec_fork_ns: u64,
    bsd_ns: u64,
    idle_ns: u64,
    gl_ns: u64,
    gl_slots: std::collections::HashMap<u32,u64>,
    first_frame_logged: bool,
    last_phase_wall: Option<Instant>,
    last_phase_icount: u64,
    last_phase_calls: u64,
    last_phase_step: u64,
    last_phase_mach: u64,
    last_phase_exec: u64,
    last_phase_bsd: u64,
    last_phase_idle: u64,
    last_phase_vm: (u64, u64, u64, u64),
}
impl BootProfile {
    fn new() -> Self {
        let env_enabled = icicle_vm::boot_profile::env_enabled();
        let enabled = env_enabled || crate::perf_trace::active();
        Self {
            env_enabled,
            enabled,
            last_phase_wall: Some(Instant::now()),
            last_phase_vm: icicle_vm::boot_profile::snapshot(),
            ..Default::default()
        }
    }
    fn emit(&mut self, phase: &str, total: u64, calls: u64, procs: usize, lifts: &icicle_vm::SharedLifts) {
        if !self.env_enabled { return; }
        let now = Instant::now();
        let wall_ms = self.last_phase_wall.map_or(0.0, |t| now.duration_since(t).as_secs_f64() * 1000.0);
        let vm_now = icicle_vm::boot_profile::snapshot();
        let d_lift = (vm_now.0 - self.last_phase_vm.0) as f64 / 1e6;
        let d_restore = (vm_now.1 - self.last_phase_vm.1) as f64 / 1e6;
        let d_jit_compile = (vm_now.2 - self.last_phase_vm.2) as f64 / 1e6;
        let d_jit_link = (vm_now.3 - self.last_phase_vm.3) as f64 / 1e6;
        let d_step = (self.step_ns - self.last_phase_step) as f64 / 1e6;
        let d_guest_exec = (d_step - d_lift - d_restore - d_jit_compile - d_jit_link).max(0.0);
        let d_mach = (self.mach_ns - self.last_phase_mach) as f64 / 1e6;
        let d_exec = (self.exec_fork_ns - self.last_phase_exec) as f64 / 1e6;
        let d_bsd = (self.bsd_ns - self.last_phase_bsd) as f64 / 1e6;
        let d_idle = (self.idle_ns - self.last_phase_idle) as f64 / 1e6;
        let d_other = (wall_ms - d_step - d_mach - d_exec - d_bsd - d_idle).max(0.0);
        let d_icount = total - self.last_phase_icount;
        let d_calls = calls - self.last_phase_calls;
        let mips = if wall_ms > 0.0 { d_icount as f64 / (wall_ms * 1000.0) } else { 0.0 };
        let (resident, _ih, _ah, _sc) = lifts.stats();
        let (lift_hits, lift_misses, image_hits, async_hits, sync_compiles) = lifts.cache_hit_stats();
        let (fb_sources, fb_hits, fb_lookups, fb_native) = lifts.fallback_stats();
        let (tier1_compiled, superblocks_compiled) = lifts.tier_stats();
        let async_link = lifts.async_link_stats();
        let pcode_mem = lifts.pcode_memory_stats();
        let async_unused = async_link.linked.saturating_sub(async_link.consumed);
        let async_link_ms = async_link.total_ns as f64 / 1e6;
        let async_link_max_us = async_link.max_batch_ns / 1000;
        let pcode_def_mb = pcode_mem.deferred_non_nat2_bytes as f64 / (1024.0 * 1024.0);
        let pcode_rel_mb = pcode_mem.released_cap_bytes as f64 / (1024.0 * 1024.0);
        let lift_total = lift_hits + lift_misses;
        let lift_hit_pct = if lift_total > 0 { lift_hits as f64 * 100.0 / lift_total as f64 } else { 0.0 };
        let jit_cached = image_hits + async_hits;
        let jit_total = jit_cached + sync_compiles;
        let jit_hit_pct = if jit_total > 0 { jit_cached as f64 * 100.0 / jit_total as f64 } else { 0.0 };
        let fb_hit_pct = if fb_lookups > 0 { fb_hits as f64 * 100.0 / fb_lookups as f64 } else { 0.0 };
        eprintln!(
            "boot-profile phase={phase} wall_ms={wall_ms:.1} mips={mips:.1} icount={d_icount} calls={d_calls} procs={procs} lift_ms={d_lift:.1} restore_ms={d_restore:.1} jit_compile_ms={d_jit_compile:.1} jit_link_ms={d_jit_link:.1} guest_exec_ms={d_guest_exec:.1} mach_ms={d_mach:.1} exec_fork_ms={d_exec:.1} bsd_ms={d_bsd:.1} idle_ms={d_idle:.1} other_ms={d_other:.1} resident={resident} image_hits={image_hits} async_hits={async_hits} sync_compiles={sync_compiles} lift_hits={lift_hits} lift_misses={lift_misses} lift_hit_pct={lift_hit_pct:.1} jit_hit_pct={jit_hit_pct:.1} fb_sources={fb_sources} fb_hits={fb_hits} fb_lookups={fb_lookups} fb_hit_pct={fb_hit_pct:.1} fb_native={fb_native} tier1={tier1_compiled} superblocks={superblocks_compiled} async_batches={} async_linked={} async_consumed={} async_unused={} async_failed={} async_pending={} async_link_ms={async_link_ms:.2} async_link_max_us={async_link_max_us} pcode_def={} pcode_def_nn={} pcode_def_mb={pcode_def_mb:.1} pcode_rel={} pcode_rel_mb={pcode_rel_mb:.1} pcode_remat={}",
            async_link.batches,
            async_link.linked,
            async_link.consumed,
            async_unused,
            async_link.failed,
            async_link.pending,
            pcode_mem.deferred_restores,
            pcode_mem.deferred_non_nat2_restores,
            pcode_mem.released_groups,
            pcode_mem.rematerializations,
        );
        self.last_phase_wall = Some(now);
        self.last_phase_icount = total;
        self.last_phase_calls = calls;
        self.last_phase_step = self.step_ns;
        self.last_phase_mach = self.mach_ns;
        self.last_phase_exec = self.exec_fork_ns;
        self.last_phase_bsd = self.bsd_ns;
        self.last_phase_idle = self.idle_ns;
        self.last_phase_vm = vm_now;
    }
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
                // guest's en0 must publish the same one unless an explicit
                // per-environment Device Wi-Fi MAC override is configured.
                crate::wireless::clear_adapter_address();
                if let Some(override_mac) = crate::wireless::config().device_mac_bytes() {
                    tree.set_wlan_mac_override(override_mac);
                    crate::wireless::set_adapter_address(override_mac);
                } else {
                    let wlan = crate::io_service::Service::Wlan
                        .tree_path(tree)
                        .and_then(|path| tree.find(path))
                        .and_then(|node| tree.properties(node).get("local-mac-address"))
                        .and_then(|mac| <&[u8; 6]>::try_from(mac.as_slice()).ok().copied());
                    if let Some(address) = wlan.filter(|mac| *mac != [0; 6]) {
                        crate::wireless::set_adapter_address(address);
                    }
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
                (crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, "10A403") => include_bytes!("../resources/iPod4,1/10A403/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, "9B206") => include_bytes!("../resources/iPod4,1/9B206/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, "9A334") => include_bytes!("../resources/iPod4,1/9A334/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, _) => include_bytes!("../resources/iPod4,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "10B329") => include_bytes!("../resources/iPod4,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "10A403") => include_bytes!("../resources/iPod4,1/10A403/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "9B206") => include_bytes!("../resources/iPod4,1/9B206/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "9A334") => include_bytes!("../resources/iPod4,1/9A334/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "8L1") => include_bytes!("../resources/iPod4,1/8L1/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, "8B118") => include_bytes!("../resources/iPod4,1/8B118/graphics-capabilities.bin"),
                (crate::pack::Device::IPod4_1, _) => include_bytes!("../resources/iPod4,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone5_1, "10A405") => include_bytes!("../resources/iPhone5,1/10A405/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone5_1, "10B329") => include_bytes!("../resources/iPhone5,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone5_2, "10A405") => include_bytes!("../resources/iPhone5,2/10A405/graphics-capabilities.bin"),
                (crate::pack::Device::IPhone5_2, "10B329") => include_bytes!("../resources/iPhone5,2/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPod5_1, "10B329") => include_bytes!("../resources/iPod5,1/10B329/graphics-capabilities.bin"),
                (crate::pack::Device::IPod5_1, "10A406") => include_bytes!("../resources/iPod5,1/10A406/graphics-capabilities.bin"),
                (device, build) => anyhow::bail!("missing graphics capabilities for {} {build}", device.product_type()),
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
        crate::cpu_config::cpu_config(jit)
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
        crate::armv7s::install(&mut vm);
        vm.cpu.mem.allow_code_updates = true;
        vm.lifter.settings.optimize = false;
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
            setup_returns: Vec::new(),
            held: None,
            purgeable: Default::default(),
            rights: Default::default(),
            thread_registration: None,
            base_priority: None,
            threads: crate::threads::Threads::default(),
            events: Default::default(),
            process: crate::process::Process::new(program == "/sbin/launchd"),
        };
        m.rights.owner_pid.set(m.process.pid);
        std::rc::Rc::get_mut(&mut m.world).unwrap().clock = m.pack.clock.clone();
        *m.world.hostname.borrow_mut() = m.pack.device.hostname().into();
        m.threads.tid = 1000;
        m.rights.set_owner_tid(m.threads.tid);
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
        if program.ends_with("/lockdownd") {
            if crate::hactivate::enabled() {
                crate::hactivate::install(m, &file, &image, crate::hactivate::Mode::Always)?;
            } else if matches!(m.pack.build, "10A403" | "10A406") && crate::sysctl::dev_board() {
                crate::hactivate::install(m, &file, &image, crate::hactivate::Mode::DevBoardOnly)?;
            }
        }
        if is_iphone4s && program.ends_with("/DataMigrator") && std::env::var_os("ALUMINA_TRACE_MIGRATION_THROW").is_some() {
            if let Some(pc) = match m.pack.build { "10A403" => Some(0x31647498), "10B329" => Some(0x388d9498), _ => None } {
                m.vm.add_breakpoint(pc);
            }
        }
        // iOS 5 launchd's job_keepalive decision points (9B206/9A334, same
        // binary): global on-demand flag, forced_peers count, RunAtLoad bit,
        // OnDemand bit. Logged only with ALUMINA_TRACE_LAUNCHD.
        if program == "/sbin/launchd" && (m.pack.build == "9B206" || m.pack.build == "9A334") && std::env::var_os("ALUMINA_TRACE_LAUNCHD").is_some() {
            for (addr, _) in launchd_keepalive_table() {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            eprintln!("launchd-bp armed build={}", m.pack.build);
        }
        // iOS 5 CommCenter's IOGeneralInterest handler (0xa3f84 on 9B206,
        // 0xe3be4 on 10B329): logs whether the reset edge reached the guest.
        if is_iphone4s && program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_HANDLER").is_some() {
            if let Some(pc) = if m.pack.build == "9B206" { Some(0xa3f84u32) } else if m.pack.build == "10B329" { Some(0xe3be4) } else { None } {
                m.vm.add_breakpoint(u64::from(pc));
                eprintln!("cc-handler-bp armed build={} pc={pc:#x}", m.pack.build);
            }
            // the handler's tail call: blx r2 with r2=[ [r0] + 0x30 ], r1 = the new state
            if m.pack.build == "9B206" {
                m.vm.add_breakpoint(0xa3faa);
                for pc in [0xa352cu32, 0xa3540, 0xa3554] { m.vm.add_breakpoint(u64::from(pc)); }
                eprintln!("cc-handler-bp armed build=9B206 pc=0xa3faa (tail call) + 0xa352c/0xa3540/0xa3554");
            }
            if is_iphone4s && program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_STATE").is_some() && m.pack.build == "9B206" {
                // setState (0xe7148) entry and the 7->8 transition (0xea46e); the event handler (0xea2b0);
                // the worker loop's callback dispatch (0xea1f2).
                for pc in [0xe7148u32, 0xea46e, 0xea2b0, 0xea1f2, 0xe95d4, 0xe9414, 0xe8e9c, 0xe9404, 0xe8e94, 0x34220c56, 0xe8ae0, 0xe8b22, 0xe8ac6, 0xe8a96, 0x4deb1c, 0x4deb5c, 0x4decac, 0xe770c, 0xe749a, 0x119f9c, 0x11a10c, 0x119f0e, 0x119f5e, 0x119f14, 0x119f4c, 0x119c8e, 0x119c90, 0x118ea6, 0x118eb2, 0x118f1e, 0x118bd0, 0x118bde, 0x117d76, 0x117db8, 0x71402, 0x6f568, 0x6fb44, 0x7145e, 0x7155c, 0x6fb8a, 0x495110, 0x49513c, 0x4db6dc, 0x4db5cc, 0x4db60c, 0x4db61c, 0x11a0c6, 0x11a0d6, 0x11a10c, 0x1bce8c, 0x1bcc00, 0x4d9d64, 0x4d9cc8, 0x1bcc60, 0x1bcd1c, 0x1bccb6, 0x1bccba, 0x1bccd2, 0x1bb744, 0x1bb83c, 0x1bb878, 0x1bb768, 0x1bb76c, 0x1bb4b8, 0x1bd33c, 0x1bd1b0, 0x1bb83c, 0x1bd264, 0x1bcfe0, 0x1bd2ae, 0x1bd2b2, 0x1bd2f0, 0x1bd426, 0x1bb7f2, 0x1bb7f6, 0x1bb7d4, 0x1bb7e0, 0x1bcc62, 0x1bcc94, 0x1bcc98, 0x4da8f8, 0x4da924, 0x4da92e, 0x4da948, 0x4da954, 0x4d90b6, 0x4d90b8, 0x4d910e, 0x4d9126, 0x4d8ed6, 0x4d8f12, 0x4d8f2e, 0x4d8f3c, 0x4d8f4a, 0x4d8f8c, 0x4d900c, 0x357f1944, 0x357f1812, 0x357f1712, 0x357f1872, 0x357f174a, 0x357f176a, 0x4daa7c, 0x4daa84, 0x66260, 0x66296, 0xea49c, 0xea440, 0x11a0ae, 0x49514c, 0x38a348, 0x38a612, 0x11a31c, 0x119cf0, 0x119cf4, 0x119cfa, 0x119f0e, 0x119f14, 0x4d8e74, 0x4d9194, 0x11a398, 0x4bd6ec, 0x4bd954, 0x4b9e00, 0x4b9ee2, 0x4b9efc, 0x4b8ee2, 0x4b7540, 0x4ba1dc, 0x4ba1ec, 0x4ba22c, 0x4a5a34, 0x49b61c, 0x4d65f8, 0x119940, 0x119b68, 0x4954e0, 0x495d10, 0x4bd998, 0x4bdb06, 0x4bc59c, 0x4bc664, 0x4bbfb4, 0x4b8674, 0x4bc6a0, 0x4bd958, 0x4b1d74, 0x4c6c9c, 0x4b1be0, 0x4b1bf8, 0x4b70e2, 0x4bc778, 0x4bc79e, 0x4bc80c, 0x4c923c, 0x4c90ae, 0x4c9646, 0x4c7a88, 0x4bcd60, 0x4b9214, 0x49dda0, 0x4bae26, 0x4bae46, 0x4bae52, 0x4bae64, 0x4baea4, 0x4bb390, 0x4bb440, 0x4bf7f0, 0x49c8b0, 0x4d76fc, 0x4d94a8, 0x4d9502, 0x4d9530, 0x4d9566, 0x4d95c8, 0x4d95d4, 0x4d9660, 0x4bf828, 0x4bf918, 0x4bfa9e, 0x4baece, 0x4baed0, 0x4b8e22] { m.vm.add_breakpoint(u64::from(pc)); }
                eprintln!("cc-state-bp armed 9B206: setState=0xe7148 to7=0xe95d4 to8=0xea46e event=0xea2b0 dispatch=0xea1f2");
            }
        }
        if is_iphone4s && program == "/Applications/Setup.app/Setup" && std::env::var_os("ALUMINA_TRACE_SETUP_THROW").is_some() {
            for (addr, _) in setup_throw_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            for (addr, _) in setup_path_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            eprintln!("setup-throw armed build={} {:?}", m.pack.build, m.vm.breakpoints());
        }
        if is_iphone4s && program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
            for (addr, _) in bb_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            for (addr, _) in bb_pc_reset_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        if is_iphone4s && program.ends_with("/SpringBoard") && std::env::var_os("ALUMINA_TRACE_SB_PC").is_some() {
            for (addr, _) in springboard_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        if program.ends_with("/locationd") {
            m.world.location_sim.borrow_mut().note_locationd_exec(m.process.pid);
        }
        if is_iphone4s && program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
            for (addr, _) in locationd_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
            for (addr, _) in usbcontrol_pc_table(&m.pack.build) {
                m.vm.add_breakpoint(u64::from(*addr));
            }
        }
        // Read-only probe (unset by default): ALUMINA_BP=<program suffix>@<hex>[,<hex>...][;...]
        // breaks on those guest addresses only while running the named program
        // and prints pc, r0..r3 and lr at each hit (see the Breakpoint arm below).
        for (suffix, addrs) in Self::ad_hoc_breakpoints() {
            if program.ends_with(suffix.as_str()) {
                for addr in addrs {
                    m.vm.add_breakpoint(u64::from(*addr));
                }
            }
        }
        if is_iphone4s && program.ends_with("/CommCenter") && (std::env::var_os("ALUMINA_TRACE_CC_ATCS").is_some() || std::env::var_os("ALUMINA_TRACE_CC_NAS").is_some()) {
            let nas_only = std::env::var_os("ALUMINA_TRACE_CC_NAS").is_some() && std::env::var_os("ALUMINA_TRACE_CC_ATCS").is_none();
            for (addr, name) in commcenter_atcs_table(&m.pack.build) {
                if nas_only && (name.starts_with("qmux_") || name.starts_with("atcs_")) {
                    continue;
                }
                m.vm.add_breakpoint(u64::from(*addr));
            }
            eprintln!("cc-bp build={} armed={:?}", m.pack.build, m.vm.breakpoints());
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
        // Blocks restored from the shared lifts come with native code that
        // run_block_jit enters through the fast lookup, past the breakpoint
        // check in the compile path. A traced program therefore lifts its
        // own text privately so its breakpoints fire.
        if !m.vm.breakpoints().is_empty() && program != "/sbin/launchd" {
            m.vm.disable_shared_lifts();
        }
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
    // Debug: walk the static USBQMIInterface registry (libUSBControl fMap, GCC _Rb_tree at
    // 0x3f41da10: [0xc]=leftmost node, header at +4; node value at +0x14) and print each
    // interface's name/state so the engage predicate can be read off the guest memory.
    pub(crate) fn dump_fmap(&mut self, tag: &str) {
        let base = 0x3f41da10u32;
        let mut node = self.u32(base + 0xc).unwrap_or(0);
        let header = base + 4;
        let mut out = Vec::new();
        for _ in 0..16 {
            if node == 0 || node == header { break; }
            let iface = self.u32(node + 0x14).unwrap_or(0);
            let name = self.read(iface + 4, 32).ok().and_then(|b| b.iter().position(|&x| x == 0).map(|n| String::from_utf8_lossy(&b[..n]).into_owned())).unwrap_or_default();
            let f8 = self.u32(iface + 8).unwrap_or(0xffffffff);
            let f1c = self.u32(iface + 0x1c).unwrap_or(0xffffffff);
            let cnt = self.u32(iface + 0x14).unwrap_or(0xffffffff);
            let f64 = self.u32(iface + 0x64).unwrap_or(0xffffffff);
            let f6c = self.read(iface + 0x6c, 1).map(|b| b[0]).unwrap_or(0xff);
            out.push(format!("@{iface:#x} {}:+8={f8:#x}/+0x1c={f1c:#x}/+0x64={f64:#x}/+0x6c={f6c:#x}/n={cnt:#x}", name));
            node = self.u32(node + 0x8).unwrap_or(0); // _M_right
        }
        eprintln!("cc-fmap {tag} n={} [{}]", out.len(), out.join(" | "));
    }

    fn ad_hoc_breakpoints() -> &'static [(String, Vec<u32>)] {
        static SPECS: std::sync::OnceLock<Vec<(String, Vec<u32>)>> = std::sync::OnceLock::new();
        SPECS.get_or_init(|| {
            let Some(spec) = std::env::var_os("ALUMINA_BP") else { return Vec::new() };
            let spec = spec.to_string_lossy();
            spec.split(';').filter_map(|part| {
                let (suffix, list) = part.split_once('@')?;
                let addrs = list.split(',').filter_map(|a| u32::from_str_radix(a.trim_start_matches("0x"), 16).ok()).collect();
                Some((suffix.to_owned(), addrs))
            }).collect()
        })
    }
    /// Read-only probe: `ALUMINA_STDOUT_STACK=<substring>` makes the write that
    /// emits that substring in a program's stdout print the guest call stack.
    fn stdout_stack_needle() -> Option<&'static [u8]> {
        static NEEDLE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
        NEEDLE.get_or_init(|| std::env::var_os("ALUMINA_STDOUT_STACK").map(|v| v.as_encoded_bytes().to_vec())).as_deref()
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
        let regs: [u32; 16] = std::array::from_fn(|i| reg(&self.vm.cpu, i));
        let s16: u32 = self
            .vm
            .cpu
            .arch
            .sleigh
            .get_varnode("s16")
            .map(|v| self.vm.cpu.read_var::<u32>(v))
            .unwrap_or(0);
        eprintln!("pid={} guest regs={regs:x?} s16={s16:#x} stack={callers:x?}", self.process.pid);
    }

    /// Processes that drive active touch handling, UI rendering, or user-launched
    /// foreground apps. Only consulted when `pointer_boost` is active during
    /// interactive mode (never during boot).
    /// In iOS 6 `memorystatus_control` (observed directly on 10B329), foreground
    /// apps (Jetsam band 6, e.g. MobileSafari) receive priority 0, background apps
    /// (band 3, e.g. MobileMail) receive priority 50, and unset daemons stay at -100.
    fn is_foreground_ui_task(&self) -> bool {
        let prio = self.process.jetsam.get().priority();
        self.process.pid == 1
            || self.program.ends_with("/SpringBoard")
            || self.program.ends_with("/backboardd")
            || ((0..50).contains(&prio)
                && !self.process.background.get()
                && (self.program.starts_with("/Applications/")
                    || self.program.starts_with("/var/mobile/Applications/")))
    }
    pub(crate) fn is_pointer_boosted_task(&self) -> bool {
        self.is_foreground_ui_task() || self.rights.is_pointer_boosted(self.process.pid)
    }
    #[inline]
    fn is_pointer_boosted_with_targets(&self, targets: &crate::mach::ActiveBoostTargets) -> bool {
        self.is_foreground_ui_task() || self.rights.owns_boost_targets(targets, self.process.pid)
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
        let mut fast_skipped = 0usize;
        let mut bg_defer_skip = 0u32;
        let mut boosted_quiet = 0usize;
        let mut bg_vblank_slices = 0u32;
        let mut cached_hint: Option<(crate::mach::PointerHint, Instant)> = None;
        let mut last_frame_seq = self.world.display.borrow().sequence();
        let mut last_frame_at: Option<Instant> = None;
        let mut calls = 0;
        let trace = std::env::var_os("ARMV7_TRACE_STATE").is_some();
        let mut next_dump = Instant::now() + std::time::Duration::from_secs(30);
        let boot_at = Instant::now();
        let mut last_perf_at = boot_at;
        let mut last_perf_total = 0u64;
        let mut last_perf_calls = 0u64;
        let mut last_perf_frames = 0u64;
        #[cfg(target_os = "macos")]
        let mut radio_loc_gate = RadioLocationPollGate::default();
        let mut bprof = BootProfile::new();
        let mut tracker = crate::perf_trace::FrameTracker::new();
        // Per-second per-process wall/instruction split for interactive spike attribution.
        let mut win: std::collections::HashMap<u32,(u64,u64,u64,u64,u64)> = Default::default();
        let mut win_names: std::collections::HashMap<u32,String> = Default::default();
        let mut win_at = Instant::now();
        let mut win_vm = icicle_vm::boot_profile::snapshot();
        let mut win_total = 0u64;
        let mut win_frames = 0u64;
        let mut win_guest = self.world.clock.elapsed();
        let mut win_slices = 0u64;
        let mut pc_hist: std::collections::HashMap<u32,u32> = Default::default();
        let pc_target = std::env::var("ALUMINA_PC_HIST").ok();
        let mut win_iters = 0u64; let mut win_empty = 0u64; let mut win_empty_ns = 0u64; let mut loop_marks = [0u64; 4]; let mut loop_t = Instant::now();
        self.world.records.borrow_mut().insert(
            self.process.pid,
            (self.process.clone(), self.program.clone()),
        );
        while total < limit {
            if trace && Instant::now() >= next_dump {
                self.report_threads();
                for m in &mut ready {
                    m.report_threads();
                }
                next_dump = Instant::now() + std::time::Duration::from_secs(30);
            }

            if cancel.load(Ordering::Relaxed) {
                bprof.emit("stop", total, calls, ready.len() + 1, &self.world.lifts);
                icicle_vm::diag_hotspots::dump(&self.vm.cpu, &self.world.lifts, total);
                bail!("stopped")
            }
            // Fast 1-ns check via Cell::get(); refresh full pointer_hint validation
            // only when a hint is present and either it changed or >= 2 ms elapsed.
            let active_hint = if self.world.clock.interactive.get() {
                if let Some(raw) = self.rights.peek_pointer_hint() {
                    let reuse = cached_hint.and_then(|(h, at)| {
                        (h == raw && at.elapsed() < std::time::Duration::from_millis(2))
                            .then_some((h, at))
                    });
                    if let Some(pair) = reuse {
                        Some(pair)
                    } else if let Some(valid) = self.rights.active_pointer_hint() {
                        let pair = (valid, Instant::now());
                        cached_hint = Some(pair);
                        Some(pair)
                    } else {
                        cached_hint = None;
                        None
                    }
                } else {
                    cached_hint = None;
                    None
                }
            } else {
                cached_hint = None;
                None
            };
            let pointer_boost = active_hint.is_some();
            let boost_targets = active_hint
                .as_ref()
                .map(|(hint, hint_now)| self.rights.active_boost_targets(hint, *hint_now));
            let boosted = if let Some(ref targets) = boost_targets {
                self.is_pointer_boosted_with_targets(targets)
            } else {
                bg_defer_skip = 0;
                boosted_quiet = 0;
                bg_vblank_slices = 0;
                true
            };
            // Fast-skip already-idle daemons while another process is actively running
            // and no relevant IPC/signal/input/timer window has elapsed.
            // Bounded by `fast_skipped < ready.len()` so we never busy-spin if the
            // last active process just went idle on its previous slice.
            if fast_skipped < ready.len()
                && self.threads.idle
                && !self.process.suspended()
                && self.exit_code.is_none()
                && self.siblings.is_empty()
                && self.threads.work.as_ref().is_none_or(|w| w.jobs.is_empty())
            {
                let cur_epoch = crate::threads::wake_epoch().wrapping_add(crate::input::input_epoch());
                let guest_now = self.world.clock.elapsed().as_nanos() as u64;
                if cur_epoch == self.threads.idle_seen_epoch
                    && !crate::threads::mach_woke_any(self.threads.idle_seen_mach_epoch, |p| {
                        self.rights.owns_port(p)
                    })
                    && guest_now < self.threads.idle_due_guest_ns
                    && self.threads.idle_poll_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(16))
                {
                    fast_skipped += 1;
                    // Nothing woke it, so it counts towards a fully idle round.
                    quiet_tasks += 1;
                    if pointer_boost && boosted {
                        boosted_quiet += 1;
                    }
                    if let Some(mut next) = ready.pop_front() {
                        std::mem::swap(self, &mut next);
                        ready.push_back(next);
                    }
                    continue;
                }
            }
            if let Some(ref targets) = boost_targets {
                if !boosted && !ready.is_empty() {
                    let all_boosted_idle = boosted_quiet >= 2 && {
                        let boosted_total = ready
                            .iter()
                            .filter(|m| m.is_pointer_boosted_with_targets(targets))
                            .count();
                        boosted_total > 0 && boosted_quiet >= boosted_total
                    };
                    if all_boosted_idle {
                        let display_on = !self.world.display.borrow().is_asleep();
                        let guest_now = self.world.clock.elapsed().as_nanos() as u64;
                        let until_vblank = self
                            .rights
                            .devices
                            .next_vblank_ns(guest_now, display_on)
                            .into_iter()
                            .chain(ready.iter().filter_map(|m| {
                                m.rights.devices.next_vblank_ns(guest_now, display_on)
                            }))
                            .min();
                        let input_pending = !self.world.input.lock().unwrap().is_empty();
                        let active_animation = until_vblank.is_some_and(|ns| ns <= 25_000_000)
                            || input_pending
                            || last_frame_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(60));
                        if display_on && active_animation && bg_vblank_slices >= 1 {
                            let stall_before = std::time::Duration::from_nanos(
                                icicle_vm::boot_profile::STALL_NS.load(Ordering::Relaxed),
                            );
                            self.world
                                .clock
                                .reconcile_interactive_frame(Instant::now(), stall_before);
                            let guest_after = self.world.clock.elapsed().as_nanos() as u64;
                            let rem_vblank = self
                                .rights
                                .devices
                                .next_vblank_ns(guest_after, display_on)
                                .into_iter()
                                .chain(ready.iter().filter_map(|m| {
                                    m.rights.devices.next_vblank_ns(guest_after, display_on)
                                }))
                                .min();
                            let sleep_dur = match rem_vblank {
                                Some(0) => std::time::Duration::ZERO,
                                Some(ns) => std::time::Duration::from_nanos(ns)
                                    .min(std::time::Duration::from_millis(1)),
                                None => std::time::Duration::from_millis(1),
                            };
                            if !sleep_dur.is_zero() {
                                let idle = Instant::now();
                                std::thread::sleep(sleep_dur);
                                let slept = idle.elapsed();
                                if bprof.enabled {
                                    let slept_ns = slept.as_nanos() as u64;
                                    bprof.idle_ns += slept_ns;
                                    if bprof.env_enabled {
                                        loop_marks[3] += slept_ns;
                                    }
                                    if crate::perf_trace::active() {
                                        tracker.record_idle(slept_ns);
                                    }
                                }
                                self.world
                                    .clock
                                    .idle(slept, std::time::Duration::from_millis(250));
                                let stall_after = std::time::Duration::from_nanos(
                                    icicle_vm::boot_profile::STALL_NS.load(Ordering::Relaxed),
                                );
                                self.world
                                    .clock
                                    .mark_frame_anchor(Instant::now(), stall_after);
                                boosted_quiet = 0;
                                fast_skipped = 0;
                                quiet_tasks = 0;
                                if let Some(mut next) = ready.pop_front() {
                                    self.clear_reservation();
                                    std::mem::swap(self, &mut next);
                                    ready.push_back(next);
                                }
                                loop_t = Instant::now();
                                continue;
                            } else if bg_defer_skip < 15 {
                                bg_defer_skip += 1;
                                boosted_quiet = 0;
                                fast_skipped = 0;
                                if let Some(mut next) = ready.pop_front() {
                                    self.clear_reservation();
                                    std::mem::swap(self, &mut next);
                                    ready.push_back(next);
                                }
                                loop_t = Instant::now();
                                continue;
                            }
                        }
                    } else if bg_defer_skip < 15 {
                        bg_defer_skip += 1;
                        if let Some(mut next) = ready.pop_front() {
                            self.clear_reservation();
                            std::mem::swap(self, &mut next);
                            ready.push_back(next);
                        }
                        continue;
                    }
                }
            }
            let count = self.vm.cpu.icount;
            let quantum = if pointer_boost && !boosted { 2048 } else { 32768 };
            let quota = (limit - total).min(quantum);
            let perf_active = crate::perf_trace::active();
            bprof.enabled = bprof.env_enabled || perf_active;
            if !perf_active {
                tracker.reset_if_inactive();
            }
            let t_pre = Instant::now();
            if let Some(pool) = self.world.compiler.get() { pool.collect(&self.world.lifts); }
            self.world.lifts.collect_async_compiled();
            let slice_start = Instant::now();
            if bprof.enabled {
                let top_ns = (t_pre - loop_t).as_nanos() as u64;
                let collect_ns = (slice_start - t_pre).as_nanos() as u64;
                if bprof.env_enabled { loop_marks[0] += top_ns; loop_marks[1] += collect_ns; }
                if perf_active { tracker.record_loop_overhead(top_ns); tracker.record_collect(collect_ns); }
            }
            let step_before = bprof.step_ns; let sys_before = bprof.mach_ns + bprof.bsd_ns + bprof.exec_fork_ns; let gl_before = bprof.gl_ns;
            if self.world.gdb_enabled.get() {
                let mut gdb_ref = self.world.gdb.borrow_mut();
                if let Some(stub) = gdb_ref.as_mut()
                    && !stub.is_attached_pid(self.process.pid)
                    && stub.matches_target(self.process.pid, root, &self.program)
                {
                    let action = stub.wait_for_client(
                        self.process.pid,
                        self.threads.tid,
                        &self.program,
                        &mut self.vm,
                        cancel,
                        &mut event,
                    )?;
                    if action == crate::gdb_rsp::ResumeAction::Kill {
                        self.exit_code = Some(0);
                        return Ok(());
                    }
                }
            }
            self.slice(count + quota, &mut calls, cancel, &mut event, &mut bprof, &mut tracker)
                .with_context(|| format!("PID {} {}", self.process.pid, self.program))?;
            let used = self.vm.cpu.icount - count;
            if used > 0 {
                fast_skipped = 0;
            }
            if pointer_boost {
                if boosted {
                    if used > 0 {
                        boosted_quiet = 0;
                        bg_vblank_slices = 0;
                    } else if (self.threads.idle || self.process.suspended())
                        && self.exit_code.is_none()
                        && self.siblings.is_empty()
                    {
                        boosted_quiet += 1;
                    } else {
                        boosted_quiet = 0;
                    }
                } else if used > 0 {
                    bg_defer_skip = 0;
                    bg_vblank_slices = bg_vblank_slices.saturating_add(1);
                }
            }
            if used == 0 && (self.threads.idle || self.process.suspended()) && self.exit_code.is_none() && self.siblings.is_empty() {
                quiet_tasks += 1;
            } else {
                quiet_tasks = 0;
            }
            let cur_seq = self.world.display.borrow().sequence();
            if cur_seq != last_frame_seq {
                last_frame_seq = cur_seq;
                last_frame_at = Some(Instant::now());
            }
            if !self.world.clock.interactive.get() && cur_seq != 0 {
                self.world.clock.interactive.set(true);
                if !bprof.first_frame_logged {
                    bprof.first_frame_logged = true;
                    bprof.emit("first_frame", total, calls, ready.len() + 1, &self.world.lifts);
                    icicle_vm::diag_hotspots::start_recording(total);
                }
            }
            let slice_wall = slice_start.elapsed();
            let t_tail = Instant::now();
            let mut tail_slept_ns = 0u64;
            let elapsed = self.world.clock.ran(used, slice_wall);
            let stall = std::time::Duration::from_nanos(icicle_vm::boot_profile::STALL_NS.load(Ordering::Relaxed));
            let synced = self.world.clock.sync(Instant::now(), stall, std::time::Duration::from_millis(250));
            let elapsed = if elapsed.is_zero() { synced } else { elapsed };
            if perf_active {
                let seq = self.world.display.borrow().sequence();
                let pc = self.vm.cpu.read_pc() as u32;
                let lr = reg(&self.vm.cpu, 14);
                tracker.after_slice(
                    self.process.pid,
                    &self.program,
                    used,
                    slice_wall.as_nanos() as u64,
                    bprof.step_ns - step_before,
                    bprof.mach_ns + bprof.bsd_ns + bprof.exec_fork_ns - sys_before,
                    bprof.gl_ns - gl_before,
                    pc,
                    lr,
                    seq,
                    self.world.clock.elapsed(),
                    total + used,
                    calls,
                    &self.world.lifts,
                );
            }
            if bprof.env_enabled {
                let pid = self.process.pid;
                if used > 0 && pc_target.as_deref().is_some_and(|t| self.program.ends_with(t)) {
                    // LR approximates the calling function better than PC in leaf loops.
                    *pc_hist.entry(self.vm.cpu.read_pc() as u32 & !0xff).or_default() += 1;
                    *pc_hist.entry(0x8000_0000 | (reg(&self.vm.cpu, 14) & !0xff)).or_default() += 1;
                }
                if win_names.get(&pid).is_none_or(|n| !self.program.ends_with(n.as_str())) { win_names.insert(pid, self.program.rsplit('/').next().unwrap_or("").to_string()); }
                let e = win.entry(pid).or_default();
                e.0 += slice_wall.as_nanos() as u64; e.1 += used; e.2 += bprof.step_ns - step_before; e.3 += bprof.mach_ns + bprof.bsd_ns + bprof.exec_fork_ns - sys_before; e.4 += bprof.gl_ns - gl_before; win_slices += slice_wall.as_nanos() as u64; win_iters += 1; if used == 0 { win_empty += 1; win_empty_ns += slice_wall.as_nanos() as u64; }
                if win_at.elapsed() >= std::time::Duration::from_secs(1) {
                    let vm_now = icicle_vm::boot_profile::snapshot();
                    let frames = self.world.display.borrow().monitor.lock().unwrap().sequence;
                    let mut top: Vec<_> = win.drain().collect();
                    top.sort_by(|a, b| b.1.0.cmp(&a.1.0));
                    let list = top.iter().take(6).map(|(pid,(ns,ic,st,sy,gl))| format!("{}:{:.0}ms(vm{:.0},sys{:.0},gl{:.0})/{:.1}M", win_names.get(pid).map_or("?", |n| n.as_str()), *ns as f64/1e6, *st as f64/1e6, *sy as f64/1e6, *gl as f64/1e6, *ic as f64/1e6)).collect::<Vec<_>>().join(" ");
                    let guest_now = self.world.clock.elapsed();
                    eprintln!("perf-clock slices_ms={:.0} guest_ms={:.0} iters={win_iters} empty={win_empty} empty_ms={:.0} top_ms={:.0} collect_ms={:.0} tail_ms={:.0} sleep_ms={:.0}", win_slices as f64/1e6, (guest_now - win_guest).as_secs_f64()*1e3, win_empty_ns as f64/1e6, loop_marks[0] as f64/1e6, loop_marks[1] as f64/1e6, loop_marks[2] as f64/1e6, loop_marks[3] as f64/1e6);
                    win_iters = 0; win_empty = 0; win_empty_ns = 0; loop_marks = [0; 4];
                    win_guest = guest_now; win_slices = 0;
                    eprintln!("perf-window t={:.1} wall_ms={:.0} frames={} mips={:.1} lift_ms={:.0} jit_ms={:.0} top={list}",
                        boot_at.elapsed().as_secs_f64(), win_at.elapsed().as_secs_f64()*1e3, frames.saturating_sub(win_frames),
                        (total + used - win_total) as f64 / (win_at.elapsed().as_secs_f64()*1e6),
                        (vm_now.0 - win_vm.0) as f64/1e6, (vm_now.2 + vm_now.3 - win_vm.2 - win_vm.3) as f64/1e6);
                    if !pc_hist.is_empty() {
                        let mut h: Vec<_> = pc_hist.drain().collect();
                        h.sort_by(|a, b| b.1.cmp(&a.1));
                        eprintln!("perf-pc {}", h.iter().take(16).map(|(pc,n)| format!("{}{:08x}:{n}", if pc & 0x8000_0000 != 0 {"lr="} else {""}, pc & 0x7fff_ffff)).collect::<Vec<_>>().join(" "));
                    }
                    let mut slots: Vec<_> = bprof.gl_slots.drain().collect();
                    slots.sort_by(|a, b| b.1.cmp(&a.1));
                    eprintln!("perf-gl {}", slots.iter().take(8).map(|(s,ns)| format!("{}:{:.1}", s, *ns as f64/1e6)).collect::<Vec<_>>().join(" "));
                    win_at = Instant::now(); win_vm = vm_now; win_total = total + used; win_frames = frames;
                }
            }
            self.usage.finish(used, elapsed);
            total += used;
            let now = Instant::now();
            let perf_dt = now.duration_since(last_perf_at);
            if perf_dt >= std::time::Duration::from_millis(500) {
                let dt = perf_dt.as_secs_f32();
                let (lift_hits, lift_misses, image_hits, async_hits, sync_compiles) = self.world.lifts.cache_hit_stats();
                let (fallback_sources, fallback_hits, fallback_lookups, fallback_native_hits) = self.world.lifts.fallback_stats();
                let lift_total = lift_hits + lift_misses;
                let lift_hit_rate = if lift_total > 0 { (lift_hits as f64 * 100.0 / lift_total as f64) as f32 } else { 0.0 };
                let jit_cached = image_hits + async_hits;
                let jit_total = jit_cached + sync_compiles;
                let jit_hit_rate = if jit_total > 0 { (jit_cached as f64 * 100.0 / jit_total as f64) as f32 } else { 0.0 };
                let fallback_hit_rate = if fallback_lookups > 0 { (fallback_hits as f64 * 100.0 / fallback_lookups as f64) as f32 } else { 0.0 };
                {
                    let display = self.world.display.borrow();
                    let mut frame = display.monitor.lock().unwrap();
                    let cur_frames = frame.sequence;
                    frame.perf.active = true;
                    frame.perf.fps = cur_frames.saturating_sub(last_perf_frames) as f32 / dt;
                    frame.perf.mips = total.saturating_sub(last_perf_total) as f32 / (dt * 1_000_000.0);
                    frame.perf.syscalls_per_sec = calls.saturating_sub(last_perf_calls) as f32 / dt;
                    frame.perf.native_blocks = jit_total;
                    frame.perf.sync_compiles = sync_compiles;
                    frame.perf.lift_hits = lift_hits;
                    frame.perf.lift_misses = lift_misses;
                    frame.perf.lift_hit_rate = lift_hit_rate;
                    frame.perf.jit_hit_rate = jit_hit_rate;
                    frame.perf.fallback_sources = fallback_sources;
                    frame.perf.fallback_hits = fallback_hits;
                    frame.perf.fallback_lookups = fallback_lookups;
                    frame.perf.fallback_hit_rate = fallback_hit_rate;
                    frame.perf.fallback_native_hits = fallback_native_hits;
                    frame.perf.processes = ready.len() + 1;
                    frame.perf.frames = cur_frames;
                    frame.perf.elapsed_secs = boot_at.elapsed().as_secs_f32();
                    last_perf_frames = cur_frames;
                }
                last_perf_at = now;
                last_perf_total = total;
                last_perf_calls = calls;
                #[cfg(not(windows))]
                crate::ui::request_redraw();
            }
            // iOS 5.1.1 (loader switch): the programmed baseband finishes its reboot.
            if self.world.modem_apps_reboot_at.get().is_some() {
                self.pump_modem_reboot();
            }
            self.world.poll_port_forwards();
            #[cfg(target_os = "macos")]
            {
                let wifi_gen = crate::wireless::config_generation();
                if self.world.wifi_config_gen.get() != wifi_gen {
                    self.world.wifi_config_gen.set(wifi_gen);
                    self.sync_wifi_link_events(&crate::wireless::snapshot());
                }
                let wifi_power = self.world.wifi_power.get();
                let modem_enabled = self.pack.device.has_baseband() && crate::modem_usb::enabled();
                let modem_gen = if modem_enabled {
                    crate::modem_usb::profile_generation()
                } else {
                    0
                };
                let loc_gen = crate::location_sim::config_generation();
                let bridge_needs_sync = self.world.location_sim.borrow().needs_sync(self.pack.device);
                if radio_loc_gate.should_poll(
                    now,
                    wifi_gen,
                    wifi_power,
                    modem_enabled,
                    modem_gen,
                    loc_gen,
                    bridge_needs_sync,
                ) {
                    let wifi_connected = crate::wireless::outbound_traffic_allowed(wifi_power);
                    let cellular_registered = modem_enabled
                        && crate::modem_usb::active_profile()
                            .is_camped(crate::modem_usb::sim_is_present());
                    let reply_port = self
                        .world
                        .location_sim
                        .borrow_mut()
                        .ensure_reply_port(|| self.rights.alloc("locationSimReply"));
                    let guest_unix_now = self
                        .world
                        .clock
                        .calendar()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(crate::location_config::CF_ABSOLUTE_TIME_OFFSET);
                    let (sim_port, sim_msgs) = {
                        let mut bridge = self.world.location_sim.borrow_mut();
                        let msgs = bridge.poll_pending_messages(
                            self.pack.device,
                            reply_port,
                            wifi_connected,
                            wifi_gen,
                            cellular_registered,
                            guest_unix_now,
                        );
                        (bridge.sim_port(), msgs)
                    };
                    if let Some(port) = sim_port {
                        for msg in sim_msgs {
                            let _ = self.rights.enqueue_location_sim(port, msg);
                        }
                    }
                }
            }
            if !self.world.phoenix_pending_writes.borrow().is_empty() {
                let now = self.world.clock.elapsed();
                let mut due = Vec::new();
                self.world.phoenix_pending_writes.borrow_mut().retain(|item| {
                    if item.0 <= now {
                        due.push((item.1.clone(), item.2.clone()));
                        false
                    } else {
                        true
                    }
                });
                for (peer, frame) in due {
                    if let Some(ep) = peer.upgrade() {
                        let _ = ep.write(&frame);
                    }
                }
            }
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
            if !self.world.task_queries.borrow().is_empty() {
                self.answer_task_queries(&ready);
                crate::threads::bump_wake_epoch();
            }
            if !self.world.remaps.borrow().is_empty() {
                self.answer_remaps(&mut ready);
                crate::threads::bump_wake_epoch();
            }
            if let Some(code) = self.exit_code {
                if self.world.gdb_enabled.get() {
                    let mut gdb_ref = self.world.gdb.borrow_mut();
                    if let Some(stub) = gdb_ref.as_mut()
                        && stub.is_attached_pid(self.process.pid)
                    {
                        stub.notify_exit(code);
                    }
                }
                if self.process.pid == root {
                    event(format!(
                        "Guest exited with status {code} · {total} instructions · {calls} syscalls"
                    ));
                    return Ok(());
                }
                self.world.proc_events.borrow_mut().entry(self.process.pid).or_default().exited = true;
                crate::threads::bump_wake_epoch();
                self.rights.release_receive_rights(self.process.pid);
                for file in self.files.open.values() {crate::record_locks::RecordLock::release(file,self.process.pid);}
                let status = self.termination_signal.unwrap_or(code << 8);
                self.world.location_sim.borrow_mut().note_process_exit(self.process.pid, status as i32);
                self.world.exits.borrow_mut().insert(self.process.pid, status);
                let mut resources = self.resource_usage();
                resources.add(self.usage.children);
                self.world
                    .zombies
                    .borrow_mut()
                    .insert(self.process.pid, (self.process.parent, status, resources));
                self.notify_parent_of_exit(self.process.parent);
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
                    fast_skipped = 0;
                    let stall_before = std::time::Duration::from_nanos(
                        icicle_vm::boot_profile::STALL_NS.load(Ordering::Relaxed),
                    );
                    self.world
                        .clock
                        .reconcile_interactive_frame(Instant::now(), stall_before);
                    let display_on = !self.world.display.borrow().is_asleep();
                    let guest_now = self.world.clock.elapsed().as_nanos() as u64;
                    let until_vblank = self
                        .rights
                        .devices
                        .next_vblank_ns(guest_now, display_on)
                        .into_iter()
                        .chain(
                            ready
                                .iter()
                                .filter_map(|m| m.rights.devices.next_vblank_ns(guest_now, display_on)),
                        )
                        .min();
                    let sleep_dur = match until_vblank {
                        Some(0) => std::time::Duration::ZERO,
                        Some(ns) => std::time::Duration::from_nanos(ns)
                            .min(std::time::Duration::from_millis(1)),
                        None => std::time::Duration::from_millis(1),
                    };
                    if !sleep_dur.is_zero() {
                        let idle = Instant::now();
                        std::thread::sleep(sleep_dur);
                        let slept = idle.elapsed();
                        if bprof.enabled {
                            let slept_ns = slept.as_nanos() as u64;
                            tail_slept_ns += slept_ns;
                            bprof.idle_ns += slept_ns;
                            if bprof.env_enabled { loop_marks[3] += slept_ns; }
                            if perf_active { tracker.record_idle(slept_ns); }
                        }
                        // Advance guest time by the idle sleep (clamped to 250 ms) in
                        // boot and segmented interactive modes; legacy wall mode uses sync().
                        self.world
                            .clock
                            .idle(slept, std::time::Duration::from_millis(250));
                        let stall_after = std::time::Duration::from_nanos(
                            icicle_vm::boot_profile::STALL_NS.load(Ordering::Relaxed),
                        );
                        self.world
                            .clock
                            .mark_frame_anchor(Instant::now(), stall_after);
                    }
                }
                if let Some(mut next) = ready.pop_front() {
                    self.clear_reservation();
                    std::mem::swap(self, &mut next);
                    ready.push_back(next)
                }
            }
            if bprof.enabled {
                loop_t = Instant::now();
                let tail_ns = (loop_t - t_tail).as_nanos() as u64;
                let non_sleep_tail = tail_ns.saturating_sub(tail_slept_ns);
                if bprof.env_enabled { loop_marks[2] += non_sleep_tail; }
                if perf_active { tracker.record_loop_overhead(non_sleep_tail); }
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
    fn slice(&mut self, limit: u64, calls: &mut u64, cancel: &Arc<AtomicBool>, event: &mut impl FnMut(String), bprof: &mut BootProfile, tracker: &mut crate::perf_trace::FrameTracker) -> Result<()> {
        if self.process.suspended() {
            if self.world.signals.borrow().get(&self.process.pid).is_some_and(|queue| queue.iter().any(|&(_, sig)| sig == 9)) {
                self.terminate_by_signal(9);
            }
            return Ok(());
        }
        if self.threads.idle {
            let t_sw = bprof.enabled.then(Instant::now);
            self.switch_thread()?;
            if let Some(t) = t_sw { tracker.record_switch(t.elapsed().as_nanos() as u64); }
            if self.threads.idle {
                return Ok(());
            }
        }
        while self.vm.cpu.icount < limit {
            self.handle_signals()?;
            if self.exit_code.is_some() || self.process.suspended() {
                return Ok(());
            }
            let gdb_attached = self.world.gdb_enabled.get()
                && self
                    .world
                    .gdb
                    .borrow()
                    .as_ref()
                    .is_some_and(|g| g.is_attached_pid(self.process.pid));
            let mut gdb_single_step = false;
            let mut gdb_stepped_off_bp = false;
            if gdb_attached {
                let mut gdb_ref = self.world.gdb.borrow_mut();
                if let Some(stub) = gdb_ref.as_mut() {
                    if stub.poll_interrupt() {
                        let action = stub.serve_stop(
                            self.process.pid,
                            self.threads.tid,
                            2,
                            true,
                            &mut self.vm,
                            cancel,
                        )?;
                        if action == crate::gdb_rsp::ResumeAction::Kill {
                            self.exit_code = Some(0);
                            return Ok(());
                        }
                    }
                    gdb_single_step = stub.single_step_pending;
                    let pc = self.vm.cpu.read_pc();
                    gdb_stepped_off_bp = stub.has_breakpoint(pc);
                }
            }
            let start = self.vm.cpu.icount;
            let t_step = bprof.enabled.then(Instant::now);
            let exit = if gdb_stepped_off_bp {
                let bp = self.vm.cpu.read_pc() & !1;
                let _ = self.vm.remove_breakpoint(bp);
                let ex = self.vm.step(1);
                self.vm.add_breakpoint(bp);
                ex
            } else if gdb_single_step {
                self.vm.step(1)
            } else {
                self.vm.step((limit - start).min(100000))
            };
            if let Some(t) = t_step {
                let ns = t.elapsed().as_nanos() as u64;
                bprof.step_ns += ns;
                tracker.record_step(ns);
            }
            self.usage.record(self.threads.tid, self.vm.cpu.icount - start);
            if gdb_attached {
                let hit_bp = matches!(exit, VmExit::Breakpoint)
                    && self
                        .world
                        .gdb
                        .borrow()
                        .as_ref()
                        .is_some_and(|g| g.has_breakpoint(self.vm.cpu.read_pc()));
                let finished_single_step =
                    gdb_single_step && matches!(exit, VmExit::InstructionLimit | VmExit::Breakpoint);
                if hit_bp || finished_single_step {
                    let mut gdb_ref = self.world.gdb.borrow_mut();
                    if let Some(stub) = gdb_ref.as_mut() {
                        let action = stub.serve_stop(
                            self.process.pid,
                            self.threads.tid,
                            5,
                            true,
                            &mut self.vm,
                            cancel,
                        )?;
                        if action == crate::gdb_rsp::ResumeAction::Kill {
                            self.exit_code = Some(0);
                            return Ok(());
                        }
                    }
                    continue;
                }
                if gdb_stepped_off_bp && matches!(exit, VmExit::InstructionLimit) {
                    continue;
                }
            }
            match exit {
                VmExit::Breakpoint if self.program.ends_with("/DataMigrator") && std::env::var_os("ALUMINA_TRACE_MIGRATION_THROW").is_some() => {
                    let pc = self.vm.cpu.read_pc();
                    ensure!(self.vm.remove_breakpoint(pc), "unexpected migration breakpoint at {pc:#x}");
                    let object = reg(&self.vm.cpu, 0);
                    eprintln!("migration throw pc={pc:#x} object={object:#x}");
                    self.trace_stack();
                    continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && (0x51df1000..0x51df9000).contains(&self.vm.cpu.read_pc()) => {
                    let pc = self.vm.cpu.read_pc();
                    let r0 = reg(&self.vm.cpu, 0); let r1 = reg(&self.vm.cpu, 1); let r2 = reg(&self.vm.cpu, 2); let r3 = reg(&self.vm.cpu, 3); let lr = reg(&self.vm.cpu, 14);
                    let f1c = self.u32(r0 + 0x1c).unwrap_or(0);
                    let f28 = self.u32(r0 + 0x28).unwrap_or(0);
                    let b60 = self.read(r0 + 0x60, 1).map(|b| b[0]).unwrap_or(0xff);
                    let b2c = self.read(r0 + 0x2c, 1).map(|b| b[0]).unwrap_or(0xff);
                    let b31 = self.read(r0 + 0x31, 1).map(|b| b[0]).unwrap_or(0xff);
                    let vt = self.u32(r0).unwrap_or(0); let s34 = self.u32(vt + 0x34).unwrap_or(0); let s38 = self.u32(vt + 0x38).unwrap_or(0); let f24 = self.u32(r0 + 0x24).unwrap_or(0); let f18 = self.u32(r0 + 0x18).unwrap_or(0); eprintln!("bb-usblib pc={pc:#x} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x} lr={lr:#x} vt={vt:#x} vt[34]={s34:#x} vt[38]={s38:#x} [+18]={f18:#x} [+1c]={f1c:#x} [+24]={f24:#x} [+28]={f28:#x} [+2c]={b2c:#x} [+31]={b31:#x} [+60]={b60:#x}");
                    let _ = self.vm.remove_breakpoint(pc); self.vm.step(1); self.vm.add_breakpoint(pc); continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_HANDLER").is_some()
                    && (self.pack.build == "9B206" || self.pack.build == "10B329")
                    && [0xa3f84u32, 0xe3be4].contains(&(self.vm.cpu.read_pc() as u32)) =>
                {
                    let pc = self.vm.cpu.read_pc();
                    eprintln!("cc-handler-bp HIT pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} (msgType)", reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2));
                    self.trace_stack();
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
                    continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_HANDLER").is_some()
                    && self.pack.build == "9B206" && self.vm.cpu.read_pc() == 0xa3faa =>
                {
                    let r0 = reg(&self.vm.cpu, 0); let r2 = reg(&self.vm.cpu, 2); let r1 = reg(&self.vm.cpu, 1);
                    let vt = self.u32(r0).unwrap_or(0);
                    let slot = self.u32(vt + 0x30).unwrap_or(0);
                    let inner = self.u32(r0 + 4).unwrap_or(0);
                    let inner_vt = self.u32(inner).unwrap_or(0);
                    // The state machine's self is inner-0x18 (adjustor subs r0,#0x18), so its
                    // [self+0x80]/[self+0x8c]/[self+0x9c]/[self+b1] are inner+0x68/0x74/0x84/0x99.
                    let machine = inner.wrapping_sub(0x18);
                    let state = self.u32(machine + 0x8c).unwrap_or(0);
                    let flag80 = self.u32(machine + 0x80).unwrap_or(0);
                    let f9c = self.u32(machine + 0x9c).unwrap_or(0);
                    let fb1 = self.read(machine + 0xb1, 1).map(|b| b[0]).unwrap_or(0);
                    let raw = (0..8).map(|i| self.u32(machine + 0x68 + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                    eprintln!("cc-handler-state machine={machine:#x} [0x68..0x84]=[{}]", raw.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "));
                    eprintln!("cc-handler-tail pc=0xa3faa self={r0:#x} state={r1} vtable={vt:#x} [vt+0x30]={slot:#x} r2={r2:#x} inner=[self+4]={inner:#x} vt={inner_vt:#x} machine=[0x80]={flag80:#x} [0x8c]={state:#x} [0x9c]={f9c:#x} [0xb1]={fb1:#x}");
                    let _ = self.vm.remove_breakpoint(0xa3faa);
                    self.vm.step(1);
                    self.vm.add_breakpoint(0xa3faa);
                    continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_HANDLER").is_some()
                    && self.pack.build == "9B206" && [0xa352cu32, 0xa3540, 0xa3554].contains(&(self.vm.cpu.read_pc() as u32)) =>
                {
                    let pc = self.vm.cpu.read_pc() as u32; let r0 = reg(&self.vm.cpu, 0); let r1 = reg(&self.vm.cpu, 1); let r2 = reg(&self.vm.cpu, 2);
                    let vt = self.u32(r0).unwrap_or(0);
                    eprintln!("cc-handler-fwd pc={pc:#x} obj={r0:#x} arg={r1} vtable={vt:#x} target={r2:#x}");
                    let _ = self.vm.remove_breakpoint(u64::from(pc));
                    self.vm.step(1);
                    self.vm.add_breakpoint(u64::from(pc));
                    continue;
                }
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_CC_STATE").is_some()
                    && self.pack.build == "9B206" && [0xe7148u32, 0xea46e, 0xea2b0, 0xea1f2, 0xe95d4, 0xe9414, 0xe8e9c, 0xe9404, 0xe8e94, 0x34220c56, 0xe8ae0, 0xe8b22, 0xe8ac6, 0xe8a96, 0x4deb1c, 0x4deb5c, 0x4decac, 0xe770c, 0xe749a, 0x119f9c, 0x11a10c, 0x119f0e, 0x119f5e, 0x119f14, 0x119f4c, 0x119c8e, 0x119c90, 0x118ea6, 0x118eb2, 0x118f1e, 0x118bd0, 0x118bde, 0x117d76, 0x117db8, 0x71402, 0x6f568, 0x6fb44, 0x7145e, 0x7155c, 0x6fb8a, 0x495110, 0x49513c, 0x4db6dc, 0x4db5cc, 0x4db60c, 0x4db61c, 0x11a0c6, 0x11a0d6, 0x11a10c, 0x1bce8c, 0x1bcc00, 0x4d9d64, 0x4d9cc8, 0x1bcc60, 0x1bcd1c, 0x1bccb6, 0x1bccba, 0x1bccd2, 0x1bb744, 0x1bb83c, 0x1bb878, 0x1bb768, 0x1bb76c, 0x1bb4b8, 0x1bd33c, 0x1bd1b0, 0x1bb83c, 0x1bd264, 0x1bcfe0, 0x1bd2ae, 0x1bd2b2, 0x1bd2f0, 0x1bd426, 0x1bb7f2, 0x1bb7f6, 0x1bb7d4, 0x1bb7e0, 0x1bcc62, 0x1bcc94, 0x1bcc98, 0x4da8f8, 0x4da924, 0x4da92e, 0x4da948, 0x4da954, 0x4d90b6, 0x4d90b8, 0x4d910e, 0x4d9126, 0x4d8ed6, 0x4d8f12, 0x4d8f2e, 0x4d8f3c, 0x4d8f4a, 0x4d8f8c, 0x4d900c, 0x357f1944, 0x357f1812, 0x357f1712, 0x357f1872, 0x357f174a, 0x357f176a, 0x4daa7c, 0x4daa84, 0x66260, 0x66296, 0xea49c, 0xea440, 0x11a0ae, 0x49514c, 0x38a348, 0x38a612, 0x11a31c, 0x119cf0, 0x119cf4, 0x119cfa, 0x119f0e, 0x119f14, 0x4d8e74, 0x4d9194, 0x11a398, 0x4bd6ec, 0x4bd954, 0x4b9e00, 0x4b9ee2, 0x4b9efc, 0x4b8ee2, 0x4b7540, 0x4ba1dc, 0x4ba1ec, 0x4ba22c, 0x4a5a34, 0x49b61c, 0x4d65f8, 0x119940, 0x119b68, 0x4954e0, 0x495d10, 0x4bd998, 0x4bdb06, 0x4bc59c, 0x4bc664, 0x4bbfb4, 0x4b8674, 0x4bc6a0, 0x4bd958, 0x4b1d74, 0x4c6c9c, 0x4b1be0, 0x4b1bf8, 0x4b70e2, 0x4bc778, 0x4bc79e, 0x4bc80c, 0x4c923c, 0x4c90ae, 0x4c9646, 0x4c7a88, 0x4bcd60, 0x4b9214, 0x49dda0, 0x4bae26, 0x4bae46, 0x4bae52, 0x4bae64, 0x4baea4, 0x4bb390, 0x4bb440, 0x4bf7f0, 0x49c8b0, 0x4d76fc, 0x4d94a8, 0x4d9502, 0x4d9530, 0x4d9566, 0x4d95c8, 0x4d95d4, 0x4d9660, 0x4bf828, 0x4bf918, 0x4bfa9e, 0x4baece, 0x4baed0, 0x4b8e22].contains(&(self.vm.cpu.read_pc() as u32)) =>
                {
                    let pc = self.vm.cpu.read_pc() as u32; let r0 = reg(&self.vm.cpu, 0); let r1 = reg(&self.vm.cpu, 1);
                    let obj = match pc { 0xea46e | 0xe95d4 => r0, 0xea1f2 => self.u32(r0).unwrap_or(0), _ => r0 };
                    let st = self.u32(obj + 0x8c).unwrap_or(0); let b0 = self.read(obj + 0xb0, 1).map(|b| b[0]).unwrap_or(0);
                    let f80 = self.u32(obj + 0x80).unwrap_or(0); let f7c = self.u32(obj + 0x7c).unwrap_or(0);
                    let reason = if pc == 0xe9414 { self.string(r1).unwrap_or_default() } else { String::new() };
                    let count = self.u32(obj + 0xac).unwrap_or(0);
                    if pc == 0xe9414 || pc == 0xe8e9c { eprintln!("cc-state-bp-caller pc={pc:#x} lr={:#x}", crate::machine::reg(&self.vm.cpu, 14)); self.trace_stack(); }
                    if pc == 0x71402 || pc == 0x6fb44 {
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1);
                        let c = |s: &mut Self, v: u32| -> String { s.read(v, 128).map(|b| String::from_utf8_lossy(&b[..b.iter().position(|&x| x==0).unwrap_or(b.len())]).into_owned()).unwrap_or_default() };
                        if pc == 0x6fb44 {
                            // r0=map, r1=&key(std::string) : print key data and the map's node count via [map+4].. header
                            // GCC COW std::string: obj = {char* p}; p-12 = length, p-4 = capacity/refcount
                            let key_obj = r1v; let data = self.u32(key_obj).unwrap_or(0);
                            let len = if data > 0x1000 { self.u32(data - 12).unwrap_or(0) } else { 0 };
                            let key = if len < 256 && data > 0x1000 { self.read(data, len as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { format!("<data {data:#x} len {len}>") };
                            eprintln!("cc-mapfind pc=0x6fb44 map={r0v:#x} key={key:?} len={len}");
                        }
                        if pc == 0x6fb8a { eprintln!("cc-mapfind-ret pc=0x6fb8a r0={:#x}", reg(&self.vm.cpu, 0)); }
                        if pc == 0x7145e { eprintln!("cc-cfgopen pc=0x7145e failbit(r4)={:#x}", reg(&self.vm.cpu, 4) & 1); }
                        else if pc == 0x7155c { let k = reg(&self.vm.cpu, 0); let v = reg(&self.vm.cpu, 1); eprintln!("cc-cfginsert key_obj={k:#x} val_obj={v:#x}"); }
                        else if pc == 0x71402 { eprintln!("cc-cfgfile pc=0x71402 map={r0v:#x} filename={:?} lr={:#x}", c(self, r1v), reg(&self.vm.cpu, 14)); }
                        else { eprintln!("cc-mapfind pc=0x6fb44 map={r0v:#x} key={:?}", c(self, r1v)); }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x117d76 || pc == 0x117db8 {
                        // libstdc++ std::string: {char* data, size_t len, union{char buf[24]; size_t cap}} — SSO inline at +11 when data==this+11
                        let hexdump = |s: &mut Self, v: u32, n: usize| -> String {
                            s.read(v, n).map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")).unwrap_or_default()
                        };
                        let asc = |s: &mut Self, v: u32, n: usize| -> String {
                            s.read(v, n).map(|b| String::from_utf8_lossy(&b.iter().map(|&x| if (0x20u8..0x7fu8).contains(&x) { x } else { b'.' }).collect::<Vec<u8>>()).into_owned()).unwrap_or_default()
                        };
                        let cstr = |s: &mut Self, v: u32| -> String {
                            // raw 32 bytes then, if the first word looks like a pointer into guest RAM, the C string there
                            let head = s.u32(v).unwrap_or(0);
                            let deref = if head > 0x1000 { format!(" deref={:?}", asc(s, head, 64)) } else { String::new() };
                            format!("raw=[{}] asc={:?}{}", hexdump(s, v, 32), asc(s, v, 32), deref)
                        };
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let r2v = reg(&self.vm.cpu, 2);
                        if pc == 0x117d76 {
                            let fmt = cstr(self, r1v); let tmpl = cstr(self, r2v);
                            eprintln!("cc-fmt pc=0x117d76 singleton={r0v:#x} fmt={fmt:?} template={tmpl:?}");
                        } else {
                            let dict = r0v; let vt = self.u32(dict).unwrap_or(0);
                            eprintln!("cc-dict pc=0x117db8 dict={dict:#x} vt={vt:#x} fmt={:?} tmpl={:?}", cstr(self, r1v), cstr(self, r2v));
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x118bd0 || pc == 0x118bde {
                        // GCC COW std::string: {char* p}; p-12 = length
                        let cow = |s: &mut Self, obj: u32| -> String {
                            let p = s.u32(obj).unwrap_or(0);
                            if p < 0x1000 { return format!("<p={p:#x}>"); }
                            let l = s.u32(p - 12).unwrap_or(0);
                            if l > 512 { return format!("<p={p:#x} len={l}>"); }
                            s.read(p, l as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
                        };
                        let r6 = reg(&self.vm.cpu, 6); let r4 = reg(&self.vm.cpu, 4);
                        let path = cow(self, r6); let tmpl = cow(self, r4);
                        let raw = Vec::<u8>::new(); let len = 0usize; let txt = String::new();
                        let r0v = reg(&self.vm.cpu, 0);
                        eprintln!("cc-devpath pc={pc:#x} path(r6)={path:?} template(r4)={tmpl:?} r0={r0v:#x}");
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x118ea6 || pc == 0x118eb2 || pc == 0x118f1e {
                        let sp = reg(&self.vm.cpu, 13); let r0v = reg(&self.vm.cpu, 0);
                        let path = self.read(sp + 0x14, 128).ok().and_then(|b| b.iter().position(|&x| x == 0).map(|n| String::from_utf8_lossy(&b[..n]).into_owned())).unwrap_or_default();
                        eprintln!("cc-devopen pc={pc:#x} path={path:?} fd(r0)={r0v:#x}");
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x119c8e || pc == 0x119c90 {
                        let this = reg(&self.vm.cpu, 0); let vt = self.u32(this).unwrap_or(0); let m = self.u32(vt + 0x20).unwrap_or(0);
                        let r0v = reg(&self.vm.cpu, 0);
                        eprintln!("cc-vt20 pc={pc:#x} this={this:#x} vt={vt:#x} method={m:#x} ret(r0)={r0v:#x}");
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x1bb744 || pc == 0x1bb83c || pc == 0x1bb878 || pc == 0x1bb768 || pc == 0x1bb76c {
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1);
                        let c = |s: &mut Self, v: u32| -> String { s.read(v, 64).map(|b| String::from_utf8_lossy(&b[..b.iter().position(|&x| x==0).unwrap_or(b.len())]).into_owned()).unwrap_or_default() };
                        let f4c = self.u32(r0v + 0x4c).unwrap_or(0);
                        let r2v = reg(&self.vm.cpu, 2); let r3v = reg(&self.vm.cpu, 3);
                        let mut input = String::new();
                        if pc == 0x1bb768 { for i in 0..4 { if let Ok(w) = self.u32(r1v + 4*i) { input.push_str(&format!("{w:#x} ")); } } }
                        let slot = self.u32(0x5c559c).unwrap_or(0);
                        let slot2 = self.u32(0x5c558c).unwrap_or(0);
                        eprintln!("cc-usbqmi pc={pc:#x} this={r0v:#x} r1={r1v:#x} r2={r2v:#x} r3={r3v:#x} name={:?} [this+0x4c]={f4c:#x} [r1..]={input}createUSBController={slot:#x} exitLowPower={slot2:#x} lr={:#x}", c(self, r1v), reg(&self.vm.cpu, 14));
                        if pc == 0x1bb76c { let obj = self.u32(r0v + 0x4c).unwrap_or(0); eprintln!("cc-usbqmi-created [this+0x4c]={obj:#x} [+8]={:#x} [+0x1c]={:#x}", self.u32(obj + 8).unwrap_or(0), self.u32(obj + 0x1c).unwrap_or(0)); self.dump_fmap("after-create"); }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x1bd33c || pc == 0x1bd1b0 || pc == 0x1bb83c || pc == 0x1bd264 || pc == 0x1bcfe0 || pc == 0x1bd2ae || pc == 0x1bd2b2 || pc == 0x1bd2f0 || pc == 0x1bd426 || pc == 0x1bb7f2 || pc == 0x1bb7f6 || pc == 0x1bb7d4 || pc == 0x1bb7e0 || pc == 0x1bcc62 || pc == 0x1bcc94 || pc == 0x1bcc98 {
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let lr = reg(&self.vm.cpu, 14);
                        let ev = if pc == 0x1bd33c { self.u32(r1v).unwrap_or(0xffffffff) } else { 0xffffffff };
                        let st = self.u32(r0v + 0x108).unwrap_or(0xffffffff); let d4 = self.u32(r0v + 0xd4).unwrap_or(0xffffffff);
                        let fe = self.u32(r0v + 0x74 + 0x0c).ok().and_then(|p| self.u32(p + 0x2c).ok()).unwrap_or(0xffffffff);
                        eprintln!("cc-disp pc={pc:#x} this(r0)={r0v:#x} r1={r1v:#x} event={ev:#x} [this+0x108]={st:#x} [+0xd4]={d4:#x} fatal?={fe:#x} lr={lr:#x}");
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x1bb4b8 {
                        let r0v = reg(&self.vm.cpu, 0);
                        let words: Vec<String> = (0..16).map(|i| self.u32(r0v + 4*i).map(|w| format!("{w:#x}")).unwrap_or_else(|_| "?".into())).collect();
                        eprintln!("cc-usbstruct this(r0)={r0v:#x} [0..0x40]=[{}]", words.join(" "));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x11a31c | 0x119cf0 | 0x119cf4 | 0x119cfa | 0x119f0e | 0x119f14 | 0x11a0ae | 0x4d8e74 | 0x4d9194 | 0x11a398) {
                        // 0x11a31c: vt[+0x10] "next stage" (first stage's starter is whoever calls it);
                        // 0x119cf0: stage calls vt[+0x28](this, &desc); 0x119cf4: ctx = 0x4954a4(&desc) return;
                        // 0x11a398: vt[+0x18] installs a block into [this+0x18].
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let r2v = reg(&self.vm.cpu, 2); let r3v = reg(&self.vm.cpu, 3); let lrv = reg(&self.vm.cpu, 14);
                        let vt = if r0v > 0x1000 { self.u32(r0v).unwrap_or(0) } else { 0 };
                        let mut w = |b: u32, o: u32| self.u32(b.wrapping_add(o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"));
                        let vtf: Vec<String> = if vt > 0x1000 { [0x8u32, 0xc, 0x10, 0x18, 0x20, 0x24, 0x28].iter().map(|o| w(vt, *o)).collect() } else { Vec::new() };
                        let desc: Vec<String> = if pc == 0x119cf0 && r1v > 0x1000 { [0x0u32, 0x4, 0x8, 0xc].iter().map(|o| w(r1v, *o)).collect() } else { Vec::new() };
                        let ctxf: Vec<String> = if pc == 0x119cf4 && r0v > 0x1000 { [0x0u32, 0x4, 0x8, 0xc].iter().map(|o| w(r0v, *o)).collect() } else { Vec::new() };
                        let obj: Vec<String> = if pc == 0x11a398 && r0v > 0x1000 { [0x0u32, 0x4, 0x8, 0xc, 0x10, 0x14, 0x18, 0x1c].iter().map(|o| w(r0v, *o)).collect() } else { Vec::new() };
                        let now = self.world.clock.elapsed().as_millis();
                        eprintln!("cc-stage ms={now} pc={pc:#x} r0={r0v:#x} r1={r1v:#x} r2={r2v:#x} r3={r3v:#x} vt={vt:#x} vt=[{}] desc=[{}] ctx=[{}] obj=[{}] lr={lrv:#x}", vtf.join(" "), desc.join(" "), ctxf.join(" "), obj.join(" "));
                        if pc == 0x11a31c || pc == 0x11a398 { self.trace_stack(); }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x4bd6ec | 0x4bd954 | 0x4b9e00 | 0x4b9ee2 | 0x4b9efc | 0x4b8ee2 | 0x4b7540 | 0x4ba1dc | 0x4ba1ec | 0x4ba22c | 0x4a5a34 | 0x49b61c | 0x4d65f8 | 0x119940 | 0x119b68 | 0x4954e0 | 0x495d10 | 0x4bd998 | 0x4bdb06 | 0x4bc59c | 0x4bc664 | 0x4bbfb4 | 0x4b8674 | 0x4bc6a0 | 0x4bd958 | 0x4b1d74 | 0x4c6c9c | 0x4b1be0 | 0x4b1bf8 | 0x4b70e2 | 0x4bc778 | 0x4bc79e | 0x4bc80c | 0x4c923c | 0x4c90ae | 0x4c9646 | 0x4c7a88 | 0x4bcd60 | 0x4b9214 | 0x49dda0 | 0x4bae26 | 0x4bae46 | 0x4bae52 | 0x4bae64 | 0x4baea4 | 0x4bb390 | 0x4bb440 | 0x4bf7f0 | 0x49c8b0 | 0x4d76fc | 0x4d94a8 | 0x4d9502 | 0x4d9530 | 0x4d9566 | 0x4d95c8 | 0x4d95d4 | 0x4d9660 | 0x4bf828 | 0x4bf918 | 0x4bfa9e | 0x4baece | 0x4baed0 | 0x4b8e22) {
                        // Firmware-stage "first stage" path (read-only dumps): 0x4bd6ec "Querying info at
                        // stage", 0x4b9e00 "Preparing first stage" (+0xc/+0x10/+0x14 member tables),
                        // 0x4b9ee2 power-on result, 0x4b9efc wait argument, 0x4b8ee2 wait result,
                        // 0x4a5a34 "Connecting to Loader" client, 0x49b61c ETLD send, 0x4d65f8 transport,
                        // 0x4ba1dc/0x4ba1ec/0x4ba22c query results, 0x4bd954 getter return,
                        // 0x119940/0x119b68 the stage's log helpers (codes and objects).
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let r2v = reg(&self.vm.cpu, 2); let r3v = reg(&self.vm.cpu, 3); let lrv = reg(&self.vm.cpu, 14);
                        let now = self.world.clock.elapsed().as_millis();
                        let members = if pc == 0x4b9e00 { [(0xcu32, 0x14u32), (0x10, 0x20), (0x14, 0x40)].iter().map(|&(off, _)| (off, self.u32(r0v + off).unwrap_or(0))).collect::<Vec<_>>() } else { Vec::new() };
                        let members = members.iter().map(|&(off, m)| (off, m, self.u32(m).unwrap_or(0))).collect::<Vec<_>>();
                        let fdp = if pc == 0x4d65f8 { self.u32(r0v + 0x18).unwrap_or(0) } else { 0 };
                        let mut words = |b: u32, n: usize| -> String { (0..n).map(|i| self.u32(b.wrapping_add(4 * i as u32)).map(|v| format!("{v:#x}")).unwrap_or_else(|_| "?".into())).collect::<Vec<_>>().join(" ") };
                        let this_words = if pc == 0x4bd6ec || pc == 0x4b9e00 { words(r0v, 24) } else { String::new() };
                        let member_words = members.iter().map(|&(off, _, vt)| (off, if vt > 0x1000 { words(vt, 32) } else { String::new() })).collect::<Vec<_>>();
                        let client_words = if pc == 0x4a5a34 { words(r0v, 6) } else { String::new() };
                        let transport_words = if pc == 0x4d65f8 { words(r0v, 8) } else { String::new() };
                        let fd_words = if fdp > 0x1000 { words(fdp, 4) } else { String::new() };
                        let log_words = if (pc == 0x119940 || pc == 0x119b68) && r1v > 0x1000 { words(r1v, 8) } else { String::new() };
                        let mut stdstr = |b: u32| -> String { match (self.u32(b), self.u32(b + 4)) { (Ok(p), Ok(l)) if l > 0 && l < 256 && p > 0x1000 => format!("{:?}", self.read(p, l as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()), _ => String::new() } };
                        let s28 = if pc == 0x4bd6ec || pc == 0x4b9e00 { stdstr(r0v + 0x28) } else { String::new() };
                        let s2c = if pc == 0x4bd6ec || pc == 0x4b9e00 { stdstr(r0v + 0x2c) } else { String::new() };
                        // The stage log helpers take (self, obj, level). Decode a CFString text, else a
                        // CFError {isa, rc, domain CFString*, code, userInfo}. 0x4954e0 (CFError wrap)
                        // gets r0 = BBU code and r1 = the C string of its name; 0x495d10 maps a code.
                        let obj_text = if (pc == 0x119940 || pc == 0x119b68) && r1v > 0x1000 {
                            let text = match (self.u32(r1v + 8), self.u32(r1v + 12)) { (Ok(q), Ok(l)) if l > 0 && l < 256 && q > 0x1000 => self.read(q, l as usize).map(|x| String::from_utf8_lossy(&x).into_owned()).unwrap_or_default(), _ => String::new() };
                            if !text.is_empty() { text } else {
                                let domain = self.u32(r1v + 8).unwrap_or(0);
                                let dtext = match (self.u32(domain + 8), self.u32(domain + 12)) { (Ok(q), Ok(l)) if l > 0 && l < 256 && q > 0x1000 => self.read(q, l as usize).map(|x| String::from_utf8_lossy(&x).into_owned()).unwrap_or_default(), _ => String::new() };
                                format!("CFError domain={dtext:?} code={:#x}", self.u32(r1v + 0xc).unwrap_or(0))
                            }
                        } else { String::new() };
                        let name_cstr = if pc == 0x4954e0 && r1v > 0x1000 { self.read(r1v, 96).map(|b| String::from_utf8_lossy(&b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())]).into_owned()).unwrap_or_default() } else { String::new() };
                        if pc == 0x4954e0 || pc == 0x495d10 { eprintln!("cc-fs-bbucode pc={pc:#x} code={r0v:#x} name={name_cstr:?} lr={lrv:#x}"); }
                        eprintln!("cc-fs ms={now} pc={pc:#x} r0={r0v:#x} r1={r1v:#x} r2={r2v:#x} r3={r3v:#x} lr={lrv:#x}");
                        if !this_words.is_empty() { eprintln!("cc-fs-obj this=[{this_words}] +0x28={s28:?} +0x2c={s2c:?}"); }
                        for (off, m, vt) in &members { let w = member_words.iter().find(|(o, _)| o == off).map(|(_, w)| w.clone()).unwrap_or_default(); eprintln!("cc-fs-member +{off:#x}={m:#x} vt={vt:#x} vt=[{w}]"); }
                        // BBUFileDataSource("zip file: CFData"): 0x4b1be0 has r0 = CFDataGetLength, r3 = CFDataGetBytePtr;
                        // 0x4b1bf8 has r0 = the data source opened for the "<len>+<ptr>" name (0 = open failed);
                        // 0x4b70e2 has r0 = the handler's open result.
                        if pc == 0x4b1be0 { eprintln!("cc-fs-fwdata len={r0v:#x} ptr={r3v:#x}"); }
                        if pc == 0x4b1bf8 { eprintln!("cc-fs-fwdata source={r0v:#x}"); }
                        if pc == 0x4b70e2 { eprintln!("cc-fs-fwdata handler-open r0={r0v:#x} name={:?}", self.read(r1v, 48).map(|b| String::from_utf8_lossy(&b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())]).into_owned()).unwrap_or_default()); }
                        if pc == 0x4a5a34 { eprintln!("cc-fs-client [{client_words}] arg(r1)={r1v:#x} cb(r2)={r2v:#x}"); }
                        // 0x4c923c "Sending %u Images" (r2 = count), 0x4c90ae the per-image descriptor
                        // (r8: +4 type, +8 name), 0x4c9646 the restore-mode Hello wait, 0x4c7a88 the
                        // Maverick (personalization) protocol start.
                        // 0x49dda0 throws a BBU error (r1 = code) for the ETL layer: lr names the site.
                        if pc == 0x49dda0 { eprintln!("cc-fs-throw code={r1v:#x} arg(r0)={r0v:#x} lr={lrv:#x}"); self.trace_stack(); }
                        // "Preparing Initial stage" after the second stage: transport results and the
                        // provisioning-state checks that follow (0x4bae46 vt[0x74], 0x4b972c, vt[0x90]).
                        // ETL transport binding: 0x4bf7f0 (BBUEURCommunication ready check, r1 = transport),
                        // 0x4d94a8 (device added, r0 = transport): dump the device context the
                        // transport carries (ctx = [transport+0x18]: +0x10 vendor, +0x30 requested
                        // locationID, +0x7c/+0x7e bound PID/VID, +0xd0 selected device, +0x4c flags).
                        if matches!(pc, 0x4bf7f0 | 0x4d94a8 | 0x4d76fc | 0x4d9660) {
                            let transport = if pc == 0x4bf7f0 { r1v } else { r0v };
                            let ctx = self.u32(transport + 0x18).unwrap_or(0);
                            let ctxf: Vec<String> = [0x10u32, 0x30, 0x4c, 0x71, 0x7c, 0x7e, 0xd0].iter().map(|o| self.u32(ctx.wrapping_add(*o)).map(|v| format!("{v:#x}")).unwrap_or_else(|_| "?".into())).collect();
                            eprintln!("cc-fs-tu pc={pc:#x} transport={transport:#x} ctx={ctx:#x} [vendor loc flags valid pid vid selected]=[{}]", ctxf.join(" "));
                        }
                        if matches!(pc, 0x4d9502 | 0x4d9530 | 0x4d9566 | 0x4d95c8 | 0x4d95d4 | 0x49c8b0 | 0x4bf828 | 0x4baed0 | 0x4b8e22) {
                            let r8v = reg(&self.vm.cpu, 8);
                            eprintln!("cc-fs-bind pc={pc:#x} r0={r0v:#x} r1={r1v:#x} r2={r2v:#x} r3={r3v:#x} r8={r8v:#x} lr={lrv:#x}");
                        }
                        if matches!(pc, 0x4bae46 | 0x4bae52 | 0x4bae64) {
                            let obj = self.u32(r0v + 0x38).ok();
                            let p98 = self.u32(r0v + 0x98).ok();
                            eprintln!("cc-fs-initial pc={pc:#x} r0={r0v:#x} [r0+0x38]={obj:?} [r0+0x98]={p98:?}");
                        }
                        if pc == 0x4c90ae {
                            let r8v = reg(&self.vm.cpu, 8);
                            let kind = self.u32(r8v + 4).unwrap_or(0);
                            let namep = self.u32(r8v + 8).unwrap_or(0);
                            let name = self.read(namep, 64).map(|b| String::from_utf8_lossy(&b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())]).into_owned()).unwrap_or_default();
                            eprintln!("cc-fs-image desc(r8)={r8v:#x} type={kind:#x} name={name:?}");
                        }
                        if pc == 0x4d65f8 { eprintln!("cc-fs-transport [{transport_words}] [+0x18]={fdp:#x} [{fd_words}]"); }
                        if pc == 0x119940 || pc == 0x119b68 { eprintln!("cc-fs-log self={r0v:#x} obj={r1v:#x} level={r2v:#x} [{log_words}] str={obj_text:?}"); }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x38a348 | 0x38a612) {
                        // 0x38a348: message handler whose error-code table (0x38a5c0) schedules the
                        // firmware job 0x119c68 for 0xe0114002; 0x38a612 is the table dispatch with r2 = code.
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let r2v = reg(&self.vm.cpu, 2); let r3v = reg(&self.vm.cpu, 3); let lrv = reg(&self.vm.cpu, 14);
                        let mut f = |b: u32, offs: &[u32]| -> Vec<String> {
                            offs.iter().map(|o| self.u32(b.wrapping_add(*o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"))).collect()
                        };
                        let msg = if pc == 0x38a612 { r3v } else { r0v };
                        let mf = if msg < 0x1000 { Vec::new() } else { f(msg, &[0x0, 0x4, 0x8, 0xc, 0x10, 0x14, 0x18, 0x1c, 0x20, 0x24, 0x28, 0x2c]) };
                        eprintln!("cc-bberr pc={pc:#x} r0={r0v:#x} r1={r1v:#x} r2={r2v:#x} r3={r3v:#x} msg={msg:#x} [{}] lr={lrv:#x}", mf.join(" "));
                        if pc == 0x38a348 { self.trace_stack(); }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x66260 | 0x66296 | 0xea49c | 0xea440 | 0x11a0ae | 0x49514c) {
                        // 0x66260: ATCSTextConverter code parser; 0x66296: the 0x7F -> [obj+0xb0]=1 write.
                        // 0xea440/0xea49c: the 7->8 and state-8 handlers. 0x11a0ae: the boot job's
                        // CFRelease of its loader context; 0x49514c: that context's finalize.
                        let sp = reg(&self.vm.cpu, 13);
                        let ctx = if pc == 0x11a0ae { self.u32(sp.wrapping_add(0x28)).unwrap_or(0) } else { reg(&self.vm.cpu, 0) };
                        let mut f = |b: u32, offs: &[u32]| -> Vec<String> {
                            offs.iter().map(|o| self.u32(b.wrapping_add(*o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"))).collect()
                        };
                        let cf = if ctx == 0 { Vec::new() } else { f(ctx, &[0x0, 0x4, 0x8, 0xc]) };
                        let now = self.world.clock.elapsed().as_millis();
                        eprintln!("cc-at-signal ms={now} pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x} ctx={ctx:#x} [{}] lr={:#x}", reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3), cf.join(" "), reg(&self.vm.cpu, 14));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x357f1944 | 0x357f1812 | 0x357f1712 | 0x357f1872 | 0x357f174a | 0x357f176a) {
                        // dsc USBQMIInterface::connectInterface (0x357f1944) and its iterator drains:
                        // 0x357f1812 stores the extra-match count, 0x357f1712 is the terminate-callback
                        // check, 0x357f1872 the processInterface result, 0x357f174a/0x357f176a the disconnect branch.
                        let this = reg(&self.vm.cpu, 5);
                        let mut f = |b: u32, offs: &[u32]| -> Vec<String> {
                            offs.iter().map(|o| self.u32(b.wrapping_add(*o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"))).collect()
                        };
                        let tf = f(this, &[0x8, 0x1c, 0x64]);
                        eprintln!("cc-dsc-conn pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x} this={this:#x} [{}] lr={:#x}", reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3), tf.join(" "), reg(&self.vm.cpu, 14));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x4d8ed6 | 0x4d8f12 | 0x4d8f2e | 0x4d8f3c | 0x4d8f4a | 0x4d8f8c | 0x4d900c) {
                        // ATCS attach 0x4d8e74: table entry = [ctrl+0x20] + idx*0xe8 (idx = [[ctrl+0x24]+0x10]);
                        // +0x2c expected bInterfaceNumber (-1 = any), +0x30 expected locationID (-1 = any); then 0x4d887c, then Open.
                        let sp = reg(&self.vm.cpu, 13); let r0v = reg(&self.vm.cpu, 0); let r10 = reg(&self.vm.cpu, 10); let r11 = reg(&self.vm.cpu, 11); let r6v = reg(&self.vm.cpu, 6); let r4v = reg(&self.vm.cpu, 4);
                        let entry = r10.wrapping_add(r11.wrapping_mul(0xe8));
                        let mut f = |b: u32, offs: &[u32]| -> Vec<String> {
                            offs.iter().map(|o| self.u32(b.wrapping_add(*o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"))).collect()
                        };
                        let ef = f(entry, &[0x0, 0x4, 0x8, 0xc, 0x10, 0x14, 0x18, 0x1c, 0x20, 0x24, 0x28, 0x2c, 0x30, 0x34, 0x38, 0x3c]);
                        let spf = f(sp, &[0x8, 0xc, 0x10, 0x14]);
                        eprintln!("cc-atcs-if3 pc={pc:#x} r0={r0v:#x} r4={r4v:#x} r6={r6v:#x} idx={r11:#x} table={r10:#x} entry={entry:#x} entry=[{}] sp=[{}] lr={:#x}", ef.join(" "), spf.join(" "), reg(&self.vm.cpu, 14));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if matches!(pc, 0x4da8f8 | 0x4da924 | 0x4da92e | 0x4da948 | 0x4da954 | 0x4d90b6 | 0x4d90b8 | 0x4d910e | 0x4d9126) {
                        // ATCS 0x4da828: after QueryInterface for kIOUSBInterfaceInterfaceID. IODestroyPlugInInterface
                        // runs at 0x4da8f8, then [out+0x38] (GetDeviceProduct) and [out+0x34] (GetDeviceVendor)
                        // are read from IOUSBLib's cached fields, gated on the started byte at A+0x60.
                        let sp = reg(&self.vm.cpu, 13); let obj = if pc >= 0x4d9000 { self.u32(sp.wrapping_add(8)).unwrap_or(0) } else { reg(&self.vm.cpu, 4) }; let r0v = reg(&self.vm.cpu, 0);
                        let out = if pc >= 0x4d9000 { self.u32(obj.wrapping_add(0x14)).unwrap_or(0) } else { self.u32(obj + 0x14).unwrap_or(0) };
                        let ppv = self.u32(sp + 0x44).unwrap_or(0);
                        let base = if pc == 0x4da8f8 { ppv } else { out }; let r2v = reg(&self.vm.cpu, 2);
                        let a = if pc == 0x4d90b6 { let o = self.u32(obj.wrapping_add(0x14)).unwrap_or(0); self.u32(o.wrapping_add(4)).unwrap_or(0) } else { self.u32(base.wrapping_add(4)).unwrap_or(0) };
                        let mut f = |b: u32, offs: &[u32]| -> Vec<String> {
                            offs.iter().map(|o| self.u32(b.wrapping_add(*o)).map(|v| format!("{o:#x}:{v:#x}")).unwrap_or_else(|_| format!("{o:#x}:?"))).collect()
                        };
                        let basef = f(base, &[0x0, 0x4, 0x8, 0xc]);
                        let af = f(a, &[0x0, 0x4, 0xc, 0x10, 0x14, 0x18, 0x1c, 0x20, 0x24, 0x28, 0x2c, 0x31, 0x36, 0x38, 0x60]);
                        let ob = f(obj, &[0x8, 0xc]);
                        eprintln!("cc-atcs-if3 pc={pc:#x} r0={r0v:#x} r2={r2v:#x} obj={obj:#x} base={base:#x} A={a:#x} base=[{}] A=[{}] obj=[{}] lr={:#x} sp8={:#x}", basef.join(" "), af.join(" "), ob.join(" "), reg(&self.vm.cpu, 14), self.u32(sp.wrapping_add(8)).unwrap_or(0));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x1bce8c || pc == 0x1bcc00 || pc == 0x4d9d64 || pc == 0x4d9cc8 {
                        let this = reg(&self.vm.cpu, 4);
                        let sp = reg(&self.vm.cpu, 13);
                        let sp = reg(&self.vm.cpu, 13);
                        let (f_d4, f_ec, f_108, f_cc) = (self.u32(this + 0xd4).unwrap_or(0), self.u32(this + 0xec).unwrap_or(0), self.u32(this + 0x108).unwrap_or(0), self.u32(this + 0xcc).unwrap_or(0));
                        let (s8, s_c) = (self.u32(sp + 8).unwrap_or(0), self.u32(sp + 0xc).unwrap_or(0));
                        let (r0v, lr) = (reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 14));
                        eprintln!("cc-atcs pc={pc:#x} this(r0)={r0v:#x} r4={this:#x} lr={lr:#x} [+0xd4]={f_d4:#x} [+0xec]={f_ec:#x} [+0x108]={f_108:#x} [+0xcc]={f_cc:#x} [sp+8]={s8:#x} [sp+0xc]={s_c:#x}");
                        if pc == 0x4d9cc8 { self.dump_fmap("at-open"); }
                        self.trace_stack();
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x11a0c6 || pc == 0x11a0d6 || pc == 0x11a10c {
                        let r6 = reg(&self.vm.cpu, 6); let vt = self.u32(r6).unwrap_or(0); let vt24 = self.u32(vt + 0x24).unwrap_or(0);
                        eprintln!("cc-exit pc={pc:#x} r6(this)={r6:#x} vt24={vt24:#x} r11={:#x} r4={:#x} r10={:#x} [sp+0x20]={:#x} r0={:#x}", reg(&self.vm.cpu, 11), reg(&self.vm.cpu, 4), reg(&self.vm.cpu, 10), self.u32(reg(&self.vm.cpu, 13) + 0x20).unwrap_or(0), reg(&self.vm.cpu, 0));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x4db60c || pc == 0x4db61c {
                        // CFDictionaryCreate(alloc, keys=r1, values=r2, count=r3, cb) / CreateCopy(alloc, other=r1)
                        let keys = reg(&self.vm.cpu, 1); let count = reg(&self.vm.cpu, 3) as usize;
                        let mut names = Vec::new();
                        if pc == 0x4db60c && count < 32 {
                            for n in 0..count {
                                let k = self.u32(keys + 4 * n as u32).unwrap_or(0);
                                let kp = self.u32(k + 8).unwrap_or(0); let kl = self.u32(k + 12).unwrap_or(0);
                                if kl > 0 && kl < 48 && kp > 0x1000 { if let Ok(kb) = self.read(kp, kl as usize) { names.push(String::from_utf8_lossy(&kb).into_owned()); } }
                            }
                        } else if pc == 0x4db61c {
                            names.push(format!("<copy of dict {keys:#x} count={}>", self.u32(keys + 8).unwrap_or(0)));
                        }
                        if names.iter().any(|k| k == "firmwareData" || k == "DebugArgs" || k == "BootMode" || k == "queryInfo") {
                            eprintln!("cc-dictcreate keys={names:?} lr={:#x}", reg(&self.vm.cpu, 14));
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x4db6dc || pc == 0x4db5cc {
                        // CFDictionarySetValue(theDict=r0, key=r1, value=r2): only the startup-table keys
                        let key = reg(&self.vm.cpu, 1); let val = reg(&self.vm.cpu, 2);
                        let kp = self.u32(key + 8).unwrap_or(0); let kl = self.u32(key + 12).unwrap_or(0);
                        if kl > 0 && kl < 48 && kp > 0x1000 {
                            if let Ok(kb) = self.read(kp, kl as usize) {
                                let ks = String::from_utf8_lossy(&kb).into_owned();
                                if ["queryInfo", "firmwareData", "DebugArgs", "EraseEFS", "BootMode", "DisallowFusiing", "performNextStage"].iter().any(|k| ks == *k) {
                                    let visa = self.u32(val).unwrap_or(0);
                                    eprintln!("cc-dictset key={ks:?} value={val:#x} visa={visa:#x} lr={:#x} dict={:#x}", reg(&self.vm.cpu, 14), reg(&self.vm.cpu, 0));
                                }
                            }
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x495110 || pc == 0x49513c {
                        // lookup(table=r0, key=r1): dump the table object, its inner object and the method it will call
                        let tbl = reg(&self.vm.cpu, 0); let key = reg(&self.vm.cpu, 1);
                        let vt = self.u32(tbl).unwrap_or(0); let inner = self.u32(tbl + 8).unwrap_or(0);
                        let ivt = self.u32(inner).unwrap_or(0); let m10 = self.u32(ivt + 0x10).unwrap_or(0);
                        let w = (0..8).map(|i| self.u32(tbl + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                        let iw = (0..8).map(|i| self.u32(inner + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                        let kptr = self.u32(key + 8).unwrap_or(0); let klen = self.u32(key + 12).unwrap_or(0);
                        let ktxt = if klen < 64 { self.read(kptr, klen as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { String::new() };
                        eprintln!("cc-qtable pc={pc:#x} table={tbl:#x} words=[{}] vt={vt:#x} inner={inner:#x} iwords=[{}] ivt={ivt:#x} method10={m10:#x} key={key:?}", w.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "), iw.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
                        if pc == 0x495110 {
                            let vts = (0..16).map(|k| self.u32(vt + 4 * k).unwrap_or(0)).collect::<Vec<_>>();
                            let ivts = (0..16).map(|k| self.u32(ivt + 4 * k).unwrap_or(0)).collect::<Vec<_>>();
                            eprintln!("cc-qtable-vt table.vt=[{}] inner.vt=[{}]", vts.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "), ivts.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
                            // dump inner object bytes 0..0x40 as words
                            let iw2 = (0..16).map(|k| self.u32(inner + 4 * k).unwrap_or(0)).collect::<Vec<_>>();
                            eprintln!("cc-qtable-inner inner=[{}]", iw2.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
                        }
                        if pc == 0x495110 && inner > 0x1000 {
                            let buckets = self.u32(inner + 0xc).unwrap_or(0);
                            let bw = (0..40).map(|k| self.u32(buckets + 4 * k).unwrap_or(0)).collect::<Vec<_>>();
                            eprintln!("cc-qtable-buckets inner={inner:#x} count={} buckets={buckets:#x} [{}]", self.u32(inner + 8).unwrap_or(0), bw.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
                            for (k, &w) in bw.iter().enumerate() {
                                if w < 0x1000 { continue; }
                                if let (Ok(ptr), Ok(len)) = (self.u32(w + 8), self.u32(w + 12)) {
                                    if len > 0 && len < 64 && ptr > 0x1000 {
                                        if let Ok(b) = self.read(ptr, len as usize) { if let Ok(t) = std::str::from_utf8(&b) { eprintln!("cc-qtable-key[{k}] {w:#x} = {t:?}"); } }
                                    }
                                }
                            }
                        }
                            let buckets = self.u32(inner + 0xc).unwrap_or(0); if let Ok(keys_arr) = self.u32(buckets + 0x1c) { if let Ok(vals_arr) = self.u32(buckets + 0x20) {
                                for n in 0..6 {
                                    let k = self.u32(keys_arr + 4 * n).unwrap_or(0); let v = self.u32(vals_arr + 4 * n).unwrap_or(0);
                                    let ks = if k > 0x1000 { self.u32(k + 8).ok().zip(self.u32(k + 12).ok()).and_then(|(p, l)| if l < 64 { self.read(p, l as usize).ok().map(|b| String::from_utf8_lossy(&b).into_owned()) } else { None }).unwrap_or_default() } else { String::new() };
                                    let isa = self.u32(v).unwrap_or(0);
                                    let vt = self.read(v + 8, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
                                    eprintln!("cc-qtable-entry[{n}] key={ks:?} value={v:#x} isa={isa:#x} [+8]={vt:#x}");
                                }
                            } }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x119f0e || pc == 0x119f5e || pc == 0x119f14 || pc == 0x119f4c {
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let sp = reg(&self.vm.cpu, 13);
                        let tbl = self.u32(sp + 0x28).unwrap_or(0); let o5c = self.u32(sp + 0x5c).unwrap_or(0); let o60 = self.u32(sp + 0x60).unwrap_or(0);
                        let now = self.world.clock.elapsed().as_millis();
                        eprintln!("cc-lookup ms={now} pc={pc:#x} r0(table)={r0v:#x} r1(key)={r1v:#x} [sp+0x28]={tbl:#x} [sp+0x5c]={o5c:#x} [sp+0x60]={o60:#x}");
                        if pc == 0x119f0e {
                            let cf = |s: &mut Self, v: u32| -> String {
                                let ptr = s.u32(v + 8).unwrap_or(0); let len = s.u32(v + 12).unwrap_or(0);
                                if len > 0 && len < 64 && ptr > 0x1000 { s.read(ptr, len as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { format!("<not CFString ptr={ptr:#x} len={len}>") }
                            };
                            eprintln!("cc-lookup-key r8key={:?} r5={:#x}", cf(self, r1v), reg(&self.vm.cpu, 5));
                            if (pc == 0x119f14 || pc == 0x119f4c) && o5c > 0x1000 && o60 > 0x1000 {
                                let cfstr_isa = self.u32(0x5dcb40).unwrap_or(0);
                                let dict = self.u32(sp + 0x24).unwrap_or(0); let dict_isa = if dict > 0x1000 { self.u32(dict).unwrap_or(0) } else { 0 };
                                for (name, o) in [("[sp+0x5c]", o5c), ("[sp+0x60]", o60)] {
                                    let isa = self.u32(o).unwrap_or(0);
                                    let kind = if isa == cfstr_isa { "CFString" } else if isa == dict_isa { "CFDictionary" } else { "other" };
                                    let p = self.u32(o + 8).unwrap_or(0); let l = self.u32(o + 12).unwrap_or(0);
                                    let cf = if l > 0 && l < 256 && p > 0x1000 { self.read(p, l as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { String::new() };
                                    let sp_ = self.u32(o).unwrap_or(0); let sl = self.u32(o + 4).unwrap_or(0);
                                    let ss = if sl < 256 && sp_ > 0x1000 { self.read(sp_, sl as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { String::new() };
                                    eprintln!("cc-lookup-obj {name}={o:#x} kind={kind} isa={isa:#x} [{}] cfstr={cf:?} stdstr={ss:?}", (0..8).map(|i| self.u32(o + 4 * i).map(|v| format!("{v:#x}")).unwrap_or_else(|_| "?".into())).collect::<Vec<_>>().join(" "));
                                }
                            }
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x119f9c || pc == 0x11a10c {
                        let r0v = reg(&self.vm.cpu, 0); let r1v = reg(&self.vm.cpu, 1); let r11v = reg(&self.vm.cpu, 11);
                        let cf = |v: u32, s: &mut Self| -> String {
                            // CFString {isa, flags, ptr, len}
                            match (s.u32(v + 4), s.u32(v + 8), s.u32(v + 12)) {
                                (Ok(fl), Ok(ptr), Ok(ln)) if ln < 256 && ptr > 0x1000 => {
                                    if fl & 0x10 != 0 { s.read(ptr, ln as usize * 2).map(|b| String::from_utf8_lossy(&b.iter().flat_map(|&x| if x == 0 { Vec::new() } else { vec![x] }).collect::<Vec<u8>>()).into_owned()).unwrap_or_default() }
                                    else { s.read(ptr, ln as usize).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() }
                                }
                                _ => format!("<not a CFString: {v:#x}>"),
                            }
                        };
                        if pc == 0x119f9c {
                            let key = cf(r1v, self);
                            eprintln!("cc-argdict pc=0x119f9c dict={r0v:#x} key={r1v:#x} key={key:?}");
                        } else {
                            let b44 = self.read(reg(&self.vm.cpu, 13) + 0x44, 1).map(|b| b[0]).unwrap_or(0xff);
                            eprintln!("cc-argbyte pc=0x11a10c r11={r11v:#x} [sp+0x44]={b44:#x}");
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0xe749a {
                        // the custom block dispatch: r0=[obj+0x104] object, r1=queue, r2=&block(invoke=0xe770d), r3=1
                        let r2v = reg(&self.vm.cpu, 2); let r3v = reg(&self.vm.cpu, 3); let r4v = reg(&self.vm.cpu, 0); let r5v = reg(&self.vm.cpu, 1);
                        let vt = self.u32(r4v).unwrap_or(0); let m = self.u32(vt + 0x10).unwrap_or(0);
                        let inv = self.u32(r2v + 0xc).unwrap_or(0); let cap = self.u32(r2v + 0x14).unwrap_or(0);
                        eprintln!("cc-custom-dispatch pc=0xe749a obj104={r4v:#x} vt={vt:#x} method={m:#x} queue={r5v:#x} block={r2v:#x} invoke={inv:#x} capture={cap:#x} r3={r3v:#x}");
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0xe770c {
                        eprintln!("cc-predicate pc=0xe770c this={r0:#x} arg(r1)={r1:#x} r2={:#x} r3={:#x} lr={:#x}", reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3), reg(&self.vm.cpu, 14));
                        self.trace_stack();
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x4deb1c || pc == 0x4deb5c || pc == 0x4decac {
                        // dispatch_async/sync(queue=r0, block=r1); dispatch_group_async(group=r0, queue=r1, block=r2)
                        let blk = if pc == 0x4deb5c { reg(&self.vm.cpu, 2) } else { r1 };
                        let invoke = self.u32(blk + 0xc).unwrap_or(0);
                        if invoke == 0xe9405 || invoke == 0xec6f5 || invoke == 0xe770d {
                            eprintln!("cc-dispatch api={pc:#x} block={blk:#x} invoke={invoke:#x} flags={:#x} lr={:#x}", self.u32(blk + 4).unwrap_or(0), reg(&self.vm.cpu, 14));
                            self.trace_stack();
                        }
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0xe8ae0 || pc == 0xe8b22 || pc == 0xe8ac6 || pc == 0xe8a96 {
                        eprintln!("cc-path pc={pc:#x} r0={r0:#x} r1={r1:#x} [0x8c]={st:#x} r0ret/pending={:#x}", reg(&self.vm.cpu, 0));
                        let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue;
                    }
                    if pc == 0x34220c56 || pc == 0xe9404 || pc == 0xe8e94 {
                        // dispatch_call_block_and_release: r4=block, r1=invoke (the thunks adjust r0 then b.w 0xe8e9c)
                        let r4 = reg(&self.vm.cpu, 4);
                        let desc = self.u32(r4 + 0x10).unwrap_or(0);
                        let dsc = (0..4).map(|i| self.u32(desc + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                        if r1 == 0xe9405 || r1 == 0xe8e95 || r1 == 0xe770d {
                            self.trace_stack();
                            let bw = (0..8).map(|i| self.u32(r4 + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                            eprintln!("cc-block-flags invoke={r1:#x} flags={:#x} {}", self.u32(r4 + 4).unwrap_or(0), if self.u32(r4 + 4).unwrap_or(0) & 0x02000000 != 0 { "OUTER-wrapper(HAS_COPY_DISPOSE)" } else { "inner" });
                            let dw = (0..8).map(|i| self.u32(desc + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                            eprintln!("cc-block-raw block=[{}] desc=[{}]", bw.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "), dw.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "));
                        }
                        eprintln!("cc-block-dispatch pc={pc:#x} r0={r0:#x} r1={r1:#x} r4(block)={r4:#x} [block+0xc]={:#x} [block+0x14]={:#x} desc={desc:#x}:[{}]", self.u32(r4 + 0xc).unwrap_or(0), self.u32(r4 + 0x14).unwrap_or(0), dsc.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "));
                        if pc == 0x34220c56 { let _ = self.vm.remove_breakpoint(u64::from(pc)); self.vm.step(1); self.vm.add_breakpoint(u64::from(pc)); continue; }
                    }
                    if pc == 0xe8e9c {
                        // iOS 5 Block_layout: isa(+0) flags(+4) reserved(+8) invoke(+0xc) descriptor(+0x10);
                        // descriptor: reserved(+0) size(+4). Captured variables follow the header at +0x14.
                        let blk = r0; let invoke = self.u32(blk + 0xc).unwrap_or(0); let desc = self.u32(blk + 0x10).unwrap_or(0); let size = self.u32(desc + 4).unwrap_or(0);
                        let n = ((size.saturating_sub(0x14)) / 4).min(8) as usize;
                        let caps = (0..n).map(|i| self.u32(blk + 0x14 + 4 * i as u32).unwrap_or(0)).collect::<Vec<_>>();
                        eprintln!("cc-block pc=0xe8e9c block={blk:#x} flags={:#x} invoke={invoke:#x} size={size:#x} captures=[{}]", self.u32(blk + 4).unwrap_or(0), caps.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "));
                        let _ = caps.iter().take(4).filter(|&&w| w >= 0x1000).map(|&w| { let vt = self.u32(w).unwrap_or(0); eprintln!("cc-block   capture {w:#x}: [0]={vt:#x}"); vt });
                    }
                    let now = self.world.clock.elapsed().as_millis(); eprintln!("cc-state-bp ms={now} pc={pc:#x} obj={obj:#x} r1={r1:#x} [0x8c]={st:#x} [0xb0]={b0:#x} [0x80]={f80:#x} [0x7c]={f7c:#x} [0xac]={count}{reason}", reason = if reason.is_empty() { String::new() } else { format!(" reason={reason:?}") });
                    let _ = self.vm.remove_breakpoint(u64::from(pc));
                    self.vm.step(1);
                    self.vm.add_breakpoint(u64::from(pc));
                    continue;
                }
                VmExit::Breakpoint if self.program == "/sbin/launchd"
                    && std::env::var_os("ALUMINA_TRACE_LAUNCHD").is_some()
                    && launchd_keepalive_table().iter().any(|(addr, _)| u64::from(*addr) == self.vm.cpu.read_pc()) =>
                {
                    let pc = self.vm.cpu.read_pc();
                    let which = launchd_keepalive_table().iter().find(|(addr, _)| u64::from(*addr) == pc).map(|(_, name)| *name);
                    let job = reg(&self.vm.cpu, 4);
                    let label = if job != 0 { self.string(job + 428).unwrap_or_default() } else { String::new() };
                    let f184 = self.u32(job + 0x184).unwrap_or(0);
                    let f188 = self.u32(job + 0x188).unwrap_or(0);
                    let bootstrap = self.u32(job + 0xd8).unwrap_or(0);
                    let g220 = self.read(bootstrap + 0x220, 1).map(|b| b[0]).unwrap_or(0);
                    let c218 = self.u32(bootstrap + 0x218).unwrap_or(0);
                    eprintln!("launchd-bp {which:?} job={label:?} f184={f184:#x}(RAL={} OD={}) f188={f188:#x} global_on_demand={} on_demand_count={c218}", (f184 >> 15) & 1, (f184 >> 1) & 1, g220 & 1);
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
                    continue;
                }
                VmExit::Breakpoint if self.program == "/Applications/Setup.app/Setup"
                    && std::env::var_os("ALUMINA_TRACE_SETUP_THROW").is_some()
                    && setup_path_table(&self.pack.build).iter().any(|(addr, _)| u64::from(*addr) == self.vm.cpu.read_pc()) =>
                {
                    // Entry breakpoints: log the arguments, then let the
                    // method run and stop at its return to log the result.
                    let pc = self.vm.cpu.read_pc();
                    let Some(which) = setup_path_table(&self.pack.build).iter().find(|(addr, _)| u64::from(*addr) == pc).map(|(_, name)| *name) else { continue };
                    let lr = reg(&self.vm.cpu, 14);
                    let args = [reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3)];
                    if which.starts_with("liblaunch.") || which.starts_with("libxpc.") || which.starts_with("foundation.") {
                        // Shared-cache probe: log registers (r0 = name pointer where relevant) and keep going.
                        let name = if which.contains("look_up") || which.contains("create_mach_service") {
                            let np = if which.contains("look_up3") { args[1] } else { args[1] };
                            self.string(np).unwrap_or_default()
                        } else { String::new() };
                        eprintln!("setup-path at {which:?} pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} name={name:?} lr={:#x}", args[0], args[1], args[2], lr);
                        let _ = self.vm.remove_breakpoint(pc);
                        self.vm.step(1);
                        self.vm.add_breakpoint(pc);
                        continue;
                    }
                    if which.starts_with("createNav.") || which == "restoreInfo.call" {
                        // Mid-function probe: log registers and keep going.
                        eprintln!("setup-path at {which:?} pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} r4={:#x} r6={:#x}", args[0], args[1], args[2], reg(&self.vm.cpu, 4), reg(&self.vm.cpu, 6));
                        let _ = self.vm.remove_breakpoint(pc);
                        self.vm.step(1);
                        self.vm.add_breakpoint(pc);
                        continue;
                    }
                    eprintln!("setup-path enter {which:?} pc={pc:#x} lr={lr:#x} args={args:08x?}");
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.add_breakpoint(u64::from(lr & !1));
                    self.setup_returns.push((lr & !1, which, pc as u32));
                    continue;
                }
                VmExit::Breakpoint if self.program == "/Applications/Setup.app/Setup"
                    && std::env::var_os("ALUMINA_TRACE_SETUP_THROW").is_some()
                    && self.setup_returns.iter().any(|(ret, _, _)| u64::from(*ret) == self.vm.cpu.read_pc()) =>
                {
                    let pc = self.vm.cpu.read_pc();
                    let index = self.setup_returns.iter().position(|(ret, _, _)| u64::from(*ret) == pc).unwrap();
                    let (ret, which, entry) = self.setup_returns.remove(index);
                    let _ = self.vm.remove_breakpoint(u64::from(ret));
                    self.vm.add_breakpoint(u64::from(entry));
                    eprintln!("setup-path return {which:?} r0={:#x} r1={:#x}", reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1));
                    continue;
                }
                VmExit::Breakpoint if self.program == "/Applications/Setup.app/Setup" && std::env::var_os("ALUMINA_TRACE_SETUP_THROW").is_some() => {
                    let pc = self.vm.cpu.read_pc();
                    let which = setup_throw_table(&self.pack.build)
                        .iter()
                        .find(|(addr, _)| u64::from(*addr) == pc)
                        .map(|(_, name)| *name);
                    let mut regs = [0u32; 16];
                    for (i, slot) in regs.iter_mut().enumerate() {
                        *slot = reg(&self.vm.cpu, i);
                    }
                    eprintln!("setup-throw hit {which:?} pc={pc:#x} regs={regs:08x?}");
                    if which == Some("cxa_throw") {
                        // Itanium ABI: r0 = exception object, r1 = std::type_info*,
                        // r2 = destructor. The mangled name pointer is the
                        // word after the type_info vtable pointer.
                        let type_name = self
                            .u32(regs[1].wrapping_add(4))
                            .ok()
                            .filter(|name| *name != 0)
                            .and_then(|name| self.string(name).ok())
                            .unwrap_or_default();
                        eprintln!("setup-throw type={type_name:?} object={:#x}", regs[0]);
                    }
                    self.trace_stack();
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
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
                VmExit::Breakpoint if self.program.ends_with("/CommCenter") && (std::env::var_os("ALUMINA_TRACE_CC_ATCS").is_some() || std::env::var_os("ALUMINA_TRACE_CC_NAS").is_some()) && commcenter_atcs_table(&self.pack.build).iter().any(|(addr, _)| u64::from(*addr) == self.vm.cpu.read_pc()) => {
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
                    if !name.starts_with("qmux_") && !name.starts_with("atcs_") {
                        let lr = reg(&self.vm.cpu, 14);
                        let a0 = self.read(r0, if name == "nas_ss_parse_tlv" || name == "nas_ss_inputs_ready" { 64 } else { 16 }).ok();
                        let a1 = self.read(r1, if name == "nas_ss_parse_tlv" { 48 } else { 16 }).ok();
                        let sp = reg(&self.vm.cpu, 13);
                        let stack = self.read(sp, 0x20).ok();
                        if name == "nas_ss_after_rssilist" {
                            eprintln!("ss-req {:02x?}", self.read(sp + 0xb0, 0x30).ok());
                            // sp+0xcc = shared_ptr<Inputs> {ptr, ctrl}; follow ptr and dump Inputs
                            let ip = self.read(sp + 0xcc, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let ctrl = self.read(sp + 0xd0, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            eprintln!("ss-inputs ptr={ip:#x} {:02x?} ctrl={ctrl:#x} {:02x?}", self.read(ip, 0x20).ok(), self.read(ctrl, 0x10).ok());
                        }
                        if name == "nas_ss_vec_returned" {
                            let frame = self.read(sp, 0x20).ok();
                            // sp+8 is the temporary vector {begin,end,cap} in 0x416394; dump its first item
                            let begin = frame.as_ref().and_then(|f| f.get(8..12)).and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let req = frame.as_ref().and_then(|f| f.get(4..8)).and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            eprintln!("ss-vec r0={r0:#x} begin={begin:#x} item={:02x?} req={req:#x} req+0..0x20={:02x?}", self.read(begin, 12).ok(), self.read(req, 0x20).ok());
                        }
                        if name == "nas_ss_gate_passed" || name == "nas_ss_gate_skipped" { eprintln!("ss-gate {name} r0={r0:#x} r1={r1:#x}"); }
                        if name.ends_with("_603") && name.starts_with("reg_") { eprintln!("ss-reg603 {name} r0={r0:#x} vt={:#x}", self.read(r0, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0)); }
                        if name == "ss_model_dispatch" { eprintln!("ss-dispatch mgr={:#x} d3={:#x} list={:02x?}", reg(&self.vm.cpu, 6), self.read(reg(&self.vm.cpu, 6) + 0xd3, 1).ok().map(|v| v[0]).unwrap_or(0), self.read(reg(&self.vm.cpu, 6) + 0x38, 8).ok()); }
                        if name == "ss_ctrl_block" {
                            let cap = self.read(r0 + 0x14, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let p4 = self.read(cap + 4, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let pc = self.read(cap + 0xc, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            eprintln!("ss-block cap={cap:#x} [0..0x10]={:02x?} +4={p4:#x}->{:02x?} +0xc={pc:#x}->{:02x?} type={r1} value={:02x?}", self.read(cap, 0x10).ok(), self.read(p4, 0x24).ok(), self.read(pc, 0x18).ok(), self.read(reg(&self.vm.cpu, 13), 0x20).ok());
                        }
                        if name.starts_with("ss_ctrl_") && name != "ss_ctrl_block" { eprintln!("ss-ctrl {name} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x}"); }
                        if name == "ss_signal_slots" { eprintln!("ss-slots slots={:#x} signal={:#x} first={:02x?}", reg(&self.vm.cpu, 4), r0, self.read(reg(&self.vm.cpu, 4), 24).ok()); }
                        if name == "nas_ss_emit" {
                            let ip = self.read(sp + 0x1c, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            eprintln!("ss-emit inputs={ip:#x} {:02x?}", self.read(ip, 0x20).ok());
                        }
                        if name == "nas_ss_before_free" {
                            let frame = self.read(sp, 0x20).ok();
                            let pp = frame.as_ref().and_then(|f| f.get(0x18..0x1c)).and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let p = self.read(pp, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            let req = frame.as_ref().and_then(|f| f.get(4..8)).and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0);
                            eprintln!("ss-free sp18={pp:#x} *sp18={p:#x} req={req:#x} req+0x18={:#x}", self.read(req + 0x18, 4).ok().and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_le_bytes).unwrap_or(0));
                        }
                        eprintln!(
                            "cc-nas guest_ms={} tid={} {name} r0={r0:#x} r1={r1:#x} r2={r2:#x} r3={r3:#x} lr={lr:#x} r4={:#x} r5={:#x} r6={:#x} r7={:#x} [r0]={a0:02x?} [r1]={a1:02x?} [sp]={stack:02x?}",
                            self.world.clock.elapsed().as_millis(), self.threads.tid, reg(&self.vm.cpu, 4), reg(&self.vm.cpu, 5), reg(&self.vm.cpu, 6), reg(&self.vm.cpu, 7),
                        );
                        let _ = self.vm.remove_breakpoint(pc);
                        self.vm.step(1);
                        self.vm.add_breakpoint(pc);
                        continue;
                    }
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
                VmExit::Breakpoint if self.program.ends_with("/SpringBoard") && std::env::var_os("ALUMINA_TRACE_SB_PC").is_some()
                    && springboard_pc_table(&self.pack.build).iter().any(|(addr, _)| u64::from(*addr) == self.vm.cpu.read_pc()) =>
                {
                    let pc = self.vm.cpu.read_pc();
                    let name = springboard_pc_table(&self.pack.build)
                        .iter().find(|(addr, _)| u64::from(*addr) == pc).map(|(_, name)| *name).unwrap_or("?");
                    let r0 = reg(&self.vm.cpu, 0);
                    let ivars = self.read(r0, 0x30).ok();
                    eprintln!(
                        "sb-trace guest_ms={} tid={} {name} r0={r0:#x} lr={:#x} r1={:#x} r2={:#x} ivars={ivars:02x?}",
                        self.world.clock.elapsed().as_millis(), self.threads.tid,
                        reg(&self.vm.cpu, 14), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2),
                    );
                    let _ = self.vm.remove_breakpoint(pc);
                    self.vm.step(1);
                    self.vm.add_breakpoint(pc);
                    continue;
                }
                VmExit::Breakpoint if Machine::ad_hoc_breakpoints().iter().any(|(suffix, addrs)| self.program.ends_with(suffix.as_str()) && addrs.contains(&(self.vm.cpu.read_pc() as u32 & !1))) => {
                    let pc = self.vm.cpu.read_pc() as u32;
                    eprintln!(
                        "bp program={} tid={} pc={pc:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x} lr={:#x} sp={:#x} guest_ms={}",
                        self.program, self.threads.tid,
                        reg(&self.vm.cpu, 0), reg(&self.vm.cpu, 1), reg(&self.vm.cpu, 2), reg(&self.vm.cpu, 3),
                        reg(&self.vm.cpu, 14), reg(&self.vm.cpu, 13),
                        self.world.clock.elapsed().as_millis(),
                    );
                    // ALUMINA_BP_STACK=1: also print the guest call stack at each hit.
                    if std::env::var_os("ALUMINA_BP_STACK").is_some() {
                        self.trace_stack();
                    }
                    // ALUMINA_BP_DUMP=<reg>[:<offset>]: also print 16 bytes read through that
                    // register, starting <offset> bytes into it (default 0).
                    if let Ok(reg_no) = std::env::var("ALUMINA_BP_DUMP")
                        && reg_no.split(':').next().is_some_and(|r| r.parse::<usize>().is_ok())
                    {
                        let (register, skip) = match reg_no.split_once(':') {
                            Some((register, off)) => (register, off.parse::<usize>().unwrap_or(0)),
                            None => (reg_no.as_str(), 0),
                        };
                        let value = reg(&self.vm.cpu, register.parse::<usize>().unwrap_or(0)).wrapping_add(skip as u32);
                        match self.read(u32::try_from(value).unwrap_or(0), 16) {
                            Ok(bytes) => eprintln!(
                                "bp-dump r{reg_no}={value:#x} -> {}",
                                bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
                            ),
                            Err(e) => eprintln!("bp-dump r{reg_no}={value:#x} -> unreadable ({e})"),
                        }
                    }
                    // The PC still sits on the breakpoint: step over the instruction
                    // with it removed, then re-arm it for the next visit.
                    self.vm.remove_breakpoint(u64::from(pc));
                    self.vm.step(1);
                    self.vm.add_breakpoint(u64::from(pc));
                    continue;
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
                        if name.starts_with("loc9_") {
                            self.trace_stack();
                        }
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
                VmExit::InstructionLimit => {
                    let t_sw = bprof.enabled.then(Instant::now);
                    self.switch_thread()?;
                    if let Some(t) = t_sw { tracker.record_switch(t.elapsed().as_nanos() as u64); }
                }
                VmExit::UnhandledException((ExceptionCode::Syscall, 0xfe000001))
                    if {
                        let t_ex = bprof.enabled.then(Instant::now);
                        let ok = self.exclusive()?;
                        if let Some(t) = t_ex { tracker.record_exclusive(t.elapsed().as_nanos() as u64); }
                        ok
                    } => {}
                VmExit::UnhandledException((ExceptionCode::Syscall, _)) => {
                    let ip = reg(&self.vm.cpu, 12);
                    if let Some((slot, export)) = self.gli.slot(self.vm.cpu.read_pc() as u32, ip) {
                        self.vm.cpu.exception = Default::default();
                        let logged = self.stdout.len();
                        let mut gli = std::mem::take(&mut self.gli);
                        let t_gl = bprof.enabled.then(Instant::now);
                        let result = gli.call(self, slot);
                        if let Some(t) = t_gl {
                            let ns = t.elapsed().as_nanos() as u64;
                            bprof.gl_ns += ns;
                            if bprof.env_enabled { *bprof.gl_slots.entry(slot as u32).or_default() += ns; }
                            tracker.record_gl(slot as u32, ns);
                        }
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
                    let t_sys = bprof.enabled.then(Instant::now);
                    self.syscall(id)
                        .with_context(|| format!("syscall {id} at {pc:#010x}"))?;
                    if let Some(t) = t_sys {
                        let ns = t.elapsed().as_nanos() as u64;
                        if id < 0 {
                            bprof.mach_ns += ns;
                        } else if matches!(id, 2 | 59 | 244) {
                            bprof.exec_fork_ns += ns;
                        } else {
                            bprof.bsd_ns += ns;
                        }
                        tracker.record_syscall(id, ns);
                    }
                    if self.stdout.len() > prev
                        && std::env::var_os("ARMV7_TRACE_STATE").is_some()
                        && self.stdout[prev..].windows(6).any(|s| s == b"malloc")
                    {
                        self.trace_stack();
                    }
                    // Read-only probe (unset by default): print the guest call
                    // stack of the write that emitted a given stdout substring,
                    // to attribute a guest log line to its code path.
                    if self.stdout.len() > prev
                        && let Some(needle) = Self::stdout_stack_needle()
                        && self.stdout[prev..].windows(needle.len()).any(|w| w == needle)
                    {
                        eprintln!("stdout-stack program={} tid={} needle={:?} pc={:#x}", self.program, self.threads.tid, String::from_utf8_lossy(needle), self.vm.cpu.read_pc());
                        self.trace_stack();
                    }
                    *calls += 1;
                    if self.threads.yield_now || self.threads.wait.is_some() {
                        let t_sw = bprof.enabled.then(Instant::now);
                        self.switch_thread()?;
                        if let Some(t) = t_sw { tracker.record_switch(t.elapsed().as_nanos() as u64); }
                    }
                    if self.stdout.len() > prev {
                        event(String::from_utf8_lossy(&self.stdout[prev..]).into_owned())
                    }
                    if gdb_single_step && self.exit_code.is_none() {
                        let mut gdb_ref = self.world.gdb.borrow_mut();
                        if let Some(stub) = gdb_ref.as_mut()
                            && stub.is_attached_pid(self.process.pid)
                        {
                            let action = stub.serve_stop(
                                self.process.pid,
                                self.threads.tid,
                                5,
                                true,
                                &mut self.vm,
                                cancel,
                            )?;
                            if action == crate::gdb_rsp::ResumeAction::Kill {
                                self.exit_code = Some(0);
                                return Ok(());
                            }
                        }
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
                        if self.pack.device.is_ice3_baseband()
                            && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                        {
                            let r4 = reg(&self.vm.cpu, 4);
                            let r7 = reg(&self.vm.cpu, 7);
                            let caller = self.u32(r7.wrapping_add(4)).unwrap_or(0);
                            let msg = self.string(r4).unwrap_or_default();
                            eprintln!("ice3-fault r4={r4:#x} r7={r7:#x} caller_lr={caller:#x} msg={msg:?}");
                        }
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
                    ) && {
                        let t_as = bprof.enabled.then(Instant::now);
                        let ok = self.assist_instruction()?;
                        if let Some(t) = t_as { tracker.record_assist(t.elapsed().as_nanos() as u64); }
                        ok
                    }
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

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct RadioLocationPollGate {
    last_polled_at: Option<Instant>,
    last_wifi_gen: u64,
    last_wifi_power: bool,
    last_modem_enabled: bool,
    last_modem_gen: u64,
    last_loc_gen: u64,
}

#[cfg(any(target_os = "macos", test))]
impl RadioLocationPollGate {
    const PERIODIC_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

    #[inline]
    fn should_poll(
        &mut self,
        now: Instant,
        wifi_gen: u64,
        wifi_power: bool,
        modem_enabled: bool,
        modem_gen: u64,
        loc_gen: u64,
        bridge_needs_sync: bool,
    ) -> bool {
        let due = self.last_polled_at.is_none()
            || bridge_needs_sync
            || wifi_gen != self.last_wifi_gen
            || wifi_power != self.last_wifi_power
            || modem_enabled != self.last_modem_enabled
            || modem_gen != self.last_modem_gen
            || loc_gen != self.last_loc_gen
            || self
                .last_polled_at
                .is_some_and(|t| now.saturating_duration_since(t) >= Self::PERIODIC_INTERVAL);
        if due {
            self.last_polled_at = Some(now);
            self.last_wifi_gen = wifi_gen;
            self.last_wifi_power = wifi_power;
            self.last_modem_enabled = modem_enabled;
            self.last_modem_gen = modem_gen;
            self.last_loc_gen = loc_gen;
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_location_poll_gate_coalesces_steady_slices_and_wakes_immediately_on_deltas() {
        let t0 = Instant::now();
        let mut gate = RadioLocationPollGate::default();
        // Initial slice always polls.
        assert!(gate.should_poll(t0, 1, true, true, 10, 100, false));
        // Steady-state slice within 50ms skips all mutexes/clones.
        assert!(!gate.should_poll(
            t0 + std::time::Duration::from_millis(10),
            1, true, true, 10, 100, false
        ));
        // Every individual delta wakes immediately (< 50ms).
        let t1 = t0 + std::time::Duration::from_millis(12);
        assert!(gate.should_poll(t1, 2, true, true, 10, 100, false));
        assert!(!gate.should_poll(t1 + std::time::Duration::from_millis(5), 2, true, true, 10, 100, false));
        assert!(gate.should_poll(t1 + std::time::Duration::from_millis(6), 2, false, true, 10, 100, false));
        assert!(gate.should_poll(t1 + std::time::Duration::from_millis(7), 2, false, false, 10, 100, false));
        assert!(gate.should_poll(t1 + std::time::Duration::from_millis(8), 2, false, false, 11, 100, false));
        assert!(gate.should_poll(t1 + std::time::Duration::from_millis(9), 2, false, false, 11, 101, false));
        assert!(gate.should_poll(t1 + std::time::Duration::from_millis(10), 2, false, false, 11, 101, true));
        // Periodic 50ms refresh fires automatically for Fixed 1s / GPX steps / HostMac scans.
        let t2 = t1 + std::time::Duration::from_millis(10);
        assert!(!gate.should_poll(t2 + std::time::Duration::from_millis(49), 2, false, false, 11, 101, false));
        assert!(gate.should_poll(t2 + std::time::Duration::from_millis(50), 2, false, false, 11, 101, false));
    }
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
            let mut tracker = crate::perf_trace::FrameTracker::new();
            let cancel = Arc::new(AtomicBool::new(false));
            m.post_signal(pid, 0, 17);
            m.slice(10, &mut 0, &cancel, &mut |_| {}, &mut BootProfile::default(), &mut tracker)?;
            assert_eq!(m.vm.cpu.icount, 0);
            m.post_signal(pid, 0, 19);
            m.slice(10, &mut 0, &cancel, &mut |_| {}, &mut BootProfile::default(), &mut tracker)?;
            assert_eq!(m.vm.cpu.icount, 10);
            m.post_signal(pid, 0, 17);
            m.post_signal(pid, 0, 9);
            m.slice(20, &mut 0, &cancel, &mut |_| {}, &mut BootProfile::default(), &mut tracker)?;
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
    fn extended_vfp_writeback_does_not_double_update_base() -> Result<()> {
        for native in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = native;
            m.vm.jit_warmup = 0;
            // fstmdbx sp!, {d8} (0xed2d8b03); fldmiax r12!, {d8} (0xecbc8b03)
            let code = [0xed2d_8b03u32, 0xecbc_8b03u32];
            m.put(0x1000, &code.map(u32::to_le_bytes).concat())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
            let d8 = m.vm.cpu.arch.sleigh.get_varnode("d8").unwrap();
            let s16 = m.vm.cpu.arch.sleigh.get_varnode("s16").unwrap();
            let bits = 0x0000_0100_0000_0100u64;
            m.vm.cpu.write_var(d8, bits);
            set(&mut m.vm.cpu, 13, 0x2080); // sp
            assert_eq!(
                m.vm.step(1),
                VmExit::UnhandledException((ExceptionCode::UnimplementedOp, 0))
            );
            assert!(m.assist_instruction()?);
            // sp decremented once by 12 bytes (not 24) and d8 stored at sp (= 0x2074).
            assert_eq!(reg(&m.vm.cpu, 13), 0x2074);
            assert_eq!(m.read(0x2074, 8)?, bits.to_le_bytes());

            // Clobber d8, then restore via fldmiax r12!, {d8} from r12 = 0x2074.
            m.vm.cpu.write_var(d8, 0xdead_beef_cafe_babeu64);
            set(&mut m.vm.cpu, 12, 0x2074);
            assert_eq!(
                m.vm.step(1),
                VmExit::UnhandledException((ExceptionCode::UnimplementedOp, 0))
            );
            assert!(m.assist_instruction()?);
            // r12 incremented once by 12 bytes (not 24) and d8/s16 restored exactly.
            assert_eq!(reg(&m.vm.cpu, 12), 0x2080);
            assert_eq!(m.vm.cpu.read_var::<u64>(d8), bits);
            assert_eq!(m.vm.cpu.read_var::<u32>(s16), 0x100);
        }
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
    #[test]
    fn foreground_ui_classification_separates_foreground_apps_from_background_daemons() -> Result<()> {
        let mut m = fixture()?;
        m.process.pid = 131;
        m.program = "/System/Library/CoreServices/SpringBoard.app/SpringBoard".into();
        assert!(m.is_foreground_ui_task());
        m.program = "/usr/libexec/backboardd".into();
        assert!(m.is_foreground_ui_task());
        // Background-launched MobileMail (Jetsam band 3 = priority 50 on iOS 6) is NOT boosted.
        m.process.pid = 143;
        m.program = "/Applications/MobileMail.app/MobileMail".into();
        m.world.records.borrow_mut().insert(143, (m.process.clone(), m.program.clone()));
        assert_eq!(m.jetsam_change(143, 50)?, 0);
        assert!(!m.is_foreground_ui_task());
        // User-launched foreground MobileSafari (Jetsam band 6 = priority 0 on iOS 6) IS boosted unless marked PRIO_DARWIN_BG.
        m.process.pid = 147;
        m.program = "/Applications/MobileSafari.app/MobileSafari".into();
        m.world.records.borrow_mut().insert(147, (m.process.clone(), m.program.clone()));
        assert_eq!(m.jetsam_change(147, 0)?, 0);
        assert!(m.is_foreground_ui_task());
        m.process.background.set(true);
        assert!(!m.is_foreground_ui_task());
        // Unset app/daemon (default priority -100) is NOT boosted.
        m.process.background.set(false);
        assert_eq!(m.jetsam_change(147, -100)?, 0);
        assert!(!m.is_foreground_ui_task());
        // Background daemons are never classified as foreground UI.
        m.process.background.set(false);
        m.program = "/System/Library/Frameworks/EventKit.framework/Support/calaccessd".into();
        assert!(!m.is_foreground_ui_task());
        Ok(())
    }
    #[test]
    fn optimizing_jit_flushes_registers_on_memory_fault_without_pre_mem_flush() -> Result<()> {
        let mut m = fixture()?;
        m.vm.use_optimizing_jit();
        m.vm.enable_jit = true;
        // ARM:
        //   0x1000: mov r0, #0x42
        //   0x1004: mov r1, #0x99
        //   0x1008: ldr r2, [r3]      ; r3 = 0xdead0000 (unmapped -> ReadUnmapped fault!)
        //   0x100c: bx lr
        let code: [u32; 4] = [0xe3a0_0042, 0xe3a0_1099, 0xe593_2000, 0xe12f_ff1e];
        for (i, w) in code.iter().enumerate() {
            m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
        }
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 3, 0xdead_0000);
        let exit = m.vm.step(10);
        assert_eq!(exit, VmExit::UnhandledException((ExceptionCode::ReadUnmapped, 0xdead_0000)));
        assert_eq!(reg(&m.vm.cpu, 0), 0x42, "r0 must be flushed on fault even without FLUSH_BEFORE_MEM");
        assert_eq!(reg(&m.vm.cpu, 1), 0x99, "r1 must be flushed on fault even without FLUSH_BEFORE_MEM");
        assert_eq!(m.vm.cpu.read_pc(), 0x1008);
        Ok(())
    }
    #[test]
    fn superblock_chains_loop_respects_fuel_and_reports_exact_fault() -> Result<()> {
        let mut m = fixture()?;
        m.vm.use_optimizing_jit();
        m.vm.enable_jit = true;
        // ARM 2-block loop:
        //   0x1000: add r0, r0, #1
        //   0x1004: subs r1, r1, #1
        //   0x1008: bne 0x1000
        //   0x100c: ldr r2, [r3]      ; fault on exit when r3 is unmapped
        let code: [u32; 4] = [0xe280_0001, 0xe251_1001, 0x1aff_fffc, 0xe593_2000];
        for (i, w) in code.iter().enumerate() {
            m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
        }
        m.vm.cpu.set_isa_mode(0);
        let g0 = m.vm.lift(0x1000).unwrap();
        let g1 = m.vm.lift(0x100c).unwrap();
        let mut pairs = Vec::new();
        let mut block_ids = Vec::new();
        for id in g0.range().chain(g1.range()) {
            block_ids.push(id);
            pairs.push((id, m.vm.code.blocks[id].clone()));
        }
        let entries = vec![
            icicle_vm::cpu::lifter::BlockKey { vaddr: 0x1000, isa_mode: 0 },
            icicle_vm::cpu::lifter::BlockKey { vaddr: 0x100c, isa_mode: 0 },
        ];
        let prepared = m.vm.jit.prepare_superblock(&pairs).unwrap();
        let funcs = m.vm.jit.link_prepared_batch(vec![prepared]);
        let func = funcs[0].expect("superblock link");
        m.vm.jit.install_superblock(&entries, &block_ids, func);

        // 1. Run 10 iterations (30 instructions) with fuel limit = 15 -> must stop cleanly at 15!
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 0, 0);
        set(&mut m.vm.cpu, 1, 10);
        set(&mut m.vm.cpu, 3, 0xdead_0000);
        let hits_before = m.vm.jit.jit_hit;
        assert_eq!(m.vm.step(15), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 5);
        assert_eq!(reg(&m.vm.cpu, 1), 5);
        // Because the 5 iterations chained directly inside the superblock, jit_hit must stay tiny (<= 2)!
        assert!(m.vm.jit.jit_hit - hits_before <= 2, "expected direct loop chaining, got {} hits", m.vm.jit.jit_hit - hits_before);

        // 2. Finish remaining 5 iterations and hit the unmapped load at 0x100c.
        let exit = m.vm.step(50);
        assert_eq!(exit, VmExit::UnhandledException((ExceptionCode::ReadUnmapped, 0xdead_0000)));
        assert_eq!(reg(&m.vm.cpu, 0), 10);
        assert_eq!(reg(&m.vm.cpu, 1), 0);
        assert_eq!(m.vm.cpu.read_pc(), 0x100c);
        Ok(())
    }
    #[test]
    fn superblock_disabled_by_default() {
        if std::env::var_os("ALUMINA_ENABLE_SUPERBLOCK").is_none() {
            assert!(!icicle_vm::superblock_enabled());
        }
    }
    #[test]
    fn optimizing_jit_mid_block_exit_and_fault_preserves_exact_state_and_fuel() -> Result<()> {
        // Compare optimizing JIT (flush_before_mem=false) directly against the interpreter on both
        // a mid-block memory fault and a mid-block SVC: registers, pc, exit code, and icount must match.
        let fault_code: [u32; 6] = [
            0xe3a0_000b, // mov r0, #11
            0xe3a0_1016, // mov r1, #22
            0xe080_0001, // add r0, r0, r1  -> r0 = 33
            0xe593_2000, // ldr r2, [r3]    -> ReadUnmapped fault
            0xe3a0_0063, // mov r0, #99     (must NOT execute)
            0xe12f_ff1e, // bx lr
        ];
        let mut interp = fixture()?;
        let mut opt_jit = fixture()?;
        interp.vm.enable_jit = false;
        opt_jit.vm.use_optimizing_jit();
        opt_jit.vm.enable_jit = true;
        for m in [&mut interp, &mut opt_jit] {
            for (i, w) in fault_code.iter().enumerate() {
                m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
            }
            m.vm.cpu.set_isa_mode(0);
            m.vm.cpu.write_pc(0x1000);
            set(&mut m.vm.cpu, 3, 0xdead_0000);
        }
        let ic_i = interp.vm.cpu.icount();
        let ic_j = opt_jit.vm.cpu.icount();
        let ex_i = interp.vm.step(20);
        let ex_j = opt_jit.vm.step(20);
        assert_eq!(ex_j, VmExit::UnhandledException((ExceptionCode::ReadUnmapped, 0xdead_0000)));
        assert_eq!(ex_j, ex_i);
        assert_eq!(reg(&opt_jit.vm.cpu, 0), 33);
        assert_eq!(reg(&opt_jit.vm.cpu, 1), 22);
        for r in 0..=15 {
            assert_eq!(reg(&opt_jit.vm.cpu, r), reg(&interp.vm.cpu, r), "fault reg r{r} mismatch");
        }
        assert_eq!(opt_jit.vm.cpu.read_pc(), interp.vm.cpu.read_pc());
        assert_eq!(opt_jit.vm.cpu.icount() - ic_j, interp.vm.cpu.icount() - ic_i, "fault icount mismatch vs interpreter");

        // 2. Mid-block SVC (syscall exception): verify bit-exact match vs interpreter.
        let svc_code: [u32; 5] = [0xe3a0_0007, 0xe3a0_1008, 0xef00_0080, 0xe080_0001, 0xe12f_ff1e];
        let mut interp2 = fixture()?;
        let mut opt_jit2 = fixture()?;
        interp2.vm.enable_jit = false;
        opt_jit2.vm.use_optimizing_jit();
        opt_jit2.vm.enable_jit = true;
        for m in [&mut interp2, &mut opt_jit2] {
            for (i, w) in svc_code.iter().enumerate() {
                m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
            }
            m.vm.cpu.set_isa_mode(0);
            m.vm.cpu.write_pc(0x1000);
        }
        let ic2_i = interp2.vm.cpu.icount();
        let ic2_j = opt_jit2.vm.cpu.icount();
        let ex2_i = interp2.vm.step(20);
        let ex2_j = opt_jit2.vm.step(20);
        assert_eq!(ex2_j, VmExit::UnhandledException((ExceptionCode::Syscall, 0x80)));
        assert_eq!(ex2_j, ex2_i);
        for r in 0..=15 {
            assert_eq!(reg(&opt_jit2.vm.cpu, r), reg(&interp2.vm.cpu, r), "svc reg r{r} mismatch");
        }
        assert_eq!(opt_jit2.vm.cpu.read_pc(), interp2.vm.cpu.read_pc());
        assert_eq!(opt_jit2.vm.cpu.icount() - ic2_j, interp2.vm.cpu.icount() - ic2_i, "svc icount mismatch vs interpreter");
        Ok(())
    }
    #[test]
    fn nat2_cache_roundtrip_old_tier0_and_optimized_reload_with_fallback() -> Result<()> {
        // ARM routine:
        //   0x1000: add r0, r0, #3
        //   0x1004: add r0, r0, r1
        //   0x1008: bx lr
        //   0x100c: sub r0, r0, #1       ; second block used for missing-slot fallback check
        //   0x1010: bx lr
        let code: [u32; 5] = [0xe280_0003, 0xe080_0001, 0xe12f_ff1e, 0xe240_0001, 0xe12f_ff1e];
        let tmp_dir = std::env::temp_dir().join(format!("alumina-nat2-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;

        for (label, use_opt) in [("tier0", false), ("tier1_opt", true)] {
            let ir_path = tmp_dir.join(format!("{label}.ir"));
            let nat_path = tmp_dir.join(format!("{label}.bin"));

            // 1. Produce NAT2 image + lifts.ir:
            //    - "tier0" simulates an existing pre-P1 Tier-0 NAT2 cache via export_cache
            //    - "tier1_opt" simulates --precompile optimizing JIT NAT2 via export_precompiled
            let mut builder = fixture()?;
            if use_opt {
                builder.vm.use_optimizing_jit();
            }
            builder.vm.enable_jit = true;
            builder.vm.jit_warmup = 0;
            for (i, w) in code.iter().enumerate() {
                builder.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
            }
            let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), &builder.vm.cpu);
            builder.vm.share_text(0x1000..0x2000, &builder.world.lifts);
            let (ir_n, nat_n) = if use_opt {
                let prepared = builder
                    .world
                    .lifts
                    .prepare_owned(&mut builder.vm, 0x1000, 0, true)
                    .expect("optimizing precompile prepare_owned");
                let entry = prepared.into_compiled_entry().expect("compiled entry");
                assert!(entry.has_native(), "optimizing precompile must produce native code");
                icicle_vm::SharedLifts::export_precompiled(
                    None,
                    None,
                    vec![entry],
                    &ir_path,
                    &nat_path,
                    identity,
                )?
            } else {
                builder.world.lifts.enable_persistence(true);
                builder.vm.cpu.set_isa_mode(0);
                builder.vm.cpu.write_pc(0x1000);
                set(&mut builder.vm.cpu, 0, 10);
                set(&mut builder.vm.cpu, 1, 5);
                set(&mut builder.vm.cpu, 14, 0x1000);
                assert_eq!(builder.vm.step(3), VmExit::InstructionLimit);
                assert_eq!(reg(&builder.vm.cpu, 0), 18, "{label} initial run");
                builder.world.lifts.export_cache(&ir_path, &nat_path, identity)?
            };
            assert!(ir_n >= 1 && nat_n >= 1, "{label}: expected exported ir={ir_n} nat={nat_n}");
            let raw_nat = std::fs::read(&nat_path)?;
            assert_eq!(&raw_nat[..4], b"NAT2", "{label}: must write NAT2 magic");

            // Wrong identity must cleanly reject NAT2 (fallback compatibility) without panicking.
            let mut bad_identity = identity;
            bad_identity[0] ^= 0xff;
            assert!(
                icicle_vm::NativeImage::from_bytes(std::sync::Arc::from(raw_nat.clone()), bad_identity)?
                    .is_none(),
                "{label}: mismatched identity must reject NAT2 cleanly"
            );

            // 2. Reload into a completely fresh VM + SharedLifts (old NAT2 & optimized NAT2 reload + missing-slot fallback)
            let mut reload = fixture()?;
            reload.vm.enable_jit = true;
            reload.vm.jit_warmup = 0;
            for (i, w) in code.iter().enumerate() {
                reload.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
            }
            let archive = icicle_vm::LiftArchive::from_owned(std::fs::read(&ir_path)?)
                .expect("saved lifts archive must reload");
            let image = icicle_vm::NativeImage::from_bytes(std::sync::Arc::from(raw_nat), identity)?
                .expect("saved NAT2 image must match identity and reload");
            assert_eq!(image.native_count(), nat_n);
            reload.world.lifts.use_archive(archive);
            reload.world.lifts.use_native_image(image);
            reload.vm.share_text(0x1000..0x2000, &reload.world.lifts);

            // Hit cached NAT2 block at 0x1000
            reload.vm.cpu.set_isa_mode(0);
            reload.vm.cpu.write_pc(0x1000);
            set(&mut reload.vm.cpu, 0, 100);
            set(&mut reload.vm.cpu, 1, 20);
            set(&mut reload.vm.cpu, 14, 0x100c);
            assert_eq!(reload.vm.step(3), VmExit::InstructionLimit);
            assert_eq!(reg(&reload.vm.cpu, 0), 123, "{label} NAT2 reload result");
            assert!(reload.vm.shared_jit_reuses > 0, "{label}: must reuse NAT2 native slot");
            assert_eq!(reload.vm.cpu.read_pc(), 0x100c);

            // Missing-slot fallback: 0x100c was never in NAT2 -> must cleanly lift & JIT-compile at runtime
            set(&mut reload.vm.cpu, 14, 0x1000);
            assert_eq!(reload.vm.step(2), VmExit::InstructionLimit);
            assert_eq!(reg(&reload.vm.cpu, 0), 122, "{label} missing-slot fallback result");
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn nat2_primary_and_fallback_entries_skip_redundant_tier1_recompilation() -> Result<()> {
        // ARM loop at 0x1000:
        //   0x1000: add r0, r0, #1    (0xe2800001)
        //   0x1004: bx lr             (0xe12fff1e)
        let code: [u32; 2] = [0xe280_0001, 0xe12f_ff1e];
        let tmp_dir = std::env::temp_dir().join(format!("alumina-nat2-tier1-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;
        let ir_path = tmp_dir.join("opt.ir");
        let nat_path = tmp_dir.join("opt.bin");

        let mut builder = fixture()?;
        builder.vm.use_optimizing_jit();
        builder.vm.enable_jit = true;
        builder.vm.jit_warmup = 0;
        for (i, w) in code.iter().enumerate() {
            builder.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
        }
        let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), &builder.vm.cpu);
        builder.vm.share_text(0x1000..0x2000, &builder.world.lifts);
        let prepared = builder
            .world
            .lifts
            .prepare_owned(&mut builder.vm, 0x1000, 0, true)
            .expect("prepare_owned");
        let entry = prepared.into_compiled_entry().expect("compiled entry");
        icicle_vm::SharedLifts::export_precompiled(None, None, vec![entry], &ir_path, &nat_path, identity)?;
        let raw_ir = std::fs::read(&ir_path)?;
        let raw_nat = std::fs::read(&nat_path)?;

        let key = icicle_vm::cpu::lifter::BlockKey { vaddr: 0x1000, isa_mode: 0 };
        for use_fallback in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = true;
            m.vm.jit_warmup = 0;
            for (i, w) in code.iter().enumerate() {
                m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
            }
            let archive = icicle_vm::LiftArchive::from_owned(raw_ir.clone()).expect("archive");
            let image = icicle_vm::NativeImage::from_bytes(std::sync::Arc::from(raw_nat.clone()), identity)?
                .expect("image");
            if use_fallback {
                m.world.lifts.add_fallback_cache(archive, Some(image));
            } else {
                m.world.lifts.use_archive(archive);
                m.world.lifts.use_native_image(image);
            }
            m.world
                .lifts
                .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
            m.vm.share_text(0x1000..0x2000, &m.world.lifts);

            m.vm.cpu.set_isa_mode(0);
            m.vm.cpu.write_pc(0x1000);
            set(&mut m.vm.cpu, 0, 0);
            set(&mut m.vm.cpu, 14, 0x1000);
            // Execute 60 iterations (well beyond TIER1_PROMOTE_HITS=12).
            assert_eq!(m.vm.step(120), VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu, 0), 60, "fallback={use_fallback}: guest result");
            assert_eq!(
                m.vm.jit.entry_tier(key),
                2,
                "fallback={use_fallback}: NAT2 entry must install directly at final tier"
            );
            let (_, img_hits, _, sync_compiles) = m.world.lifts.stats();
            assert!(img_hits >= 1, "fallback={use_fallback}: expected NAT2 image_hits >= 1");
            assert_eq!(sync_compiles, 0, "fallback={use_fallback}: expected 0 sync compiles");
            if use_fallback {
                assert!(m.world.lifts.fallback_stats().3 >= 1, "expected fallback_native_hits >= 1");
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
            m.world.lifts.collect_async_compiled();
            assert_eq!(
                m.world.lifts.tier_stats().0,
                0,
                "fallback={use_fallback}: NAT2 entry must not trigger redundant Tier-1 recompilation"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn non_nat2_sync_compiled_block_still_promotes_to_tier1() -> Result<()> {
        // Fresh shared-text ARM loop with no NAT2 image: sync-compiled at Tier-0 must still
        // promote asynchronously to Tier-1 after TIER1_PROMOTE_HITS executions.
        let code: [u32; 2] = [0xe280_0001, 0xe12f_ff1e];
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 0;
        for (i, w) in code.iter().enumerate() {
            m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
        }
        m.world
            .lifts
            .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);

        let key = icicle_vm::cpu::lifter::BlockKey { vaddr: 0x1000, isa_mode: 0 };
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 0, 0);
        set(&mut m.vm.cpu, 14, 0x1000);

        // First 2 iterations: sync-compiled at Tier-0.
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 2);
        assert_eq!(m.world.lifts.stats().3, 1, "expected 1 Tier-0 sync compile");
        assert_eq!(m.vm.jit.entry_tier(key), 0, "non-NAT2 sync-compiled entry must start at tier 0");

        // Run past TIER1_PROMOTE_HITS (12) to enqueue async Tier-1 compilation.
        assert_eq!(m.vm.step(60), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 32);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while m.world.lifts.tier_stats().0 == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(30));
            m.world.lifts.collect_async_compiled();
        }
        assert!(
            m.world.lifts.tier_stats().0 >= 1,
            "non-NAT2 sync-compiled block must still promote to Tier-1"
        );
        // Next step applies the Tier-1 update and continues producing exact results.
        assert_eq!(m.vm.step(10), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 37);
        assert_eq!(m.vm.jit.entry_tier(key), 2, "upgraded block must reach final tier");
        Ok(())
    }

    #[test]
    fn thumb_neon_scalar_vqrdmulh_uses_thumb_dm_register() -> Result<()> {
        // Exact Thumb-2 encodings from iOS 4.1 (8B118) ImageIO JPEG IDCT & ycc_rgb_convert:
        //   0xff94 0x4d41 -> vqrdmulh.s16 q2, q2, d1[0]  (Vn[2:0]=4, real Dm=d1)
        //   0xffd2 0x8de0 -> vqrdmulh.s16 q12, q9, d0[2] (Vn[2:0]=2, real Dm=d0)
        // Prior to fixing vmlDmA in ARMneon.sinc, TMode=1 used ARM-mode Dm_3 (Vn[2:0]) instead of thv_Dm_3.
        let insns: [u16; 4] = [0xff94, 0x4d41, 0xffd2, 0x8de0];
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            for (i, h) in insns.iter().enumerate() {
                m.put(0x1000 + (i as u32) * 2, &h.to_le_bytes())?;
            }
            let d0 = m.vm.cpu.arch.sleigh.get_varnode("d0").unwrap();
            let d1 = m.vm.cpu.arch.sleigh.get_varnode("d1").unwrap();
            let d2 = m.vm.cpu.arch.sleigh.get_varnode("d2").unwrap();
            let d4 = m.vm.cpu.arch.sleigh.get_varnode("d4").unwrap();
            let q2 = m.vm.cpu.arch.sleigh.get_varnode("q2").unwrap();
            let q9 = m.vm.cpu.arch.sleigh.get_varnode("q9").unwrap();
            let q12 = m.vm.cpu.arch.sleigh.get_varnode("q12").unwrap();

            // Put true scalars in d1[0]=0x4000 (0.5) and d0[2]=0x2000 (0.25);
            // put poison values in d4 and d2 which the broken ARM-mode Dm_3 would read.
            m.vm.cpu.write_var(d1, 0x0000_0000_0000_4000u64);
            m.vm.cpu.write_var(d0, 0x0000_2000_0000_0000u64);
            m.vm.cpu.write_var(d4, 0x7fff_7fff_7fff_7fffu64); // d4 is low half of q2 -> overwritten below!
            // Set q2 lanes to [2000, -4000, 1000, 0, 8000, -8000, 4000, 6000]
            let q2_in: [i16; 8] = [2000, -4000, 1000, 0, 8000, -8000, 4000, 6000];
            let mut q2_bytes = [0u8; 16];
            for (i, v) in q2_in.iter().enumerate() {
                q2_bytes[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
            }
            m.vm.cpu.write_var(q2, u128::from_le_bytes(q2_bytes));
            m.vm.cpu.write_var(d2, 0x7fff_7fff_7fff_7fffu64);
            let q9_in: [i16; 8] = [4000, -8000, 12000, -16000, 400, -400, 0, 800];
            let mut q9_bytes = [0u8; 16];
            for (i, v) in q9_in.iter().enumerate() {
                q9_bytes[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
            }
            m.vm.cpu.write_var(q9, u128::from_le_bytes(q9_bytes));
            m.vm.cpu.write_var(q12, 0u128);

            m.vm.cpu.set_isa_mode(1);
            m.vm.cpu.write_pc(0x1000);
            assert_eq!(m.vm.step(2), VmExit::InstructionLimit);

            let q2_out: u128 = m.vm.cpu.read_var(q2);
            let q12_out: u128 = m.vm.cpu.read_var(q12);
            let q2_lanes: [i16; 8] = std::array::from_fn(|i| i16::from_le_bytes(q2_out.to_le_bytes()[2 * i..2 * i + 2].try_into().unwrap()));
            let q12_lanes: [i16; 8] = std::array::from_fn(|i| i16::from_le_bytes(q12_out.to_le_bytes()[2 * i..2 * i + 2].try_into().unwrap()));
            assert_eq!(q2_lanes, [1000, -2000, 500, 0, 4000, -4000, 2000, 3000], "jit={jit} vqrdmulh q2,q2,d1[0]");
            assert_eq!(q12_lanes, [1000, -2000, 3000, -4000, 100, -100, 0, 200], "jit={jit} vqrdmulh q12,q9,d0[2]");
        }
        Ok(())
    }

    #[test]
    fn thumb_neon_self_vzip_preserves_both_operands() -> Result<()> {
        // Exact Thumb-2 encoding from iOS 4.1 (8B118) CoreGraphics glyph mask expander:
        //   0xfff2 0x61e6 -> vzip.8 q11, q11 (executed twice to replicate 4 alpha bytes to 4x4 RGBA lanes)
        // Prior to saving `other = Qm` before writing `Qd`, self-vzip corrupted R vs G/B lanes.
        let insns: [u16; 4] = [0xfff2, 0x61e6, 0xfff2, 0x61e6];
        for jit in [false, true] {
            let mut m = fixture()?;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            for (i, h) in insns.iter().enumerate() {
                m.put(0x1000 + (i as u32) * 2, &h.to_le_bytes())?;
            }
            let q11 = m.vm.cpu.arch.sleigh.get_varnode("q11").unwrap();
            let input: [u8; 16] = [
                0x00, 0x00, 0x0b, 0x99,
                0x00, 0x00, 0x0b, 0x99,
                0x00, 0x00, 0x0b, 0x99,
                0x00, 0x00, 0x0b, 0x99,
            ];
            m.vm.cpu.write_var(q11, u128::from_le_bytes(input));
            m.vm.cpu.set_isa_mode(1);
            m.vm.cpu.write_pc(0x1000);
            assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
            let out: u128 = m.vm.cpu.read_var(q11);
            assert_eq!(
                out.to_le_bytes(),
                [
                    0x00, 0x00, 0x00, 0x00,
                    0x00, 0x00, 0x00, 0x00,
                    0x0b, 0x0b, 0x0b, 0x0b,
                    0x99, 0x99, 0x99, 0x99,
                ],
                "jit={jit} double self-vzip.8 q11, q11"
            );
        }
        Ok(())
    }

    #[test]
    fn non_executed_mapping_changes_preserve_jit_fast_lookup_and_code_changes_invalidate() -> Result<()> {
        use icicle_vm::cpu::mem::{Mapping, perm};
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 0;
        // 0x1000: add r0, r0, #1; b 0x1000 (ARM)
        let code_inc1: [u32; 2] = [0xe280_0001, 0xeaff_fffd];
        // 0x1000: add r0, r0, #5; b 0x1000 (ARM)
        let code_inc5: [u32; 2] = [0xe280_0005, 0xeaff_fffd];
        for (i, w) in code_inc1.iter().enumerate() {
            m.put(0x1000 + (i as u32) * 4, &w.to_le_bytes())?;
        }
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 0, 0);
        // Warm up JIT entry into fast lookup table.
        assert_eq!(m.vm.step(20), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 10);

        // Non-executed data page map/protect/unmap must NOT flush JIT fast lookup.
        let misses_before = m.vm.jit.jit_miss;
        let hits_before = m.vm.jit.jit_hit;
        assert!(m.vm.cpu.mem.map_memory_len(
            0x20000,
            0x2000,
            Mapping { perm: perm::READ | perm::WRITE | perm::INIT, value: 0x00 },
        ));
        m.vm.cpu.mem.update_perm(0x20000, 0x1000, perm::READ | perm::INIT).unwrap();
        assert!(m.vm.cpu.mem.unmap_memory_len(0x20000, 0x2000));
        assert!(m.vm.cpu.mem.mapping_changed);

        assert_eq!(m.vm.step(20), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 20);
        assert_eq!(
            m.vm.jit.jit_miss, misses_before,
            "non-executed data mapping mutation should not cause JIT fast-lookup misses"
        );
        assert!(m.vm.jit.jit_hit > hits_before);

        // Reprotecting an executed page to non-exec MUST invalidate JIT and fault on exec.
        m.vm.cpu.mem.update_perm(0x1000, 0x1000, perm::READ | perm::INIT).unwrap();
        assert!(!m.vm.cpu.mem.changed_code_ranges.is_empty());
        assert_eq!(
            m.vm.step(4),
            VmExit::UnhandledException((ExceptionCode::ExecViolation, 0x1000))
        );

        // Unmapping and remapping an executed page with new code MUST execute the new code.
        assert!(m.vm.cpu.mem.unmap_memory_len(0x1000, 0x1000));
        assert!(m.vm.cpu.mem.map_memory_len(
            0x1000,
            0x1000,
            Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0x00 },
        ));
        for (i, w) in code_inc5.iter().enumerate() {
            m.vm.cpu.mem.write_bytes(0x1000 + (i as u64) * 4, &w.to_le_bytes(), perm::NONE).unwrap();
        }
        set(&mut m.vm.cpu, 0, 0);
        m.vm.cpu.write_pc(0x1000);
        assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 5);

        // Whole-address-space VM snapshot restore MUST flush JIT fast lookup.
        let snap = m.vm.snapshot();
        m.vm.restore(&snap);
        let misses_pre_restore = m.vm.jit.jit_miss;
        assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        assert!(
            m.vm.jit.jit_miss > misses_pre_restore,
            "Vm::restore must flush JIT fast lookup"
        );
        assert_eq!(reg(&m.vm.cpu, 0), 10);
        Ok(())
    }

    #[test]
    fn fast_lookup_four_way_eliminates_64k_stride_and_same_set_thrashing() -> Result<()> {
        use icicle_vm::cpu::mem::{Mapping, perm};
        // Four functions placed 64 KiB apart (which all aliased the exact same slot under
        // `addr % 0x10000`) plus a 4-way same-set loop calling across ARM and Thumb modes.
        let mut m = fixture()?;
        m.vm.jit_warmup = 0;
        let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0x00 };
        let bases: [u64; 4] = [0x10000, 0x20000, 0x30000, 0x40000];
        for &b in &bases {
            assert!(m.vm.cpu.mem.map_memory_len(b, 0x1000, rx));
        }
        // Main loop at 0x10000 (ARM): calls 0x20000 (ARM), 0x30000 (ARM), 0x40001 (Thumb), repeats.
        // r4 = target 0x20000, r5 = target 0x30000, r6 = target 0x40001 (Thumb)
        let main_arm: [u32; 7] = [
            0xe12f_ff34, // blx r4 (0x20000 ARM)
            0xe12f_ff35, // blx r5 (0x30000 ARM)
            0xe12f_ff36, // blx r6 (0x40001 Thumb)
            0xe280_0001, // add r0, r0, #1
            0xe251_1001, // subs r1, r1, #1
            0x1aff_fff9, // bne 0x10000
            0xeaff_fffe, // b .
        ];
        // 0x20000 (ARM): r0 += 2; bx lr
        let fn2_arm: [u32; 2] = [0xe280_0002, 0xe12f_ff1e];
        // 0x30000 (ARM): r0 += 4; bx lr
        let fn3_arm: [u32; 2] = [0xe280_0004, 0xe12f_ff1e];
        // 0x40000 (Thumb): adds r0, #8; bx lr
        let fn4_thumb: [u16; 2] = [0x3008, 0x4770];

        for (i, w) in main_arm.iter().enumerate() {
            m.vm.cpu.mem.write_bytes(bases[0] + (i as u64) * 4, &w.to_le_bytes(), perm::NONE).unwrap();
        }
        for (i, w) in fn2_arm.iter().enumerate() {
            m.vm.cpu.mem.write_bytes(bases[1] + (i as u64) * 4, &w.to_le_bytes(), perm::NONE).unwrap();
        }
        for (i, w) in fn3_arm.iter().enumerate() {
            m.vm.cpu.mem.write_bytes(bases[2] + (i as u64) * 4, &w.to_le_bytes(), perm::NONE).unwrap();
        }
        for (i, h) in fn4_thumb.iter().enumerate() {
            m.vm.cpu.mem.write_bytes(bases[3] + (i as u64) * 2, &h.to_le_bytes(), perm::NONE).unwrap();
        }

        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(bases[0]);
        set(&mut m.vm.cpu, 0, 0);
        set(&mut m.vm.cpu, 1, 20);
        set(&mut m.vm.cpu, 4, bases[1] as u32);
        set(&mut m.vm.cpu, 5, bases[2] as u32);
        set(&mut m.vm.cpu, 6, (bases[3] as u32) | 1);

        // Warm up 1 iteration (12 instructions: 6 in main + 2*3 callees).
        assert_eq!(m.vm.step(12), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 15);
        let misses_after_warmup = m.vm.jit.jit_miss;
        let hits_after_warmup = m.vm.jit.jit_hit;

        // Remaining 19 iterations (228 instructions) must incur ZERO fast-lookup misses.
        assert_eq!(m.vm.step(228), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 20 * 15);
        assert_eq!(reg(&m.vm.cpu, 1), 0);
        assert_eq!(m.vm.cpu.isa_mode(), 0);
        assert_eq!(
            m.vm.jit.jit_miss, misses_after_warmup,
            "64 KiB-stride ARM/Thumb callees must not thrash in 4-way hashed fast lookup"
        );
        assert!(m.vm.jit.jit_hit > hits_after_warmup + 50);

        // Breakpoint on a compiled entry must still trap cleanly and not be bypassed by reload_fast_lookup.
        assert!(m.vm.add_breakpoint(bases[1]));
        set(&mut m.vm.cpu, 1, 2);
        m.vm.cpu.write_pc(bases[0]);
        assert_eq!(m.vm.step(50), VmExit::Breakpoint);
        assert_eq!(m.vm.cpu.read_pc(), bases[1]);
        assert!(m.vm.remove_breakpoint(bases[1]));

        // After removing breakpoint and clearing fast lookup, reload_fast_lookup + recompilation resume cleanly.
        m.vm.jit.clear_fast_lookup();
        assert_eq!(m.vm.step(50), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 22 * 15);
        Ok(())
    }

    #[test]
    fn fast_lookup_four_way_collision_upgrade_invalidate_and_reload() -> Result<()> {
        use icicle_vm::{NativeCompiler, cpu::lifter::BlockKey};

        unsafe extern "C" fn stub_a(_: *mut Cpu, addr: u64, _: u64) -> u64 { addr }
        unsafe extern "C" fn stub_b(_: *mut Cpu, addr: u64, _: u64) -> u64 { addr }
        unsafe extern "C" fn stub_c(_: *mut Cpu, addr: u64, _: u64) -> u64 { addr }
        unsafe extern "C" fn stub_d(_: *mut Cpu, addr: u64, _: u64) -> u64 { addr }
        unsafe extern "C" fn stub_e(_: *mut Cpu, addr: u64, _: u64) -> u64 { addr }

        // 64 KiB-stride and adjacent Thumb PCs must map to distinct sets.
        assert_ne!(NativeCompiler::lookup_set(0x38e4_25a0), NativeCompiler::lookup_set(0x38e5_25a0));
        assert_ne!(NativeCompiler::lookup_set(0x38e4_25a0), NativeCompiler::lookup_set(0x38e4_25a2));

        let mut m = fixture()?;
        let jit = &mut m.vm.jit;
        // 4 keys engineered to land in the exact same 4-way set.
        let base_addr = 0x38e4_25a0_u64;
        let keys = [
            BlockKey { vaddr: base_addr, isa_mode: 1 },
            BlockKey { vaddr: base_addr + (1 << 29), isa_mode: 1 },
            BlockKey { vaddr: base_addr + (2 << 29), isa_mode: 1 },
            BlockKey { vaddr: base_addr + (3 << 29), isa_mode: 1 },
        ];
        let set_idx = NativeCompiler::lookup_set(keys[0].vaddr);
        for k in &keys {
            assert_eq!(NativeCompiler::lookup_set(k.vaddr), set_idx);
        }
        let funcs: [icicle_vm::JitFunction; 4] = [stub_a, stub_b, stub_c, stub_d];
        for (i, (&k, &f)) in keys.iter().zip(funcs.iter()).enumerate() {
            unsafe { jit.install_shared_tiered(k, f, 100 + i as u32, i..(i + 1), if i == 0 { 0 } else { 2 }) };
        }
        // All 4 colliding keys hit without evicting each other.
        for (i, (&k, &f)) in keys.iter().zip(funcs.iter()).enumerate() {
            let (got_f, got_base, _) = jit.lookup_fast(k).expect("expected 4-way hit");
            assert_eq!(got_f as usize, f as usize);
            assert_eq!(got_base, 100 + i as u64);
        }
        // Upgrade keys[0] while it is in a non-zero way -> must update in place without leaving stale entry.
        jit.upgrade_shared_entry(keys[0], stub_e, 100, 2);
        let (got_f, got_base, promote) = jit.lookup_fast(keys[0]).unwrap();
        assert_eq!(got_f as usize, stub_e as usize);
        assert_eq!(got_base, 100);
        assert_eq!(promote, 0);
        assert_eq!(jit.entry_points[&keys[0]] as usize, stub_e as usize);

        // Push keys[0] out of way 0, then invalidate block_id 0 -> must clear keys[0] while preserving keys[1..4].
        let _ = jit.lookup_fast(keys[1]).unwrap();
        jit.invalidate(0);
        assert!(jit.lookup_fast(keys[0]).is_none());
        assert!(jit.reload_fast_lookup(keys[0]).is_none());
        assert!(jit.lookup_fast(keys[1]).is_some());

        // Same vaddr with different isa_mode must remain distinct.
        let k1_arm = BlockKey { vaddr: keys[1].vaddr, isa_mode: 0 };
        unsafe { jit.install_shared_tiered(k1_arm, stub_a, 200, 10..11, 2) };
        assert_eq!(jit.lookup_fast(keys[1]).unwrap().0 as usize, stub_b as usize);
        assert_eq!(jit.lookup_fast(k1_arm).unwrap().0 as usize, stub_a as usize);

        // 5th colliding entry evicts one way; reload_fast_lookup restores it in 1 lookup.
        let k5 = BlockKey { vaddr: base_addr + (4 << 29), isa_mode: 1 };
        unsafe { jit.install_shared_tiered(k5, stub_e, 300, 11..12, 2) };
        assert!(jit.lookup_fast(k5).is_some());
        let all5 = [keys[1], keys[2], keys[3], k1_arm, k5];
        let evicted = all5.iter().copied().find(|k| jit.lookup_fast(*k).is_none()).expect("5th entry should evict one way");
        let reloaded = jit.reload_fast_lookup(evicted).expect("must remain in consolidated EntryTable");
        assert_eq!(
            jit.lookup_fast(evicted).map(|(f, b, _)| (f as usize, b)),
            Some((reloaded.entry as usize, u64::from(reloaded.base)))
        );

        // clear_fast_lookup invalidates all ways; reload restores from consolidated EntryTable.
        jit.clear_fast_lookup();
        assert!(jit.lookup_fast(keys[1]).is_none());
        assert_eq!(jit.reload_fast_lookup(keys[1]).unwrap().base, 101);
        Ok(())
    }

    #[test]
    fn opt12_async_batch_link_immediate_first_use_and_unused_accounting() -> Result<()> {
        // 6 distinct non-NAT2 ARM blocks at 0x1000..0x1030:
        //   add r0, r0, #(i + 1)
        //   bx lr
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 8;
        for i in 0..6u32 {
            let base = 0x1000 + i * 8;
            let add_insn = 0xe280_0000 | (i + 1);
            m.put(base, &add_insn.to_le_bytes())?;
            m.put(base + 4, &0xe12f_ff1eu32.to_le_bytes())?;
        }
        m.world
            .lifts
            .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m.vm.cpu.set_isa_mode(0);
        set(&mut m.vm.cpu, 0, 0);

        // Warm each of the 6 blocks up to visit #3 (enqueues async compilation, stays in interpreter).
        for i in 0..6u32 {
            let addr = (0x1000 + i * 8) as u64;
            for _ in 0..3 {
                m.vm.cpu.write_pc(addr);
                set(&mut m.vm.cpu, 14, addr as u32);
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
            }
        }
        let expected_after_warmup = (1..=6u32).sum::<u32>() * 3;
        assert_eq!(reg(&m.vm.cpu, 0), expected_after_warmup);

        // Wait until all 6 non-NAT2 async compiles arrive in `pending_async`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while m.world.lifts.async_link_stats().pending < 6 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            m.world.lifts.collect_async_compiled();
        }
        let pre = m.world.lifts.async_link_stats();
        assert_eq!(pre.pending, 6, "all 6 ready non-NAT2 results should coalesce in pending_async");
        assert_eq!(pre.batches, 0, "small ready queue must wait for first demand or high-water cap");

        // Demand block #0 once: must immediately batch-link all 6 in ONE batch (zero first-use delay!).
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 14, 0x1000);
        assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), expected_after_warmup + 1);
        let after_one = m.world.lifts.async_link_stats();
        assert_eq!(after_one.batches, 1, "first demand must link coalesced queue in 1 batch");
        assert_eq!(after_one.linked, 6);
        assert_eq!(after_one.consumed, 1);
        assert_eq!(after_one.pending, 0);
        assert_eq!(after_one.failed, 0);
        assert_eq!(m.world.lifts.stats().2, 1, "async_hits must match consumed blocks");
        assert_eq!(m.world.lifts.stats().3, 0, "no sync compile needed");

        // Execute blocks #1 and #2 (total 3 consumed, 3 eagerly-linked unused).
        for i in [1u32, 2u32] {
            let addr = (0x1000 + i * 8) as u64;
            m.vm.cpu.write_pc(addr);
            set(&mut m.vm.cpu, 14, addr as u32);
            assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        }
        assert_eq!(reg(&m.vm.cpu, 0), expected_after_warmup + 1 + 2 + 3);
        let after_three = m.world.lifts.async_link_stats();
        assert_eq!(after_three.batches, 1, "already batch-linked blocks must not re-link");
        assert_eq!(after_three.linked, 6);
        assert_eq!(after_three.consumed, 3);
        assert_eq!(after_three.linked - after_three.consumed, 3, "exact unused eagerly-linked count");
        assert_eq!(m.world.lifts.stats().2, 3);

        // Re-executing block #0 from a second VM sharing the same SharedLifts must reuse native
        // directly with zero duplicate linking and zero double-counting of consumed/async_hits.
        let mut m2 = fixture()?;
        m2.vm.enable_jit = true;
        m2.vm.jit_warmup = 8;
        for i in 0..6u32 {
            let base = 0x1000 + i * 8;
            let add_insn = 0xe280_0000 | (i + 1);
            m2.put(base, &add_insn.to_le_bytes())?;
            m2.put(base + 4, &0xe12f_ff1eu32.to_le_bytes())?;
        }
        m2.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m2.vm.cpu.set_isa_mode(0);
        set(&mut m2.vm.cpu, 0, 100);
        m2.vm.cpu.write_pc(0x1000);
        set(&mut m2.vm.cpu, 14, 0x1000);
        assert_eq!(m2.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m2.vm.cpu, 0), 101);
        let after_vm2 = m.world.lifts.async_link_stats();
        assert_eq!(after_vm2.batches, 1);
        assert_eq!(after_vm2.linked, 6);
        assert_eq!(after_vm2.consumed, 3);
        assert_eq!(m.world.lifts.stats().2, 3);
        Ok(())
    }

    #[test]
    fn opt12_async_batch_link_bounded_high_water_and_persistence_roundtrip() -> Result<()> {
        // 80 distinct non-NAT2 blocks (> MAX_ASYNC_LINK_BATCH=64) plus 1 seed block to init JIT.
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 16;
        m.world.lifts.enable_persistence(true);
        // Seed block at 0x1000 (sync-compiled first so SharedCode.jit is initialized).
        m.put(0x1000, &0xe280_0001u32.to_le_bytes())?;
        m.put(0x1004, &0xe12f_ff1eu32.to_le_bytes())?;
        for i in 0..80u32 {
            let base = 0x1010 + i * 8;
            let add_insn = 0xe280_0000 | ((i % 200) + 1);
            m.put(base, &add_insn.to_le_bytes())?;
            m.put(base + 4, &0xe12f_ff1eu32.to_le_bytes())?;
        }
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m.vm.cpu.set_isa_mode(0);
        set(&mut m.vm.cpu, 0, 0);

        // Sync-compile seed block (17 visits > jit_warmup=16) with async pool not yet started.
        for _ in 0..17 {
            m.vm.cpu.write_pc(0x1000);
            set(&mut m.vm.cpu, 14, 0x1000);
            assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        }
        assert_eq!(m.world.lifts.stats().3, 1, "seed block initializes SharedCode.jit");
        assert_eq!(m.world.lifts.dirty_counts().1, 1);

        // Now start async pool and warm up all 80 blocks to visit #3 so all 80 compile in parallel.
        m.world
            .lifts
            .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
        for i in 0..80u32 {
            let addr = (0x1010 + i * 8) as u64;
            for _ in 0..3 {
                m.vm.cpu.write_pc(addr);
                set(&mut m.vm.cpu, 14, addr as u32);
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
            }
        }

        // Wait until the first high-water batch links (capped at <= 64 in one collect call).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while m.world.lifts.async_link_stats().batches == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            m.world.lifts.collect_async_compiled();
        }
        let first_flush = m.world.lifts.async_link_stats();
        assert_eq!(first_flush.batches, 1);
        assert!(
            first_flush.linked > 0 && first_flush.linked <= 64,
            "single collect_async_compiled must cap batch size at <= 64, got {}",
            first_flush.linked
        );

        // Drain until all 80 blocks are either linked or pending in SharedCode.
        while m.world.lifts.async_link_stats().linked + m.world.lifts.async_link_stats().pending < 80
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
            m.world.lifts.collect_async_compiled();
        }
        assert_eq!(
            m.world.lifts.dirty_counts().1,
            1 + 80,
            "dirty_native must count each persisted block once across linked + pending"
        );

        // Export cache: flush_all drains remaining pending blocks and writes valid NAT2 archive+image.
        let tmp_dir = std::env::temp_dir().join(format!("alumina-opt12-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;
        let ir_path = tmp_dir.join("lifts.ir");
        let nat_path = tmp_dir.join("native.bin");
        let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), &m.vm.cpu);
        let (exported_groups, exported_native) = m.world.lifts.export_cache(&ir_path, &nat_path, identity)?;
        assert_eq!(m.world.lifts.async_link_stats().pending, 0, "export_cache must flush all pending");
        assert_eq!(exported_groups, 81);
        assert_eq!(exported_native, 81);
        assert_eq!(m.world.lifts.dirty_counts().1, 81, "no double-counting after export flush");

        // Reload exported NAT2 cache in a fresh Machine: must hit NAT2 directly with 0 async batch-links.
        let mut r = fixture()?;
        r.vm.enable_jit = true;
        r.vm.jit_warmup = 16;
        let arch = icicle_vm::LiftArchive::from_owned(std::fs::read(&ir_path)?)
            .expect("reopen exported lifts.ir");
        let img = icicle_vm::NativeImage::from_bytes(
            std::sync::Arc::from(std::fs::read(&nat_path)?),
            identity,
        )?
        .expect("reopen exported native.bin");
        r.world.lifts.use_archive(arch);
        r.world.lifts.use_native_image(img);
        for i in 0..80u32 {
            let base = 0x1010 + i * 8;
            let add_insn = 0xe280_0000 | ((i % 200) + 1);
            r.put(base, &add_insn.to_le_bytes())?;
            r.put(base + 4, &0xe12f_ff1eu32.to_le_bytes())?;
        }
        r.vm.share_text(0x1000..0x2000, &r.world.lifts);
        r.vm.cpu.set_isa_mode(0);
        set(&mut r.vm.cpu, 0, 10);
        let target_addr = (0x1010 + 79 * 8) as u64;
        r.vm.cpu.write_pc(target_addr);
        set(&mut r.vm.cpu, 14, target_addr as u32);
        assert_eq!(r.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&r.vm.cpu, 0), 10 + 80);
        assert_eq!(r.world.lifts.stats().1, 1, "reloaded block must hit NAT2 image");
        assert_eq!(r.world.lifts.async_link_stats().batches, 0, "NAT2 path must stay untouched");

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn opt12_async_batch_link_respects_breakpoints_and_code_mutation() -> Result<()> {
        // Version 1 at 0x1000: add r0, r0, #5; bx lr
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 8;
        m.put(0x1000, &0xe280_0005u32.to_le_bytes())?;
        m.put(0x1004, &0xe12f_ff1eu32.to_le_bytes())?;
        m.world
            .lifts
            .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m.vm.cpu.set_isa_mode(0);
        set(&mut m.vm.cpu, 0, 0);

        for _ in 0..3 {
            m.vm.cpu.write_pc(0x1000);
            set(&mut m.vm.cpu, 14, 0x1000);
            assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while m.world.lifts.async_link_stats().pending == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            m.world.lifts.collect_async_compiled();
        }
        // Demand once so it batch-links.
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 14, 0x1000);
        assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 20);
        assert_eq!(m.world.lifts.async_link_stats().linked, 1);

        // 1. Setting a breakpoint must bypass batch-linked native code and stop on Breakpoint.
        assert!(m.vm.add_breakpoint(0x1000));
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 14, 0x1000);
        assert_eq!(m.vm.step(2), VmExit::Breakpoint);
        assert_eq!(reg(&m.vm.cpu, 0), 20, "breakpoint must stop before executing add r0, #5");

        // 2. A second VM with mutated bytes at 0x1000 (add r0, r0, #9) must NOT execute stale v1 code.
        let mut m2 = fixture()?;
        m2.vm.enable_jit = true;
        m2.vm.jit_warmup = 0;
        m2.put(0x1000, &0xe280_0009u32.to_le_bytes())?;
        m2.put(0x1004, &0xe12f_ff1eu32.to_le_bytes())?;
        m2.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m2.vm.cpu.set_isa_mode(0);
        set(&mut m2.vm.cpu, 0, 100);
        m2.vm.cpu.write_pc(0x1000);
        set(&mut m2.vm.cpu, 14, 0x1000);
        assert_eq!(m2.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m2.vm.cpu, 0), 109, "mutated guest bytes must never reuse stale batch-linked native");
        Ok(())
    }

    #[test]
    fn opt12_async_batch_link_jit_none_export_and_compile_true_path() -> Result<()> {
        // Part A: `export_cache()` while SharedCode.jit is still `None` must move pending_async to
        // `prepared` and export valid native code without losing any entries.
        let mut m = fixture()?;
        m.vm.enable_jit = true;
        m.vm.jit_warmup = 16;
        m.world.lifts.enable_persistence(true);
        for i in 0..3u32 {
            let base = 0x1000 + i * 8;
            let add_insn = 0xe280_0000 | (i + 7);
            m.put(base, &add_insn.to_le_bytes())?;
            m.put(base + 4, &0xe12f_ff1eu32.to_le_bytes())?;
        }
        m.world
            .lifts
            .start_async_compiler(m.template.clone(), Machine::cpu_config(true));
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);
        m.vm.cpu.set_isa_mode(0);
        set(&mut m.vm.cpu, 0, 0);

        for i in 0..3u32 {
            let addr = (0x1000 + i * 8) as u64;
            for _ in 0..3 {
                m.vm.cpu.write_pc(addr);
                set(&mut m.vm.cpu, 14, addr as u32);
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while m.world.lifts.async_link_stats().pending < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            m.world.lifts.collect_async_compiled();
        }
        assert_eq!(m.world.lifts.async_link_stats().pending, 3);
        assert_eq!(m.world.lifts.dirty_counts().1, 3);

        let tmp_dir = std::env::temp_dir().join(format!("alumina-opt12-jitnone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;
        let ir_path = tmp_dir.join("lifts.ir");
        let nat_path = tmp_dir.join("native.bin");
        let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), &m.vm.cpu);
        let (exported_groups, exported_native) = m.world.lifts.export_cache(&ir_path, &nat_path, identity)?;
        assert_eq!(exported_groups, 3);
        assert_eq!(exported_native, 3, "jit==None export must preserve all pending async native entries");
        assert_eq!(m.world.lifts.async_link_stats().pending, 0);

        // Now run with jit_warmup=0 (`compile=true`): links from fallback `prepared` cleanly with 0 sync compiles.
        m.vm.jit_warmup = 0;
        set(&mut m.vm.cpu, 0, 50);
        m.vm.cpu.write_pc(0x1000);
        set(&mut m.vm.cpu, 14, 0x1000);
        assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&m.vm.cpu, 0), 57);
        assert_eq!(m.world.lifts.stats().3, 0, "fallback prepared must link without sync compile");
        assert_eq!(m.world.lifts.dirty_counts().1, 3, "dirty_native must not double-count on prepared link");

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn opt13_runtime_lifter_unoptimized_differential_arm_thumb_flags_mem_exceptions() -> Result<()> {
        #[derive(Debug, PartialEq, Eq)]
        struct Snapshot {
            exit: VmExit,
            exc_code: u32,
            exc_val: u64,
            icount: u64,
            regs: [u32; 16],
            flags: [u8; 4],
            fpscr: u32,
            mem: Vec<u8>,
        }

        let run_case = |optimize: bool,
                        jit: bool,
                        isa_mode: u8,
                        code: &[u8],
                        init_regs: &[(usize, u32)],
                        init_mem: &[(u32, &[u8])],
                        mem_dump: (u32, usize),
                        max_steps: u64|
         -> Result<Snapshot> {
            let mut m = fixture()?;
            m.vm.lifter.settings.optimize = optimize;
            m.vm.enable_jit = jit;
            m.vm.jit_warmup = 0;
            // Executable code page at 0x1000, RW data scratch page at 0x2000.
            m.put(0x1000, code)?;
            m.put(0x2000, &[0u8; 64])?;
            for &(addr, bytes) in init_mem {
                m.put(addr, bytes)?;
            }
            m.vm.cpu.set_isa_mode(isa_mode);
            for &(r, v) in init_regs {
                set(&mut m.vm.cpu, r, v);
            }
            m.vm.cpu.write_pc(0x1000);
            let exit = m.vm.step(max_steps);
            let mut regs = [0u32; 16];
            for i in 0..15 {
                regs[i] = reg(&m.vm.cpu, i);
            }
            regs[15] = m.vm.cpu.read_pc() as u32;
            let flags = [
                m.vm.cpu.read_var::<u8>(m.vm.cpu.arch.sleigh.get_varnode("NG").unwrap()),
                m.vm.cpu.read_var::<u8>(m.vm.cpu.arch.sleigh.get_varnode("ZR").unwrap()),
                m.vm.cpu.read_var::<u8>(m.vm.cpu.arch.sleigh.get_varnode("CY").unwrap()),
                m.vm.cpu.read_var::<u8>(m.vm.cpu.arch.sleigh.get_varnode("OV").unwrap()),
            ];
            let fpscr = m.vm.cpu.read_var::<u32>(m.vm.cpu.arch.sleigh.get_varnode("fpscr").unwrap());
            let mut mem = vec![0u8; mem_dump.1];
            m.vm.cpu.mem.read_bytes(mem_dump.0 as u64, &mut mem, icicle_vm::cpu::mem::perm::NONE)?;
            let (exc_code, exc_val) = if matches!(exit, VmExit::InstructionLimit) {
                (0, 0)
            } else {
                (m.vm.cpu.exception.code, m.vm.cpu.exception.value)
            };
            Ok(Snapshot {
                exit,
                exc_code,
                exc_val,
                icount: m.vm.cpu.icount,
                regs,
                flags,
                fpscr,
                mem,
            })
        };

        let check_4way = |label: &str,
                          isa_mode: u8,
                          code: &[u8],
                          init_regs: &[(usize, u32)],
                          init_mem: &[(u32, &[u8])],
                          mem_dump: (u32, usize),
                          max_steps: u64|
         -> Result<Snapshot> {
            let oracle_interp = run_case(true, false, isa_mode, code, init_regs, init_mem, mem_dump, max_steps)?;
            let oracle_jit = run_case(true, true, isa_mode, code, init_regs, init_mem, mem_dump, max_steps)?;
            let unopt_interp = run_case(false, false, isa_mode, code, init_regs, init_mem, mem_dump, max_steps)?;
            let unopt_jit = run_case(false, true, isa_mode, code, init_regs, init_mem, mem_dump, max_steps)?;
            assert_eq!(oracle_jit, oracle_interp, "{label}: opt+jit diverged from opt+interp");
            assert_eq!(unopt_interp, oracle_interp, "{label}: unopt+interp diverged from opt+interp");
            assert_eq!(unopt_jit, oracle_interp, "{label}: unopt+jit diverged from opt+interp");
            Ok(oracle_interp)
        };

        // Case 1: ARM conditional execution, flags (ADDS/SUBS/CMP/ADCS vs non-S ADD), conditional
        // stores/loads (taken & skipped), PC-relative LDR, BL/BX lr, and BNE loop.
        let arm_words: [u32; 16] = [
            0xe3a0_0005, // mov r0, #5
            0xe350_0005, // cmp r0, #5          -> Z=1, C=1, N=0, V=0
            0x0280_100a, // addeq r1, r0, #10   -> taken: r1 = 15 (flags unchanged!)
            0x1280_2014, // addne r2, r0, #20   -> skipped: r2 stays init
            0xe281_3001, // add r3, r1, #1      -> non-S: r3 = 16, must NOT clobber Z/C/N/V
            0x0584_1000, // streq r1, [r4]      -> taken: mem[0x3000] = 15
            0x1584_2004, // strne r2, [r4, #4]  -> skipped: mem[0x3004] unchanged
            0xe59f_5014, // ldr r5, [pc, #20]   -> loads literal at 0x101c + 8 + 20 = 0x1038
            0xeb00_0003, // bl +12 -> 0x1020 + 8 + 12 = 0x1034 (helper: adcs r6, r6, #1; bx lr)
            0xe250_0001, // subs r0, r0, #1     -> loop counter 5..0
            0x1aff_fffc, // bne 0x1020 (0x1028 + 8 - 16 = 0x1020: repeat bl + subs 5 times)
            0xe594_7000, // ldr r7, [r4]        -> r7 = 15
            0xeaff_fffe, // b . (halt loop)
            0xe2b6_6001, // 0x1034: adcs r6, r6, #1
            0xe12f_ff1e, // 0x1038: bx lr  (note: literal at 0x1038!)
            0xdead_beef, // 0x103c: padding
        ];
        let mut arm_bytes = Vec::new();
        for w in arm_words {
            arm_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s1 = check_4way(
            "arm_cond_flags_mem_loop",
            0,
            &arm_bytes,
            &[(2, 0x77), (4, 0x2000), (6, 0)],
            &[(0x2004, &0x1234_5678u32.to_le_bytes())],
            (0x2000, 16),
            64,
        )?;
        assert_eq!(s1.regs[0], 0);
        assert_eq!(s1.regs[1], 15);
        assert_eq!(s1.regs[2], 0x77);
        assert_eq!(s1.regs[3], 16);
        assert_eq!(s1.regs[5], 0xe12f_ff1e);
        assert_eq!(s1.regs[6], 10, "BL helper adcs r6, r6, #1 must run 5 times with C=1");
        assert_eq!(s1.regs[7], 15);
        assert_eq!(&s1.mem[0..8], &[15, 0, 0, 0, 0x78, 0x56, 0x34, 0x12]);

        // Case 2: Thumb / Thumb-2 IT blocks (ITE EQ, ITTE NE, IT AL), flag suppression inside IT,
        // conditional memory store inside IT, CBZ/CBNZ, and POP {r4, pc}.
        // Layout at 0x1000 (Thumb, isa_mode=1):
        let thumb_halfs: [u16; 16] = [
            0x2803, // 0x1000: cmp r0, #3           (r0=3 -> Z=1, C=1)
            0xbf0c, // 0x1002: ite eq               (T=eq, E=ne)
            0x310a, // 0x1004: addeq r1, #10        (taken, inside IT -> flags untouched!)
            0x3214, // 0x1006: addne r2, #20        (skipped)
            0xbf14, // 0x1008: ite ne               (T=ne, E=eq)
            0x6022, // 0x100a: strne r2, [r4]       (skipped)
            0x6061, // 0x100c: streq r1, [r4, #4]   (taken -> [0x3004] = r1)
            0xbfe8, // 0x100e: it al                (cond_full=14 edge case!)
            0x3307, // 0x1010: addal r3, #7         (always taken -> r3 += 7)
            0xb908, // 0x1012: cbnz r0, +2 -> 0x1018 (r0=3 -> taken)
            0x20ff, // 0x1014: movs r0, #0xff       (skipped)
            0xbf00, // 0x1016: nop
            0xb125, // 0x1018: cbz r5, +8 -> 0x1024 (r5=0 -> taken)
            0x20ee, // 0x101a: movs r0, #0xee       (skipped)
            0xbf00, // 0x101c: nop
            0xe7fe, // 0x101e: b .
        ];
        let mut thumb_bytes = Vec::new();
        for h in thumb_halfs {
            thumb_bytes.extend_from_slice(&h.to_le_bytes());
        }
        // Append at 0x1020..0x1028: nop; nop; pop {r4, pc}; b .
        for h in [0xbf00u16, 0xbf00, 0xbd10, 0xe7fe] {
            thumb_bytes.extend_from_slice(&h.to_le_bytes());
        }
        // Stack at 0x3020 holds [saved_r4 = 0x55aa, return_pc = 0x1027 (Thumb -> 0x1026 `b .`)]
        let mut stack_init = Vec::new();
        stack_init.extend_from_slice(&0x55aa_1122u32.to_le_bytes());
        stack_init.extend_from_slice(&0x1027u32.to_le_bytes());
        let s2 = check_4way(
            "thumb_it_ital_cbz_pop_pc",
            1,
            &thumb_bytes,
            &[(0, 3), (1, 1), (2, 2), (3, 10), (4, 0x2000), (5, 0), (13, 0x2020)],
            &[(0x2000, &0xaabb_ccdd_u32.to_le_bytes()), (0x2020, &stack_init)],
            (0x2000, 40),
            32,
        )?;
        assert_eq!(s2.regs[0], 3);
        assert_eq!(s2.regs[1], 11);
        assert_eq!(s2.regs[2], 2);
        assert_eq!(s2.regs[3], 17);
        assert_eq!(s2.regs[4], 0x55aa_1122);
        assert_eq!(&s2.mem[0..8], &[0xdd, 0xcc, 0xbb, 0xaa, 11, 0, 0, 0]);

        // Case 3: Mid-block unmapped MemRead fault (verifies partial icount & exception state).
        let fault_read: [u32; 4] = [
            0xe280_0001, // add r0, r0, #1
            0xe280_0002, // add r0, r0, #2
            0xe591_2000, // ldr r2, [r1]   -> unmapped 0x4000_0000 fault!
            0xe280_0004, // add r0, r0, #4 (must NOT execute)
        ];
        let mut fr_bytes = Vec::new();
        for w in fault_read {
            fr_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s3 = check_4way("mid_block_mem_read_fault", 0, &fr_bytes, &[(0, 10), (1, 0x4000_0000)], &[], (0x2000, 8), 16)?;
        assert_eq!(s3.regs[0], 13);
        assert_eq!(s3.icount, 3);
        assert_eq!(s3.exc_val, 0x4000_0000);

        // Case 4: Unmapped MemWrite fault.
        let fault_write: [u32; 3] = [
            0xe280_0005, // add r0, r0, #5
            0xe581_0000, // str r0, [r1]   -> unmapped 0x4000_0004 fault!
            0xe280_0009, // add r0, r0, #9 (must NOT execute)
        ];
        let mut fw_bytes = Vec::new();
        for w in fault_write {
            fw_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s4 = check_4way("mem_write_fault", 0, &fw_bytes, &[(0, 7), (1, 0x4000_0004)], &[], (0x2000, 8), 16)?;
        assert_eq!(s4.regs[0], 12);
        assert_eq!(s4.icount, 2);
        assert_eq!(s4.exc_val, 0x4000_0004);

        // Case 5: SVC #0 trap (exact PC/regs/flags/icount).
        let svc_words: [u32; 3] = [
            0xe350_0000, // cmp r0, #0 -> Z=1, C=1
            0xef00_0000, // svc #0
            0xe280_0001, // add r0, r0, #1
        ];
        let mut svc_bytes = Vec::new();
        for w in svc_words {
            svc_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s5 = check_4way("svc_trap", 0, &svc_bytes, &[(0, 0), (12, 0x20)], &[], (0x2000, 8), 16)?;
        assert_eq!(s5.icount, 2);
        assert_eq!(s5.flags, [0, 1, 1, 0]);

        // Case 6: UDF (InvalidInstruction) trap.
        let udf_words: [u32; 2] = [0xe280_0003, 0xe7f0_00f0]; // add r0, #3; udf #0
        let mut udf_bytes = Vec::new();
        for w in udf_words {
            udf_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s6 = check_4way("udf_invalid_insn", 0, &udf_bytes, &[(0, 4)], &[], (0x2000, 8), 16)?;
        assert_eq!(s6.regs[0], 7);

        // Case 7: Self-modifying code (allow_code_updates = true) on RWX page.
        // First calls 0x1014 (`add r0, #1; bx lr`) so it is lifted/JITted into code cache,
        // then overwrites 0x1014 with `add r0, #9` (0xe280_0009) triggering real SMC invalidation,
        // then calls 0x1014 again (10 + 1 + 9 = 20).
        let smc_words: [u32; 7] = [
            0xeb00_0003, // 0x1000: bl 0x1014 (0x1000 + 8 + 12 = 0x1014 -> add r0, #1)
            0xe581_2000, // 0x1004: str r2, [r1] (r1=0x1014, r2=0xe280_0009 -> triggers SMC!)
            0xeb00_0001, // 0x1008: bl 0x1014 (0x1008 + 8 + 4 = 0x1014 -> add r0, #9)
            0xeaff_fffe, // 0x100c: b .
            0xe1a0_0000, // 0x1010: nop
            0xe280_0001, // 0x1014: initially add r0, #1 -> overwritten to add r0, #9
            0xe12f_ff1e, // 0x1018: bx lr
        ];
        let mut smc_bytes = Vec::new();
        for w in smc_words {
            smc_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let s7 = check_4way(
            "self_modifying_code",
            0,
            &smc_bytes,
            &[(0, 10), (1, 0x1014), (2, 0xe280_0009)],
            &[],
            (0x1000, 28),
            24,
        )?;
        assert_eq!(s7.regs[0], 20, "SMC must invalidate cached block and execute patched add r0, #9 (10+1+9=20)");
        Ok(())
    }

    #[test]
    fn opt13_unoptimized_cache_export_and_optimized_reload_roundtrip() -> Result<()> {
        let tmp_dir = std::env::temp_dir().join(format!("alumina-opt13-cache-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;

        // Program 1 (0x1000, ARM): conditional flag + store + return (will be async-compiled into native.bin).
        let prog_arm: [u32; 5] = [
            0xe350_0005, // cmp r0, #5
            0x0280_100a, // addeq r1, r0, #10
            0x0584_1000, // streq r1, [r4]
            0xe281_1001, // add r1, r1, #1
            0xe12f_ff1e, // bx lr
        ];
        let mut arm_bytes = Vec::new();
        for w in prog_arm {
            arm_bytes.extend_from_slice(&w.to_le_bytes());
        }

        // Program 2 (0x1100, Thumb): IT block + mid-block MemRead fault (exercising jit_exit_before_end_of_block
        // + ensure_block_pcode materializing unoptimized FastRecord IR inside an optimize=true consumer!).
        let prog_thumb: [u16; 6] = [
            0x2803, // cmp r0, #3
            0xbf08, // it eq
            0x3104, // addeq r1, #4
            0x6812, // ldr r2, [r2] -> unmapped 0x4000_0000 fault!
            0x3109, // adds r1, #9 (must NOT run)
            0x4770, // bx lr
        ];
        let mut thumb_bytes = Vec::new();
        for h in prog_thumb {
            thumb_bytes.extend_from_slice(&h.to_le_bytes());
        }

        // Program 3 (0x1200, ARM): executed ONLY ONCE (no native_slot -> tests uncompiled IR restore by optimize=true!).
        let prog_cold: [u32; 3] = [
            0xe280_002a, // add r0, r0, #42
            0xe250_3002, // subs r3, r0, #2
            0xe12f_ff1e, // bx lr
        ];
        let mut cold_bytes = Vec::new();
        for w in prog_cold {
            cold_bytes.extend_from_slice(&w.to_le_bytes());
        }

        let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let fingerprint = "opt13-roundtrip-fp";

        // 1. Producer VM (candidate298: optimize=false) lifts & exports disk cache.
        {
            let mut prod = fixture()?;
            assert!(!prod.vm.lifter.settings.optimize, "runtime VM default must have optimize=false");
            prod.vm.enable_jit = true;
            prod.vm.jit_warmup = 16;
            prod.world.lifts.enable_persistence(true);
            prod.put(0x1000, &arm_bytes)?;
            prod.put(0x1100, &thumb_bytes)?;
            prod.put(0x1200, &cold_bytes)?;
            prod.put(0x2000, &[0u8; 16])?;
            prod.world
                .lifts
                .start_async_compiler(prod.template.clone(), Machine::cpu_config(true));
            prod.vm.share_text(0x1000..0x2000, &prod.world.lifts);

            // Warm prog_arm & prog_thumb (3 visits -> enqueued for async compile into native.bin).
            prod.vm.cpu.set_isa_mode(0);
            for _ in 0..3 {
                set(&mut prod.vm.cpu, 0, 5);
                set(&mut prod.vm.cpu, 1, 0);
                set(&mut prod.vm.cpu, 4, 0x2000);
                set(&mut prod.vm.cpu, 14, 0x1000);
                prod.vm.cpu.write_pc(0x1000);
                assert_eq!(prod.vm.step(5), VmExit::InstructionLimit);
                assert_eq!(reg(&prod.vm.cpu, 1), 16);
            }
            prod.vm.cpu.set_isa_mode(1);
            for _ in 0..3 {
                set(&mut prod.vm.cpu, 0, 3);
                set(&mut prod.vm.cpu, 1, 10);
                set(&mut prod.vm.cpu, 2, 0x4000_0000);
                set(&mut prod.vm.cpu, 14, 0x1101);
                prod.vm.cpu.write_pc(0x1100);
                let _ = prod.vm.step(10);
                assert_eq!(reg(&prod.vm.cpu, 1), 14);
            }
            // Visit prog_cold only ONCE -> stays in lifts.ir WITHOUT native_slot.
            prod.vm.cpu.set_isa_mode(0);
            set(&mut prod.vm.cpu, 0, 10);
            set(&mut prod.vm.cpu, 14, 0x1200);
            prod.vm.cpu.write_pc(0x1200);
            assert_eq!(prod.vm.step(3), VmExit::InstructionLimit);
            assert_eq!(reg(&prod.vm.cpu, 0), 52);
            assert_eq!(reg(&prod.vm.cpu, 3), 50);

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while prod.world.lifts.async_link_stats().pending < 2 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
                prod.world.lifts.collect_async_compiled();
            }
            assert!(prod.world.lifts.async_link_stats().pending >= 2);
            let saved = crate::startup::save_disk_cache(
                &prod.world.lifts,
                &prod.vm.cpu,
                &spec,
                &tmp_dir,
                fingerprint,
            )?;
            let (groups, native) = saved.expect("disk cache should be saved");
            assert_eq!(groups, 3);
            assert_eq!(native, 2);
        }

        // 2. Reload into BOTH an optimize=true VM (simulating candidate297 reading candidate298's cache!)
        //    AND an optimize=false VM (same-volume reload), verifying identical results & cache hits.
        for consumer_optimize in [true, false] {
            let mut cons = fixture()?;
            cons.vm.lifter.settings.optimize = consumer_optimize;
            cons.vm.enable_jit = true;
            cons.vm.jit_warmup = 0;
            cons.put(0x1000, &arm_bytes)?;
            cons.put(0x1100, &thumb_bytes)?;
            cons.put(0x1200, &cold_bytes)?;
            cons.put(0x2000, &[0u8; 16])?;
            let loaded = crate::startup::install_disk_cache(
                &cons.world.lifts,
                &cons.vm.cpu,
                &spec,
                &tmp_dir,
                fingerprint,
            )?;
            assert!(loaded, "consumer optimize={consumer_optimize} must load candidate298 cache");
            cons.vm.share_text(0x1000..0x2000, &cons.world.lifts);

            // Execute native-backed ARM block
            cons.vm.cpu.set_isa_mode(0);
            set(&mut cons.vm.cpu, 0, 5);
            set(&mut cons.vm.cpu, 1, 0);
            set(&mut cons.vm.cpu, 4, 0x2000);
            set(&mut cons.vm.cpu, 14, 0x1000);
            cons.vm.cpu.write_pc(0x1000);
            assert_eq!(cons.vm.step(5), VmExit::InstructionLimit);
            assert_eq!(reg(&cons.vm.cpu, 1), 16);
            let mut word = [0u8; 4];
            cons.vm.cpu.mem.read_bytes(0x2000, &mut word, icicle_vm::cpu::mem::perm::NONE)?;
            assert_eq!(u32::from_le_bytes(word), 15);

            // Execute native-backed Thumb IT block that faults mid-block (forces ensure_block_pcode!)
            cons.vm.cpu.set_isa_mode(1);
            let ic_before = cons.vm.cpu.icount;
            set(&mut cons.vm.cpu, 0, 3);
            set(&mut cons.vm.cpu, 1, 10);
            set(&mut cons.vm.cpu, 2, 0x4000_0000);
            set(&mut cons.vm.cpu, 14, 0x1101);
            cons.vm.cpu.write_pc(0x1100);
            let _ = cons.vm.step(10);
            assert_eq!(reg(&cons.vm.cpu, 1), 14);
            assert_eq!(cons.vm.cpu.exception.value, 0x4000_0000);
            assert_eq!(
                cons.vm.cpu.icount - ic_before,
                4,
                "mid-block fault icount must match exact instruction count via ensure_block_pcode (consumer optimize={consumer_optimize})"
            );

            // Execute IR-only (no native_slot) ARM block restored from candidate298 lifts.ir
            cons.vm.cpu.set_isa_mode(0);
            set(&mut cons.vm.cpu, 0, 10);
            set(&mut cons.vm.cpu, 14, 0x1200);
            cons.vm.cpu.write_pc(0x1200);
            assert_eq!(cons.vm.step(3), VmExit::InstructionLimit);
            assert_eq!(reg(&cons.vm.cpu, 0), 52);
            assert_eq!(reg(&cons.vm.cpu, 3), 50);

            let (hits, misses, image_hits, _, _) = cons.world.lifts.cache_hit_stats();
            assert_eq!(hits, 3, "all 3 blocks must restore from candidate298 cache");
            assert_eq!(misses, 0, "zero re-lifts expected on cache reload");
            assert_eq!(image_hits, 2, "2 native blocks must hit candidate298 native.bin");
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn opt14_defer_and_release_pcode_producer_consumer_fault_bp_injector_smc_export() -> Result<()> {
        use icicle_vm::cpu::lifter::{BlockGroup, BlockTable};
        use icicle_vm::injector::CodeInjector;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        // Shared ARM + Thumb test programs:
        // 0x1000 (ARM): r1 = r0 + 7; str r1, [r4]; add r0, r0, #1; bx lr  (4 insns)
        let arm_words: [u32; 4] = [
            0xe280_1007, // add r1, r0, #7
            0xe584_1000, // str r1, [r4]
            0xe280_0001, // add r0, r0, #1
            0xe12f_ff1e, // bx lr
        ];
        let mut arm_bytes = Vec::new();
        for w in arm_words {
            arm_bytes.extend_from_slice(&w.to_le_bytes());
        }

        // 0x1100 (Thumb): ITTE eq + mid-block MemRead fault at insn #4 (exact icount == 4)
        //   0x1100: cmp r0, #3      (0x2803)
        //   0x1102: itte eq         (0xbf04)
        //   0x1104: addeq r1, #4    (0x3104)
        //   0x1106: ldreq r3, [r2]  (0x6813) -> faults when r2 = 0x4000_0000
        //   0x1108: addne r1, #9    (0x3109)
        //   0x110a: bx lr           (0x4770)
        let thumb_halfs: [u16; 6] = [0x2803, 0xbf04, 0x3104, 0x6813, 0x3109, 0x4770];
        let mut thumb_bytes = Vec::new();
        for h in thumb_halfs {
            thumb_bytes.extend_from_slice(&h.to_le_bytes());
        }

        // 0x1200 (ARM, for SMC): mov r0, #10; bx lr
        let smc_v1: [u8; 8] = [
            0x0a, 0x00, 0xa0, 0xe3, // mov r0, #10
            0x1e, 0xff, 0x2f, 0xe1, // bx lr
        ];
        let smc_v2: [u8; 8] = [
            0x14, 0x00, 0xa0, 0xe3, // mov r0, #20
            0x1e, 0xff, 0x2f, 0xe1, // bx lr
        ];

        // 0x1010 (ARM): svc #0 (clean stop without exhausting fuel on 0x1000)
        let svc_bytes: [u8; 4] = 0xef00_0000u32.to_le_bytes();

        let lifts = icicle_vm::SharedLifts::default();
        lifts.enable_persistence(true);

        // --- 1. First producing VM (VM1): lifts & sync-compiles -> local pcode released after exact equivalence ---
        let mut vm1 = fixture()?;
        vm1.vm.enable_jit = true;
        vm1.vm.jit_warmup = 0;
        vm1.put(0x1000, &arm_bytes)?;
        vm1.put(0x1010, &svc_bytes)?;
        vm1.put(0x1100, &thumb_bytes)?;
        vm1.put(0x1200, &smc_v1)?;
        vm1.put(0x2000, &[0u8; 16])?;
        vm1.vm.share_text(0x1000..0x2000, &lifts);

        vm1.vm.cpu.set_isa_mode(0);
        set(&mut vm1.vm.cpu, 0, 5);
        set(&mut vm1.vm.cpu, 1, 0);
        set(&mut vm1.vm.cpu, 4, 0x2000);
        set(&mut vm1.vm.cpu, 14, 0x1010);
        vm1.vm.cpu.write_pc(0x1000);
        assert_eq!(vm1.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm1.vm.cpu, 0), 6);
        assert_eq!(reg(&vm1.vm.cpu, 1), 12);

        let st_after_vm1 = lifts.pcode_memory_stats();
        assert!(st_after_vm1.released_groups >= 1, "VM1 must release local pcode after native install");
        assert!(st_after_vm1.released_cap_bytes > 0, "VM1 must report released pcode capacity bytes");
        assert!(
            vm1.vm.code.blocks[0].pcode.instructions.is_empty(),
            "VM1 local block 0x1000 for native-installed group must be empty"
        );

        // --- 2. Subsequent VM (VM2): restores DEFERRED from non-NAT2 native CachedGroup (zero pcode clone!) ---
        let mut vm2 = fixture()?;
        vm2.vm.enable_jit = true;
        vm2.vm.jit_warmup = 0;
        vm2.put(0x1000, &arm_bytes)?;
        vm2.put(0x1010, &svc_bytes)?;
        vm2.put(0x1100, &thumb_bytes)?;
        vm2.put(0x1200, &smc_v1)?;
        vm2.put(0x2000, &[0u8; 16])?;
        vm2.vm.share_text(0x1000..0x2000, &lifts);

        vm2.vm.cpu.set_isa_mode(0);
        set(&mut vm2.vm.cpu, 0, 5);
        set(&mut vm2.vm.cpu, 1, 0);
        set(&mut vm2.vm.cpu, 4, 0x2000);
        set(&mut vm2.vm.cpu, 14, 0x1010);
        vm2.vm.cpu.write_pc(0x1000);
        assert_eq!(vm2.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm2.vm.cpu, 0), 6);
        assert_eq!(reg(&vm2.vm.cpu, 1), 12);
        let mut w = [0u8; 4];
        vm2.vm.cpu.mem.read_bytes(0x2000, &mut w, icicle_vm::cpu::mem::perm::NONE)?;
        assert_eq!(u32::from_le_bytes(w), 12);

        let st_after_vm2 = lifts.pcode_memory_stats();
        assert!(
            st_after_vm2.deferred_non_nat2_restores >= 1 && st_after_vm2.deferred_non_nat2_bytes > 0,
            "VM2 must defer non-NAT2 pcode on restore: {st_after_vm2:?}"
        );
        assert!(
            vm2.vm.code.blocks[0].pcode.instructions.is_empty(),
            "VM2 restored deferred block 0x1000 must remain empty"
        );

        // --- 2b. Low-fuel interpreter fallback on deferred block (exact icount=2 via ensure_block_pcode) ---
        let mut vm_interp = fixture()?;
        vm_interp.vm.enable_jit = true;
        vm_interp.vm.jit_warmup = 0;
        vm_interp.put(0x1000, &arm_bytes)?;
        vm_interp.put(0x2000, &[0u8; 16])?;
        vm_interp.vm.share_text(0x1000..0x2000, &lifts);
        vm_interp.vm.cpu.set_isa_mode(0);
        set(&mut vm_interp.vm.cpu, 0, 5);
        set(&mut vm_interp.vm.cpu, 1, 0);
        set(&mut vm_interp.vm.cpu, 4, 0x2000);
        set(&mut vm_interp.vm.cpu, 14, 0x1000);
        vm_interp.vm.cpu.write_pc(0x1000);
        let remat_if0 = lifts.pcode_memory_stats().rematerializations;
        let ic_if0 = vm_interp.vm.cpu.icount;
        assert_eq!(vm_interp.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(vm_interp.vm.cpu.icount - ic_if0, 2);
        assert_eq!(vm_interp.vm.cpu.read_pc(), 0x1008);
        assert_eq!(reg(&vm_interp.vm.cpu, 1), 12);
        assert!(lifts.pcode_memory_stats().rematerializations > remat_if0);

        // --- 3. Mid-block fault & exact icount on BOTH VM1 (released) & VM2 (deferred) vs non-shared ref ---
        let mut vm_ref = fixture()?;
        vm_ref.vm.enable_jit = false;
        vm_ref.put(0x1100, &thumb_bytes)?;
        vm_ref.vm.cpu.set_isa_mode(1);
        set(&mut vm_ref.vm.cpu, 0, 3);
        set(&mut vm_ref.vm.cpu, 1, 10);
        set(&mut vm_ref.vm.cpu, 2, 0x4000_0000);
        set(&mut vm_ref.vm.cpu, 14, 0x1101);
        vm_ref.vm.cpu.write_pc(0x1100);
        let ref_ic0 = vm_ref.vm.cpu.icount;
        let ref_exit = vm_ref.vm.step(10);
        let ref_ic = vm_ref.vm.cpu.icount - ref_ic0;
        let ref_r1 = reg(&vm_ref.vm.cpu, 1);
        let ref_exc = (vm_ref.vm.cpu.exception.code, vm_ref.vm.cpu.exception.value);
        assert_eq!(ref_ic, 4);

        // Run Thumb block on VM1 first (non-faulting r2=0x2000, lr=0x1010 svc #0 so 0x1100 finishes in JIT & releases pcode!)
        vm1.vm.cpu.set_isa_mode(1);
        set(&mut vm1.vm.cpu, 0, 3);
        set(&mut vm1.vm.cpu, 1, 10);
        set(&mut vm1.vm.cpu, 2, 0x2000);
        set(&mut vm1.vm.cpu, 14, 0x1010);
        vm1.vm.cpu.write_pc(0x1100);
        assert_eq!(vm1.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        let thumb_blk_id = vm1.vm.code.map[&icicle_vm::cpu::lifter::BlockKey { vaddr: 0x1100, isa_mode: 1 }].blocks.0;
        assert!(vm1.vm.code.blocks[thumb_blk_id].pcode.instructions.is_empty());

        // Now trigger mid-block fault on VM1 (released) AND VM2 (deferred restore) -> both must rematerialize!
        let remat_before = lifts.pcode_memory_stats().rematerializations;
        for (label, m) in [("vm1_released", &mut vm1), ("vm2_deferred", &mut vm2)] {
            m.vm.cpu.set_isa_mode(1);
            set(&mut m.vm.cpu, 0, 3);
            set(&mut m.vm.cpu, 1, 10);
            set(&mut m.vm.cpu, 2, 0x4000_0000);
            set(&mut m.vm.cpu, 14, 0x1101);
            m.vm.cpu.write_pc(0x1100);
            let ic0 = m.vm.cpu.icount;
            let exit = m.vm.step(10);
            assert_eq!(exit, ref_exit, "{label}: VmExit mismatch");
            assert_eq!(m.vm.cpu.icount - ic0, ref_ic, "{label}: exact mid-block icount mismatch");
            assert_eq!(reg(&m.vm.cpu, 1), ref_r1, "{label}: r1 mismatch");
            assert_eq!((m.vm.cpu.exception.code, m.vm.cpu.exception.value), ref_exc, "{label}: exception mismatch");
        }
        assert!(
            lifts.pcode_memory_stats().rematerializations >= remat_before + 2,
            "both VM1 and VM2 must have rematerialized deferred pcode on mid-block fault"
        );

        // --- 4. Dynamic breakpoint added to an ALREADY-deferred block on VM2 (at mid-block 0x1008!) ---
        assert!(
            vm2.vm.code.blocks[0].pcode.instructions.is_empty(),
            "0x1000 block in VM2 should still be deferred before add_breakpoint"
        );
        let remat_bp_before = lifts.pcode_memory_stats().rematerializations;
        assert!(vm2.vm.add_breakpoint(0x1008));
        assert!(
            lifts.pcode_memory_stats().rematerializations > remat_bp_before,
            "add_breakpoint must materialize overlapping deferred block"
        );
        assert!(
            !vm2.vm.code.blocks[0].pcode.instructions.is_empty() && vm2.vm.code.blocks[0].breakpoints == 1,
            "add_breakpoint must mark breakpoint=1 on materialized block"
        );
        vm2.vm.cpu.set_isa_mode(0);
        set(&mut vm2.vm.cpu, 0, 5);
        set(&mut vm2.vm.cpu, 1, 0);
        set(&mut vm2.vm.cpu, 4, 0x2000);
        set(&mut vm2.vm.cpu, 14, 0x1000);
        vm2.vm.cpu.write_pc(0x1000);
        let bp_ic0 = vm2.vm.cpu.icount;
        assert_eq!(vm2.vm.step(10), VmExit::Breakpoint);
        assert_eq!(vm2.vm.cpu.read_pc(), 0x1008);
        assert_eq!(vm2.vm.cpu.icount - bp_ic0, 2, "exact icount up to mid-block breakpoint");
        assert!(vm2.vm.remove_breakpoint(0x1008));
        assert_eq!(vm2.vm.step(2), VmExit::InstructionLimit);
        assert_eq!(reg(&vm2.vm.cpu, 0), 6);

        // --- 5. Injector-modified local IR MUST NOT be released or masked by shared native ---
        struct TestNoopInjector(Arc<AtomicUsize>);
        impl CodeInjector for TestNoopInjector {
            fn inject(&mut self, _cpu: &mut icicle_vm::cpu::Cpu, group: &BlockGroup, code: &mut BlockTable) {
                self.0.fetch_add(1, Ordering::Relaxed);
                // Append a harmless no-op copy into local IR so it diverges from shared IR.
                if let Some(b) = code.blocks.get_mut(group.blocks.0) {
                    b.pcode.push((pcode::VarNode::NONE, pcode::Op::Copy, pcode::Value::Const(0, 4)));
                }
            }
        }
        let inj_hits = Arc::new(AtomicUsize::new(0));
        let mut vm_inj = fixture()?;
        vm_inj.vm.enable_jit = true;
        vm_inj.vm.jit_warmup = 0;
        vm_inj.put(0x1000, &arm_bytes)?;
        vm_inj.put(0x2000, &[0u8; 16])?;
        vm_inj.vm.share_text(0x1000..0x2000, &lifts);
        vm_inj.vm.add_injector(TestNoopInjector(inj_hits.clone()));
        let rel_before_inj = lifts.pcode_memory_stats().released_groups;
        vm_inj.vm.cpu.set_isa_mode(0);
        set(&mut vm_inj.vm.cpu, 0, 5);
        set(&mut vm_inj.vm.cpu, 1, 0);
        set(&mut vm_inj.vm.cpu, 4, 0x2000);
        set(&mut vm_inj.vm.cpu, 14, 0x1000);
        vm_inj.vm.cpu.write_pc(0x1000);
        assert_eq!(vm_inj.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(reg(&vm_inj.vm.cpu, 0), 6);
        assert!(inj_hits.load(Ordering::Relaxed) >= 1);
        assert_eq!(
            lifts.pcode_memory_stats().released_groups,
            rel_before_inj,
            "injector VM must NEVER release local pcode"
        );
        assert!(
            !vm_inj.vm.code.blocks[0].pcode.instructions.is_empty(),
            "injector-modified local IR must stay intact"
        );

        // --- 6. Real guest-instruction SMC invalidation on released/deferred block (VM1 & VM2) ---
        // 0x1240 (ARM): str r1, [r2]; bx r2 (overwrites 0x1200 with mov r0, #20 then jumps to 0x1200)
        let smc_writer: [u8; 8] = [
            0x00, 0x10, 0x82, 0xe5, // str r1, [r2]
            0x12, 0xff, 0x2f, 0xe1, // bx r2
        ];
        let mov_r0_20: u32 = u32::from_le_bytes([smc_v2[0], smc_v2[1], smc_v2[2], smc_v2[3]]);
        for m in [&mut vm1, &mut vm2] {
            m.put(0x1240, &smc_writer)?;
            m.vm.cpu.mem.allow_code_updates = true;
            m.vm.cpu.set_isa_mode(0);
            set(&mut m.vm.cpu, 0, 0);
            set(&mut m.vm.cpu, 14, 0x1010);
            m.vm.cpu.write_pc(0x1200);
            assert_eq!(m.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
            assert_eq!(reg(&m.vm.cpu, 0), 10);
            // Execute guest SMC writer at 0x1240 -> triggers SelfModifyingCode -> invalidates deferred 0x1200 -> runs new code!
            set(&mut m.vm.cpu, 0, 0);
            set(&mut m.vm.cpu, 1, mov_r0_20);
            set(&mut m.vm.cpu, 2, 0x1200);
            set(&mut m.vm.cpu, 14, 0x1010);
            m.vm.cpu.write_pc(0x1240);
            assert_eq!(m.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
            assert_eq!(reg(&m.vm.cpu, 0), 20, "SMC invalidation must re-lift updated code");
        }

        // --- 7. Disk cache export & reload after local pcode release ---
        let tmp_dir = std::env::temp_dir().join(format!("alumina-opt14-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let fingerprint = "opt14-export-test";
        let (groups, native) = crate::startup::save_disk_cache(&lifts, &vm1.vm.cpu, &spec, &tmp_dir, fingerprint)?
            .expect("save_disk_cache must write exported cache");
        assert!(groups >= 3 && native >= 3, "exported cache must preserve all groups & native code");

        let mut vm3 = fixture()?;
        vm3.vm.enable_jit = true;
        vm3.vm.jit_warmup = 0;
        vm3.put(0x1000, &arm_bytes)?;
        vm3.put(0x1100, &thumb_bytes)?;
        vm3.put(0x2000, &[0u8; 16])?;
        assert!(crate::startup::install_disk_cache(&vm3.world.lifts, &vm3.vm.cpu, &spec, &tmp_dir, fingerprint)?);
        vm3.vm.share_text(0x1000..0x2000, &vm3.world.lifts);
        vm3.vm.cpu.set_isa_mode(0);
        set(&mut vm3.vm.cpu, 0, 5);
        set(&mut vm3.vm.cpu, 1, 0);
        set(&mut vm3.vm.cpu, 4, 0x2000);
        set(&mut vm3.vm.cpu, 14, 0x1000);
        vm3.vm.cpu.write_pc(0x1000);
        assert_eq!(vm3.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(reg(&vm3.vm.cpu, 0), 6);
        assert_eq!(reg(&vm3.vm.cpu, 1), 12);

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn opt14_counterexample_non_nat2_same_len_edit_not_masked() -> Result<()> {
        // ARM block at 0x1000:
        //   0x1000: add r0, r0, #1
        //   0x1004: svc #0
        let arm_bytes: [u8; 8] = [
            0x01, 0x00, 0x80, 0xe2, // add r0, r0, #1
            0x00, 0x00, 0x00, 0xef, // svc #0
        ];

        // Replace the immediate `1` in `IntAdd` with `9` in-place (exact same instruction count!).
        fn patch_add_imm_same_len(block: &mut icicle_vm::cpu::lifter::Block) -> usize {
            let mut patched = 0usize;
            for inst in &mut block.pcode.instructions {
                if inst.op == pcode::Op::IntAdd {
                    let mut arr = inst.inputs.get();
                    for v in &mut arr {
                        if *v == pcode::Value::Const(1, 4) {
                            *v = pcode::Value::Const(9, 4);
                            patched += 1;
                        }
                    }
                    inst.inputs = arr.into();
                }
            }
            patched
        }

        // Non-NAT2 same-length replacement + forced re-install via `jit.clear()`.
        let lifts = icicle_vm::SharedLifts::default();
        let mut vm1 = fixture()?;
        vm1.vm.enable_jit = true;
        vm1.vm.jit_warmup = 0;
        vm1.put(0x1000, &arm_bytes)?;
        vm1.vm.share_text(0x1000..0x2000, &lifts);
        vm1.vm.cpu.set_isa_mode(0);
        set(&mut vm1.vm.cpu, 0, 10);
        vm1.vm.cpu.write_pc(0x1000);
        assert_eq!(vm1.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm1.vm.cpu, 0), 11);
        assert!(lifts.pcode_memory_stats().released_groups >= 1);

        // Ensure local IR is materialized (`pcode_deferred` -> false), then apply SAME-LENGTH edit (+1 -> +9).
        vm1.vm.ensure_block_pcode(0);
        let orig_len = vm1.vm.code.blocks[0].pcode.instructions.len();
        assert!(orig_len > 0);
        assert_eq!(patch_add_imm_same_len(&mut vm1.vm.code.blocks[0]), 1);
        assert_eq!(vm1.vm.code.blocks[0].pcode.instructions.len(), orig_len);

        // Force JIT re-install (mirrors SMC on another page calling `self.jit.clear()`).
        let rel_before = lifts.pcode_memory_stats().released_groups;
        vm1.vm.jit.clear();
        vm1.vm.cpu.block_id = u64::MAX;
        vm1.vm.cpu.block_offset = 0;
        set(&mut vm1.vm.cpu, 0, 10);
        vm1.vm.cpu.write_pc(0x1000);
        assert_eq!(vm1.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(
            reg(&vm1.vm.cpu, 0),
            19,
            "non-NAT2 same-length local edit must NOT be masked by stale shared native"
        );
        assert_eq!(
            lifts.pcode_memory_stats().released_groups,
            rel_before,
            "modified non-NAT2 local block must NOT be released"
        );
        assert!(!vm1.vm.code.blocks[0].pcode.instructions.is_empty());

        // Interpreter re-entry must agree with JIT (+9).
        vm1.vm.enable_jit = false;
        vm1.vm.cpu.block_id = u64::MAX;
        vm1.vm.cpu.block_offset = 0;
        set(&mut vm1.vm.cpu, 0, 10);
        vm1.vm.cpu.write_pc(0x1000);
        assert_eq!(vm1.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm1.vm.cpu, 0), 19, "interpreter re-entry must match edited +9 result");
        Ok(())
    }

    #[test]
    fn opt14_counterexample_nat2_materialized_edit_not_masked_or_released() -> Result<()> {
        use icicle_vm::cpu::lifter::{BlockGroup, BlockTable};
        use icicle_vm::injector::CodeInjector;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let arm_bytes: [u8; 8] = [
            0x01, 0x00, 0x80, 0xe2, // add r0, r0, #1
            0x00, 0x00, 0x00, 0xef, // svc #0
        ];

        fn patch_add_imm_same_len(block: &mut icicle_vm::cpu::lifter::Block) -> usize {
            let mut patched = 0usize;
            for inst in &mut block.pcode.instructions {
                if inst.op == pcode::Op::IntAdd {
                    let mut arr = inst.inputs.get();
                    for v in &mut arr {
                        if *v == pcode::Value::Const(1, 4) {
                            *v = pcode::Value::Const(9, 4);
                            patched += 1;
                        }
                    }
                    inst.inputs = arr.into();
                }
            }
            patched
        }

        // Produce and export a real NAT2+IR disk cache (`lazy_record.is_some()`, `native_slot.is_some()`).
        let lifts = icicle_vm::SharedLifts::default();
        lifts.enable_persistence(true);
        let mut prod = fixture()?;
        prod.vm.enable_jit = true;
        prod.vm.jit_warmup = 0;
        prod.put(0x1000, &arm_bytes)?;
        prod.vm.share_text(0x1000..0x2000, &lifts);
        prod.vm.cpu.set_isa_mode(0);
        set(&mut prod.vm.cpu, 0, 10);
        prod.vm.cpu.write_pc(0x1000);
        assert_eq!(prod.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&prod.vm.cpu, 0), 11);

        let tmp_dir = std::env::temp_dir().join(format!("alumina-opt14-ce-nat2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir)?;
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let fingerprint = "opt14-ce-nat2";
        let (groups, native) = crate::startup::save_disk_cache(&lifts, &prod.vm.cpu, &spec, &tmp_dir, fingerprint)?
            .expect("save_disk_cache must write NAT2+IR cache");
        assert!(groups >= 1 && native >= 1);

        let mut vm2 = fixture()?;
        vm2.vm.enable_jit = true;
        vm2.vm.jit_warmup = 0;
        vm2.put(0x1000, &arm_bytes)?;
        assert!(crate::startup::install_disk_cache(&vm2.world.lifts, &vm2.vm.cpu, &spec, &tmp_dir, fingerprint)?);
        vm2.vm.share_text(0x1000..0x2000, &vm2.world.lifts);
        vm2.vm.cpu.set_isa_mode(0);
        set(&mut vm2.vm.cpu, 0, 10);
        vm2.vm.cpu.write_pc(0x1000);
        assert_eq!(vm2.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm2.vm.cpu, 0), 11);
        assert!(vm2.world.lifts.pcode_memory_stats().deferred_restores >= 1);

        // Materialize NAT2 block and apply same-length edit (+1 -> +9).
        vm2.vm.ensure_block_pcode(0);
        let nat2_len = vm2.vm.code.blocks[0].pcode.instructions.len();
        assert!(nat2_len > 0);
        assert_eq!(patch_add_imm_same_len(&mut vm2.vm.code.blocks[0]), 1);
        assert_eq!(vm2.vm.code.blocks[0].pcode.instructions.len(), nat2_len);

        // (a) Reuse attempt with `injectors.is_empty()` (`fast_match` path).
        let rel_before_2 = vm2.world.lifts.pcode_memory_stats().released_groups;
        vm2.vm.jit.clear();
        vm2.vm.cpu.block_id = u64::MAX;
        vm2.vm.cpu.block_offset = 0;
        set(&mut vm2.vm.cpu, 0, 10);
        vm2.vm.cpu.write_pc(0x1000);
        assert_eq!(vm2.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm2.vm.cpu, 0), 19, "NAT2 materialized+edited block must NOT reuse old NAT2 native (fast path)");
        assert_eq!(vm2.world.lifts.pcode_memory_stats().released_groups, rel_before_2);
        assert!(!vm2.vm.code.blocks[0].pcode.instructions.is_empty());

        // (b) Reuse attempt with an injector registered (`fast_match = false` -> hits `cached.matches()` directly!).
        struct IdleInjector(Arc<AtomicUsize>);
        impl CodeInjector for IdleInjector {
            fn inject(&mut self, _cpu: &mut icicle_vm::cpu::Cpu, _group: &BlockGroup, _code: &mut BlockTable) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        vm2.vm.add_injector(IdleInjector(Arc::new(AtomicUsize::new(0))));
        vm2.vm.jit.clear();
        vm2.vm.cpu.block_id = u64::MAX;
        vm2.vm.cpu.block_offset = 0;
        set(&mut vm2.vm.cpu, 0, 10);
        vm2.vm.cpu.write_pc(0x1000);
        assert_eq!(vm2.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(
            reg(&vm2.vm.cpu, 0),
            19,
            "NAT2 materialized+edited block must NOT be masked via cached.matches() skipping lazy_record comparison"
        );
        assert!(!vm2.vm.code.blocks[0].pcode.instructions.is_empty());

        // Interpreter re-entry must ALSO preserve +9.
        vm2.vm.enable_jit = false;
        vm2.vm.cpu.block_id = u64::MAX;
        vm2.vm.cpu.block_offset = 0;
        set(&mut vm2.vm.cpu, 0, 10);
        vm2.vm.cpu.write_pc(0x1000);
        assert_eq!(vm2.vm.step(20), VmExit::UnhandledException((ExceptionCode::Syscall, 0)));
        assert_eq!(reg(&vm2.vm.cpu, 0), 19, "NAT2 interpreter re-entry must match edited +9 result");

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }
}
