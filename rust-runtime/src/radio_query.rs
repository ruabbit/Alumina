use crate::{
    files::{Endpoint, OpenFile},
    machine::Machine,
};
use std::{cell::OnceCell, rc::Rc};

// Independent client of the unmodified guest lockdownd Unix listener.
// Only place the accepted socket in its backlog. The guest produces every reply.
pub struct Query {
    samples: usize,
    times: Vec<u64>,
    clients: Vec<(&'static str, Endpoint)>,
}

fn sample_times(recheck: Option<&str>) -> Vec<u64> {
    let Some(value) = recheck else {
        return vec![29];
    };
    if value.contains(',') {
        let parsed: Option<Vec<u64>> = value
            .split(',')
            .map(|part| part.trim().parse::<u64>().ok())
            .collect();
        if let Some(times) = parsed.filter(|times| !times.is_empty()) {
            return times;
        }
    }
    vec![29, 90, 160, 240]
}

impl Default for Query {
    fn default() -> Self {
        let recheck = std::env::var("ALUMINA_RADIO_RECHECK").ok();
        Self {
            samples: 0,
            times: sample_times(recheck.as_deref()),
            clients: Vec::new(),
        }
    }
}

impl Query {
    pub fn poll(&mut self, machine: &Machine) {
        if self.clients.is_empty() && self.times.get(self.samples).is_some_and(|t| machine.world.clock.elapsed().as_secs() >= *t) {
            let path = "/private/var/run/lockdown.sock";
            let Some(server) = machine
                .world
                .sockets
                .borrow()
                .get(path)
                .and_then(|s| s.upgrade())
            else {
                return;
            };
            let keys = if std::env::var_os("ALUMINA_CHECK_IDENTITY").is_some() {
                // lockdownd computes UniqueDeviceID from the serial number,
                // ECID and the WLAN/Bluetooth addresses the board publishes.
                ["UniqueDeviceID", "SerialNumber", "UniqueChipID", "WiFiAddress"]
            } else if std::env::var_os("ALUMINA_CHECK_BOARD").is_some() {
                ["ProductVersion", "ProductType", "HardwareModel", "ActivationState"]
            } else {
                ["ProductVersion", "BasebandVersion", "BasebandStatus", "SIMStatus"]
            };
            if server.backlog.get().unwrap_or(0) < server.pending.borrow().len() + keys.len() {
                return;
            }
            self.samples += 1;
            for key in keys {
                let (client, accepted) = Endpoint::pair(true);
                let peer = OpenFile {
                    socket_family: 1,
                    socket_type: 1,
                    bound: path.to_owned().into(),
                    endpoint: OnceCell::from(accepted),
                    ..OpenFile::new("socket", 2)
                };
                server.pending.borrow_mut().push_back(Rc::new(peer));
                crate::threads::bump_wake_epoch();
                let xml = format!(
                    "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Label</key><string>radio-check</string><key>Request</key><string>GetValue</string><key>Key</key><string>{key}</string></dict></plist>"
                );
                let mut message = (xml.len() as u32).to_be_bytes().to_vec();
                message.extend(xml.as_bytes());
                if client.write(&message).is_ok() {
                    self.clients.push((key, client));
                }
            }
            eprintln!(
                "bb-query submitted guest_ms={}",
                machine.world.clock.elapsed().as_millis()
            );
        }
        let pending = !self.clients.is_empty();
        self.clients.retain(|(key, client)| {
            if client.available() >= 4 {
                let n = u32::from_be_bytes(client.peek(4).try_into().unwrap()) as usize;
                if n > 65536 {
                    eprintln!("bb-query {key} invalid-frame bytes={n}");
                    return false;
                }
                if client.available() >= 4 + n {
                    let bytes = client.peek(4 + n);
                    eprintln!(
                        "bb-query {key} reply={:?}",
                        String::from_utf8_lossy(&bytes[4..])
                    );
                    return false;
                }
            }
            if client.closed() {
                eprintln!("bb-query {key} closed bytes={}", client.available());
                return false;
            }
            true
        });
        if pending && self.clients.is_empty() {
            let exits = machine.world.exits.borrow();
            for (pid, (_, program)) in machine.world.records.borrow().iter() {
                if program.ends_with("/CommCenter") || program.ends_with("/lockdownd") {
                    eprintln!(
                        "bb-live pid={pid} program={program} exit={:?}",
                        exits.get(pid)
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sample_times;

    #[test]
    fn recheck_env_supports_explicit_schedule_and_legacy_flag() {
        assert_eq!(sample_times(None), vec![29]);
        assert_eq!(sample_times(Some("1")), vec![29, 90, 160, 240]);
        assert_eq!(sample_times(Some("60,90,160,240")), vec![60, 90, 160, 240]);
        assert_eq!(sample_times(Some("60, 90, 160, 240")), vec![60, 90, 160, 240]);
    }
}
