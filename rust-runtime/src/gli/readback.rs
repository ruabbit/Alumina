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
    // (backing, surface_id, (attachment_target, attachment_name))
    static PENDING: RefCell<(Weak<SharedBytes>, u32, (u32, u32))> = const { RefCell::new((Weak::new(), 0, (0, 0))) };
    // Every SharedBytes that currently holds a deferred Readback (unissued OR issued).
    // Tracked from schedule() onward so Platform::drop can never miss an entry even after a bind failure.
    static LIVE_READBACKS: RefCell<Vec<Weak<SharedBytes>>> = const { RefCell::new(Vec::new()) };
    static PBO_POOL: RefCell<Vec<(Weak<glow::Context>, glow::Buffer, usize)>> = const { RefCell::new(Vec::new()) };
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static PBO_COPY_NS: Cell<u64> = const { Cell::new(0) };
    static BIND_FAILURES: Cell<u64> = const { Cell::new(0) };
    static DROP_DISCARDS: Cell<u64> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IssueOutcome {
    IssuedAsync,
    MaterializedSync,
    ContextBindFailed,
}

const MAX_POOLED_PBOS: usize = 8;

pub(crate) fn counts() -> (u64, u64) { COUNTS.with(Cell::get) }

pub(crate) fn pbo_copy_ns() -> u64 { PBO_COPY_NS.with(Cell::get) }

#[allow(dead_code)]
pub(crate) fn bind_failure_count() -> u64 { BIND_FAILURES.with(Cell::get) }

#[allow(dead_code)]
pub(crate) fn drop_discard_count() -> u64 { DROP_DISCARDS.with(Cell::get) }

fn track_live(backing: &Rc<SharedBytes>) {
    let _ = LIVE_READBACKS.try_with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|w| {
            w.upgrade()
                .is_some_and(|b| b.has_readback() && !Rc::ptr_eq(&b, backing))
        });
        list.push(Rc::downgrade(backing));
    });
}

/// Issue the currently pending FBO readback asynchronously into a PBO and flush
/// the GL command stream so the GPU transfers pixels while the VM keeps running.
/// If PBO allocation fails while the context is valid, synchronously reads pixels
/// directly (preserving row padding) so the caller may safely mutate the attachment.
/// If binding the owning CGL context fails, keeps PENDING intact and returns Err
/// without issuing any GL call on the wrong context.
pub(super) fn issue_pending() -> Result<()> {
    let target = PENDING
        .try_with(|slot| slot.borrow().0.upgrade())
        .ok()
        .flatten();
    let Some(bytes) = target else {
        return Ok(());
    };
    match bytes.issue_or_materialize_readback() {
        IssueOutcome::IssuedAsync | IssueOutcome::MaterializedSync => {
            let _ = PENDING.try_with(|slot| {
                let mut p = slot.borrow_mut();
                if p.0.upgrade().is_some_and(|cur| Rc::ptr_eq(&cur, &bytes)) {
                    *p = (Weak::new(), 0, (0, 0));
                }
            });
            Ok(())
        }
        IssueOutcome::ContextBindFailed => {
            anyhow::bail!("CGL context unavailable for deferred readback")
        }
    }
}

/// Returns true if the pending unissued readback targets `TEXTURE_2D` with GL object `tex_name`.
pub(super) fn pending_uses_texture(tex_name: u32) -> bool {
    PENDING
        .try_with(|slot| {
            let p = slot.borrow();
            p.0.strong_count() > 0 && p.2 == (glow::TEXTURE_2D, tex_name)
        })
        .unwrap_or(false)
}

/// Synchronously materialize (or safely discard with explicit accounting if context
/// cannot bind) every pending or issued readback bound to `ctx`. Must be called before
/// `CGLReleaseContext(ctx)`.
pub(super) fn finish_context(ctx: *mut std::ffi::c_void) {
    let _ = PENDING.try_with(|slot| {
        let matches = slot
            .borrow()
            .0
            .upgrade()
            .is_some_and(|b| b.has_readback_for_context(ctx));
        if matches {
            let (backing, _, _) = slot.take();
            if let Some(bytes) = backing.upgrade() {
                bytes.finish_for_context_drop();
            }
        }
    });
    let _ = LIVE_READBACKS.try_with(|list| {
        let mut to_finish = Vec::new();
        list.borrow_mut().retain(|w| {
            let Some(bytes) = w.upgrade() else { return false };
            if !bytes.has_readback() {
                return false;
            }
            if bytes.has_readback_for_context(ctx) {
                to_finish.push(bytes);
                false
            } else {
                true
            }
        });
        for bytes in to_finish {
            bytes.finish_for_context_drop();
        }
    });
}

