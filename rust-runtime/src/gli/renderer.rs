use super::platform::Platform;
use crate::{
    display::{RGBA, Surface},
    machine::Machine,
};
use anyhow::{Context, Result, bail, ensure};
use glow::HasContext;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
};

#[derive(Clone)]
struct Attribute {
    size: u32,
    ty: u32,
    normalized: bool,
    stride: u32,
    address: u32,
    buffer: u32,
}
struct SurfaceAttachment {surface: Surface, uploaded: std::cell::Cell<u64>}
type SurfaceObjects = std::rc::Rc<std::cell::RefCell<BTreeMap<(u32, u32), SurfaceAttachment>>>;
/// The part of the vertex state a vertex array object captures.
#[derive(Default)]
struct VertexArray {
    attributes: BTreeMap<u32, Attribute>,
    enabled: BTreeSet<u32>,
    element: u32,
}
pub struct Renderer {
    vertex_array: u32,
    vertex_arrays: BTreeMap<u32, VertexArray>,
    next_vertex_array: u32,
    gl: std::rc::Rc<glow::Context>,
    platform: Platform,
    default_fbo: glow::NativeFramebuffer,
    attributes: BTreeMap<u32, Attribute>,
    enabled: BTreeSet<u32>,
    buffers: BTreeMap<u32, Vec<u8>>,
    array: u32,
    element: u32,
    framebuffer: u32,
    pack: u32,
    unpack: u32,
    pack_bytes: u32,
    unpack_bytes: u32,
    pack_row: u32,
    unpack_row: u32,
    client_storage: u32,
    strings: BTreeMap<u32, u32>,
    error: u32,
    surfaces: SurfaceObjects,
    texture_unit: u32,
    bound_textures: BTreeMap<u32,u32>,
    texture_units: u32,
}
fn native(n: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(n)
}
fn bounded(n: usize) -> Result<usize> {
    ensure!(n <= 64 << 20, "graphics transfer exceeds 64 MiB");
    Ok(n)
}
fn glerr(e: String) -> anyhow::Error {
    anyhow::anyhow!(e)
}
fn shader_source(src: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut out = String::from("#version 120\n#define lowp\n#define mediump\n#define highp\n");
        let mut rest = src.trim_start();
        if rest.starts_with("#version") {
            rest = rest.split_once('\n').map_or("", |s| s.1);
        }
        for line in rest.split_inclusive(';') {
            let mut s = line;
            while let Some(i) = s.find("precision ") {
                out.push_str(&s[..i]);
                let Some((_, tail)) = s[i..].split_once(';') else {
                    break;
                };
                s = tail;
            }
            if !s.contains("precision ") {
                out.push_str(s);
            }
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        src.to_owned()
    }
}
impl Renderer {
    pub fn new(shared: Option<&Self>, screen: crate::display::ScreenSize) -> Result<Self> {
        let platform = Platform::new(shared.map(|s| &s.platform))?;
        unsafe {
            let gl = glow::Context::from_loader_function_cstr(|n| {
                let p = platform.symbol(n);
                if !p.is_null() {
                    return p;
                }
                let Some(s) = n.to_str().ok() else {
                    return p;
                };
                let name = std::ffi::CString::new(format!("{s}EXT")).unwrap();
                platform.symbol(&name)
            });
            let fbo = gl.create_framebuffer().map_err(glerr)?;
            let tex = gl.create_texture().map_err(glerr)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                screen.width as i32,
                screen.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            ensure!(
                gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE,
                "native color buffer incomplete"
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let texture_units = gl.get_parameter_i32(glow::MAX_COMBINED_TEXTURE_IMAGE_UNITS) as u32;
            Ok(Self {
                gl: std::rc::Rc::new(gl),
                platform,
                default_fbo: fbo,
                vertex_array: 0,
            vertex_arrays: Default::default(),
            next_vertex_array: 1,
            attributes: Default::default(),
                enabled: Default::default(),
                buffers: Default::default(),
                strings: Default::default(),
                surfaces: shared.map(|r| r.surfaces.clone()).unwrap_or_default(),
                texture_unit: glow::TEXTURE0,
                bound_textures: Default::default(),
                texture_units,
                array: 0,
                element: 0,
                framebuffer: 0,
                pack: 4,
                unpack: 4,
                pack_bytes: 0,
                unpack_bytes: 0,
                pack_row: 0,
                unpack_row: 0,
                client_storage: 0,
                error: 0,
            })
        }
    }
    pub fn attach(&mut self, s: Surface, target: u32) -> Result<()> {
        self.platform.make_current()?;
        #[cfg(target_os = "macos")]
        super::readback::issue_pending()?;
        unsafe {
            ensure!(s.is_color32() || s.is_rgb555() || s.is_alpha8(), "unsupported IOSurface format {:#x} for target {target:#x}, {}x{}, element {} bytes per {}x{}, stride {}", s.format,s.width,s.height,s.element.bytes,s.element.width,s.element.height,s.stride);
            let gl = &self.gl;
            let name = if target == glow::RENDERBUFFER {
                let n = gl.get_parameter_i32(glow::RENDERBUFFER_BINDING) as u32;
                ensure!(n != 0, "no bound renderbuffer");
                gl.renderbuffer_storage(target, glow::RGBA8, s.width as i32, s.height as i32);
                n
            } else {
                ensure!(
                    target == glow::TEXTURE_2D,
                    "unsupported surface attachment"
                );
                let n = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D) as u32;
                ensure!(n != 0, "no bound texture");
                self.upload_surface(&s, true)?;
                n
            };
            let uploaded = s.data.version().into();
            self.surfaces.borrow_mut().insert((target,name), SurfaceAttachment {surface:s,uploaded});
            Ok(())
        }
    }
    fn upload_surface(&self, surface: &Surface, allocate: bool) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let bound = self.bound_textures.get(&self.texture_unit).copied().unwrap_or(0);
            if super::readback::pending_uses_texture(bound) {
                super::readback::issue_pending()?;
            }
        }
        let row = surface.width as usize * surface.element.bytes as usize;
        let data = surface.data.try_borrow()?;
        let start = surface.offset as usize;
        let stride = surface.stride as usize;
        let height = surface.height as usize;
        let source = data.get(start..start + (height - 1) * stride + row)
            .context("IOSurface bitmap truncated")?;
        #[cfg(target_os = "macos")]
        let native_layout = surface.is_color32() && stride.is_multiple_of(4);
        #[cfg(not(target_os = "macos"))]
        let native_layout = false;
        let mut packed;
        let (bytes, format) = if native_layout {
            (source, if surface.format == RGBA { glow::RGBA } else { glow::BGRA })
        } else if surface.is_alpha8() {
            packed = Vec::with_capacity(row * height * 4);
            for scanline in source.chunks(stride) {
                for &alpha in &scanline[..row] {
                    packed.extend_from_slice(&[0, 0, 0, alpha]);
                }
            }
            (packed.as_slice(), glow::RGBA)
        } else if surface.is_rgb555() {
            packed = Vec::with_capacity(surface.width as usize * height * 4);
            for scanline in source.chunks(stride) {
                for pair in scanline[..row].chunks_exact(2) {
                    let rgb = u16::from_le_bytes([pair[0],pair[1]]);
                    let expand = |v: u16| { let n = (v & 31) as u8; (n << 3) | (n >> 2) };
                    packed.extend([expand(rgb >> 10), expand(rgb >> 5), expand(rgb), 255]);
                }
            }
            (packed.as_slice(), glow::RGBA)
        } else {
            packed = Vec::with_capacity(row * height);
            for scanline in source.chunks(stride) {
                packed.extend_from_slice(&scanline[..row]);
            }
            if surface.format != RGBA {
                for pixel in packed.chunks_exact_mut(4) { pixel.swap(0, 2); }
            }
            (packed.as_slice(), glow::RGBA)
        };
        unsafe {
            if native_layout { self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (stride / 4) as i32); }
            let pixels = glow::PixelUnpackData::Slice(Some(bytes));
            let (w, h) = (surface.width as i32, surface.height as i32);
            if allocate {
                self.gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA as i32, w, h, 0, format, glow::UNSIGNED_BYTE, pixels);
            } else {
                self.gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, h, format, glow::UNSIGNED_BYTE, pixels);
            }
            if native_layout { self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0); }
        }
        Ok(())
    }
    // IOSurface texture storage stays live across guest CPU writes and shared GL contexts.
    fn refresh_textures(&self) -> Result<()> {
        let objects = self.surfaces.borrow();
        let mut active = self.texture_unit;
        for (&unit,&name) in &self.bound_textures {
            let Some(binding) = objects.get(&(glow::TEXTURE_2D,name)) else {continue;};
            let version = binding.surface.data.version();
            if binding.uploaded.get() == version {continue;}
            unsafe {if active != unit {self.gl.active_texture(unit); active = unit;}}
            let update = self.upload_surface(&binding.surface,false);
            if update.is_err() {unsafe {self.gl.active_texture(self.texture_unit);}}
            update?;
            binding.uploaded.set(version);
        }
        if active != self.texture_unit {unsafe {self.gl.active_texture(self.texture_unit);}}
        Ok(())
    }
    fn sync_color_attachment(&self) -> Result<()> {
        if self.surfaces.borrow().is_empty() {
            return Ok(());
        }
        unsafe {
            let gl = &self.gl;
            let attachment = |field| {
                gl.get_framebuffer_attachment_parameter_i32(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    field,
                ) as u32
            };
            let target = match attachment(glow::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE) {
                glow::TEXTURE => glow::TEXTURE_2D,
                glow::RENDERBUFFER => glow::RENDERBUFFER,
                _ => return Ok(()),
            };
            if target == glow::TEXTURE_2D
                && attachment(glow::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL) != 0
            {
                return Ok(());
            }
            let name = attachment(glow::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME);
            let objects = self.surfaces.borrow();
            let Some(binding) = objects.get(&(target,name)) else {return Ok(());};
            let s = &binding.surface;
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Ok(());
            }
            #[cfg(target_os = "macos")]
            if s.is_color32() && s.stride % 4 == 0 {
                super::readback::schedule(&self.gl, s, (target, name))?;
                binding.uploaded.set(s.data.version());
                return Ok(());
            }
            let row = s.width as usize * 4;
            let mut pixels = vec![0; row * s.height as usize];
            gl.read_pixels(
                0,
                0,
                s.width as i32,
                s.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            if s.is_color32() && s.format != RGBA {
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }
            let mut buf = s.data.try_borrow_mut()?;
            for (y, source) in pixels.chunks_exact(row).enumerate() {
                let at = s.offset as usize + y * s.stride as usize;
                let guest_row = s.width as usize * s.element.bytes as usize;
                let out = buf.get_mut(at..at + guest_row).context("IOSurface render target truncated")?;
                if s.is_alpha8() {
                    for (dst, rgba) in out.iter_mut().zip(source.chunks_exact(4)) {
                        *dst = rgba[3];
                    }
                } else if s.is_rgb555() {
                    for (dst, rgba) in out.chunks_exact_mut(2).zip(source.chunks_exact(4)) {
                        let five = |n: u8| u16::from(n >> 3);
                        let word = (five(rgba[0]) << 10) | (five(rgba[1]) << 5) | five(rgba[2]);
                        dst.copy_from_slice(&word.to_le_bytes());
                    }
                } else {
                    out.copy_from_slice(source);
                }
            }
            binding.uploaded.set(s.data.version());
        }
        Ok(())
    }
    fn pixels(&self, m: &mut Machine, id: u32, a: [u32; 9]) -> Result<()> {
        let out = id == 237;
        let (width, height, format, dtype, pointer) = if out {
            (a[2], a[3], a[4], a[5], a[6])
        } else if id == 301 {
            (a[3], a[4], a[6], a[7], a[8])
        } else {
            (a[4], a[5], a[6], a[7], a[8])
        };
        ensure!(width <= 16384 && height <= 16384, "invalid texture size");
        let components = match format {
            glow::RGBA | glow::BGRA => 4,
            glow::RGB => 3,
            glow::LUMINANCE_ALPHA => 2,
            glow::ALPHA | glow::LUMINANCE => 1,
            _ => bail!("unsupported pixel format {format:#x}"),
        };
        let bytes = match dtype {
            glow::UNSIGNED_BYTE => components,
            glow::FLOAT => components * 4,
            glow::UNSIGNED_SHORT_5_6_5
            | glow::UNSIGNED_SHORT_4_4_4_4
            | glow::UNSIGNED_SHORT_5_5_5_1 => 2,
            _ => bail!("unsupported pixel type {dtype:#x}"),
        };
        let (align, row_bytes, row_len) = if out {
            (self.pack, self.pack_bytes, self.pack_row)
        } else {
            (self.unpack, self.unpack_bytes, self.unpack_row)
        };
        let row = width as usize * bytes;
        let stride = if row_bytes != 0 {
            row_bytes as usize
        } else {
            (row_len.max(width) as usize * bytes).next_multiple_of(align as usize)
        };
        ensure!(stride >= row, "invalid pixel stride");
        bounded(stride * height.saturating_sub(1) as usize + row)?;
        let mut pixels = vec![0; bounded(row * height as usize)?];
        let bgra = format == glow::BGRA;
        let glfmt = if bgra { glow::RGBA } else { format };
        unsafe {
            if out {
                self.gl.read_pixels(
                    a[0] as i32,
                    a[1] as i32,
                    width as i32,
                    height as i32,
                    glfmt,
                    dtype,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
            } else {
                if pointer != 0 && row > 0 {
                    for (y, b) in pixels.chunks_exact_mut(row).enumerate() {
                        b.copy_from_slice(
                            &m.read(
                                pointer
                                    .checked_add((y * stride) as u32)
                                    .context("pixel address overflow")?,
                                row,
                            )?,
                        );
                    }
                    if bgra {
                        for p in pixels.chunks_exact_mut(4) {
                            p.swap(0, 2);
                        }
                    }
                }
                let data = glow::PixelUnpackData::Slice((pointer != 0).then_some(&pixels));
                if id == 301 {
                    self.gl.tex_image_2d(
                        a[0],
                        a[1] as i32,
                        if a[2] == glow::BGRA {
                            glow::RGBA as i32
                        } else {
                            a[2] as i32
                        },
                        width as i32,
                        height as i32,
                        a[5] as i32,
                        glfmt,
                        dtype,
                        data,
                    );
                } else {
                    self.gl.tex_sub_image_2d(
                        a[0],
                        a[1] as i32,
                        a[2] as i32,
                        a[3] as i32,
                        width as i32,
                        height as i32,
                        glfmt,
                        dtype,
                        data,
                    );
                }
                return Ok(());
            }
        }
        if bgra {
            for p in pixels.chunks_exact_mut(4) {
                p.swap(0, 2);
            }
        }
        if row > 0 {
            for (y, r) in pixels.chunks_exact(row).enumerate() {
                m.put(
                    pointer
                        .checked_add((y * stride) as u32)
                        .context("pixel address overflow")?,
                    r,
                )?;
            }
        }
        Ok(())
    }
    fn draw(&self, m: &mut Machine, indexed: bool, a: [u32; 9]) -> Result<()> {
        let gl = &self.gl;
        let count = a[if indexed { 1 } else { 2 }];
        ensure!(count <= 1 << 22, "invalid vertex count");
        if count == 0 {
            return Ok(());
        }
        self.refresh_textures()?;
        let first = if indexed { 0 } else { a[1] };
        let mut temps = vec![];
        let mut indices = vec![];
        let mut off = 0;
        let last = if indexed {
            let width = match a[2] {
                glow::UNSIGNED_BYTE => 1,
                glow::UNSIGNED_SHORT => 2,
                glow::UNSIGNED_INT => 4,
                _ => bail!("invalid index type"),
            };
            let size = count as usize * width;
            if self.element == 0 {
                indices = m.read(a[3], size)?;
            } else {
                off = a[3];
                indices.extend(
                    self.buffers
                        .get(&self.element)
                        .and_then(|v| v.get(off as usize..off as usize + size))
                        .context("index buffer range")?,
                );
            }
            indices
                .chunks_exact(width)
                .map(|chunk| {
                    let mut word = [0; 4];
                    word[..width].copy_from_slice(chunk);
                    u32::from_le_bytes(word)
                })
                .max()
                .unwrap()
        } else {
            first
                .checked_add(count - 1)
                .context("vertex range overflow")?
        };
        // Validate every enabled array before the driver sees the draw command.
        let mut arrays = vec![];
        for &index in &self.enabled {
            let a = self
                .attributes
                .get(&index)
                .context("enabled attribute missing")?;
            let width = match a.ty {
                glow::BYTE | glow::UNSIGNED_BYTE => 1,
                glow::SHORT | glow::UNSIGNED_SHORT => 2,
                glow::FLOAT => 4,
                _ => bail!("invalid attribute type"),
            };
            let row = a.size as usize * width;
            let stride = if a.stride == 0 {
                row
            } else {
                a.stride as usize
            };
            let size = bounded(last as usize * stride + row)?;
            let bytes = if a.buffer == 0 {
                Some(m.read(a.address, size)?)
            } else {
                ensure!(
                    self.buffers
                        .get(&a.buffer)
                        .is_some_and(|v| a.address as usize + size <= v.len()),
                    "vertex buffer range"
                );
                None
            };
            arrays.push((index, a, bytes));
        }
        unsafe {
            for (index, a, bytes) in arrays {
                let (id, offset) = if let Some(data) = bytes {
                    let b = gl.create_buffer().map_err(glerr)?;
                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(b));
                    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &data, glow::STREAM_DRAW);
                    temps.push(b);
                    (Some(b), 0)
                } else {
                    (native(a.buffer).map(glow::NativeBuffer), a.address)
                };
                gl.bind_buffer(glow::ARRAY_BUFFER, id);
                gl.vertex_attrib_pointer_f32(
                    index,
                    a.size as i32,
                    a.ty,
                    a.normalized,
                    a.stride as i32,
                    offset as i32,
                );
            }
            if indexed {
                if self.element == 0 {
                    let b = gl.create_buffer().map_err(glerr)?;
                    temps.push(b);
                    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(b));
                    gl.buffer_data_u8_slice(
                        glow::ELEMENT_ARRAY_BUFFER,
                        &indices,
                        glow::STREAM_DRAW,
                    );
                }
                gl.draw_elements(a[0], count as i32, a[2], off as i32);
            } else {
                gl.draw_arrays(a[0], first as i32, count as i32);
            }
            gl.bind_buffer(
                glow::ARRAY_BUFFER,
                native(self.array).map(glow::NativeBuffer),
            );
            gl.bind_buffer(
                glow::ELEMENT_ARRAY_BUFFER,
                native(self.element).map(glow::NativeBuffer),
            );
            for b in temps {
                gl.delete_buffer(b);
            }
        }
        self.sync_color_attachment()
    }
    /// Vertex arrays live here because `draw` already submits attributes from
    /// this state; the driver only needs its enables and index buffer switched.
    fn bind_vertex_array(&mut self, name: u32) {
        if name == self.vertex_array { return; }
        if name != 0 && !self.vertex_arrays.contains_key(&name) {
            self.error = glow::INVALID_OPERATION;
            return;
        }
        let next = self.vertex_arrays.remove(&name).unwrap_or_default();
        let old = VertexArray {
            attributes: std::mem::replace(&mut self.attributes, next.attributes),
            enabled: std::mem::replace(&mut self.enabled, next.enabled),
            element: std::mem::replace(&mut self.element, next.element),
        };
        unsafe {
            for &index in old.enabled.difference(&self.enabled) { self.gl.disable_vertex_attrib_array(index); }
            for &index in self.enabled.difference(&old.enabled) { self.gl.enable_vertex_attrib_array(index); }
            self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, native(self.element).map(glow::NativeBuffer));
        }
        self.vertex_arrays.insert(std::mem::replace(&mut self.vertex_array, name), old);
    }
    pub fn call(&mut self, m: &mut Machine, id: u32, r: [u32; 4], sp: u32) -> Result<u32> {
        self.platform.make_current()?;
        let n = arity(id);
        let mut a = [0u32; 9];
        for (i, v) in a.iter_mut().take(n).enumerate() {
            *v = if i < 3 {
                r[i + 1]
            } else {
                m.u32(sp.wrapping_add((i as u32 - 3) * 4))?
            };
        }
        // Issue pending PBO readback asynchronously before an operation can replace or detach
        // the pending color storage, or when switching framebuffers / flushing the command stream.
        // Unrelated glTexImage2D/glTexSubImage2D uploads do not disturb another FBO's color target.
        #[cfg(target_os = "macos")]
        if matches!(id, 59 | 89 | 90 | 588 | 589 | 667 | 669 | 673 | 677 | 679 | 681)
            || (id == 672 && self.framebuffer != a[1])
            || (matches!(id, 301 | 307)
                && super::readback::pending_uses_texture(
                    self.bound_textures.get(&self.texture_unit).copied().unwrap_or(0),
                ))
        {
            super::readback::issue_pending()?;
        }
        // A zero object name is the guest's error to handle, not a reason to stop it.
        if matches!(id, 593 | 595 | 596 | 598 | 599 | 601 | 625 | 630 | 632 | 657..=660)
            && (a[0] == 0 || matches!(id, 593 | 598) && a[1] == 0) {
            self.error = glow::INVALID_VALUE;
            return Ok(if matches!(id, 625 | 632) { u32::MAX } else { 0 });
        }
        match id {
            768 => { self.bind_vertex_array(a[0]); return Ok(0); }
            769 | 770 => {
                ensure!(a[0] <= 65536, "invalid GL object count");
                for j in 0..a[0] {
                    let p = a[1].wrapping_add(j * 4);
                    if id == 770 {
                        let name = self.next_vertex_array;
                        self.next_vertex_array += 1;
                        self.vertex_arrays.insert(name, Default::default());
                        m.put(p, &name.to_le_bytes())?;
                    } else {
                        let name = m.u32(p)?;
                        if name == 0 { continue; }
                        if name == self.vertex_array { self.bind_vertex_array(0); }
                        self.vertex_arrays.remove(&name);
                    }
                }
                return Ok(0);
            }
            771 => return Ok(u32::from(a[0] != 0 && (a[0] == self.vertex_array || self.vertex_arrays.contains_key(&a[0])))),
            _ => {}
        }
        let f = |i: usize| f32::from_bits(a[i]);
        let u = |i: usize| a[i];
        let i = |i: usize| a[i] as i32;
        let b = |i: usize| a[i] != 0;
        let shader = |idx: usize| {
            native(a[idx])
                .map(glow::NativeShader)
                .context("null shader")
        };
        let program = |idx: usize| {
            native(a[idx])
                .map(glow::NativeProgram)
                .context("null program")
        };
        let gl = &self.gl;
        let loc = glow::NativeUniformLocation(a[0]);
        let uniform = (a[0] != u32::MAX).then_some(&loc);
        unsafe {
            match id {
                10 => {
                    gl.clear(a[0]);
                    if a[0] & glow::COLOR_BUFFER_BIT != 0 {
                        self.sync_color_attachment()?;
                    }
                }
                102 => {
                    if self.error != 0 {
                        return Ok(std::mem::take(&mut self.error));
                    }
                    return Ok(gl.get_error());
                }
                117 => {
                    if let Some(p) = self.strings.get(&a[0]) {
                        return Ok(*p);
                    }
                    let s = match a[0] {
                        glow::VERSION => "OpenGL ES 2.0 ARMv7 Runtime".into(),
                        glow::SHADING_LANGUAGE_VERSION => "OpenGL ES GLSL ES 1.00".into(),
                        glow::EXTENSIONS => "GL_EXT_texture_format_BGRA8888 GL_APPLE_row_bytes GL_APPLE_client_storage".into(),
                        // GLEngine exposes private extensions through this separate
                        // string. Our renderer has no GL_APPLE_tile_order_rot support.
                        0x8a1e => String::new(),
                        glow::VENDOR | glow::RENDERER => gl.get_parameter_string(a[0]),
                        _ => {
                            self.error = glow::INVALID_ENUM;
                            return Ok(0);
                        }
                    };
                    let p = m.allocate(s.len() as u32 + 1, 3)?;
                    m.put(p, &[s.as_bytes(), &[0]].concat())?;
                    self.strings.insert(a[0], p);
                    return Ok(p);
                }
                195 => {
                    let slot = match a[0] {
                        0xd05 => &mut self.pack,
                        0xcf5 => &mut self.unpack,
                        0xd02 => &mut self.pack_row,
                        0xcf2 => &mut self.unpack_row,
                        0x8a15 => &mut self.pack_bytes,
                        0x8a16 => &mut self.unpack_bytes,
                        0x85b2 => &mut self.client_storage,
                        _ => {
                            self.error = glow::INVALID_ENUM;
                            return Ok(0);
                        }
                    };
                    if i(1) < 0 || matches!(a[0], 0xd05 | 0xcf5) && !matches!(a[1], 1 | 2 | 4 | 8) {
                        self.error = glow::INVALID_VALUE;
                    } else {
                        *slot = a[1];
                    }
                }
                237 | 301 | 307 => self.pixels(m, id, a)?,
                594 => return Ok(gl.create_shader(a[0]).map_err(glerr)?.0.get()),
                597 => return Ok(gl.create_program().map_err(glerr)?.0.get()),
                595 => {
                    ensure!(a[1] <= 256, "too many shader strings");
                    let mut src = String::new();
                    for j in 0..a[1] {
                        let p = m.u32(a[2].wrapping_add(j * 4))?;
                        let len = if a[3] == 0 {
                            -1
                        } else {
                            m.u32(a[3].wrapping_add(j * 4))? as i32
                        };
                        let text = if len < 0 {
                            m.string(p)?
                        } else {
                            String::from_utf8(m.read(p, bounded(len as usize)?)?)?
                        };
                        ensure!(src.len() + text.len() <= 1 << 20, "shader source too long");
                        src.push_str(&text);
                    }
                    gl.shader_source(shader(0)?, &shader_source(&src));
                }
                596 => gl.compile_shader(shader(0)?),
                598 => gl.attach_shader(program(0)?, shader(1)?),
                593 => gl.detach_shader(program(0)?, shader(1)?),
                599 => gl.link_program(program(0)?),
                600 => gl.use_program(native(a[0]).map(glow::NativeProgram)),
                601 => gl.validate_program(program(0)?),
                591 => {
                    if let Some(n) = native(a[0]) {
                        if gl.is_program(glow::NativeProgram(n)) {
                            gl.delete_program(glow::NativeProgram(n));
                        } else if gl.is_shader(glow::NativeShader(n)) {
                            gl.delete_shader(glow::NativeShader(n));
                        }
                    }
                }
                630 => gl.bind_attrib_location(program(0)?, a[1], &m.string(a[2])?),
                632 => {
                    return Ok(gl
                        .get_attrib_location(program(0)?, &m.string(a[1])?)
                        .unwrap_or(u32::MAX));
                }
                625 => {
                    return Ok(gl
                        .get_uniform_location(program(0)?, &m.string(a[1])?)
                        .map_or(u32::MAX, |v| v.0));
                }
                657 => {
                    let v = match a[1] {
                        glow::COMPILE_STATUS => u32::from(gl.get_shader_compile_status(shader(0)?)),
                        glow::INFO_LOG_LENGTH => match gl.get_shader_info_log(shader(0)?).len() as u32 { 0 => 0, n => n + 1 },
                        _ => { self.error = glow::INVALID_ENUM; return Ok(0); }
                    };
                    m.put(a[2], &v.to_le_bytes())?;
                }
                658 => {
                    let v = match a[1] {
                        glow::INFO_LOG_LENGTH => match gl.get_program_info_log(program(0)?).len() as i32 { 0 => 0, n => n + 1 },
                        glow::LINK_STATUS | glow::VALIDATE_STATUS | glow::DELETE_STATUS | glow::ATTACHED_SHADERS
                        | glow::ACTIVE_ATTRIBUTES | glow::ACTIVE_ATTRIBUTE_MAX_LENGTH
                        | glow::ACTIVE_UNIFORMS | glow::ACTIVE_UNIFORM_MAX_LENGTH => gl.get_program_parameter_i32(program(0)?, a[1]),
                        _ => { self.error = glow::INVALID_ENUM; return Ok(0); }
                    };
                    m.put(a[2], &v.to_le_bytes())?;
                }
                622 => {
                    let v = if a[1] == glow::COMPILE_STATUS {
                        u32::from(gl.get_shader_compile_status(shader(0)?))
                    } else if gl.is_program(program(0)?) {
                        gl.get_program_parameter_i32(program(0)?, a[1]) as u32
                    } else if a[1] == glow::INFO_LOG_LENGTH {
                        gl.get_shader_info_log(shader(0)?).len() as u32 + 1
                    } else {
                        0
                    };
                    m.put(a[2], &v.to_le_bytes())?;
                }
                623 | 659 | 660 => {
                    let s = if id == 660 || id == 623 && gl.is_program(program(0)?) {
                        gl.get_program_info_log(program(0)?)
                    } else {
                        gl.get_shader_info_log(shader(0)?)
                    };
                    let bytes = &s.as_bytes()[..s.len().min(a[1].saturating_sub(1) as usize)];
                    if a[1] != 0 {
                        m.put(a[3], &[bytes, &[0]].concat())?;
                    }
                    if a[2] != 0 {
                        m.put(a[2], &(bytes.len() as u32).to_le_bytes())?;
                    }
                }
                98 | 644 | 668 | 674 | 59 | 643 | 667 | 673 => {
                    ensure!(a[0] <= 65536, "invalid GL object count");
                    for j in 0..a[0] {
                        let p = a[1].wrapping_add(j * 4);
                        let name = match id {
                            98 => gl.create_texture().map_err(glerr)?.0,
                            644 => gl.create_buffer().map_err(glerr)?.0,
                            668 => gl.create_renderbuffer().map_err(glerr)?.0,
                            674 => gl.create_framebuffer().map_err(glerr)?.0,
                            _ => {
                                let n = m.u32(p)?;
                                if let Some(nz) = native(n) {
                                    match id {
                                        59 => {
                                            gl.delete_texture(glow::NativeTexture(nz));
                                            self.surfaces.borrow_mut().remove(&(glow::TEXTURE_2D,n));
                                            self.bound_textures.retain(|_,id| *id != n);
                                        }
                                        643 => {
                                            gl.delete_buffer(glow::NativeBuffer(nz));
                                            self.buffers.remove(&n);
                                            if self.array == n {
                                                self.array = 0;
                                            }
                                            if self.element == n {
                                                self.element = 0;
                                            }
                                        }
                                        667 => {
                                            gl.delete_renderbuffer(glow::NativeRenderbuffer(nz));
                                            self.surfaces.borrow_mut().remove(&(glow::RENDERBUFFER,n));
                                        }
                                        _ => gl.delete_framebuffer(glow::NativeFramebuffer(nz)),
                                    }
                                }
                                continue;
                            }
                        };
                        m.put(p, &name.get().to_le_bytes())?;
                    }
                }
                5 => {
                    gl.bind_texture(a[0], native(a[1]).map(glow::NativeTexture));
                    if a[0]==glow::TEXTURE_2D {self.bound_textures.insert(self.texture_unit,a[1]);}
                }
                672 => {
                    self.framebuffer = a[1];
                    gl.bind_framebuffer(
                        a[0],
                        native(a[1])
                            .map(glow::NativeFramebuffer)
                            .or(Some(self.default_fbo)),
                    );
                }
                666 => gl.bind_renderbuffer(a[0], native(a[1]).map(glow::NativeRenderbuffer)),
                677 => gl.framebuffer_texture_2d(
                    a[0],
                    a[1],
                    a[2],
                    native(a[3]).map(glow::NativeTexture),
                    i(4),
                ),
                679 => gl.framebuffer_renderbuffer(
                    a[0],
                    a[1],
                    a[2],
                    native(a[3]).map(glow::NativeRenderbuffer),
                ),
                675 => return Ok(gl.check_framebuffer_status(a[0])),
                669 => gl.renderbuffer_storage(a[0], a[1], i(2), i(3)),
                670 => m.put(
                    a[2],
                    &gl.get_renderbuffer_parameter_i32(a[0], a[1]).to_le_bytes(),
                )?,
                642 => {
                    match a[0] {
                        glow::ARRAY_BUFFER => self.array = a[1],
                        glow::ELEMENT_ARRAY_BUFFER => self.element = a[1],
                        _ => {
                            self.error = glow::INVALID_ENUM;
                            return Ok(0);
                        }
                    }
                    gl.bind_buffer(a[0], native(a[1]).map(glow::NativeBuffer));
                }
                646 | 647 => {
                    let name = match a[0] {
                        glow::ARRAY_BUFFER => self.array,
                        glow::ELEMENT_ARRAY_BUFFER => self.element,
                        _ => 0,
                    };
                    if name == 0 {
                        self.error = glow::INVALID_OPERATION;
                        return Ok(0);
                    }
                    if id == 646 {
                        let len = bounded(a[1] as usize)?;
                        let data = if a[2] != 0 {
                            m.read(a[2], len)?
                        } else {
                            vec![0; len]
                        };
                        gl.buffer_data_u8_slice(a[0], &data, a[3]);
                        self.buffers.insert(name, data);
                    } else {
                        let bytes = m.read(a[3], bounded(a[2] as usize)?)?;
                        let slice = self
                            .buffers
                            .get_mut(&name)
                            .and_then(|v| v.get_mut(a[1] as usize..a[1] as usize + bytes.len()))
                            .context("buffer subrange")?;
                        slice.copy_from_slice(&bytes);
                        gl.buffer_sub_data_u8_slice(a[0], i(1), &bytes);
                    }
                }
                511 => {
                    if a[0] > 31 || !(1..=4).contains(&a[1]) || a[4] > 255 {
                        self.error = glow::INVALID_VALUE;
                    } else {
                        self.attributes.insert(
                            a[0],
                            Attribute {
                                size: a[1],
                                ty: a[2],
                                normalized: b(3),
                                stride: a[4],
                                address: a[5],
                                buffer: self.array,
                            },
                        );
                    }
                }
                512 => {
                    self.enabled.insert(a[0]);
                    gl.enable_vertex_attrib_array(a[0]);
                }
                513 => {
                    self.enabled.remove(&a[0]);
                    gl.disable_vertex_attrib_array(a[0]);
                }
                65 | 67 => self.draw(m, id == 67, a)?,
                99 | 103 | 104 => {
                    let n = match a[0] {
                        glow::VIEWPORT
                        | glow::SCISSOR_BOX
                        | glow::COLOR_CLEAR_VALUE
                        | glow::COLOR_WRITEMASK => 4,
                        glow::MAX_VIEWPORT_DIMS
                        | glow::ALIASED_LINE_WIDTH_RANGE
                        | glow::ALIASED_POINT_SIZE_RANGE => 2,
                        glow::MAX_TEXTURE_SIZE
                        | glow::MAX_CUBE_MAP_TEXTURE_SIZE
                        | glow::MAX_VERTEX_ATTRIBS
                        | glow::MAX_TEXTURE_IMAGE_UNITS
                        | glow::MAX_VERTEX_TEXTURE_IMAGE_UNITS
                        | glow::MAX_COMBINED_TEXTURE_IMAGE_UNITS
                        | glow::MAX_RENDERBUFFER_SIZE
                        | glow::MAX_FRAGMENT_UNIFORM_VECTORS
                        | glow::MAX_VERTEX_UNIFORM_VECTORS
                        | glow::MAX_VARYING_VECTORS
                        | glow::DEPTH_BITS
                        | glow::STENCIL_BITS
                        | glow::RED_BITS
                        | glow::GREEN_BITS
                        | glow::BLUE_BITS
                        | glow::ALPHA_BITS
                        | glow::CURRENT_PROGRAM
                        | glow::NUM_COMPRESSED_TEXTURE_FORMATS
                        | glow::ACTIVE_TEXTURE
                        | glow::TEXTURE_BINDING_2D
                        | glow::ARRAY_BUFFER_BINDING
                        | glow::ELEMENT_ARRAY_BUFFER_BINDING
                        | glow::FRAMEBUFFER_BINDING
                        | glow::RENDERBUFFER_BINDING
                        | glow::PACK_ALIGNMENT
                        | glow::UNPACK_ALIGNMENT => 1,
                        _ => {
                            self.error = glow::INVALID_ENUM;
                            return Ok(0);
                        }
                    };
                    let mut values = [0i32; 4];
                    gl.get_parameter_i32_slice(a[0], &mut values[..n]);
                    if id == 103 {
                        let mut floats = [0f32; 4];
                        gl.get_parameter_f32_slice(a[0], &mut floats[..n]);
                        for j in 0..n {
                            m.put(a[1] + 4 * j as u32, &floats[j].to_le_bytes())?;
                        }
                    } else {
                        for (j, v) in values[..n].iter().enumerate() {
                            if id == 99 {
                                m.put(a[1] + j as u32, &[u8::from(*v != 0)])?;
                            } else {
                                m.put(a[1] + 4 * j as u32, &v.to_le_bytes())?;
                            }
                        }
                    }
                }
                127 => m.put(a[2], &gl.get_tex_parameter_i32(a[0], a[1]).to_le_bytes())?,
                610..=620 => {
                    let matrix = id >= 618;
                    let dim = if matrix { id - 616 } else { 1 + (id - 610) % 4 };
                    let bytes = m.read(
                        if matrix { a[3] } else { a[2] },
                        bounded(
                            a[1] as usize
                                * dim as usize
                                * if matrix { dim as usize } else { 1 }
                                * 4,
                        )?,
                    )?;
                    if id < 614 || matrix {
                        let v: Vec<_> = bytes
                            .chunks_exact(4)
                            .map(|s| f32::from_le_bytes(s.try_into().unwrap()))
                            .collect();
                        match id {
                            610 => gl.uniform_1_f32_slice(uniform, &v),
                            611 => gl.uniform_2_f32_slice(uniform, &v),
                            612 => gl.uniform_3_f32_slice(uniform, &v),
                            613 => gl.uniform_4_f32_slice(uniform, &v),
                            618 => gl.uniform_matrix_2_f32_slice(uniform, b(2), &v),
                            619 => gl.uniform_matrix_3_f32_slice(uniform, b(2), &v),
                            _ => gl.uniform_matrix_4_f32_slice(uniform, b(2), &v),
                        }
                    } else {
                        let v: Vec<_> = bytes
                            .chunks_exact(4)
                            .map(|s| i32::from_le_bytes(s.try_into().unwrap()))
                            .collect();
                        match id {
                            614 => gl.uniform_1_i32_slice(uniform, &v),
                            615 => gl.uniform_2_i32_slice(uniform, &v),
                            616 => gl.uniform_3_i32_slice(uniform, &v),
                            _ => gl.uniform_4_i32_slice(uniform, &v),
                        }
                    }
                }
                7 => gl.blend_func(u(0), u(1)),
                336 => gl.blend_func_separate(u(0), u(1), u(2), u(3)),
                338 => gl.blend_equation(u(0)),
                458 => gl.blend_equation_separate(u(0), u(1)),
                337 => gl.blend_color(f(0), f(1), f(2), f(3)),
                12 => gl.clear_color(f(0), f(1), f(2), f(3)),
                842 => gl.clear_depth_f32(f(0)),
                15 => gl.clear_stencil(i(0)),
                49 => gl.color_mask(b(0), b(1), b(2), b(3)),
                60 => gl.depth_func(u(0)),
                61 => gl.depth_mask(b(0)),
                847 => gl.depth_range_f32(f(0), f(1)),
                57 => gl.cull_face(u(0)),
                95 => gl.front_face(u(0)),
                155 => gl.line_width(f(0)),
                201 => gl.polygon_offset(f(0), f(1)),
                254 => gl.stencil_func(u(0), i(1), u(2)),
                661 => gl.stencil_func_separate(u(0), u(1), i(2), u(3)),
                255 => gl.stencil_mask(u(0)),
                662 => gl.stencil_mask_separate(u(0), u(1)),
                256 => gl.stencil_op(u(0), u(1), u(2)),
                586 => gl.stencil_op_separate(u(0), u(1), u(2), u(3)),
                128 => gl.hint(u(0), u(1)),
                342 => {
                    gl.active_texture(u(0));
                    if (glow::TEXTURE0..glow::TEXTURE0+self.texture_units).contains(&u(0)) {self.texture_unit=u(0);}
                },
                72 => gl.enable(u(0)),
                63 => gl.disable(u(0)),
                335 => gl.viewport(i(0), i(1), i(2), i(3)),
                251 => gl.scissor(i(0), i(1), i(2), i(3)),
                89 => gl.finish(),
                90 => gl.flush(),
                588 => gl.flush(),
                589 => gl.finish(),
                681 => gl.generate_mipmap(u(0)),
                304 => gl.tex_parameter_i32(u(0), u(1), i(2)),
                302 => gl.tex_parameter_f32(u(0), u(1), f(2)),
                602 => gl.uniform_1_f32(uniform, f(1)),
                603 => gl.uniform_2_f32(uniform, f(1), f(2)),
                604 => gl.uniform_3_f32(uniform, f(1), f(2), f(3)),
                605 => gl.uniform_4_f32(uniform, f(1), f(2), f(3), f(4)),
                606 => gl.uniform_1_i32(uniform, i(1)),
                607 => gl.uniform_2_i32(uniform, i(1), i(2)),
                608 => gl.uniform_3_i32(uniform, i(1), i(2), i(3)),
                609 => gl.uniform_4_i32(uniform, i(1), i(2), i(3), i(4)),
                468 | 470 | 900 | 901 => {}
                _ => {
                    self.error = glow::INVALID_OPERATION;
                    if std::env::var_os("ARMV7_TRACE_GL").is_some() {
                        eprintln!("unsupported GLD slot {id}");
                    }
                }
            }
        }
        Ok(0)
    }
}

