use crate::display::{Display, Surface};
use anyhow::{Context, Result, ensure};
use std::{io::Read, path::Path, sync::OnceLock};

// A single, explicitly selected planar Y4M frame is a repeatable virtual sensor input.
pub struct Source {
    width: usize,
    height: usize,
    samples: Vec<u8>,
}
pub static SOURCE: OnceLock<Source> = OnceLock::new();
// The virtual sensor uses calibration bars until the caller selects a frame file.
pub fn source() -> &'static Source {
    SOURCE.get_or_init(|| Source {
        width: 8,
        height: 2,
        samples: vec![
            76, 76, 150, 150, 29, 29, 226, 226, 76, 76, 150, 150, 29, 29, 226, 226, 85, 44, 255, 0,
            255, 21, 107, 149,
        ],
    })
}
impl Source {
    pub fn preview_rgb(&self, x: usize, y: usize) -> [u8; 4] {
        let pos = y * self.width + x;
        let area = self.width * self.height;
        let uv = (y / 2) * (self.width / 2) + x / 2;
        crate::display::full_range_601(
            self.samples[pos],
            self.samples[area + uv],
            self.samples[area + area / 4 + uv],
        )
    }
    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    pub fn open(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(32 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 32 * 1024 * 1024,
            "camera frame exceeds 32 MiB"
        );
        let mut lines = bytes.splitn(3, |b| *b == b'\n');
        let mut header = std::str::from_utf8(lines.next().context("missing Y4M header")?)?
            .split_ascii_whitespace();
        ensure!(
            header.next() == Some("YUV4MPEG2"),
            "expected a Y4M camera frame"
        );
        let (mut width, mut height) = (0usize, 0usize);
        for field in header {
            match field.as_bytes()[0] {
                b'W' => width = field[1..].parse()?,
                b'H' => height = field[1..].parse()?,
                b'X' if field.starts_with("XCOLORRANGE=") => ensure!(
                    field == "XCOLORRANGE=FULL",
                    "virtual camera expects full-range input"
                ),
                b'C' => ensure!(
                    matches!(field, "C420" | "C420jpeg"),
                    "camera input needs 8-bit centered YUV420"
                ),
                _ => {}
            }
        }
        ensure!(
            (2..=4096).contains(&width)
                && (2..=4096).contains(&height)
                && width % 2 == 0
                && height % 2 == 0,
            "invalid Y4M camera dimensions"
        );
        ensure!(
            lines.next() == Some(&b"FRAME"[..]),
            "expected a single Y4M FRAME"
        );
        let samples = lines.next().context("missing camera samples")?;
        ensure!(
            samples.len() == width * height * 3 / 2,
            "expected one complete camera frame"
        );
        Ok(Self {
            width,
            height,
            samples: samples.into(),
        })
    }
    fn fill(&self, surface: &Surface) -> bool {
        let Some([(y0, ys, w, h), (uv0, uvs, cw, ch)]) = surface.nv12_layout() else {
            return false;
        };
        let (y, uv) = self.samples.split_at(self.width * self.height);
        let (u, v) = uv.split_at(uv.len() / 2);
        let Ok(mut data) = surface.data.try_borrow_mut() else {
            return false;
        };
        for (src, offset, stride, width, height, srcw, srch, chroma) in [
            (y, y0, ys, w, h, self.width, self.height, false),
            (u, uv0, uvs, cw, ch, self.width / 2, self.height / 2, true),
        ] {
            let xs: Vec<_> = (0..width).map(|x| x * srcw / width).collect();
            let mut previous = None;
            for row in 0..height {
                let sr = row * srch / height;
                let to = offset + row * stride;
                let bytes = width * if chroma { 2 } else { 1 };
                if previous == Some(sr) {
                    data.copy_within(to - stride..to - stride + bytes, to);
                    continue;
                }
                let start = sr * srcw;
                if chroma {
                    for (p, &x) in data[to..to + bytes].chunks_exact_mut(2).zip(xs.iter()) {
                        p.copy_from_slice(&[src[start + x], v[start + x]]);
                    }
                } else {
                    for (p, &x) in data[to..to + bytes].iter_mut().zip(xs.iter()) {
                        *p = src[start + x];
                    }
                }
                previous = Some(sr);
            }
        }
        drop(data);
        surface.modified();
        true
    }
}