#[allow(dead_code)]
pub(super) fn finish() {
    let _ = PENDING.try_with(|slot| {
        let (backing, _, _) = slot.take();
        if let Some(bytes) = backing.upgrade() { let _ = bytes.try_materialize(); }
    });
}

#[cfg(test)]
thread_local! {
    static TEST_FAIL_ACQUIRE_PBO: Cell<bool> = const { Cell::new(false) };
    static TEST_FAIL_SET_CONTEXT: Cell<Option<*mut std::ffi::c_void>> = const { Cell::new(None) };
    static TEST_WRONG_CTX_GL_OPS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn test_set_fail_acquire_pbo(fail: bool) {
    TEST_FAIL_ACQUIRE_PBO.with(|c| c.set(fail));
}

#[cfg(test)]
pub(super) fn test_set_fail_context_bind(ctx: Option<*mut std::ffi::c_void>) {
    TEST_FAIL_SET_CONTEXT.with(|c| c.set(ctx));
}

#[cfg(test)]
pub(super) fn test_take_wrong_ctx_gl_ops() -> u64 {
    TEST_WRONG_CTX_GL_OPS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn test_take_drop_discards() -> u64 {
    DROP_DISCARDS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn test_take_bind_failures() -> u64 {
    BIND_FAILURES.with(|c| c.replace(0))
}

unsafe fn set_current_context(ctx: *mut std::ffi::c_void) -> i32 {
    #[cfg(test)]
    if TEST_FAIL_SET_CONTEXT.with(|c| c.get() == Some(ctx)) {
        return -1;
    }
    unsafe { CGLSetCurrentContext(ctx) }
}

fn acquire_pbo(gl: &Rc<glow::Context>, len: usize) -> Result<(glow::Buffer, usize)> {
    #[cfg(test)]
    if TEST_FAIL_ACQUIRE_PBO.with(Cell::get) {
        anyhow::bail!("injected PBO allocation failure");
    }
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

    pub(crate) fn context(&self) -> *mut std::ffi::c_void { self.context }

    /// Synchronously read directly from `self.framebuffer` into `bytes` while preserving
    /// guest row padding. Caller must already have `self.context` bound as current.
    unsafe fn read_direct_current(&self, bytes: &mut [u8]) {
        #[cfg(test)]
        if unsafe { CGLGetCurrentContext() } != self.context {
            TEST_WRONG_CTX_GL_OPS.with(|c| c.set(c.get() + 1));
        }
        COUNTS.with(|c| { let (draws, reads) = c.get(); c.set((draws, reads + 1)); });
        let tight_len = self.row_bytes * self.height as usize;
        let started = std::time::Instant::now();
        let mut scratch = SCRATCH.with(|slot| slot.take());
        scratch.resize(tight_len, 0);
        unsafe {
            let gl = &self.gl;
            let current = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING) as u32;
            if current != self.framebuffer {
                gl.bind_framebuffer(
                    glow::READ_FRAMEBUFFER,
                    std::num::NonZeroU32::new(self.framebuffer).map(glow::NativeFramebuffer),
                );
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
            gl.read_pixels(
                0,
                0,
                self.width,
                self.height,
                self.format,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut scratch[..tight_len])),
            );
            if current != self.framebuffer {
                gl.bind_framebuffer(
                    glow::READ_FRAMEBUFFER,
                    std::num::NonZeroU32::new(current).map(glow::NativeFramebuffer),
                );
            }
        }
        PBO_COPY_NS.with(|ns| ns.set(ns.get() + started.elapsed().as_nanos() as u64));
        for y in 0..self.height as usize {
            let dst = self.range.start + y * self.stride;
            let src = y * self.row_bytes;
            bytes[dst..dst + self.row_bytes]
                .copy_from_slice(&scratch[src..src + self.row_bytes]);
        }
        SCRATCH.with(|slot| slot.replace(scratch));
    }

    pub(crate) fn issue_or_materialize(&mut self, bytes: &RefCell<Vec<u8>>) -> IssueOutcome {
        if self.pbo.is_some() {
            return IssueOutcome::IssuedAsync;
        }
        let len = self.range.end - self.range.start;
        let previous = unsafe { CGLGetCurrentContext() };
        if previous != self.context && unsafe { set_current_context(self.context) } != 0 {
            BIND_FAILURES.with(|c| c.set(c.get() + 1));
            return IssueOutcome::ContextBindFailed;
        }
        let outcome = match acquire_pbo(&self.gl, len) {
            Ok((pbo, capacity)) => {
                #[cfg(test)]
                if unsafe { CGLGetCurrentContext() } != self.context {
                    TEST_WRONG_CTX_GL_OPS.with(|c| c.set(c.get() + 1));
                }
                unsafe {
                    let gl = &self.gl;
                    let current = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING) as u32;
                    if current != self.framebuffer {
                        gl.bind_framebuffer(
                            glow::READ_FRAMEBUFFER,
                            std::num::NonZeroU32::new(self.framebuffer).map(glow::NativeFramebuffer),
                        );
                    }
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pbo));
                    gl.pixel_store_i32(glow::PACK_ROW_LENGTH, self.stride as i32 / 4);
                    gl.read_pixels(
                        0,
                        0,
                        self.width,
                        self.height,
                        self.format,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::BufferOffset(0),
                    );
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
                    if current != self.framebuffer {
                        gl.bind_framebuffer(
                            glow::READ_FRAMEBUFFER,
                            std::num::NonZeroU32::new(current).map(glow::NativeFramebuffer),
                        );
                    }
                    gl.flush();
                }
                self.pbo = Some(pbo);
                self.capacity = capacity;
                IssueOutcome::IssuedAsync
            }
            Err(_) => {
                // PBO unavailable while original attachment is still intact: fall back
                // synchronously to direct glReadPixels preserving row padding.
                let mut dst = bytes.borrow_mut();
                unsafe { self.read_direct_current(&mut dst) };
                IssueOutcome::MaterializedSync
            }
        };
        if previous != self.context {
            unsafe { let _ = CGLSetCurrentContext(previous); }
        }
        outcome
    }

    /// Attempt to materialize this readback into `bytes`.
    /// On CGL context bind failure, leaves `self` (including any issued PBO) intact,
    /// executes zero GL operations on the wrong context, and returns `Err` so normal
    /// observation callers fail observably and can retry once the context is bindable.
    pub(crate) fn try_copy_into(&mut self, bytes: &mut [u8]) -> Result<()> {
        let previous = unsafe { CGLGetCurrentContext() };
        if previous != self.context && unsafe { set_current_context(self.context) } != 0 {
            BIND_FAILURES.with(|c| c.set(c.get() + 1));
            anyhow::bail!("CGL context unavailable for deferred readback materialization");
        }
        if let Some(pbo) = self.pbo.take() {
            #[cfg(test)]
            if unsafe { CGLGetCurrentContext() } != self.context {
                TEST_WRONG_CTX_GL_OPS.with(|c| c.set(c.get() + 1));
            }
            COUNTS.with(|c| { let (draws, reads) = c.get(); c.set((draws, reads + 1)); });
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
        } else {
            // Unissued readback materialized directly on CPU observation or context drop:
            // read synchronously without requiring a PBO, preserving row padding.
            unsafe { self.read_direct_current(bytes) };
        }
        if previous != self.context {
            unsafe { let _ = CGLSetCurrentContext(previous); }
        }
        Ok(())
    }

    /// Termination-only cleanup when the owning CGL context is being destroyed and cannot
    /// be bound. Drops any PBO handle without issuing GL calls or recycling into the pool,
    /// and explicitly logs and counts the discard.
    pub(crate) fn discard_for_destroyed_context(&mut self, err: &anyhow::Error) {
        let had_pbo = self.pbo.take().is_some();
        let total = DROP_DISCARDS.with(|c| {
            let next = c.get() + 1;
            c.set(next);
            next
        });
        eprintln!(
            "gli-readback: discarded unbindable deferred readback on context destroy (issued_pbo={had_pbo}, total_discards={total}): {err}"
        );
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        if let Some(pbo) = self.pbo.take() {
            release_pbo(&self.gl, pbo, self.capacity);
        }
    }
}

pub(super) fn schedule(gl: &Rc<glow::Context>, surface: &Surface, attachment: (u32, u32)) -> Result<()> {
    let start = surface.offset as usize;
    let end = start + surface.stride as usize * (surface.height as usize - 1) + 4 * surface.width as usize;
    ensure!(end <= surface.data.len(), "IOSurface render target truncated");
    let prev_to_flush = PENDING.with(|slot| {
        let pending = slot.borrow();
        if pending.1 != surface.id || pending.0.as_ptr() != Rc::as_ptr(&surface.data) {
            pending.0.upgrade()
        } else {
            None
        }
    });
    if let Some(previous) = prev_to_flush {
        match previous.issue_or_materialize_readback() {
            IssueOutcome::IssuedAsync | IssueOutcome::MaterializedSync => {}
            IssueOutcome::ContextBindFailed => {
                // Keep previous in PENDING + LIVE_READBACKS; never silently drop tracking.
                anyhow::bail!("CGL context unavailable while switching deferred readback target");
            }
        }
    }
    PENDING.with(|slot| {
        *slot.borrow_mut() = (Rc::downgrade(&surface.data), surface.id, attachment);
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
    track_live(&surface.data);
    Ok(())
}
