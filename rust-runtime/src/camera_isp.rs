#[derive(Clone, Copy, Default, PartialEq)]
enum FaceDetection {
    #[default]
    Disabled,
    Enabled,
    Running,
}

#[derive(Default, Clone)]
pub struct Channel {
    pub pending: std::collections::VecDeque<crate::camera_frame::Request>,
    pub returning: std::collections::VecDeque<crate::camera_frame::Request>,
    pub sequence: u32,
    pub next_frame: u64,
    pub sensor_power: bool,
    pub preset: u32,
    crop: Option<[u32; 4]>,
    output: Option<[u32; 6]>,
    recycle_mode: u32,
    recycle_on: bool,
    pub streaming: bool,
    face_detection: FaceDetection,
    white_balance_suspended: bool,
    temporal_filter: [bool; 3],
    focus_windows: std::collections::BTreeMap<u32, [u16; 4]>,
    focus_search: Vec<u8>,
    focus_early_out: [u8; 4],
    lens_position: u8,
    lux: std::collections::BTreeMap<u16, [u8; 30]>,
}
impl Channel {
    pub fn return_buffers(&mut self) {
        self.returning.append(&mut self.pending);
    }
    pub fn configure(&mut self, opcode: u16, cmd: &mut [u8], presets: u32) -> Option<bool> {
        let get = |off: usize| u32::from_le_bytes(cmd[off..off + 4].try_into().unwrap());
        match (opcode, cmd.len()) {
            (0x107, 16) => {
                let preset = get(12);
                if !self.sensor_power || preset >= presets {
                    return Some(false);
                }
                self.preset = preset;
            }
            (0x801, 28) => {
                let r = [get(12), get(16), get(20), get(24)];
                if r[2] <= r[0] || r[3] <= r[1] {
                    return Some(false);
                }
                self.crop = Some(r);
            }
            (0xb01, 40) => {
                let geometry = [get(12), get(16), get(20), get(24), get(28), get(32)];
                if geometry[0] == 0 || geometry[1] == 0 || geometry[4] < geometry[0] {
                    return Some(false);
                }
                self.output = Some(geometry);
            }
            (0x10e, 16) => self.recycle_mode = get(12),
            (0x10f, 12) => {
                if self.recycle_mode == 0 {
                    return Some(false);
                }
                self.recycle_on = true;
            }
            (0x110, 12) => self.recycle_on = false,
            (0x100, 12) => {
                if !self.sensor_power || self.crop.is_none() || self.output.is_none() {
                    return Some(false);
                }
                self.streaming = true;
            }
            (0x101, 12) => self.streaming = false,
            (0x104, 12) => self.return_buffers(),
            (0xd05, 12) => self.face_detection = FaceDetection::Enabled,
            (0xd00, 12) => {
                if self.face_detection == FaceDetection::Disabled { return Some(false); }
                self.face_detection = FaceDetection::Running;
            }
            (0xd01, 12) => {
                if self.face_detection == FaceDetection::Running {
                    self.face_detection = FaceDetection::Enabled;
                }
            }
            (0xd04, 12) => self.face_detection = FaceDetection::Disabled,
            (0x30f | 0x310, 12) => self.white_balance_suspended = opcode == 0x30f,
            (0xc100 | 0xc101, 12) => self.temporal_filter[0] = opcode == 0xc100,
            (0xc102 | 0xc103, 12) => self.temporal_filter[1] = opcode == 0xc102,
            (0xc113 | 0xc114, 12) => self.temporal_filter[2] = opcode == 0xc113,
            (0x8401, 24) => {
                let index = get(12);
                let rect = std::array::from_fn(|i| {
                    u16::from_le_bytes([cmd[16 + i * 2], cmd[17 + i * 2]])
                });
                self.focus_windows.insert(index, rect);
            }
            (0x403, 16) => self.focus_early_out.copy_from_slice(&cmd[12..16]),
            (0x406, len) if len >= 16 => {
                if get(12) as usize != len - 16 { return Some(false); }
                self.focus_search.clear();
                self.focus_search.extend_from_slice(&cmd[16..]);
            }
            (0x407, 12) => {
                // Every focus position produces the same image on the fixed input.
                // Settle at the nearest position in the firmware's search table.
                if let Some(&position) = self.focus_search.iter().min_by_key(|p| p.abs_diff(self.lens_position)) {
                    self.lens_position = position;
                }
            }
            (0x702, 16) => self.lens_position = cmd[12],
            (0x703, 16) => cmd[12] = self.lens_position,
            (0xa16 | 0xa15, 44) => {
                let key = u16::from_le_bytes(cmd[12..14].try_into().unwrap());
                let table = self.lux.entry(key).or_insert([0; 30]);
                if opcode == 0xa16 {
                    cmd[14..].copy_from_slice(table);
                } else {
                    table.copy_from_slice(&cmd[14..]);
                }
            }
            _ => return None,
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_focus_uses_the_channel_search_table() {
        let mut camera = Channel::default();
        let mut position = [0u8; 16];
        position[12] = 52;
        assert_eq!(camera.configure(0x702, &mut position, 1), Some(true));
        let mut table = [0u8; 19];
        table[12] = 3;
        table[16..].copy_from_slice(&[10, 50, 90]);
        assert_eq!(camera.configure(0x406, &mut table, 1), Some(true));
        table[12] = 4;
        assert_eq!(camera.configure(0x406, &mut table, 1), Some(false));
        assert_eq!(camera.configure(0x407, &mut [0; 12], 1), Some(true));
        assert_eq!(camera.configure(0x703, &mut position, 1), Some(true));
        assert_eq!(position[12], 50);
    }
}
