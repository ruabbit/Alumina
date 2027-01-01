use crate::machine::Machine;
use anyhow::Result;
enum Value {
    Text(&'static str),
    Int(u32),
    Quad(u64),
}
// The retail N94AP board is the default identity. `--dev-board` selects the
// development board name instead: 10B329 lockdownd (sub_1BCD8) treats an
// hw.model ending in "DEV" as a development board and activates locally
// without an Apple-signed record. hw.machine and the DeviceTree "compatible"
// entry keep the iPhone4,1 / N94AP values in both modes.
static DEV_BOARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_dev_board(enabled: bool) {
    DEV_BOARD.store(enabled, std::sync::atomic::Ordering::Relaxed);
}
pub fn dev_board() -> bool {
    DEV_BOARD.load(std::sync::atomic::Ordering::Relaxed)
}
const MIBS: &[(&str, [u32; 2], Value)] = &[
    ("kern.ostype", [1, 1], Value::Text("Darwin")),
    ("kern.osrelease", [1, 2], Value::Text("11.0.0")),
    ("kern.osrevision", [1, 3], Value::Int(199506)),
    (
        "kern.version",
        [1, 4],
        Value::Text(
            "Darwin Kernel Version 11.0.0: Thu Sep 15 23:34:43 PDT 2011; root:xnu-1878.4.43~2/RELEASE_ARM_S5L8940X",
        ),
    ),
    ("kern.maxproc", [1, 6], Value::Int(532)),
    ("kern.maxfiles", [1, 7], Value::Int(12288)),
    ("kern.argmax", [1, 8], Value::Int(262144)),
    ("kern.securelevel", [1, 9], Value::Int(0)),
    ("kern.hostname", [1, 10], Value::Text("iPhone")),
    ("kern.clockrate", [1, 12], Value::Int(0)),
    ("kern.boottime", [1, 21], Value::Int(0)),
    ("kern.maxfilesperproc", [1, 29], Value::Int(10240)),
    ("kern.maxprocperuid", [1, 30], Value::Int(266)),
    ("kern.usrstack", [1, 35], Value::Int(0x2e000000)),
    ("kern.netboot", [1, 40], Value::Int(0)),
    ("kern.osversion", [1, 65], Value::Text("9A334")),
    ("kern.bootargs", [1, 66], Value::Text("")),
    // iOS 5 launchd registers a job's jetsam priority through this sysctl
    // (XNU 1699 names it dynamically; the number only has to be unique here).
    ("kern.memorystatus_jetsam_change", [1, 123], Value::Int(0)),
    ("hw.machine", [6, 1], Value::Text("iPhone4,1")),
    ("hw.model", [6, 2], Value::Text("N94AP")),
    ("hw.ncpu", [6, 3], Value::Int(2)),
    ("hw.byteorder", [6, 4], Value::Int(1234)),
    ("hw.physmem", [6, 5], Value::Int(536870912)),
    ("hw.usermem", [6, 6], Value::Int(536870912)),
    ("hw.pagesize", [6, 7], Value::Int(4096)),
    ("hw.floatingpoint", [6, 11], Value::Int(1)),
    ("hw.machinearch", [6, 12], Value::Text("arm")),
    ("hw.vectorunit", [6, 13], Value::Int(1)),
    ("hw.l1icachesize", [6, 17], Value::Int(32768)),
    ("hw.l3cachesize", [6, 22], Value::Int(0)),
    ("hw.memsize", [6, 24], Value::Quad(536870912)),
    ("hw.availcpu", [6, 25], Value::Int(2)),
    ("hw.cputype", [100, 1], Value::Int(12)),
    ("hw.cpusubtype", [100, 2], Value::Int(9)),
    ("hw.cpufamily", [100, 3], Value::Int(0xe73283ae)),
    ("hw.activecpu", [100, 4], Value::Int(2)),
    ("hw.physicalcpu", [100, 5], Value::Int(2)),
    ("hw.physicalcpu_max", [100, 6], Value::Int(2)),
    ("hw.logicalcpu", [100, 7], Value::Int(2)),
    ("hw.logicalcpu_max", [100, 8], Value::Int(2)),
    ("hw.optional.neon", [100, 9], Value::Int(1)),
    ("hw.cachelinesize", [6, 16], Value::Int(32)),
    ("hw.l1dcachesize", [6, 18], Value::Int(32768)),
    ("hw.l2cachesize", [6, 20], Value::Int(1048576)),
    ("vfs.generic.noremotehang", [100, 13], Value::Int(0)),
];
impl Machine {
    pub fn sysctl(&mut self, [name, n, out, len, input, size]: [u32; 6]) -> Result<u32> {
        if !(2..=12).contains(&n) {
            return Ok(22);
        }
        let key = [self.u32(name)?, self.u32(name + 4)?];
        if std::env::var_os("ALUMINA_TRACE_SYSCTL").is_some() {
            let mut mib = Vec::new();
            for i in 0..n.min(12) { if let Ok(v) = self.u32(name + i * 4) { mib.push(v); } }
            let extra = if n == 6 { format!(" newp={input:#x} newlen={size}") } else { String::new() };
            eprintln!("sysctl pid={} mib={mib:?}{extra}", self.process.pid);
        }
        let data = if n == 6 && key == [4, 17] && self.u32(name + 16)? == 3 {
            if input != 0 {
                return Ok(1);
            }
            let family = self.u32(name + 12)?;
            let index = self.u32(name + 20)?;
            self.interface_list(family, index)
        } else if cfg!(target_os="macos") && n==6 && key==[4,17] && matches!(self.u32(name+16)?,1|2) {
            let af=self.u32(name+12)?;let mask=self.u32(name+20)?;
            if matches!(af,0|2) && (self.u32(name+16)?==1||mask==0||mask&0x803!=0) {
                match crate::cellular_net::active_transport(self.world.wifi_power.get()) {
                    crate::cellular_net::ActiveTransport::Wifi => crate::wireless::route_message(0,0,[0;4]),
                    crate::cellular_net::ActiveTransport::Cellular => crate::cellular_net::pdp_route_message(0,0,[0;4]),
                    crate::cellular_net::ActiveTransport::Offline => vec![],
                }
            } else { vec![] }
        } else if n == 4 && key == [1, 14] && self.u32(name + 8)? == 1 {
            if input != 0 { return Ok(1); }
            let pid = self.u32(name + 12)?;
            let record = if pid == self.process.pid { Some((self.process.clone(), self.program.clone())) }
                else { self.world.records.borrow().get(&pid).cloned() };
            if let Some((p, program)) = record && !self.world.proc_events.borrow().get(&pid).is_some_and(|ev| ev.reaped) {
                // user32_kinfo_proc, shared by the 32-bit ARM firmware. Opaque
                // kernel pointers have no guest address and remain zero.
                let mut bytes = vec![0; 492];
                // P_EXEC tells iOS 5 SpringBoard and iOS 6 backboardd (10A403 0x18048,
                // 10B329 0x17f40) that a launched app got past exec before their
                // NOTE_EXEC watch existed; without it the wait never ends.
                let executed = pid == 1 || self.world.proc_events.borrow().get(&pid).is_some_and(|ev| ev.execs > 0);
                let flags = u32::from(p.traced) * 0x800 | u32::from(executed) * 0x4000;
                for (at, value) in [(16,flags),(24,pid),(416,p.parent),(420,p.group),(280,p.real_uid),
                    (284,p.saved_uid),(288,p.real_gid),(292,p.saved_gid),(304,p.uid)] {
                    bytes[at..at+4].copy_from_slice(&value.to_le_bytes());
                }
                bytes[20] = if self.world.exits.borrow().contains_key(&pid) {5} else if p.job.stopped() {4} else {2};
                let comm = program.rsplit('/').next().unwrap_or("").as_bytes();
                let len = comm.len().min(16);
                bytes[163..163+len].copy_from_slice(&comm[..len]);
                let groups = &p.groups[..p.groups.len().min(16)];
                bytes[308..310].copy_from_slice(&(groups.len() as u16).to_le_bytes());
                for (dest,group) in bytes[312..].chunks_exact_mut(4).zip(groups) { dest.copy_from_slice(&group.to_le_bytes()); }
                bytes
            } else { Vec::new() }
        } else if n != 2 {
            return Ok(2);
        } else if key == [0, 3] {
            if input == 0 || size == 0 || size > 1024 {
                return Ok(22);
            }
            let Ok(bytes) = self.read(input, size as usize) else { return Ok(14); };
            let text = bytes.split(|b| *b == 0).next().unwrap_or_default();
            let Some((_, oid, _)) = MIBS.iter().find(|v| v.0.as_bytes() == text) else {
                if std::env::var_os("ALUMINA_TRACE_SYSCTL").is_some() {
                    eprintln!("sysctlbyname MISS pid={} name={text:?} -> ENOENT", self.process.pid);
                }
                return Ok(2);
            };
            if std::env::var_os("ALUMINA_TRACE_SYSCTL").is_some() {
                eprintln!("sysctlbyname hit pid={} name={text:?}", self.process.pid);
            }
            oid.iter()
                .flat_map(|i| i.to_le_bytes())
                .collect::<Vec<u8>>()
        } else {
            if input != 0 {
                if key == [100, 13] {
                    return Ok(1);
                }
                if key != [1, 10] || self.process.uid != 0 {
                    return Ok(1);
                }
                if size > 255 {
                    return Ok(22);
                }
                let Ok(buf) = self.read(input, size as usize) else { return Ok(14); };
                let host =
                    String::from_utf8_lossy(buf.split(|v| *v == 0).next().unwrap_or_default())
                        .into_owned();
                let old = self.world.hostname.replace(host);
                if out == 0 {
                    return Ok(0);
                }
                let data = [old.as_bytes(), &[0]].concat();
                if len == 0 {
                    return Ok(14);
                }
                let cap = self.u32(len)? as usize;
                let n = cap.min(data.len());
                self.put(out, &data[..n])?;
                self.put(len, &(n as u32).to_le_bytes())?;
                return Ok(if n < data.len() { 12 } else { 0 });
            }
            if key == [1, 123] {
                // sysctlbyname("kern.memorystatus_jetsam_change", NULL, NULL, &jpe, 24):
                // one jetsam_priority_entry_t {pid, flags, _pad, priority, _pad}.
                if input == 0 || size != 24 {
                    return Ok(22);
                }
                let entry = self.read(input, 24)?;
                let pid = u32::from_le_bytes(entry[0..4].try_into().unwrap());
                let priority = i32::from_le_bytes(entry[16..20].try_into().unwrap());
                return self.jetsam_change(pid, priority);
            }
            let Some((_, _, value)) = MIBS.iter().find(|v| v.1 == key) else {
                return Ok(2);
            };
            match key {
                [1, 2] => {
                    let release = if self.pack.build == "8B118" { "10.4.0" } else if self.pack.device.is_armv7s() || self.pack.device == crate::pack::Device::IPod5_1 { "13.0.0" } else { "11.0.0" };
                    [release.as_bytes(), &[0]].concat()
                }
                [1, 4] => {
                    let version = match (self.pack.device, self.pack.build) {
                        (crate::pack::Device::IPod4_1 | crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, "8B118") =>
                            "Darwin Kernel Version 10.4.0: Thu Sep 16 14:47:13 PDT 2010; root:xnu-1504.58.28~3/RELEASE_ARM_S5L8930X",
                        (crate::pack::Device::IPod4_1 | crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3, _) =>
                            "Darwin Kernel Version 11.0.0: Thu Sep 15 23:34:43 PDT 2011; root:xnu-1878.4.43~2/RELEASE_ARM_S5L8930X",
                        // Read from each restore kernelcache; both models share these strings.
                        (crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2, "10A405") =>
                            "Darwin Kernel Version 13.0.0: Sun Aug 19 00:31:06 PDT 2012; root:xnu-2107.2.33~4/RELEASE_ARM_S5L8950X",
                        (crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2, _) =>
                            "Darwin Kernel Version 13.0.0: Wed Feb 13 21:40:10 PST 2013; root:xnu-2107.7.55.2.2~1/RELEASE_ARM_S5L8950X",
                        (crate::pack::Device::IPod5_1, "10A406") =>
                            "Darwin Kernel Version 13.0.0: Sun Aug 19 00:28:36 PDT 2012; root:xnu-2107.2.33~4/RELEASE_ARM_S5L8942X",
                        (crate::pack::Device::IPod5_1, _) =>
                            "Darwin Kernel Version 13.0.0: Wed Feb 13 21:37:47 PST 2013; root:xnu-2107.7.55.2.2~1/RELEASE_ARM_S5L8942X",
                        (crate::pack::Device::IPhone4_1, _) =>
                            "Darwin Kernel Version 11.0.0: Thu Sep 15 23:34:43 PDT 2011; root:xnu-1878.4.43~2/RELEASE_ARM_S5L8940X",
                    };
                    [version.as_bytes(), &[0]].concat()
                }
                [1, 65] => [self.pack.build.as_bytes(), &[0]].concat(),
                [1, 10] => [self.world.hostname.borrow().as_bytes(), &[0]].concat(),
                [1, 12] => [100u32, 10000, 0, 100, 100]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect(),
                [1, 21] => {
                    let t = self.world.clock.calendar()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .saturating_sub(self.world.clock.elapsed());
                    [
                        (t.as_secs() as u32).to_le_bytes(),
                        t.subsec_micros().to_le_bytes(),
                    ]
                    .concat()
                }
                [6, 1] => [self.pack.device.product_type().as_bytes(), &[0]].concat(),
                [6, 2] => [self.pack.device.board(dev_board()).as_bytes(), &[0]].concat(),
                [6, 3] | [6, 25] | [100, 4] | [100, 5] | [100, 6] | [100, 7] | [100, 8] => {
                    let cpus: u32 = match self.pack.device {
                        crate::pack::Device::IPhone4_1 | crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 | crate::pack::Device::IPod5_1 => 2,
                        crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3 | crate::pack::Device::IPod4_1 => 1,
                    };
                    cpus.to_le_bytes().to_vec()
                }
                [6, 5] | [6, 6] => {
                    let mem: u32 = match self.pack.device {
                        crate::pack::Device::IPhone4_1 | crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3 | crate::pack::Device::IPod5_1 => 536870912,
                        crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 => 1073741824,
                        crate::pack::Device::IPod4_1 => 268435456,
                    };
                    mem.to_le_bytes().to_vec()
                }
                [6, 20] => {
                    let l2: u32 = match self.pack.device {
                        crate::pack::Device::IPhone4_1 | crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 | crate::pack::Device::IPod5_1 => 1048576,
                        crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3 | crate::pack::Device::IPod4_1 => 524288,
                    };
                    l2.to_le_bytes().to_vec()
                }
                [6, 24] => {
                    let mem: u64 = match self.pack.device {
                        crate::pack::Device::IPhone4_1 | crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3 | crate::pack::Device::IPod5_1 => 536870912,
                        crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 => 1073741824,
                        crate::pack::Device::IPod4_1 => 268435456,
                    };
                    mem.to_le_bytes().to_vec()
                }
                // CPU_SUBTYPE_ARM_V7S
                [100, 2] if self.pack.device.is_armv7s() => 11u32.to_le_bytes().to_vec(),
                [100, 3] => {
                    let family: u32 = match self.pack.device {
                        crate::pack::Device::IPhone4_1 | crate::pack::Device::IPod5_1 => 0xe73283ae,
                        // CPUFAMILY_ARM_SWIFT
                        crate::pack::Device::IPhone5_1 | crate::pack::Device::IPhone5_2 => 0x1e2d6381,
                        crate::pack::Device::IPhone3_1 | crate::pack::Device::IPhone3_2 | crate::pack::Device::IPhone3_3 | crate::pack::Device::IPod4_1 => 0x573b5eec,
                    };
                    family.to_le_bytes().to_vec()
                }
                _ => match value {
                    Value::Text(s) => [s.as_bytes(), &[0]].concat(),
                    Value::Int(n) => n.to_le_bytes().to_vec(),
                    Value::Quad(n) => n.to_le_bytes().to_vec(),
                },
            }
        };
        if len == 0 {
            return Ok(if out == 0 { 0 } else { 14 });
        }
        let count = if out == 0 {
            data.len()
        } else {
            let copy = (self.u32(len)? as usize).min(data.len());
            self.put(out, &data[..copy])?;
            copy
        };
        self.put(len, &(count as u32).to_le_bytes())?;
        Ok(if count < data.len() { 12 } else { 0 })
    }