#[derive(Clone)]
pub struct Request {
    pub port: u32,
    callback: u32,
    context: u32,
    buffers: Vec<(u32, Surface)>,
}
impl Request {
    pub fn parse(port: u32, bytes: &[u8], display: &Display) -> Option<Self> {
        if bytes.is_empty() || bytes.len() % 36 != 0 || bytes.len() > 36 * 4 {
            return None;
        }
        let mut records = bytes.chunks_exact(36);
        let first = records.next()?;
        let word = |buf: &[u8], at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
        let callback = word(first, 0);
        let context = word(first, 8);
        if callback == 0 {
            return None;
        }
        let mut buffers = Vec::new();
        for record in std::iter::once(first).chain(records) {
            let stream = word(record, 32);
            let s = display.surface(word(record, 16))?;
            if word(record, 0) != callback
                || word(record, 8) != context
                || stream > 2
                || word(record, 20) != s.width
                || word(record, 24) != s.height
                || buffers
                    .iter()
                    .any(|(id, prior): &(u32, Surface)| *id == stream || prior.id == s.id)
            {
                return None;
            }
            if stream == 0 {
                s.nv12_layout()?;
            } else if s.height != 1 || s.stride < 16 {
                return None;
            }
            buffers.push((stream, s));
        }
        Some(Self {
            port,
            callback,
            context,
            buffers,
        })
    }
    pub fn queue(self, pending: &mut std::collections::VecDeque<Request>, capacity: usize) -> bool {
        if let Some(partial) = pending.iter_mut().find(|p| {
            p.port == self.port
                && p.callback == self.callback
                && p.context == self.context
                && self
                    .buffers
                    .iter()
                    .all(|(stream, _)| p.buffers.iter().all(|(other, _)| stream != other))
        }) {
            partial.buffers.extend(self.buffers);
            return true;
        }
        if pending.len() >= capacity {
            return false;
        }
        pending.push_back(self);
        true
    }
    pub fn full(&self) -> bool {
        self.buffers.len() == 3
    }
    pub fn complete(&self, now: u64, frame: u32, source: &Source) -> Vec<u8> {
        for (stream, surface) in &self.buffers {
            if *stream == 0 {
                source.fill(surface);
            } else if let Ok(mut bytes) = surface.data.try_borrow_mut() {
                let at = surface.offset as usize;
                // Frame header, ticks in the sensor clock, sequence, number of statistics tables.
                bytes[at + 4..at + 8].copy_from_slice(&ticks(now).to_le_bytes());
                bytes[at + 8..at + 12].copy_from_slice(&frame.to_le_bytes());
                bytes[at + 12..at + 16].fill(0);
                drop(bytes);
                surface.modified();
            }
        }
        self.return_message()
    }
    pub fn return_message(&self) -> Vec<u8> {
        let mut ids = [None; 3];
        for (stream, surface) in &self.buffers {
            ids[*stream as usize] = Some(surface.id);
        }
        let len = 76 + 4 * self.buffers.len() as u32;
        let mut words = vec![
            0,
            len,
            0,
            self.port,
            0,
            53,
            len - 64,
            150,
            0,
            self.callback,
            self.context,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        words.extend([0, 0]);
        words.extend(ids.into_iter().flatten());
        words.into_iter().flat_map(u32::to_le_bytes).collect()
    }
}
pub fn ticks(now: u64) -> u32 {
    (u128::from(now) * 24_000_000 / 1_000_000_000) as u32
}
