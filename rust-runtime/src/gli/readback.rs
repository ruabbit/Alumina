use crate::display::{RGBA, Surface};
use crate::shared::SharedBytes;
use anyhow::{Result, ensure};
use glow::HasContext;
use std::{cell::{Cell, RefCell}, rc::{Rc, Weak}};

// The emulation thread owns the CGL contexts. Between framebuffer changes,
// several draws can update one color attachment without any CPU observer.
// Its backing materializes on guest or compositor access. Context switches,
// storage changes and destruction materialize it before invalidating the source.
thread_local! {
    static COUNTS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static PENDING: RefCell<(Weak<SharedBytes>, u32)> = const { RefCell::new((Weak::new(), 0)) };
}

pub(crate) fn counts() -> (u64, u64) { COUNTS.with(Cell::get) }

pub(super) fn finish() {
    let _ = PENDING.try_with(|slot| {
        let (backing, _) = slot.take();
        if let Some(bytes) = backing.upgrade() { bytes.materialize(); }
    });
}

pub(crate) struct Readback {
    gl: Rc<glow::Context>,
    width: i32,
    height: i32,
    stride: i32,
    format: u32,
    range: std::ops::Range<usize>,
}

impl Readback {
    pub(crate) fn copy_into(self, bytes: &mut [u8]) {
        COUNTS.with(|c| { let (draws, reads) = c.get(); c.set((draws, reads + 1)); });
        unsafe {
            self.gl.pixel_store_i32(glow::PACK_ROW_LENGTH, self.stride / 4);
            self.gl.read_pixels(0, 0, self.width, self.height, self.format, glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut bytes[self.range])));
            self.gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
        }
    }
}

pub(super) fn schedule(gl: &Rc<glow::Context>, surface: &Surface) -> Result<()> {
    let start = surface.offset as usize;
    let end = start + surface.stride as usize * (surface.height as usize - 1) + 4 * surface.width as usize;
    ensure!(end <= surface.data.len(), "IOSurface render target truncated");
    PENDING.with(|slot| {
        let mut pending = slot.borrow_mut();
        if pending.1 != surface.id || pending.0.as_ptr() != Rc::as_ptr(&surface.data) {
            if let Some(previous) = pending.0.upgrade() { previous.materialize(); }
            *pending = (Rc::downgrade(&surface.data), surface.id);
        }
    });
    COUNTS.with(|c| { let (draws, reads) = c.get(); c.set((draws + 1, reads)); });
    surface.data.defer_readback(Readback {
        gl: gl.clone(), width: surface.width as i32, height: surface.height as i32,
        stride: surface.stride as i32, format: if surface.format == RGBA { glow::RGBA } else { glow::BGRA },
        range: start..end,
    });
    Ok(())
}