    fn interface_list(&self, family: u32, index: u32) -> Vec<u8> {
        #[cfg(target_os="macos")]
        if index==2{return crate::wireless::interface_record(family, crate::wireless::interface_flags(self.world.wifi_power.get()));}
        #[cfg(target_os="macos")]
        if index==3{
            return if self.pack.device.has_baseband() {
                crate::cellular_net::pdp_interface_record(family)
            } else {
                Vec::new()
            };
        }
        if index > 1 {
            return Vec::new();
        }
        // Darwin ILP32 if_msghdr followed by a word-aligned sockaddr_dl for lo0.
        let mut records = vec![0; 124];
        records[0..4].copy_from_slice(&[124, 0, 5, 14]);
        records[4] = 0x10;
        records[8..10].copy_from_slice(&self.world.loop_flags.get().to_le_bytes());
        records[12] = 1;
        records[16] = 24;
        records[24..28].copy_from_slice(&16384u32.to_le_bytes());
        records[112..123].copy_from_slice(&[11, 18, 1, 0, 24, 3, 0, 0, b'l', b'o', b'0']);
        for ((af, addr), (mask, destination)) in self.world.loop_addresses.borrow().iter() {
            if family != 0 && *af != family {
                continue;
            }
            let len = (20 + 3 * addr.len()) as u16;
            let mut header = [0; 20];
            header[..2].copy_from_slice(&len.to_le_bytes());
            header[2..5].copy_from_slice(&[5, 12, 0xa4]);
            header[12] = 1;
            records.extend(header);
            records.extend(mask);
            records.extend(addr);
            records.extend(destination);
        }
        #[cfg(target_os="macos")]
        if index==0{
            records.extend(crate::wireless::interface_record(family, crate::wireless::interface_flags(self.world.wifi_power.get())));
            if self.pack.device.has_baseband() {
                records.extend(crate::cellular_net::pdp_interface_record(family));
            }
        }
        records
    }
}

#[cfg(test)]
mod process_query_tests {
    use super::*;
    #[test]
    fn wifi_client_can_read_the_process_name_from_an_arm_kinfo_record() -> anyhow::Result<()> {
        let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/Applications/Setup.app/Setup", false)?;
        crate::macho::map(&mut m.vm.cpu,0x2000,4096,3)?;
        let pid = m.fork_process()?;
        m.put(0x2000,&[1u32,14,1,pid].map(u32::to_le_bytes).concat())?;
        assert_eq!(m.sysctl([0x2000,4,0,0x2010,0,0])?,0);
        assert_eq!(m.u32(0x2010)?,492);
        assert_eq!(m.sysctl([0x2000,4,0x2100,0x2010,0,0])?,0);
        assert_eq!(m.u32(0x2118)?,pid);
        assert_eq!(m.read(0x21a3,6)?, b"Setup\0");
        m.put(0x200c,&u32::MAX.to_le_bytes())?;
        assert_eq!(m.sysctl([0x2000,4,0,0x2010,0,0])?,0);
        assert_eq!(m.u32(0x2010)?,0);
        Ok(())
    }