#[cfg(all(test, target_os = "macos"))]
impl Renderer {
    fn take_error(&mut self) -> u32 {
        match std::mem::take(&mut self.error) { 0 => unsafe { self.gl.get_error() }, error => error }
    }
}

fn arity(id: u32) -> usize {
    match id {
        5 | 7 | 59 | 98 | 99 | 103 | 104 | 128 | 195 | 201 | 458 | 459 | 593 | 598 | 602 | 606
        | 625 | 632 | 642 | 643 | 644 | 662 | 666 | 667 | 668 | 672 | 673 | 674 | 769 | 770 | 847 => 2,
        10 | 15 | 57 | 60 | 61 | 63 | 72 | 95 | 117 | 143 | 145 | 155 | 255 | 338 | 342 | 512
        | 513 | 591 | 594 | 596 | 599 | 600 | 601 | 645 | 665 | 671 | 675 | 681 | 768 | 771 | 842 => 1,
        12 | 49 | 67 | 251 | 335 | 336 | 337 | 586 | 595 | 604 | 608 | 618 | 619 | 620 | 623
        | 646 | 647 | 659 | 660 | 661 | 669 | 679 | 680 | 899 => 4,
        54 | 56 => 8,
        65 | 127 | 254 | 256 | 302 | 304 | 603 | 607 | 610 | 611 | 612 | 613 | 614 | 615 | 616
        | 617 | 622 | 630 | 657 | 658 | 670 => 3,
        237 => 7,
        301 | 307 => 9,
        511 => 6,
        605 | 609 | 677 | 756 => 5,
        _ => 0,
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn shader_queries_and_vertex_arrays_answer_the_guest() -> Result<()> {
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/gl-test", false)?;
    let page = m.allocate(4096, 3)?;
    let (text, out, log, stack) = (page + 256, page + 16, page + 1024, page + 3072);
    let mut shaders = vec![];
    for (kind, source, good) in [
        (glow::VERTEX_SHADER, "attribute vec4 p; void main() { gl_Position = p; }\0", 1u32),
        (glow::FRAGMENT_SHADER, "void main() { gl_FragColor = vec4(1.0); }\0", 1),
        (glow::FRAGMENT_SHADER, "void main() { broken }\0", 0),
    ] {
        m.put(text, source.as_bytes())?;
        m.put(page, &text.to_le_bytes())?;
        let shader = renderer.call(&mut m, 594, [0, kind, 0, 0], stack)?;
        m.put(stack, &0u32.to_le_bytes())?;
        renderer.call(&mut m, 595, [0, shader, 1, page], stack)?;
        renderer.call(&mut m, 596, [0, shader, 0, 0], stack)?;
        renderer.call(&mut m, 657, [0, shader, glow::COMPILE_STATUS, out], stack)?;
        assert_eq!(m.u32(out)?, good, "{source}");
        // VectorKit allocates whatever length comes back, so it must be written.
        m.put(out, &0x5014_b000u32.to_le_bytes())?;
        renderer.call(&mut m, 657, [0, shader, glow::INFO_LOG_LENGTH, out], stack)?;
        let length = m.u32(out)?;
        assert!(length < 1024 && (good == 1 || length > 1), "{length}");
        m.put(stack, &log.to_le_bytes())?;
        renderer.call(&mut m, 659, [0, shader, 1024, out], stack)?;
        assert_eq!(m.u32(out)?, length.saturating_sub(1));
        assert_eq!(m.string(log)?.len() as u32, length.saturating_sub(1));
        shaders.push(shader);
    }
    let program = renderer.call(&mut m, 597, [0; 4], stack)?;
    for &shader in &shaders[..2] { renderer.call(&mut m, 598, [0, program, shader, 0], stack)?; }
    renderer.call(&mut m, 599, [0, program, 0, 0], stack)?;
    renderer.call(&mut m, 658, [0, program, glow::LINK_STATUS, out], stack)?;
    assert_eq!(m.u32(out)?, 1);
    // A null shader is a GL error and leaves the guest running.
    while renderer.take_error() != glow::NO_ERROR {}
    renderer.call(&mut m, 598, [0, program, 0, 0], stack)?;
    assert_eq!(renderer.take_error(), glow::INVALID_VALUE);

    renderer.call(&mut m, 770, [0, 2, out, 0], stack)?;
    let (first, second) = (m.u32(out)?, m.u32(out + 4)?);
    assert!(first != 0 && second != 0 && first != second);
    renderer.call(&mut m, 768, [0, first, 0, 0], stack)?;
    renderer.call(&mut m, 512, [0, 3, 0, 0], stack)?;
    renderer.call(&mut m, 768, [0, second, 0, 0], stack)?;
    assert!(renderer.enabled.is_empty());
    renderer.call(&mut m, 768, [0, first, 0, 0], stack)?;
    assert!(renderer.enabled.contains(&3));
    m.put(out, &first.to_le_bytes())?;
    renderer.call(&mut m, 769, [0, 1, out, 0], stack)?;
    assert!(renderer.vertex_array == 0 && renderer.enabled.is_empty());
    assert_eq!(renderer.call(&mut m, 771, [0, first, 0, 0], stack)?, 0);
    assert_eq!(renderer.call(&mut m, 771, [0, second, 0, 0], stack)?, 1);
    renderer.call(&mut m, 768, [0, first, 0, 0], stack)?;
    assert_eq!(renderer.take_error(), glow::INVALID_OPERATION);
    Ok(())
}

#[cfg(all(test,target_os="macos"))]
#[test]
fn shared_iosurface_textures_show_later_cpu_writes_in_another_context() -> Result<()> {
    let mut uploader = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut display = crate::display::Display::default();
    let bitmap = display.allocate(1,1,4,None,None,RGBA).unwrap();
    bitmap.data.borrow_mut()[..4].copy_from_slice(&[100,0,0,255]);
    let texture = unsafe {uploader.gl.create_texture().map_err(glerr)?};
    unsafe {uploader.gl.bind_texture(glow::TEXTURE_2D,Some(texture));}
    uploader.attach(bitmap.clone(),glow::TEXTURE_2D)?;
    let mut consumer = Renderer::new(Some(&uploader), crate::display::ScreenSize::RETINA_3_5)?;
    let mut m = Machine::empty(crate::pack::Pack::empty(),&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/gl-test",false)?;
    consumer.call(&mut m,5,[0,glow::TEXTURE_2D,texture.0.get(),0],0)?;
    unsafe {
        let gl=&consumer.gl;
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER,glow::COLOR_ATTACHMENT0,glow::TEXTURE_2D,Some(texture),0);
        assert_eq!(gl.check_framebuffer_status(glow::FRAMEBUFFER),glow::FRAMEBUFFER_COMPLETE);
        for color in [[100,0,0,255],[0,170,35,255]] {
            bitmap.data.borrow_mut()[..4].copy_from_slice(&color);
            consumer.refresh_textures()?;
            let mut readback=[0;4];
            gl.read_pixels(0,0,1,1,glow::RGBA,glow::UNSIGNED_BYTE,glow::PixelPackData::Slice(Some(&mut readback)));
            assert_eq!(readback,color);
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn default_framebuffer_covers_the_whole_panel() -> Result<()> {
    use crate::display::ScreenSize;
    for screen in [ScreenSize::RETINA_3_5, ScreenSize::RETINA_4] {
        let renderer = Renderer::new(None, screen)?;
        let gl = &renderer.gl;
        let (w, h) = (screen.width as i32, screen.height as i32);
        let mut corner = [0; 4];
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(renderer.default_fbo));
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0., 1., 0., 1.);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.read_pixels(w - 1, h - 1, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut corner)));
            assert_eq!(corner, [0, 255, 0, 255], "{screen:?}");
            // One row further is outside the attachment and leaves the buffer alone.
            corner = [7; 4];
            gl.read_pixels(0, h, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut corner)));
            assert_ne!(corner, [0, 255, 0, 255], "{screen:?}");
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn texture_upload_reads_bgra_rows_with_offset_and_padding() -> Result<()> {
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut display = crate::display::Display::default();
    for stride in [16, 13] {
        let element = crate::display::Element { bytes: 4, width: 1, height: 1 };
        let bitmap = display.allocate_elements(2, 2, element, Some(stride), None, 4, crate::display::BGRA).unwrap();
        let colors = [[23, 80, 230, 255], [147, 22, 51, 138]];
        for (y, row) in colors.iter().enumerate() {
            let at = 4 + y * stride as usize;
            bitmap.data.borrow_mut()[at..at + 8].copy_from_slice(&row.repeat(2));
        }
        unsafe {
            let texture = renderer.gl.create_texture().map_err(glerr)?;
            renderer.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            renderer.attach(bitmap, glow::TEXTURE_2D)?;
            let gl = &renderer.gl;
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let mut got = [0; 16];
            gl.read_pixels(0, 0, 2, 2, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut got)));
            for (y, &[b, g, r, a]) in colors.iter().enumerate() {
                assert_eq!(&got[8*y..8*y+8], &[r,g,b,a,r,g,b,a]);
            }
            assert_eq!(gl.get_parameter_i32(glow::UNPACK_ROW_LENGTH), 0);
            assert_eq!(gl.get_error(), glow::NO_ERROR);
            gl.delete_texture(texture);
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn springboard_alpha8_mask_preserves_alpha_stride_and_offset() -> Result<()> {
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut display = crate::display::Display::default();
    let (width, height, stride, offset) = (52usize, 63usize, 64usize, 7usize);
    let size = offset + stride * height;
    let element = crate::display::Element { bytes: 1, width: 1, height: 1 };
    let mask = display.allocate_elements(width as u32, height as u32, element, Some(stride as u32),
        None, offset as u32, crate::display::ALPHA8).unwrap();
    let mut original = vec![0xa5; size];
    for y in 0..height {
        for x in 0..width {
            original[offset + y * stride + x] = (x + y * 19) as u8;
        }
    }
    mask.data.borrow_mut()[..size].copy_from_slice(&original);
    unsafe {
        let texture = renderer.gl.create_texture().map_err(glerr)?;
        renderer.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        renderer.attach(mask.clone(), glow::TEXTURE_2D)?;
        let gl = &renderer.gl;
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        assert_eq!(gl.check_framebuffer_status(glow::FRAMEBUFFER), glow::FRAMEBUFFER_COMPLETE);
        let mut pixels = vec![0; width * height * 4];
        gl.read_pixels(0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixels)));
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            assert_eq!(pixel, [0, 0, 0, original[offset + i / width * stride + i % width]]);
        }
        gl.clear_color(1., 0., 0., 0.4);
        gl.clear(glow::COLOR_BUFFER_BIT);
        renderer.sync_color_attachment()?;
        for y in 0..height {
            original[offset + y * stride..offset + y * stride + width].fill(102);
        }
        assert_eq!(&mask.data.borrow()[..size], original);
        assert_eq!(gl.get_error(), glow::NO_ERROR);
        gl.delete_texture(texture);
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn readback_preserves_bgra_order_row_padding_and_surface_offset() -> Result<()> {
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut display = crate::display::Display::default();
    let element = crate::display::Element { bytes: 4, width: 1, height: 1 };
    let surface = display.allocate_elements(3, 2, element, Some(32), None, 4, crate::display::BGRA).unwrap();
    surface.data.borrow_mut()[..68].fill(0x7d);
    unsafe {
        let buffer = renderer.gl.create_renderbuffer().map_err(glerr)?;
        renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
        renderer.attach(surface.clone(), glow::RENDERBUFFER)?;
        renderer.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(buffer));
        renderer.gl.clear_color(1., 0., 0., 1.);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);
        renderer.sync_color_attachment()?;
        assert_eq!(renderer.gl.get_error(), glow::NO_ERROR);
    }
    let mut expected = vec![0x7d; 68];
    for y in 0..2 { for x in 0..3 {
        let at = 4 + 32*y + 4*x;
        expected[at..at+4].copy_from_slice(&[0,0,255,255]);
    }}
    assert_eq!(&surface.data.borrow()[..68], expected);
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn repeated_draws_materialize_on_observation_or_framebuffer_change() -> Result<()> {
    use crate::gli::readback::counts;
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let mut display = crate::display::Display::default();
    let surface = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
    unsafe {
        let buffer = renderer.gl.create_renderbuffer().map_err(glerr)?;
        renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
        renderer.attach(surface.clone(), glow::RENDERBUFFER)?;
        renderer.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(buffer));
        let (draws, reads) = counts();
        for color in [[1.,0.,0.,1.], [0.,1.,0.,1.]] {
            renderer.gl.clear_color(color[0],color[1],color[2],color[3]);
            renderer.call(&mut m, 10, [0,glow::COLOR_BUFFER_BIT,0,0], 0)?;
        }
        assert_eq!(counts(), (draws+2, reads));
        surface.data.borrow_mut()[0] = 17;
        assert_eq!(&surface.data.borrow()[..8], [17,255,0,255,0,255,0,255]);
        assert_eq!(counts().1, reads+1);
        renderer.gl.clear_color(0.,0.,1.,1.);
        renderer.call(&mut m, 10, [0,glow::COLOR_BUFFER_BIT,0,0], 0)?;
        let other = renderer.gl.create_framebuffer().map_err(glerr)?;
        renderer.call(&mut m, 672, [0,glow::FRAMEBUFFER,other.0.get(),0], 0)?;
        assert_eq!(&surface.data.borrow()[..4], [0,0,255,255]);
        assert_eq!(counts().1, reads+2);
        assert_eq!(renderer.gl.get_error(),glow::NO_ERROR);
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn async_pbo_survives_fbo_switch_context_drop_and_skips_unrelated_tex_upload() -> Result<()> {
    use crate::gli::readback::counts;
    let mut display = crate::display::Display::default();
    let surface_a = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let surface_b = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let mut m = Machine::empty(
        crate::pack::Pack::empty(),
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        "/probe",
        false,
    )?;
    {
        let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
        unsafe {
            let rb_a = renderer.gl.create_renderbuffer().map_err(glerr)?;
            renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_a));
            renderer.attach(surface_a.clone(), glow::RENDERBUFFER)?;
            renderer.gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(rb_a),
            );
            // 1. Unrelated glTexImage2D must NOT materialize or break pending FBO readback.
            let (_, reads0) = counts();
            renderer.gl.clear_color(1., 0., 0., 1.);
            renderer.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
            let unrelated_tex = renderer.gl.create_texture().map_err(glerr)?;
            renderer.call(&mut m, 5, [0, glow::TEXTURE_2D, unrelated_tex.0.get(), 0], 0)?;
            let stack = 0x20000u32;
            let rw = icicle_vm::cpu::mem::Mapping {
                perm: icicle_vm::cpu::mem::perm::READ | icicle_vm::cpu::mem::perm::WRITE | icicle_vm::cpu::mem::perm::INIT,
                value: 0,
            };
            assert!(m.vm.cpu.mem.map_memory_len(stack as u64, 0x1000, rw));
            // glTexImage2D(TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, UNSIGNED_BYTE, NULL)
            m.put(stack, &1u32.to_le_bytes())?;
            m.put(stack + 4, &1u32.to_le_bytes())?;
            m.put(stack + 8, &0u32.to_le_bytes())?;
            m.put(stack + 12, &glow::RGBA.to_le_bytes())?;
            m.put(stack + 16, &glow::UNSIGNED_BYTE.to_le_bytes())?;
            m.put(stack + 20, &0u32.to_le_bytes())?;
            renderer.call(&mut m, 301, [0, glow::TEXTURE_2D, 0, glow::RGBA], stack)?;
            assert_eq!(counts().1, reads0, "unrelated glTexImage2D should not copy PBO");

            // Draw green over red before switching FBO: still 0 synchronous reads!
            renderer.gl.clear_color(0., 1., 0., 1.);
            renderer.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
            let fbo_b = renderer.gl.create_framebuffer().map_err(glerr)?;
            renderer.call(&mut m, 672, [0, glow::FRAMEBUFFER, fbo_b.0.get(), 0], 0)?;
            assert_eq!(counts().1, reads0, "glBindFramebuffer issues async PBO without CPU copy");
            assert!(surface_a.data.has_readback(), "surface_a holds issued PBO");

            // Overwrite renderbuffer rb_a storage after async PBO issue: snapshot in PBO must stay green!
            renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_a));
            renderer.gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, 4, 4);
            assert_eq!(&surface_a.data.borrow()[..4], [0, 255, 0, 255]);
            assert_eq!(counts().1, reads0 + 1);

            // 2. Context drop safety: draw blue into surface_b, switch FBO (async PBO), drop renderer!
            let rb_b = renderer.gl.create_renderbuffer().map_err(glerr)?;
            renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_b));
            renderer.attach(surface_b.clone(), glow::RENDERBUFFER)?;
            renderer.gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(rb_b),
            );
            renderer.gl.clear_color(0., 0., 1., 1.);
            renderer.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
            renderer.call(&mut m, 672, [0, glow::FRAMEBUFFER, 0, 0], 0)?;
            assert!(surface_b.data.has_readback());
            assert_eq!(renderer.gl.get_error(), glow::NO_ERROR);
        }
        // Dropping `renderer` invokes Platform::drop -> readback::finish_context(ctx)
    }
    assert!(!surface_b.data.has_readback(), "context drop must materialize issued PBOs");
    assert_eq!(&surface_b.data.borrow()[..4], [0, 0, 255, 255]);
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn fault_injection_pbo_failure_preserves_pixels_and_padding_on_issue_and_schedule() -> Result<()> {
    use crate::gli::readback;
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            readback::test_set_fail_acquire_pbo(false);
            readback::test_set_fail_context_bind(None);
        }
    }
    let _guard = ResetGuard;

    let mut display = crate::display::Display::default();
    let mut m = Machine::empty(
        crate::pack::Pack::empty(),
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        "/probe",
        false,
    )?;
    let mut renderer = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;

    // Case 1: issue_pending() when acquire_pbo fails on padded surface (offset=4, stride=32, 3x2)
    let element = crate::display::Element { bytes: 4, width: 1, height: 1 };
    let surface1 = display.allocate_elements(3, 2, element, Some(32), None, 4, RGBA).unwrap();
    surface1.data.borrow_mut()[..68].fill(0x7d);
    unsafe {
        let rb1 = renderer.gl.create_renderbuffer().map_err(glerr)?;
        renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb1));
        renderer.attach(surface1.clone(), glow::RENDERBUFFER)?;
        renderer.gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::RENDERBUFFER,
            Some(rb1),
        );
        renderer.gl.clear_color(1., 0., 0., 1.);
        renderer.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;

        // Inject PBO failure right before glBindFramebuffer switch (triggers issue_pending)
        readback::test_set_fail_acquire_pbo(true);
        let fbo_other = renderer.gl.create_framebuffer().map_err(glerr)?;
        renderer.call(&mut m, 672, [0, glow::FRAMEBUFFER, fbo_other.0.get(), 0], 0)?;
        readback::test_set_fail_acquire_pbo(false);

        // Immediately overwrite rb1 storage (as guest would after switching FBO / reallocating)
        renderer.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(renderer.default_fbo));
        renderer.gl.clear_color(0., 0., 1., 1.);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    assert!(!surface1.data.has_readback(), "PBO failure must synchronously materialize without leaving stale unissued readback");
    let mut expected1 = vec![0x7d; 68];
    for y in 0..2 {
        for x in 0..3 {
            let at = 4 + 32 * y + 4 * x;
            expected1[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
    }
    assert_eq!(&surface1.data.borrow()[..68], expected1.as_slice());

    // Case 2: schedule() surface switch (surface2 -> surface3) when acquire_pbo fails on padded surface
    let surface2 = display.allocate_elements(3, 2, element, Some(32), None, 4, RGBA).unwrap();
    surface2.data.borrow_mut()[..68].fill(0x5a);
    let surface3 = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    unsafe {
        let fbo2 = renderer.gl.create_framebuffer().map_err(glerr)?;
        let rb2 = renderer.gl.create_renderbuffer().map_err(glerr)?;
        renderer.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo2));
        renderer.framebuffer = fbo2.0.get();
        renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb2));
        renderer.attach(surface2.clone(), glow::RENDERBUFFER)?;
        renderer.gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::RENDERBUFFER,
            Some(rb2),
        );
        renderer.gl.clear_color(0., 1., 0., 1.);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);
        renderer.sync_color_attachment()?;

        // Now directly schedule a different surface while surface2 is PENDING with PBO failing!
        let fbo3 = renderer.gl.create_framebuffer().map_err(glerr)?;
        let rb3 = renderer.gl.create_renderbuffer().map_err(glerr)?;
        renderer.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo3));
        renderer.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb3));
        renderer.gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, 2, 1);
        renderer.gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::RENDERBUFFER,
            Some(rb3),
        );
        renderer.gl.clear_color(0., 0., 1., 1.);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);

        readback::test_set_fail_acquire_pbo(true);
        super::readback::schedule(&renderer.gl, &surface3, (glow::RENDERBUFFER, rb3.0.get()))?;
        readback::test_set_fail_acquire_pbo(false);

        // Overwrite fbo2 immediately after switching to surface3
        renderer.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo2));
        renderer.gl.clear_color(1., 1., 0., 1.);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    assert!(!surface2.data.has_readback(), "schedule() switch with PBO failure must synchronously materialize previous surface");
    let mut expected2 = vec![0x5a; 68];
    for y in 0..2 {
        for x in 0..3 {
            let at = 4 + 32 * y + 4 * x;
            expected2[at..at + 4].copy_from_slice(&[0, 255, 0, 255]);
        }
    }
    assert_eq!(&surface2.data.borrow()[..68], expected2.as_slice());
    assert_eq!(&surface3.data.borrow()[..4], [0, 0, 255, 255]);
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn fault_injection_context_bind_failure_and_multi_context_destroy() -> Result<()> {
    use crate::gli::readback;
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            readback::test_set_fail_acquire_pbo(false);
            readback::test_set_fail_context_bind(None);
        }
    }
    let _guard = ResetGuard;

    let mut display = crate::display::Display::default();
    let mut m = Machine::empty(
        crate::pack::Pack::empty(),
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        "/probe",
        false,
    )?;

    // 1. Multi-context destruction: drop ctx1 while ctx2 is current; ctx1 has BOTH issued & unissued readbacks!
    let s1_issued = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let s1_pending = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let s2_live = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    let mut r2 = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let ctx2 = r2.platform.raw_ctx();
    {
        let mut r1 = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
        let ctx1 = r1.platform.raw_ctx();
        assert_ne!(ctx1, ctx2);
        unsafe {
            // Draw red to s1_issued on ctx1, switch FBO -> async PBO issued
            let rb1 = r1.gl.create_renderbuffer().map_err(glerr)?;
            r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb1));
            r1.attach(s1_issued.clone(), glow::RENDERBUFFER)?;
            r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb1));
            r1.gl.clear_color(1., 0., 0., 1.);
            r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
            let fbo1b = r1.gl.create_framebuffer().map_err(glerr)?;
            r1.call(&mut m, 672, [0, glow::FRAMEBUFFER, fbo1b.0.get(), 0], 0)?;
            assert!(s1_issued.data.has_readback());

            // Draw blue to s1_pending on ctx1 (keep unissued in PENDING)
            let rb1b = r1.gl.create_renderbuffer().map_err(glerr)?;
            r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb1b));
            r1.attach(s1_pending.clone(), glow::RENDERBUFFER)?;
            r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb1b));
            r1.gl.clear_color(0., 0., 1., 1.);
            r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;

            // Switch to ctx2 and draw green to s2_live
            let rb2 = r2.gl.create_renderbuffer().map_err(glerr)?;
            r2.platform.make_current()?;
            r2.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb2));
            r2.attach(s2_live.clone(), glow::RENDERBUFFER)?;
            r2.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb2));
            r2.gl.clear_color(0., 1., 0., 1.);
            r2.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        }
        // Drop r1 (ctx1) WHILE ctx2 is current!
        drop(r1);
    }
    assert!(!s1_issued.data.has_readback(), "ctx1 drop must materialize issued PBO even when ctx2 is current");
    assert!(!s1_pending.data.has_readback(), "ctx1 drop must materialize pending readback even when ctx2 is current");
    assert_eq!(&s1_issued.data.borrow()[..4], [255, 0, 0, 255]);
    assert_eq!(&s1_pending.data.borrow()[..4], [0, 0, 255, 255]);
    assert_eq!(&s2_live.data.borrow()[..4], [0, 255, 0, 255]);

    // 2. Inject CGLSetCurrentContext failure on ctx_a during issue_pending() AND copy_into() while ctx2 is current:
    //    - Must NEVER execute GL ops on wrong context (ctx2)
    //    - Must NOT silently lose tracking or leave dangling ctx_a after drop(r_a)
    let s_fail = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    s_fail.data.borrow_mut()[..8].fill(0x33);
    let _ = readback::test_take_wrong_ctx_gl_ops();
    {
        let mut r_a = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
        let ctx_a = r_a.platform.raw_ctx();
        unsafe {
            let rb_a = r_a.gl.create_renderbuffer().map_err(glerr)?;
            r_a.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_a));
            r_a.attach(s_fail.clone(), glow::RENDERBUFFER)?;
            r_a.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb_a));
            r_a.gl.clear_color(1., 0., 1., 1.);
            r_a.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        }
        // Make ctx2 current, then inject bind failure for ctx_a!
        r2.platform.make_current()?;
        readback::test_set_fail_context_bind(Some(ctx_a));

        // Normal observation try_borrow() MUST fail observably, retain readback, and NOT execute GL on ctx2!
        assert!(s_fail.data.try_borrow().is_err(), "normal try_borrow must report bind failure rather than dropping readback");
        assert!(s_fail.data.has_readback(), "normal bind failure must keep readback retryable");
        assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0, "try_copy_into must never call GL on wrong context when bind fails");

        // Now test issue_pending() with bind failure on ctx_a (while ctx2 is current) + drop(r_a)
        readback::test_set_fail_context_bind(None);
        r_a.platform.make_current()?;
        unsafe {
            r_a.gl.clear_color(1., 1., 0., 1.);
            r_a.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        }
        // Simulate ctx2 being current directly without flushing r_a, then failing ctx_a bind on issue_pending()
        unsafe {
            #[link(name = "OpenGL", kind = "framework")]
            unsafe extern "C" { fn CGLSetCurrentContext(ctx: *mut std::ffi::c_void) -> i32; }
            assert_eq!(CGLSetCurrentContext(ctx2), 0);
        }
        readback::test_set_fail_context_bind(Some(ctx_a));
        assert!(super::readback::issue_pending().is_err(), "issue_pending must report bind failure rather than silently dropping tracking");
        assert!(s_fail.data.has_readback(), "failed issue_pending must preserve readback tracking until recovery or context drop");
        // Also test schedule() switch failing to bind ctx_a (must return Err and preserve tracking!)
        let s_other = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
        assert!(
            super::readback::schedule(&r2.gl, &s_other, (glow::RENDERBUFFER, 999)).is_err(),
            "schedule() switch must report bind failure rather than silently dropping previous pending target"
        );
        assert!(s_fail.data.has_readback(), "failed schedule() switch must preserve previous readback tracking");
        assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0, "failed issue_pending/schedule must never call GL on wrong context");
        // Drop r_a while ctx_a bind fails -> MUST clear s_fail readback so ZERO dangling ctx_a remains!
        drop(r_a);
        readback::test_set_fail_context_bind(None);
    }
    assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0, "no GL calls allowed on wrong context");
    assert!(!s_fail.data.has_readback(), "dropping ctx_a must leave zero dangling readbacks even after bind failure");
    drop(r2);
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn fault_injection_transient_bind_failure_recovers_issued_unissued_and_write_path() -> Result<()> {
    use crate::gli::readback;
    use icicle_vm::cpu::mem::IoMemory;
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            readback::test_set_fail_acquire_pbo(false);
            readback::test_set_fail_context_bind(None);
        }
    }
    let _guard = ResetGuard;

    let mut display = crate::display::Display::default();
    let mut m = Machine::empty(
        crate::pack::Pack::empty(),
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        "/probe",
        false,
    )?;
    let mut r2 = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let ctx2 = r2.platform.raw_ctx();
    let mut r1 = Renderer::new(None, crate::display::ScreenSize::RETINA_3_5)?;
    let ctx1 = r1.platform.raw_ctx();
    assert_ne!(ctx1, ctx2);

    // Helper: create a SharedMap over a surface
    let make_map = |s: &crate::display::Surface| crate::shared::SharedMap {
        base: 0x1000,
        offset: 0,
        prot: 3,
        data: s.data.clone(),
    };

    // --- 1. ISSUED PBO: transient bind failure on read & write -> recover -> exact pixels & preserved write ---
    let s_issued_read = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    s_issued_read.data.borrow_mut()[..8].fill(0x33);
    let s_issued_write = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    s_issued_write.data.borrow_mut()[..8].fill(0x44);
    unsafe {
        r1.platform.make_current()?;
        // Draw RED to s_issued_read, then switch FBO -> async PBO issued
        let rb1 = r1.gl.create_renderbuffer().map_err(glerr)?;
        r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb1));
        r1.attach(s_issued_read.clone(), glow::RENDERBUFFER)?;
        r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb1));
        r1.gl.clear_color(1., 0., 0., 1.);
        r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        let fbo_w = r1.gl.create_framebuffer().map_err(glerr)?;
        r1.call(&mut m, 672, [0, glow::FRAMEBUFFER, fbo_w.0.get(), 0], 0)?;

        // Draw GREEN to s_issued_write, then switch FBO -> async PBO issued
        let rb2 = r1.gl.create_renderbuffer().map_err(glerr)?;
        r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb2));
        r1.attach(s_issued_write.clone(), glow::RENDERBUFFER)?;
        r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb2));
        r1.gl.clear_color(0., 1., 0., 1.);
        r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        let fbo_u = r1.gl.create_framebuffer().map_err(glerr)?;
        r1.call(&mut m, 672, [0, glow::FRAMEBUFFER, fbo_u.0.get(), 0], 0)?;

        // Switch to ctx2 (unrelated live context) and draw CYAN to s_ctx2
        r2.platform.make_current()?;
    }
    let s_ctx2 = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    unsafe {
        let rb_c2 = r2.gl.create_renderbuffer().map_err(glerr)?;
        r2.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_c2));
        r2.attach(s_ctx2.clone(), glow::RENDERBUFFER)?;
        r2.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb_c2));
        r2.gl.clear_color(0., 1., 1., 1.);
        r2.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
    }

    // Inject transient bind failure for ctx1 while ctx2 is current
    let _ = readback::test_take_wrong_ctx_gl_ops();
    let _ = readback::test_take_drop_discards();
    let _ = readback::test_take_bind_failures();
    readback::test_set_fail_context_bind(Some(ctx1));

    let mut map_ir = make_map(&s_issued_read);
    let mut buf = [0u8; 8];
    assert!(map_ir.read(0x1000, &mut buf).is_err(), "issued PBO read must fail observably on bind failure");
    assert!(s_issued_read.data.try_borrow().is_err(), "issued PBO try_borrow must fail observably");
    assert!(s_issued_read.data.has_readback(), "issued PBO must stay retryable after transient bind failure");

    let ver_before_failed_write = s_issued_write.data.version();
    let mut map_iw = make_map(&s_issued_write);
    assert!(map_iw.write(0x1000, &[17]).is_err(), "issued PBO write must fail observably without mutating before materialization");
    assert!(s_issued_write.data.try_borrow_mut().is_err(), "issued PBO try_borrow_mut must fail observably");
    assert_eq!(s_issued_write.data.version(), ver_before_failed_write, "failed write must not bump version");
    assert!(s_issued_write.data.has_readback(), "issued PBO on write path must stay retryable after transient bind failure");
    assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0);
    assert_eq!(readback::test_take_drop_discards(), 0, "normal bind failures must never count as context-destroy discards");
    assert!(readback::test_take_bind_failures() >= 4);

    // Metadata access (seed/modified) is disjoint from pixel range and must neither panic nor disturb deferred readback
    let seed0 = s_issued_read.seed();
    s_issued_read.modified();
    assert_eq!(s_issued_read.seed(), seed0.wrapping_add(1));
    assert!(s_issued_read.data.has_readback());

    // Recover ctx1 bind -> retry read & write MUST return exact GPU pixels & preserve write!
    readback::test_set_fail_context_bind(None);
    map_ir.read(0x1000, &mut buf).unwrap();
    assert_eq!(&buf[..8], &[255, 0, 0, 255, 255, 0, 0, 255], "issued PBO retry must return original RED pixels");
    assert!(!s_issued_read.data.has_readback());

    map_iw.write(0x1000, &[17]).unwrap();
    map_iw.read(0x1000, &mut buf).unwrap();
    assert_eq!(&buf[..8], &[17, 255, 0, 255, 0, 255, 0, 255], "issued PBO write retry must materialize GREEN first then keep CPU byte 17");
    assert!(!s_issued_write.data.has_readback());

    // --- 2. UNISSUED PENDING: transient bind failure on read & write -> recover -> exact pixels & preserved write ---
    let s_unissued_read = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    s_unissued_read.data.borrow_mut()[..8].fill(0x55);
    unsafe {
        r1.platform.make_current()?;
        let rb_ur = r1.gl.create_renderbuffer().map_err(glerr)?;
        r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_ur));
        r1.attach(s_unissued_read.clone(), glow::RENDERBUFFER)?;
        r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb_ur));
        r1.gl.clear_color(0., 0., 1., 1.);
        r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        // Switch current CGL context directly to ctx2 WITHOUT issuing r1's pending readback
        #[link(name = "OpenGL", kind = "framework")]
        unsafe extern "C" { fn CGLSetCurrentContext(ctx: *mut std::ffi::c_void) -> i32; }
        assert_eq!(CGLSetCurrentContext(ctx2), 0);
    }
    readback::test_set_fail_context_bind(Some(ctx1));
    let ver_unissued = s_unissued_read.data.version();
    let mut map_ur = make_map(&s_unissued_read);
    assert!(map_ur.read(0x1000, &mut buf).is_err(), "unissued read must fail observably on bind failure");
    assert!(s_unissued_read.data.try_borrow().is_err(), "unissued try_borrow must fail observably");
    assert!(s_unissued_read.data.has_readback(), "unissued readback must stay retryable after transient bind failure");
    assert!(map_ur.write(0x1000, &[99]).is_err(), "unissued write must fail observably without mutating");
    assert!(s_unissued_read.data.try_borrow_mut().is_err(), "unissued try_borrow_mut must fail observably");
    assert_eq!(s_unissued_read.data.version(), ver_unissued, "failed unissued write must not bump version");
    assert!(s_unissued_read.data.has_readback(), "unissued readback must stay retryable after failed write");
    assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0);
    assert_eq!(readback::test_take_drop_discards(), 0);

    // Recover ctx1 bind -> write MUST materialize original BLUE pixels first, then apply byte 99!
    readback::test_set_fail_context_bind(None);
    map_ur.write(0x1000, &[99]).unwrap();
    map_ur.read(0x1000, &mut buf).unwrap();
    assert_eq!(&buf[..8], &[99, 0, 255, 255, 0, 0, 255, 255], "unissued write retry must materialize BLUE first then keep CPU byte 99");
    assert!(!s_unissued_read.data.has_readback());

    // --- 3. TRUE CONTEXT DESTRUCTION while unbindable: safe cleanup, explicit discard count, ctx2 unaffected ---
    let s_drop = display.allocate(2, 1, 4, None, None, RGBA).unwrap();
    s_drop.data.borrow_mut()[..8].fill(0x66);
    unsafe {
        r1.platform.make_current()?;
        let rb_d = r1.gl.create_renderbuffer().map_err(glerr)?;
        r1.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb_d));
        r1.attach(s_drop.clone(), glow::RENDERBUFFER)?;
        r1.gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb_d));
        r1.gl.clear_color(1., 1., 0., 1.);
        r1.call(&mut m, 10, [0, glow::COLOR_BUFFER_BIT, 0, 0], 0)?;
        #[link(name = "OpenGL", kind = "framework")]
        unsafe extern "C" { fn CGLSetCurrentContext(ctx: *mut std::ffi::c_void) -> i32; }
        assert_eq!(CGLSetCurrentContext(ctx2), 0);
    }
    let _ = readback::test_take_drop_discards();
    readback::test_set_fail_context_bind(Some(ctx1));
    drop(r1);
    readback::test_set_fail_context_bind(None);
    assert!(!s_drop.data.has_readback(), "context drop must clear unbindable readback with zero dangling ctx");
    assert_eq!(readback::test_take_drop_discards(), 1, "context drop with unbindable ctx must explicitly record 1 discard");
    assert_eq!(readback::test_take_wrong_ctx_gl_ops(), 0);
    // ctx2's readback must still be intact and yield CYAN!
    assert_eq!(&s_ctx2.data.borrow()[..4], [0, 255, 255, 255]);
    drop(r2);
    Ok(())
}
