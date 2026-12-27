use crate::display::{RGBA, Surface};
use crate::shared::SharedBytes;
use anyhow::{Result, ensure};
use glow::HasContext;
use std::{cell::{Cell, RefCell}, rc::{Rc, Weak}};

// The emulation thread owns the CGL contexts. Between framebuffer changes,
// several draws can update one color attachment without any CPU observer.
// Its backing materializes on guest or compositor access. Context switches,
// storage changes and destruction materialize it before invalidating the source.
//
// The read into a pooled pixel-pack buffer is issued once per frame, when the
// backing is first observed or the target is about to change, not per draw:
// UIKit issues dozens of draws per frame and each full-surface glReadPixels
// costs the driver several milliseconds even into a PBO. Buffers are pooled per GL context (contexts only share objects
// within a share group).
thread_local! {
    static COUNTS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static PENDING: RefCell<(Weak<SharedBytes>, u32)> = const { RefCell::new((Weak::new(), 0)) };
    static PBO_POOL: RefCell<Vec<(Weak<glow::Context>, glow::Buffer, usize)>> = const { RefCell::new(Vec::new()) };
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static PBO_COPY_NS: Cell<u64> = const { Cell::new(0) };
}

const MAX_POOLED_PBOS: usize = 8;

pub(crate) fn counts() -> (u64, u64) { COUNTS.with(Cell::get) }

pub(crate) fn pbo_copy_ns() -> u64 { PBO_COPY_NS.with(Cell::get) }

pub(super) fn finish() {
    let _ = PENDING.try_with(|slot| {
        let (backing, _) = slot.take();
        if let Some(bytes) = backing.upgrade() { bytes.materialize(); }
    });
}

fn acquire_pbo(gl: &Rc<glow::Context>, len: usize) -> Result<(glow::Buffer, usize)> {
    let pooled = PBO_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        let mut found = None;
        let mut spare = None;
        pool.retain(|(owner, candidate, cap)| {
            let Some(live) = owner.upgrade() else { return false };
            if !Rc::ptr_eq(&live, gl) { return true; }
            if found.is_none() && *cap >= len {
                found = Some((*candidate, *cap));
                return false;
            }
            if spare.is_none() {
                spare = Some((*candidate, *cap));
                return false;
            }
            true
        });
        found.or(spare)
    });
    let (buffer, capacity) = match pooled {
        Some(pair) => pair,
        None => (unsafe { gl.create_buffer() }.map_err(|e| anyhow::anyhow!("PBO create: {e}"))?, 0),
    };
    let capacity = if capacity >= len {
        capacity
    } else {
        unsafe {
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
            gl.buffer_data_u8_slice(glow::PIXEL_PACK_BUFFER, &vec![0; len], glow::STREAM_READ);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        }
        len
    };
    Ok((buffer, capacity))
}

fn release_pbo(gl: &Rc<glow::Context>, buffer: glow::Buffer, capacity: usize) {
    let pooled = PBO_POOL
        .try_with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.len() < MAX_POOLED_PBOS {
                pool.push((Rc::downgrade(gl), buffer, capacity));
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if !pooled {
        // No current-context guarantee on this path; dropping the handle leaks
        // at most one driver buffer instead of deleting another context's object.
        let _ = (gl, buffer);
    }
}

pub(crate) struct Readback {
    gl: Rc<glow::Context>,
    pbo: Option<glow::Buffer>,
    capacity: usize,
    range: std::ops::Range<usize>,
    stride: usize,
    row_bytes: usize,
    // Geometry for issuing the read lazily: several draws into one target
    // collapse into a single read of the final contents.
    width: i32,
    height: i32,
    format: u32,
    framebuffer: u32,
    // Framebuffer objects are per context: the read must run on the
    // context that drew, whichever guest context is current on observation.
    context: *mut std::ffi::c_void,
}

#[link(name = "OpenGL", kind = "framework")]
unsafe extern "C" {
    fn CGLGetCurrentContext() -> *mut std::ffi::c_void;
    fn CGLSetCurrentContext(ctx: *mut std::ffi::c_void) -> i32;
}

impl Readback {
    pub(crate) fn issued(&self) -> bool { self.pbo.is_some() }

    fn issue(&mut self) {
        if self.pbo.is_some() { return; }
        let len = self.range.end - self.range.start;
        let previous = unsafe { CGLGetCurrentContext() };
        if previous != self.context && unsafe { CGLSetCurrentContext(self.context) } != 0 { return; }
        let Ok((pbo, capacity)) = acquire_pbo(&self.gl, len) else {
            if previous != self.context { unsafe { CGLSetCurrentContext(previous); } }
            return;
        };
        unsafe {
            let gl = &self.gl;
            let current = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING) as u32;
            if current != self.framebuffer {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, std::num::NonZeroU32::new(self.framebuffer).map(glow::NativeFramebuffer));
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pbo));
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, self.stride as i32 / 4);
            gl.read_pixels(0, 0, self.width, self.height, self.format, glow::UNSIGNED_BYTE,
                glow::PixelPackData::BufferOffset(0));
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
            if current != self.framebuffer {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, std::num::NonZeroU32::new(current).map(glow::NativeFramebuffer));
            }
        }
        if previous != self.context { unsafe { CGLSetCurrentContext(previous); } }
        self.pbo = Some(pbo);
        self.capacity = capacity;
    }

    pub(crate) fn copy_into(mut self, bytes: &mut [u8]) {
        COUNTS.with(|c| { let (draws, reads) = c.get(); c.set((draws, reads + 1)); });
        self.issue();
        let previous = unsafe { CGLGetCurrentContext() };
        if previous != self.context { unsafe { CGLSetCurrentContext(self.context); } }
        if let Some(pbo) = self.pbo.take() {
            let len = self.range.end - self.range.start;
            let started = std::time::Instant::now();
            let mut scratch = SCRATCH.with(|slot| slot.take());
            scratch.resize(len, 0);
            unsafe {
                self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pbo));
                self.gl.get_buffer_sub_data(glow::PIXEL_PACK_BUFFER, 0, &mut scratch[..len]);
                self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            }
            PBO_COPY_NS.with(|ns| ns.set(ns.get() + started.elapsed().as_nanos() as u64));
            // GL leaves row padding untouched in the PBO; scatter only pixel
            // rows so guest surface padding keeps its previous contents.
            for row in (0..len).step_by(self.stride.max(1)) {
                let n = self.row_bytes.min(len - row);
                bytes[self.range.start + row..self.range.start + row + n]
                    .copy_from_slice(&scratch[row..row + n]);
            }
            SCRATCH.with(|slot| slot.replace(scratch));
            release_pbo(&self.gl, pbo, self.capacity);
        }
        if previous != self.context { unsafe { CGLSetCurrentContext(previous); } }
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        if let Some(pbo) = self.pbo.take() {
            release_pbo(&self.gl, pbo, self.capacity);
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
    // A read not yet issued already captures this draw when it is issued.
    if surface.data.bump_unissued_readback() { return Ok(()); }
    let framebuffer = unsafe { gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING) } as u32;
    surface.data.defer_readback(Readback {
        gl: gl.clone(), pbo: None, capacity: 0,
        range: start..end,
        stride: surface.stride as usize,
        row_bytes: 4 * surface.width as usize,
        width: surface.width as i32,
        height: surface.height as i32,
        format: if surface.format == RGBA { glow::RGBA } else { glow::BGRA },
        framebuffer,
        context: unsafe { CGLGetCurrentContext() },
    });
    Ok(())
}