    #[test]
    fn launchd_boot_reports_the_selected_board_and_keeps_iphone4_1() -> anyhow::Result<()> {
        let mut m = Machine::empty(
            crate::pack::Pack::empty(),
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/sbin/launchd",
            false,
        )?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().n94_boot = true;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        fn read(m: &mut Machine, name: &[u8]) -> Result<([u32; 2], Vec<u8>)> {
            m.put(0x2000, &[0u32, 3].map(u32::to_le_bytes).concat())?;
            m.put(0x2020, name)?;
            m.put(0x2010, &8u32.to_le_bytes())?;
            m.sysctl([0x2000, 2, 0x2040, 0x2010, 0x2020, name.len() as u32])?;
            assert_eq!(m.u32(0x2010)?, 8);
            let mib = [m.u32(0x2040)?, m.u32(0x2044)?];
            m.put(0x2010, &64u32.to_le_bytes())?;
            m.sysctl([0x2040, 2, 0x2080, 0x2010, 0, 0])?;
            let len = m.u32(0x2010)? as usize;
            Ok((mib, m.read(0x2080, len)?))
        }
        // The process-wide switch is exercised in this one test so parallel
        // tests never observe it halfway.
        assert_eq!(read(&mut m, b"hw.machine\0")?, ([6, 1], b"iPhone4,1\0".to_vec()));
        assert_eq!(read(&mut m, b"hw.model\0")?, ([6, 2], b"N94AP\0".to_vec()));
        set_dev_board(true);
        let dev = (read(&mut m, b"hw.machine\0")?, read(&mut m, b"hw.model\0")?);
        set_dev_board(false);
        assert_eq!(dev.0, ([6, 1], b"iPhone4,1\0".to_vec()));
        assert_eq!(dev.1, ([6, 2], b"N94DEV\0".to_vec()));
        assert_eq!(read(&mut m, b"hw.model\0")?, ([6, 2], b"N94AP\0".to_vec()));
        Ok(())
    }
}
