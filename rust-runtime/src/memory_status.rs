use crate::machine::Machine;

#[derive(Clone, Copy)]
pub(crate) struct JetsamProperties {
    priority: i32,
    high_water_mark: i32,
    user_data: u64,
}
impl JetsamProperties {
    pub(crate) fn priority(&self) -> i32 {
        self.priority
    }
}
impl Default for JetsamProperties {
    fn default() -> Self { Self { priority: -100, high_water_mark: -1, user_data: 0 } }
}

impl Machine {
    pub(crate) fn memory_status(&mut self, uid: u32, cmd: u32, pid: u32, flags: u32, address: u32, size: u32) -> Result<u32, u32> {
        if uid != 0 { return Err(1); }
        if size > 65536 { return Err(22); }
        match cmd {
            1 => {
                let mut rows = Vec::new();
                let exits = self.world.exits.borrow();
                for (&pid, (p, _)) in self.world.records.borrow().iter() {
                    if pid <= 1 || exits.contains_key(&pid) { continue; }
                    rows.push((pid, p.jetsam.get()));
                }
                drop(exits);
                rows.sort_by_key(|(pid,p)| (p.priority, *pid));
                let length = rows.len() as u32 * 20;
                if address == 0 { return Ok(length); }
                if size < length { return Err(22); }
                let mut data = Vec::with_capacity(length as usize);
                for (pid, p) in rows {
                    data.extend(pid.to_le_bytes());
                    data.extend(p.priority.to_le_bytes());
                    data.extend(p.high_water_mark.to_le_bytes());
                    data.extend(p.user_data.to_le_bytes());
                }
                self.put(address, &data).map_err(|_| 14u32)?;
                Ok(length)
            }
            2 | 5 => {
                if cmd == 2 && (pid == 0 || address == 0 || !matches!(size, 12 | 24)) { return Err(22); }
                let bytes = if cmd == 2 { self.read(address, size as usize).map_err(|_| 14u32)? } else { Vec::new() };
                if pid <= 1 || self.world.exits.borrow().contains_key(&pid) { return Err(3); }
                let records = self.world.records.borrow();
                let (p, _) = records.get(&pid).ok_or(3u32)?;
                let mut props = p.jetsam.get();
                if cmd == 5 { props.high_water_mark = flags as i32; }
                for entry in bytes.chunks_exact(12) {
                    props.priority = i32::from_le_bytes(entry[..4].try_into().unwrap());
                    props.user_data = u64::from_le_bytes(entry[4..].try_into().unwrap());
                }
                p.jetsam.set(props);
                Ok(0)
            }
            // The guest has no pressure events or jetsam kills to snapshot.
            3 | 4 => Ok(0),
            _ => Err(22),
        }
    }
    /// kern.memorystatus_jetsam_change: iOS 5 launchd announces a job's
    /// priority after spawn. The entry is accepted for any live pid (and for
    /// pid 0, which launchd uses while the child has not checked in yet);
    /// unknown pids are ignored the way the kernel ignores a vanished one.
    pub(crate) fn jetsam_change(&mut self, pid: u32, priority: i32) -> anyhow::Result<u32> {
        if let Some((p, _)) = self.world.records.borrow().get(&pid) {
            let mut props = p.jetsam.get();
            props.priority = priority;
            p.jetsam.set(props);
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jetsam_change_registers_the_priority_launchd_announces() -> anyhow::Result<()> {
        let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/init", false)?;
        let pid = m.fork_process()?;
        assert_eq!(m.jetsam_change(pid, 25)?, 0);
        let priority = m.world.records.borrow()[&pid].0.jetsam.get().priority;
        assert_eq!(priority, 25);
        assert_eq!(m.jetsam_change(0, -49)?, 0);
        assert_eq!(m.jetsam_change(9999, 1)?, 0);
        Ok(())
    }
    #[test]
    fn jetsam_list_reports_live_process_properties_in_arm_layout() -> anyhow::Result<()> {
        let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/init", false)?;
        crate::macho::map(&mut m.vm.cpu,0x2000,4096,3)?;
        let pid = m.fork_process()?;
        let entry = [50, 0x00012100, 0x12345678u32].map(u32::to_le_bytes).concat();
        m.put(0x2000,&entry)?;
        assert_eq!(m.memory_status(501,2,pid,0,0x2000,12), Err(1));
        assert_eq!(m.memory_status(0,2,pid,0,0x2000,8), Err(22));
        assert_eq!(m.memory_status(0,2,pid,0,0x2000,12), Ok(0));
        let size = m.memory_status(0,1,0,0,0,0).unwrap();
        assert_eq!(m.memory_status(0,1,0,0,0x2100,size-1), Err(22));
        assert_eq!(m.memory_status(0,1,0,0,0x2100,size), Ok(size));
        let data = m.read(0x2100,size as usize)?;
        let row = data.chunks_exact(20).find(|row| row[..4] == pid.to_le_bytes()).unwrap();
        assert_eq!(row, [pid,50,u32::MAX,0x00012100,0x12345678].map(u32::to_le_bytes).concat());
        Ok(())
    }
}
