use crate::{machine::Machine, shared::{Backing,SharedMap}};
use anyhow::{Result,ensure};
use std::{cell::RefCell,collections::BTreeMap,rc::Rc,sync::{Arc,Mutex}};

/// Panel size in pixels. Every host and guest view of the screen derives from this.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenSize { pub width: usize, pub height: usize }
impl ScreenSize {
    pub const RETINA_3_5: Self = Self { width: 640, height: 960 };
    /// iPhone 5 and iPod touch 5.
    pub const RETINA_4: Self = Self { width: 640, height: 1136 };
    pub const fn stride(self) -> usize { self.width * 4 }
    pub const fn frame_bytes(self) -> usize { self.stride() * self.height }
    /// UIKit coordinates; every supported panel has a scale of 2.
    pub const fn points(self) -> (f32, f32) { (self.width as f32 / 2., self.height as f32 / 2.) }
    pub fn height_for_width(self, width: f32) -> f32 { width * (self.height as f32 / self.width as f32) }
    /// Guest point under an offset from the top left of a view `view_width` wide.
    pub fn point_at(self, x: f32, y: f32, view_width: f32) -> (f32, f32) {
        let points = self.points().0;
        (x * points / view_width, y * points / view_width)
    }
}
impl crate::pack::Device {
    pub const fn screen_size(self) -> ScreenSize {
        // Exhaustive on purpose: a new model has to state its panel here.
        match self {
            Self::IPhone4_1 | Self::IPhone3_1 | Self::IPhone3_2 | Self::IPhone3_3 | Self::IPod4_1 => ScreenSize::RETINA_3_5,
            Self::IPhone5_1 | Self::IPhone5_2 | Self::IPod5_1 => ScreenSize::RETINA_4,
        }
    }
}
pub const BGRA:u32=u32::from_be_bytes(*b"BGRA");
pub const RGBA:u32=u32::from_be_bytes(*b"RGBA");
pub const RGB555_LE:u32=u32::from_be_bytes(*b"L555");
pub const ALPHA8: u32 = u32::from_be_bytes(*b"A008");
pub type Monitor=Arc<Mutex<Frame>>;
#[cfg(test)]
thread_local! {
    /// Lets a test run the device paths on a panel that no bundled model has yet.
    pub(crate) static TEST_SCREEN: std::cell::Cell<Option<ScreenSize>> = const { std::cell::Cell::new(None) };
}
impl Machine {
    pub fn screen_size(&self) -> ScreenSize {
        #[cfg(test)]
        if let Some(size) = TEST_SCREEN.get() { return size; }
        self.pack.device.screen_size()
    }
}
#[derive(Default,Clone,Copy,Debug)]
pub struct PerfSnapshot {
    pub active: bool,
    pub fps: f32,
    pub frame_ms: f32,
    pub mips: f32,
    pub syscalls_per_sec: f32,
    pub native_blocks: usize,
    pub sync_compiles: usize,
    pub lift_hits: u64,
    pub lift_misses: u64,
    pub lift_hit_rate: f32,
    pub jit_hit_rate: f32,
    pub fallback_sources: usize,
    pub fallback_hits: u64,
    pub fallback_lookups: u64,
    pub fallback_hit_rate: f32,
    pub fallback_native_hits: usize,
    pub processes: usize,
    pub frames: u64,
    pub elapsed_secs: f32,
}
#[derive(Default,Clone)]
pub struct Frame {
    pub sequence: u64,
    /// Set once the guest's model is known, before its first frame.
    pub size: Option<ScreenSize>,
    pub pixels: Option<Arc<[u8]>>,
    pub asleep: bool,
    pub perf: PerfSnapshot,
    pub last_present: Option<std::time::Instant>,
}
pub fn trace_time() -> Option<f64> {
    use std::{sync::OnceLock, time::Instant};
    static ORIGIN: OnceLock<Option<Instant>>=OnceLock::new();
    ORIGIN.get_or_init(|| std::env::var_os("ARMV7_FRAME_TIMING").map(|_|Instant::now()))
        .as_ref().map(|start|start.elapsed().as_secs_f64())
}
#[derive(Clone, Copy)]
pub struct Element { pub bytes: u32, pub width: u8, pub height: u8 }
#[derive(Clone, Copy)]
struct Plane {
    width: u32,
    height: u32,
    stride: u32,
    base: u32,
    offset: u32,
    size: u32,
    element: Element,
}

// An omitted number can have a default. A present, invalid number rejects the request.
fn number(dict: &serde_json::Value, key: &str) -> Option<Option<u32>> {
    match dict.get(key) {
        None => Some(None),
        Some(value) => Some(Some(value.as_u64()?.try_into().ok()?)),
    }
}

impl Plane {
    fn from_properties(dict: &serde_json::Value, previous_end: u32) -> Option<Self> {
        let width = number(dict, "IOSurfacePlaneWidth")??;
        let height = number(dict, "IOSurfacePlaneHeight")??;
        let element = Element {
            bytes: number(dict, "IOSurfacePlaneBytesPerElement")?.unwrap_or(1),
            width: number(dict, "IOSurfacePlaneElementWidth")?.unwrap_or(1).try_into().ok()?,
            height: number(dict, "IOSurfacePlaneElementHeight")?.unwrap_or(1).try_into().ok()?,
        };
        if width == 0 || height == 0 || element.width == 0 || element.height == 0 || !(1..=16).contains(&element.bytes) { return None; }
        let min_row = width.div_ceil(u32::from(element.width)).checked_mul(element.bytes)?;
        let stride = number(dict, "IOSurfacePlaneBytesPerRow")?.unwrap_or(min_row.checked_next_multiple_of(64)?);
        if stride < min_row { return None; }
        let offset = number(dict, "IOSurfacePlaneOffset")?.unwrap_or(previous_end.checked_next_multiple_of(64)?);
        let base = number(dict, "IOSurfacePlaneBase")?.unwrap_or(offset);
        let extent = stride.checked_mul(height.div_ceil(u32::from(element.height)))?;
        let required = offset.checked_sub(base)?.checked_add(extent)?;
        let size = number(dict, "IOSurfacePlaneSize")?.unwrap_or(required);
        if size < required { return None; }
        base.checked_add(size)?;
        Some(Self { width, height, stride, base, offset, size, element })
    }
}

#[derive(Clone)]
pub struct Surface(Rc<SurfaceData>);
impl std::ops::Deref for Surface {type Target=SurfaceData;fn deref(&self)->&SurfaceData {&self.0}}
#[derive(Clone,Copy)]
struct Wrapped { owner:u32, address:u32, protection:u32 }
pub struct SurfaceData { wrapped:Option<Wrapped>, pub header:Backing, planes: Rc<[Plane]>,pub id:u32,pub width:u32,pub height:u32,pub stride:u32,pub element:Element,pub offset:u32,pub format:u32,pub bytes:u32,pub metadata:usize,pub data:Backing,pub properties:Rc<RefCell<serde_json::Map<String,serde_json::Value>>> }
#[derive(Default,Clone)]
pub(crate) struct SurfaceMappings {
    active: BTreeMap<u32, Vec<icicle_vm::cpu::mem::IoHandler>>,
    free: Vec<icicle_vm::cpu::mem::IoHandler>,
}

impl Machine {
    fn map_surface_range(&mut self,id:u32,backing:&Backing,offset:usize,length:u64,prot:u32) -> Result<u32> {
        use icicle_vm::cpu::mem::MemoryMapping;
        if let Some(handles)=self.rights.devices.surface_maps.active.get(&id) {
            for &handle in handles.iter().rev() {
                let MemoryMapping::Io(index)=handle.into() else {unreachable!()};
                let map=&self.shared_maps[index];
                if map.offset==offset && map.prot==prot && Rc::ptr_eq(&map.data,backing) && self.vm.cpu.mem.mapping.get_with_range(map.base.into()).is_some_and(|(lo,hi,kind)|
                    lo==u64::from(map.base) && hi-lo+1>=length && *kind==MemoryMapping::Io(index)) {return Ok(map.base);}
            }
        }
        let base=self.allocate(length as u32,prot)?;
        self.vm.cpu.mem.unmap_memory_len(base.into(),length.next_multiple_of(4096));
        let map=SharedMap {base,offset,prot,data:backing.clone()};
        let handle=if let Some(handle)=self.rights.devices.surface_maps.free.pop() {
            self.replace_surface_handler(handle,map);handle
        } else {
            let handle=self.vm.cpu.mem.register_io_handler(map.clone());self.shared_maps.push(map);handle
        };
        ensure!(self.vm.cpu.mem.map_memory_len(base.into(),length,handle),"IOSurface mapping collision");
        self.rights.devices.surface_maps.active.entry(id).or_default().push(handle);
        self.regions.record(base.into(),length,0,prot,0,true);
        Ok(base)
    }
    fn map_surface(&mut self,surface:&Surface) -> Result<u32> {
        if let Some(wrap)=surface.wrapped {
            if wrap.owner==self.process.pid && let Some((_,hi,icicle_vm::cpu::mem::MemoryMapping::Io(index)))=self.vm.cpu.mem.mapping.get_with_range(wrap.address.into()) {
                let map=&self.shared_maps[*index];
                if hi+1>=u64::from(wrap.address)+u64::from(surface.bytes) && Rc::ptr_eq(&map.data,&surface.data) && map.offset+(wrap.address-map.base) as usize==surface.offset as usize {return Ok(wrap.address);}
            }
            return self.map_surface_range(surface.id,&surface.data,surface.offset as usize,surface.bytes.into(),wrap.protection);
        }
        self.map_surface_range(surface.id,&surface.data,0,surface.data.len() as u64,3)
    }
    pub fn wrap_image(&mut self,w:u32,h:u32,format:u32,bpp:u32,stride:u32,bytes:u32,address:u32)->Option<Surface> {
        let row=w.checked_mul(bpp)?;
        if row==0 || h==0 || !(1..=16).contains(&bpp) || stride<row || bytes>64<<20 || stride.checked_mul(h-1)?.checked_add(row)?>bytes || address==0 {return None;}
        let page=address&!4095;let prefix=address-page;
        let length=(u64::from(bytes)+u64::from(prefix)).next_multiple_of(4096);
        // Core Animation also wraps immutable bitmaps mapped from other tasks.
        let prot = match self.vm.cpu.mem.mapping.get(page.into()) {
            Some(icicle_vm::cpu::mem::MemoryMapping::Io(i)) => self.shared_maps.get(*i)?.prot,
            _ => u32::from(self.vm.cpu.mem.get_perm(page.into()) >> 1),
        } & 3;
        if prot & 1 == 0 {return None;}
        let (data,origin)=self.share_guest_pages(page.into(),length,prot).ok()?;
        let offset=u32::try_from(origin.checked_add(prefix as usize)?).ok()?;
        if u64::from(offset)+u64::from(bytes)>data.len() as u64 {return None;}
        let mut display=self.world.display.borrow_mut();let id=display.next_surface.checked_add(1)?;
        let mut meta=vec![0;4096];meta[8]=1;
        let s=Surface(Rc::new(SurfaceData {wrapped:Some(Wrapped{owner:self.process.pid,address,protection:prot}),header:crate::shared::SharedBytes::new(meta),planes:Rc::default(),id,width:w,height:h,stride,element:Element{bytes:bpp,width:1,height:1},offset,format,bytes,metadata:0,data,properties:Default::default()}));
        display.register(s.clone());Some(s)
    }
    fn replace_surface_handler(&mut self, handle:icicle_vm::cpu::mem::IoHandler, map:SharedMap) {
        let icicle_vm::cpu::mem::MemoryMapping::Io(index) = handle.into() else { unreachable!() };
        *self.vm.cpu.mem.get_io_memory_mut(handle).as_mut_any().downcast_mut::<SharedMap>().unwrap() = map.clone();
        self.shared_maps[index] = map;
    }

    pub(crate) fn release_surface_mapping(&mut self,id:u32) {
        let Some(handles) = self.rights.devices.surface_maps.active.remove(&id) else {return};
        for handle in handles {
            let kind = handle.into();
            let ranges:Vec<_> = self.vm.cpu.mem.mapping.iter().filter(|(_,_,m)| **m==kind).map(|(lo,hi,_)|(lo,hi-lo+1)).collect();
            for (addr,len) in ranges {self.vm.cpu.mem.unmap_memory_len(addr,len);self.regions.forget(addr,len);}
            self.replace_surface_handler(handle,SharedMap {base:0,offset:0,prot:0,data:Default::default()});
            self.rights.devices.surface_maps.free.push(handle);
        }
    }
}

impl Surface {
    pub fn nv12_layout(&self) -> Option<[(usize,usize,usize,usize);2]> {
        let [y,uv]=self.planes.as_ref() else{return None;};
        if self.format!=u32::from_be_bytes(*b"420f") || (y.width,y.height)!=(self.width,self.height) || (uv.width,uv.height)!=(y.width.div_ceil(2),y.height.div_ceil(2)) || (y.element.bytes,uv.element.bytes)!=(1,2) || [y,uv].iter().any(|p| p.element.height!=1 || p.element.width!=1) {return None;}
        Some([y,uv].map(|p|(p.offset as usize,p.stride as usize,p.width as usize,p.height as usize)))
    }
    pub(crate) fn descriptor_len(ios_major: u8) -> u32 {
        match ios_major {
            4 => 1212,
            6 => 1352,
            _ => 1344,
        }
    }
    pub(crate) fn descriptor_identity(&self, ios_major: u8) -> Vec<u8> {
        let mut bytes = vec![0; Self::descriptor_len(ios_major) as usize];
        let id_offset = match ios_major {
            4 => 4,
            6 => 16,
            _ => 8,
        };
        bytes[id_offset..id_offset + 4].copy_from_slice(&self.id.to_le_bytes());
        bytes
    }
    pub fn descriptor(&self,m:&mut Machine)->Result<Vec<u8>>{
        let base = m.map_surface(self)?;
        let (offset,header)=if self.wrapped.is_some(){(0,m.map_surface_range(self.id,&self.header,0,4096,3)?)}else{(self.offset,base+self.metadata as u32)};
        let major = m.pack.ios_major();
        let mut desc = self.descriptor_identity(major);
        desc[..4].copy_from_slice(&base.to_le_bytes());
        if major == 4 {
            // iOS 4 uses a 32-bit pixel base address and 36-byte plane records.
            for (off, value) in [(8,self.bytes), (12,self.width), (16,self.height),
                (20,self.stride), (24,offset), (28,self.format), (32,self.bytes), (36,self.planes.len() as u32),
                (48,self.seed()), (52,header)] {
                desc[off..off + 4].copy_from_slice(&value.to_le_bytes());
            }
            desc[44..46].copy_from_slice(&(self.element.bytes as u16).to_le_bytes());
            desc[46] = self.element.width;
            desc[47] = self.element.height;
            for (i, plane) in self.planes.iter().enumerate() {
                let at = 56 + i * 36;
                for (off, value) in [(0, header), (4, plane.width), (8, plane.height),
                    (12, plane.base), (16, plane.offset), (20, plane.stride), (24, plane.size)] {
                    desc[at+off..at+off+4].copy_from_slice(&value.to_le_bytes());
                }
                desc[at+28..at+30].copy_from_slice(&(plane.element.bytes as u16).to_le_bytes());
                desc[at+30] = plane.element.width;
                desc[at+31] = plane.element.height;
            }
            return Ok(desc);
        }
        // iOS 6 moved the shared status address to a 64-bit slot directly
        // after the pixel address. The ID and per-plane records follow it.
        let extra = if major == 6 { 8 } else { 0 };
        if major == 6 {
            desc[8..12].copy_from_slice(&header.to_le_bytes());
        } else {
            desc[52..56].copy_from_slice(&self.seed().to_le_bytes());
            desc[56..60].copy_from_slice(&header.to_le_bytes());
        }
        for (off, value) in [(12,self.bytes), (16,self.width), (20,self.height),
            (24,self.stride), (28,offset), (32,self.format), (36,self.bytes), (40,self.planes.len() as u32)] {
            desc[extra + off..extra + off + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (i, plane) in self.planes.iter().enumerate() {
            let at = 64 + extra + i * 40;
            for (off, value) in [(0, header), (8, plane.width), (12, plane.height),
                (16, plane.base), (20, plane.offset), (24, plane.stride), (28, plane.size)] {
                desc[at+off..at+off+4].copy_from_slice(&value.to_le_bytes());
            }
            desc[at+32..at+34].copy_from_slice(&(plane.element.bytes as u16).to_le_bytes());
            desc[at+34] = plane.element.width;
            desc[at+35] = plane.element.height;
        }
        let element = &mut desc[48 + extra..52 + extra];
        element[..2].copy_from_slice(&(self.element.bytes as u16).to_le_bytes());
        element[2] = self.element.width;
        element[3] = self.element.height;
        Ok(desc)
    }
    pub fn is_color32(&self) -> bool {
        self.planes.is_empty() && self.element.bytes == 4 && self.element.width == 1 && self.element.height == 1 && matches!(self.format, 0 | RGBA | BGRA)
    }
    pub fn is_rgb555(&self) -> bool {
        self.format == RGB555_LE && self.planes.is_empty() && self.element.bytes == 2
            && self.element.width == 1 && self.element.height == 1
    }
    pub fn is_alpha8(&self) -> bool {
        self.format == ALPHA8 && self.planes.is_empty() && self.element.bytes == 1
            && self.element.width == 1 && self.element.height == 1
    }
    pub fn seed(&self)->u32{u32::from_le_bytes(self.header.borrow_metadata()[self.metadata+8..self.metadata+12].try_into().unwrap())}
    pub fn modified(&self){let seed=self.seed().wrapping_add(1);self.header.borrow_metadata_mut()[self.metadata+8..self.metadata+12].copy_from_slice(&seed.to_le_bytes());}
}
#[derive(Default)]
pub struct Display {
    pub monitor: Monitor,
    asleep: std::sync::atomic::AtomicBool,
    sequence: std::sync::atomic::AtomicU64,
    surfaces: BTreeMap<u32, std::rc::Weak<SurfaceData>>,
    next_surface: u32,
}
impl Display {
    #[inline]
    pub fn is_asleep(&self) -> bool { self.asleep.load(std::sync::atomic::Ordering::Relaxed) }
    #[inline]
    pub fn set_asleep(&self, asleep: bool) { self.asleep.store(asleep, std::sync::atomic::Ordering::Relaxed); }
    #[inline]
    pub fn sequence(&self) -> u64 { self.sequence.load(std::sync::atomic::Ordering::Relaxed) }
    #[inline]
    pub fn set_sequence(&self, seq: u64) { self.sequence.store(seq, std::sync::atomic::Ordering::Relaxed); }
    pub fn surface(&self,id:u32)->Option<Surface> {self.surfaces.get(&id)?.upgrade().map(Surface)}
    pub fn allocate(&mut self,w:u32,h:u32,bpp:u32,stride:Option<u32>,bytes:Option<u32>,format:u32)->Option<Surface>{
        self.allocate_elements(w,h,Element { bytes:bpp, width:1, height:1 },stride,bytes,0,format)
    }
    pub fn allocate_properties(&mut self, dict: &serde_json::Value) -> Option<Surface> {
        let mut planes: Vec<Plane> = Vec::new();
        let mut end = 0;
        if let Some(info) = dict.get("IOSurfacePlaneInfo") {
            let info = info.as_array()?;
            if !(1..=32).contains(&info.len()) { return None; }
            for item in info {
                let plane = Plane::from_properties(item, end)?;
                let limit = plane.base.checked_add(plane.size)?;
                if planes.iter().any(|p| plane.base < p.base + p.size && p.base < limit) { return None; }
                end = end.max(limit);
                planes.push(plane);
            }
        }
        let width = number(dict, "IOSurfaceWidth")??;
        let height = number(dict, "IOSurfaceHeight")??;
        let element = Element {
            bytes: number(dict, "IOSurfaceBytesPerElement")?.unwrap_or(if planes.is_empty() { 4 } else { 1 }),
            width: number(dict, "IOSurfaceElementWidth")?.unwrap_or(1).try_into().ok()?,
            height: number(dict, "IOSurfaceElementHeight")?.unwrap_or(1).try_into().ok()?,
        };
        let bytes = number(dict, "IOSurfaceAllocSize")?;
        if bytes.is_some_and(|n| n < end) { return None; }
        self.allocate_layout(width, height, element, number(dict,"IOSurfaceBytesPerRow")?, bytes,
            number(dict,"IOSurfaceOffset")?.unwrap_or(0), number(dict,"IOSurfacePixelFormat")?.unwrap_or(0), planes.into(), end)
    }
    pub fn allocate_elements(&mut self, w:u32, h:u32, element:Element, stride:Option<u32>, bytes:Option<u32>, offset:u32, format:u32) -> Option<Surface> {
        self.allocate_layout(w,h,element,stride,bytes,offset,format,Rc::default(),0)
    }
    fn allocate_layout(&mut self, w:u32, h:u32, element:Element, stride:Option<u32>, bytes:Option<u32>, offset:u32, format:u32, planes:Rc<[Plane]>, plane_end:u32) -> Option<Surface> {
        if w == 0 || h == 0 || !(1..=16).contains(&element.bytes) || element.width == 0 || element.height == 0 { return None; }
        let row_bytes = w.div_ceil(u32::from(element.width)).checked_mul(element.bytes)?;
        let stride = stride.unwrap_or(row_bytes);
        let required = stride.checked_mul(h.div_ceil(u32::from(element.height)))?.checked_add(offset)?;
        let required = required.max(plane_end);
        let bytes = bytes.unwrap_or(required);
        if stride < row_bytes || bytes < required || bytes > 64 << 20 { return None; }
        let id=self.next_surface.checked_add(1)?;let metadata=(bytes as usize).next_multiple_of(4096);
        let mut buf=vec![0;metadata+4096];buf[metadata+8]=1;
        let data=crate::shared::SharedBytes::new(buf);
        let s=Surface(Rc::new(SurfaceData{wrapped:None,header:data.clone(),planes,id,width:w,height:h,stride,element,offset,format,bytes,metadata,properties:Default::default(),data}));
        self.register(s.clone());Some(s)
    }
    fn register(&mut self,s:Surface){
        self.next_surface=s.id;
        if s.id % 64 == 0 {self.surfaces.retain(|_,weak| weak.strong_count()!=0);}
        self.surfaces.insert(s.id,Rc::downgrade(&s.0));
    }
    pub fn swap(&self,packet:&[u8], ios6:bool, screen:ScreenSize)->Option<()>{
        let swap_t = crate::perf_trace::active().then(std::time::Instant::now);
        let ScreenSize {width,height}=screen;
        let (dest_off, mask_off, bg_off) = if packet.len() >= 216 {
            (136, 184, 192)
        } else if packet.len() >= 140 {
            // iOS 4.1 (8B118) IOMobileFramebufferSwapEnd submits a 140-byte descriptor.
            (64, 112, 120)
        } else {
            return None;
        };
        let word=|o:usize|u32::from_le_bytes(packet[o..o+4].try_into().unwrap());let mask=word(mask_off);let bg=word(bg_off);
        // SpringBoard usually presents one full-screen premultiplied surface on black.
        // Its RGB channels are already the composite; only the output alpha and byte order change.
        if mask == 1 && bg & 0xff_ffff == 0
            && [16,dest_off].iter().all(|&o| [word(o),word(o+4),word(o+8),word(o+12)] == [0,0,width as u32,height as u32])
            && let Some(surface) = self.surface(word(4))
            && surface.is_color32() && surface.width as usize==width && surface.height as usize==height
            && surface.stride as usize==screen.stride() && matches!(surface.format,0|BGRA|RGBA) {
            let data=surface.data.try_borrow().ok()?;
            let pixels = copy_opaque_frame(&data[surface.offset as usize..][..screen.frame_bytes()], surface.format == RGBA);
            self.present(pixels, screen);
            if let Some(t) = swap_t { crate::perf_trace::record_swap_ns(t.elapsed().as_nanos() as u64); }
            return Some(());
        }
        let mut pixels=vec![0;screen.frame_bytes()];for p in pixels.chunks_exact_mut(4){p.copy_from_slice(&[(bg>>16)as u8,(bg>>8)as u8,bg as u8,255]);}
        // iOS 6 presents the migration UI above its plane-zero backdrop.
        // The iOS 5 camera submits a UI plane in front of the video plane.
        let back_to_front = if ios6 { [0,1,2] } else { [2,1,0] };
        for i in back_to_front {if mask&(1<<i)==0 {continue;}let Some(s)=self.surface(word(4+4*i)) else{continue;};
            let nv12 = s.nv12_layout();
            if !s.is_color32() && nv12.is_none() {return None;}
            let rect=|offset| std::array::from_fn::<_,4,_>(|j|i64::from(word(offset+i*16+j*4) as i32));
            let [sx,sy,sw,sh]=rect(16);let [dx,dy,dw,dh]=rect(dest_off);if dw<=0||dh<=0||sw<=0||sh<=0{continue;}
            let src=s.data.try_borrow().ok()?;for y in dy.max(0)..(dy+dh).min(height as i64){let v=sy+(y-dy)*sh/dh;if !(0..i64::from(s.height)).contains(&v){continue;}
                for x in dx.max(0)..(dx+dw).min(width as i64){let u=sx+(x-dx)*sw/dw;if !(0..i64::from(s.width)).contains(&u){continue;}
                    let out=(y as usize*width+x as usize)*4;
                    if let Some([(luma,ys,_,_),(chroma,cs,_,_)])=nv12 {
                        let uv=chroma+(v as usize/2)*cs+(u as usize/2)*2;
                        let rgb=full_range_601(src[luma+v as usize*ys+u as usize],src[uv],src[uv+1]);
                        pixels[out..out+4].copy_from_slice(&rgb);
                        continue;
                    }
                    let p=s.offset as usize+v as usize*s.stride as usize+u as usize*4;let alpha=src[p+3] as u32;
                    for j in 0..3{ let src_channel=if s.format==RGBA{j}else{2-j};let value=src[p+src_channel]as u32+((255-alpha)*pixels[out+j]as u32+127)/255;pixels[out+j]=value.min(255)as u8; }
                }
            }
        }
        self.present(pixels, screen);
        if let Some(t) = swap_t { crate::perf_trace::record_swap_ns(t.elapsed().as_nanos() as u64); }
        Some(())
    }
    fn present(&self, pixels:Vec<u8>, screen:ScreenSize) {
        {
            let mut frame=self.monitor.lock().unwrap();
            frame.sequence=frame.sequence.wrapping_add(1);
            self.sequence.store(frame.sequence, std::sync::atomic::Ordering::Relaxed);
            let now = std::time::Instant::now();
            if let Some(prev) = frame.last_present {
                frame.perf.frame_ms = now.duration_since(prev).as_secs_f32() * 1000.0;
            }
            frame.last_present = Some(now);
            frame.perf.frames = frame.sequence;
            if let Some(time)=trace_time() {
                // Exclude the status bar. Identical refreshes do not advance an animation.
                use std::hash::Hasher;
                let mut hash=std::collections::hash_map::DefaultHasher::new();
                for y in (56..screen.height).step_by(17) {
                    for x in (9..screen.width).step_by(19) {let p=(y*screen.width+x)*4;hash.write(&pixels[p..p+3]);}
                }
                eprintln!("guest-frame {time:.6} {} {:016x}",frame.sequence,hash.finish());
                #[cfg(target_os = "macos")]
                { let (draws, reads) = crate::gli::readback::counts(); eprintln!("color-readback {draws} {reads} {}", crate::gli::readback::pbo_copy_ns() as f64 / 1e6); }
            }
            frame.size=Some(screen);
            frame.pixels=Some(pixels.into());
        }
        crate::ui::request_redraw();
    }
}

fn copy_opaque_frame(src: &[u8], is_rgba: bool) -> Vec<u8> {
    let len = src.len();
    debug_assert_eq!(len % 4, 0);
    let mut pixels = Vec::with_capacity(len);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{uint8x16x4_t, vdupq_n_u8, vld4q_u8, vst4q_u8};
        let chunks = len / 64;
        let alpha = unsafe { vdupq_n_u8(255) };
        let src_ptr = src.as_ptr();
        let dst_ptr: *mut u8 = pixels.as_mut_ptr();
        for i in 0..chunks {
            let off = i * 64;
            unsafe {
                let p = vld4q_u8(src_ptr.add(off));
                let out = if is_rgba {
                    uint8x16x4_t(p.0, p.1, p.2, alpha)
                } else {
                    uint8x16x4_t(p.2, p.1, p.0, alpha)
                };
                vst4q_u8(dst_ptr.add(off), out);
            }
        }
        let done = chunks * 64;
        unsafe {
            pixels.set_len(done);
        }
        for px in src[done..].chunks_exact(4) {
            let (red, blue) = if is_rgba { (px[0], px[2]) } else { (px[2], px[0]) };
            pixels.extend_from_slice(&[red, px[1], blue, 255]);
        }
        return pixels;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for px in src.chunks_exact(4) {
            let (red, blue) = if is_rgba { (px[0], px[2]) } else { (px[2], px[0]) };
            pixels.extend_from_slice(&[red, px[1], blue, 255]);
        }
        pixels
    }
}
// Full-range 8-bit Y'CbCr with the BT.601 matrix used by the virtual camera.
pub(crate) fn full_range_601(y:u8, cb:u8, cr:u8) -> [u8;4] {
    let y=i32::from(y)*256+128;
    let cb=i32::from(cb)-128;
    let cr=i32::from(cr)-128;
    let byte=|fixed:i32| (fixed>>8).clamp(0,255) as u8;
    [byte(y+359*cr),byte(y-88*cb-183*cr),byte(y+454*cb),255]
}

impl Surface {
    /// Scale a rectangle in each plane of an 8-bit full-range bi-planar image.
    pub fn scale_nv12(&self, dst: &Self, src_rect: [u32; 4], dst_rect: [u32; 4], flags: u32) -> bool {
        let (Some(src_planes), Some(dst_planes)) = (self.nv12_layout(), dst.nv12_layout()) else {return false};
        let valid = |[x,y,w,h]: [u32;4], s: &Self| w>0 && h>0 && x%2==0 && y%2==0 &&
            x.checked_add(w).is_some_and(|end|end<=s.width && (end%2==0||end==s.width)) &&
            y.checked_add(h).is_some_and(|end|end<=s.height && (end%2==0||end==s.height));
        if !valid(src_rect,self) || !valid(dst_rect,dst) {return false;}
        // The driver shifts the symmetric-transform key one bit to form the blit flags.
        let (transpose, reverse_x, reverse_y) = match flags & !0x6 {
            0 => (false, false, false),
            0x10 => (true, false, true),
            0x20 => (false, true, true),
            0x40 => (true, true, false),
            _ => return false,
        };
        let reverse_x = reverse_x ^ (flags & 2 != 0);
        let reverse_y = reverse_y ^ (flags & 4 != 0);
        if self.id==dst.id {return src_rect==dst_rect && flags==0;}
        let Ok(input)=self.data.try_borrow() else {return false;};let Ok(mut output)=dst.data.try_borrow_mut() else {return false;};
        for (plane,((src_base,src_pitch,_,_),(dst_base,dst_pitch,_,_))) in src_planes.into_iter().zip(dst_planes).enumerate(){
            let step=plane+1;
            let rect=|[x,y,w,h]:[u32;4]|[x as usize/step,y as usize/step,(w as usize).div_ceil(step),(h as usize).div_ceil(step)];
            let [sx,sy,sw,sh]=rect(src_rect);let [dx,dy,dw,dh]=rect(dst_rect);
            let index = |pos:usize, count:usize, extent:usize, reverse:bool| {
                let at = pos * extent / count;
                if reverse {extent - 1 - at} else {at}
            };
            let base = src_base + sy * src_pitch + sx * step;
            let columns: Vec<_> = (0..dw).map(|x| if transpose {
                index(x,dw,sh,reverse_y) * src_pitch
            } else {index(x,dw,sw,reverse_x) * step}).collect();
            for y in 0..dh {
                let source=base + if transpose {index(y,dh,sw,reverse_x) * step} else {index(y,dh,sh,reverse_y) * src_pitch};
                let target=dst_base+(dy+y)*dst_pitch+dx*step;
                for (pixel,&x) in output[target..target+dw*step].chunks_exact_mut(step).zip(&columns) {pixel.copy_from_slice(&input[source+x..source+x+step]);}
            }
        }
        drop(output);dst.modified();true
    }
    pub fn scale_to(&self,dst:&Self)->bool {
        if !self.is_color32() || !dst.is_color32(){return false;}
        if self.id!=dst.id{
            let snapshot=if Rc::ptr_eq(&self.data,&dst.data){let Ok(b)=self.data.try_borrow() else {return false;};Some(b.clone())}else{None};
            let guard=if snapshot.is_none(){let Ok(b)=self.data.try_borrow() else {return false;};Some(b)}else{None};
            let src:&[u8]=snapshot.as_deref().unwrap_or_else(||guard.as_ref().unwrap().as_slice());let Ok(mut data)=dst.data.try_borrow_mut() else {return false;};let swap=(self.format==RGBA)!=(dst.format==RGBA);
            for y in 0..dst.height{let source_row=self.offset as usize+(u64::from(y)*u64::from(self.height)/u64::from(dst.height))as usize*self.stride as usize;let dest_row=dst.offset as usize+y as usize*dst.stride as usize;
                if self.width==dst.width&&!swap{let n=dst.width as usize*4;data[dest_row..dest_row+n].copy_from_slice(&src[source_row..source_row+n]);continue;}
                for x in 0..dst.width{let at=source_row+(u64::from(x)*u64::from(self.width)/u64::from(dst.width))as usize*4;let dest=dest_row+x as usize*4;data[dest..dest+4].copy_from_slice(&src[at..at+4]);if swap{data.swap(dest,dest+2);}}
            }
        }dst.modified();true
    }
}

#[cfg(test)]
#[test]
fn every_model_states_its_panel_and_points_follow_it() {
    use crate::pack::Device;
    for device in [Device::IPhone4_1, Device::IPhone3_1, Device::IPhone3_2, Device::IPhone3_3, Device::IPod4_1] {
        assert_eq!(device.screen_size(), ScreenSize { width: 640, height: 960 }, "{device:?}");
    }
    for device in [Device::IPhone5_1, Device::IPhone5_2, Device::IPod5_1] {
        assert_eq!(device.screen_size(), ScreenSize { width: 640, height: 1136 }, "{device:?}");
    }
    let (short, tall) = (ScreenSize::RETINA_3_5, ScreenSize::RETINA_4);
    assert_eq!((short.frame_bytes(), short.points()), (2_457_600, (320., 480.)));
    assert_eq!((tall.frame_bytes(), tall.points()), (2_908_160, (320., 568.)));
    // The view keeps square pixels at any width, and its corner is the last point.
    for (screen, height) in [(short, 480.), (tall, 568.)] {
        for view in [320., 480., 640., 1280.] {
            let bottom = screen.height_for_width(view);
            assert_eq!(bottom, view * height / 320.);
            assert_eq!(screen.point_at(view, bottom, view), (320., height));
            assert_eq!(screen.point_at(view / 2., bottom / 2., view), (160., height / 2.));
        }
    }
}

// GraphicsServices reads the panel from this shared plist while MobileGestalt asks the
// framebuffer. The two have to agree, so a new model's resources are picked up here.
#[cfg(test)]
#[test]
fn bundled_graphics_capabilities_state_the_models_panel() -> Result<()> {
    use crate::{bplist::{self, Value}, pack::Device};
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut files = vec![(Device::IPhone4_1, resources.join("n94-graphics-capabilities.bin"))];
    for model in std::fs::read_dir(&resources)? {
        let model = model?;
        let Some(device) = model.file_name().to_str().and_then(Device::from_arg) else { continue; };
        for build in std::fs::read_dir(model.path())? {
            let file = build?.path().join("graphics-capabilities.bin");
            if file.is_file() { files.push((device, file)); }
        }
    }
    ensure!(files.len() > 1, "no per-model capabilities found");
    for (device, file) in files {
        let bytes = std::fs::read(&file)?;
        let plist = bplist::parse(&bytes[4..])?;
        let panel = plist.get("screen-dimensions").unwrap_or_else(|| panic!("{}", file.display()));
        let pixels = |key: &str| match panel.get(key) { Some(&Value::Int(n)) => n as usize, other => panic!("{key} {other:?} in {}", file.display()) };
        let stated = ScreenSize { width: pixels("main-screen-width"), height: pixels("main-screen-height") };
        assert_eq!(stated, device.screen_size(), "{}", file.display());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn full_screen_surface_matches_premultiplied_layer_compositing() {
    for (screen, format) in [ScreenSize::RETINA_3_5, ScreenSize::RETINA_4].into_iter().flat_map(|s| [RGBA, BGRA, 0].map(|f| (s, f))) {
        let (width, height) = (screen.width as u32, screen.height as u32);
        let mut display=Display::default();
        let surface=display.allocate(width,height,4,None,None,format).unwrap();
        for (i,byte) in surface.data.borrow_mut()[..screen.frame_bytes()].iter_mut().enumerate() {
            *byte=(i.wrapping_mul(13) ^ (i>>6)) as u8;
        }
        let mut packet=[0;216];
        for (offset,value) in [(4,surface.id),(24,width),(28,height),(144,width),(148,height),(184,1)] {
            packet[offset..offset+4].copy_from_slice(&value.to_le_bytes());
        }
        display.swap(&packet, false, screen).unwrap();
        let first=display.monitor.lock().unwrap().pixels.clone().unwrap();
        assert_eq!((first.len(), display.monitor.lock().unwrap().size), (screen.frame_bytes(), Some(screen)));
        // The last pixel comes from the last row of the guest surface.
        let end=screen.frame_bytes()-4;
        let source=surface.data.borrow()[end..end+4].to_vec();
        assert_eq!(first[end..], if format==RGBA {[source[0],source[1],source[2],255]} else {[source[2],source[1],source[0],255]});
        // A missing second plane exercises the general compositor with the same inputs.
        packet[184]=3; display.swap(&packet, false, screen).unwrap();
        assert_eq!(display.monitor.lock().unwrap().pixels.as_deref(), Some(first.as_ref()));
    }
}

#[cfg(test)]
#[test]
fn ios6_overlay_blends_above_the_opaque_backdrop() {
    let mut display = Display::default();
    let mut packet = [0; 216];
    let backdrop = display.allocate(1,1,4,None,None,RGBA).unwrap();
    let overlay = display.allocate(1,1,4,None,None,RGBA).unwrap();
    backdrop.data.borrow_mut()[..4].copy_from_slice(&[80,0,0,255]);
    overlay.data.borrow_mut()[..4].copy_from_slice(&[0,128,0,128]);
    for (offset, value) in [(4,backdrop.id),(8,overlay.id),(24,1),(28,1),(40,1),(44,1),
                            (144,1),(148,1),(160,1),(164,1),(184,3)] {
        packet[offset..offset+4].copy_from_slice(&value.to_le_bytes());
    }
    for (ios6, expected) in [(true,[40,128,0,255]),(false,[80,0,0,255])] {
        display.swap(&packet, ios6, ScreenSize::RETINA_3_5).unwrap();
        assert_eq!(display.monitor.lock().unwrap().pixels.as_ref().unwrap()[..4], expected);
    }
}

#[cfg(test)]
#[test]
fn packed_pixel_elements_use_their_guest_geometry_and_byte_offset() -> Result<()> {
    use crate::macho::word;
    let mut display = Display::default();
    let pair = Element { bytes: 4, width: 2, height: 1 };
    let yuv = u32::from_be_bytes(*b"yuvf");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/test", false)?;
    let surface = display.allocate_elements(3264,2448,pair,Some(6528),Some(15980552),0,yuv).unwrap();
    let desc = surface.descriptor(&mut m)?;
    assert_eq!((word(&desc,12)?, word(&desc,24)?), (15980552,6528));
    assert_eq!(&desc[48..52], &[4,0,2,1]);
    assert!(!surface.is_color32());
    assert!(display.allocate_elements(3,2,pair,Some(7),None,0,yuv).is_none());
    assert!(display.allocate_elements(3,2,pair,Some(8),Some(19),4,yuv).is_none());
    let rgba = Element { bytes: 4, width: 1, height: 1 };
    let src = display.allocate_elements(1,1,rgba,None,None,8,RGBA).unwrap();
    let dst = display.allocate_elements(1,1,rgba,None,None,4,RGBA).unwrap();
    src.data.borrow_mut()[8..12].copy_from_slice(&[1,2,3,255]);
    assert_eq!(word(&src.descriptor(&mut m)?,28)?,8);
    assert!(src.scale_to(&dst));
    assert_eq!(&dst.data.borrow()[..8], &[0,0,0,0,1,2,3,255]);
    Ok(())
}

#[cfg(test)]
#[test]
fn planar_camera_surface_maps_both_planes_and_rejects_invalid_extents() -> Result<()> {
    use crate::macho::word;
    use serde_json::json;
    let mut display = Display::default();
    let mut attrs = json!({"IOSurfaceAllocSize":862784,"IOSurfaceWidth":852,"IOSurfaceHeight":640,
        "IOSurfaceBytesPerElement":1,"IOSurfaceBytesPerRow":1348,"IOSurfacePixelFormat":875704422,
        "IOSurfacePlaneInfo":[
            {"IOSurfacePlaneWidth":852,"IOSurfacePlaneHeight":640,"IOSurfacePlaneBytesPerElement":1,
             "IOSurfacePlaneBytesPerRow":896,"IOSurfacePlaneOffset":64,"IOSurfacePlaneSize":573440},
            {"IOSurfacePlaneWidth":426,"IOSurfacePlaneHeight":320,"IOSurfacePlaneBytesPerElement":2,
             "IOSurfacePlaneBytesPerRow":896,"IOSurfacePlaneOffset":573504,"IOSurfacePlaneSize":286720}]});
    let s = display.allocate_properties(&attrs).unwrap();
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/test", false)?;
    let d = s.descriptor(&mut m)?;
    assert_eq!((d.len(),word(&d,40)?),(1344,2));
    for (i,(w,h,bpe,offset)) in [(852,640,1,64),(426,320,2,573504)].into_iter().enumerate() {
        let at=64+i*40;
        assert_eq!((word(&d,at+8)?,word(&d,at+12)?,word(&d,at+20)?,word(&d,at+24)?), (w,h,offset,896));
        assert_eq!(&d[at+32..at+36],&[bpe,0,1,1]);
        m.put(word(&d,0)?+offset,&[0x55])?;
        assert_eq!(s.data.borrow()[offset as usize],0x55);
        assert_eq!(m.read(word(&d,at)?+8,4)?,s.seed().to_le_bytes());
    }
    s.modified();
    assert_eq!(m.read(word(&d,104)?+8,4)?,2u32.to_le_bytes());
    for build in ["10A403", "10B329"] {
        m.pack.build = build;
        let d = s.descriptor(&mut m)?;
        assert_eq!((d.len(), word(&d,16)?, word(&d,24)?, word(&d,48)?), (1352,s.id,852,2));
        assert_eq!(m.read(word(&d,8)? + 8,4)?, s.seed().to_le_bytes());
        assert_eq!(word(&d,72 + 40 + 20)?,573504);
        assert_eq!(word(&d,60)?,0); // Default cache mode.
    }
    let original = attrs["IOSurfacePlaneInfo"][1].clone();
    for (key, value) in [("IOSurfacePlaneOffset",64), ("IOSurfacePlaneBytesPerRow",851),
        ("IOSurfacePlaneOffset",u32::MAX),("IOSurfacePlaneSize",10),("IOSurfacePlaneBase",573505)] {
        attrs["IOSurfacePlaneInfo"][1]=original.clone(); attrs["IOSurfacePlaneInfo"][1][key]=json!(value);
        assert!(display.allocate_properties(&attrs).is_none(),"{key}");
    }
    attrs["IOSurfacePlaneInfo"] = json!(vec![original;33]);
    assert!(display.allocate_properties(&attrs).is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn surface_release_reclaims_the_owner_mapping_and_preserves_other_mappings() -> Result<()> {
    use crate::macho::word;
    let path=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let empty=|| Machine::empty(crate::pack::Pack::empty(),&path,"/test",false);
    let (mut owner,mut peer)=(empty()?,empty()?);
    let mut display=Display::default();
    for round in 0..128u8 {
        let surface=display.allocate(64,64,4,None,None,RGBA).unwrap();let id=surface.id;
        let origin=word(&surface.descriptor(&mut owner)?,0)?;
        let remote=word(&surface.descriptor(&mut peer)?,0)?;
        let reference=display.surface(id).unwrap();
        owner.put(origin,&[round])?;
        owner.release_surface_mapping(id); drop(surface);
        assert!(owner.read(origin,1).is_err());
        assert_eq!(peer.read(remote,1)?,[round]);
        assert!(display.surface(id).is_some());
        peer.release_surface_mapping(id);drop(reference);
        assert!(display.surface(id).is_none());
    }
    assert_eq!(owner.shared_maps.len(),1);
    assert!(owner.shared_maps[0].data.borrow().is_empty());
    Ok(())
}

#[cfg(test)]
#[test]
fn bi_planar_blit_scales_both_planes_and_preserves_row_padding() {
    use serde_json::json;
    let mut display=Display::default();
    let surface=|display:&mut Display,w:u32,h:u32| display.allocate_properties(&json!({
        "IOSurfaceWidth":w,"IOSurfaceHeight":h,"IOSurfacePixelFormat":u32::from_be_bytes(*b"420f"),
        "IOSurfacePlaneInfo":[{"IOSurfacePlaneWidth":w,"IOSurfacePlaneHeight":h,"IOSurfacePlaneOffset":16,"IOSurfacePlaneBytesPerElement":1,"IOSurfacePlaneBytesPerRow":16},
            {"IOSurfacePlaneWidth":w/2,"IOSurfacePlaneHeight":h/2,"IOSurfacePlaneBytesPerElement":2,"IOSurfacePlaneBytesPerRow":16}]})).unwrap();
    let src=surface(&mut display,8,4);let dst=surface(&mut display,6,4);
    let [(y,stride,_,_),(uv,uv_stride,_,_)]=src.nv12_layout().unwrap();
    for row in 0..4 {for x in 0..8 {src.data.borrow_mut()[y+row*stride+x]=(row*10+x) as u8;}}
    for row in 0..2 {src.data.borrow_mut()[uv+row*uv_stride..][..8].copy_from_slice(&[101,201,102,202,103,203,104,204]);}
    let before=dst.seed();assert!(src.scale_nv12(&dst,[2,0,4,4],[2,0,2,2],0));assert_eq!(dst.seed(),before+1);
    let [(y,stride,_,_),(uv,_,_,_)]=dst.nv12_layout().unwrap();let bytes=dst.data.borrow();assert_eq!(&bytes[y..y+6],&[0,0,2,4,0,0]);
    assert_eq!(&bytes[y+stride..][..6],&[0,0,22,24,0,0]);assert_eq!(&bytes[uv..][..6],&[0,0,102,202,0,0]);drop(bytes);
    assert!(!src.scale_nv12(&dst,[u32::MAX,0,4,2],[0,0,2,2],0));assert!(!src.scale_nv12(&dst,[1,0,4,2],[0,0,2,2],0));assert_eq!(dst.seed(),before+1);
}

#[cfg(test)]
#[test]
fn asymmetric_nv12_rotations_keep_chroma_pairs_together() {
    use serde_json::json;
    let mut display=Display::default();
    let mut make_surface=|w,h| display.allocate_properties(&json!({
        "IOSurfaceWidth":w,"IOSurfaceHeight":h,"IOSurfacePixelFormat":u32::from_be_bytes(*b"420f"),
        "IOSurfacePlaneInfo":[{"IOSurfacePlaneWidth":w,"IOSurfacePlaneHeight":h,"IOSurfacePlaneBytesPerElement":1,"IOSurfacePlaneBytesPerRow":12},
            {"IOSurfacePlaneWidth":w/2,"IOSurfacePlaneHeight":h/2,"IOSurfacePlaneBytesPerElement":2,"IOSurfacePlaneBytesPerRow":12}]})).unwrap();
    let src=make_surface(4,6);
    let [(luma,ys,_,_),(chroma,cs,_,_)]=src.nv12_layout().unwrap();
    // Each of the six 2x2 blocks has a distinct intensity and two distinct chroma bytes.
    for (id, value) in (1u8..=6).enumerate() {
        let (x,y)=(id%2,id/2);
        let mut data=src.data.borrow_mut();
        for dy in 0..2 {data[luma+(2*y+dy)*ys+2*x..][..2].fill(value);}
        data[chroma+y*cs+2*x..][..2].copy_from_slice(&[value+50,value+100]);
    }
    for (flags,w,h,expected) in [(0x10,6,4,[5,3,1,6,4,2]), (0x20,4,6,[6,5,4,3,2,1]),
                                (0x40,6,4,[2,4,6,1,3,5]), (0x14,6,4,[1,3,5,2,4,6]), (2,4,6,[2,1,4,3,6,5])] {
        let dst=make_surface(w,h);
        dst.data.borrow_mut().fill(255);
        assert!(src.scale_nv12(&dst,[0,0,4,6],[0,0,w,h],flags));
        let [(luma,ys,_,_),(chroma,cs,_,_)]=dst.nv12_layout().unwrap();
        let bytes=dst.data.borrow();
        for (i,v) in expected.into_iter().enumerate(){
            let (x,y)=(i%(w as usize/2),i/(w as usize/2));
            for dy in 0..2 {assert_eq!(&bytes[luma+(2*y+dy)*ys+2*x..][..2],&[v,v]);}
            assert_eq!(&bytes[chroma+y*cs+2*x..][..2],&[v+50,v+100]);
        }
        assert_eq!(bytes[luma+w as usize],255); assert_eq!(bytes[chroma+w as usize],255);
        assert!(!src.scale_nv12(&dst,[0,0,4,6],[0,0,w,h],0x80));
    }
}

#[cfg(test)]
#[test]
fn wrapped_bitmap_shares_pixels_and_keeps_neighbors_and_header_private() -> Result<()> {
    let resources=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m=Machine::empty(crate::pack::Pack::empty(),&resources,"/owner",false)?;
    let mut other=Machine::empty(crate::pack::Pack::empty(),&resources,"/peer",false)?;
    other.process.pid=m.process.pid+1;
    let page=m.allocate(8192,3)?;
    let address=page+4040;
    m.put(address-1,&[0xc1,1,2,3])?;
    // Only the last row's pixels need to fit. The unused end of its stride is outside the image.
    let s=m.wrap_image(7,4,BGRA,4,32,124,address).unwrap();
    let local=s.descriptor(&mut m)?;let remote=s.descriptor(&mut other)?;
    let base=crate::macho::word(&remote,0)?;let header=crate::macho::word(&remote,56)?;
    assert_eq!(crate::macho::word(&local,0)?,address);
    assert_eq!(other.read(base,3)?,[1,2,3]);
    other.put(base+63,b"alias")?;assert_eq!(m.read(address+63,5)?,b"alias");
    assert!(other.read(base+124,1).is_err());
    let trimmed=m.wrap_image(7,4,BGRA,4,32,125,address).unwrap();
    let alias=crate::macho::word(&trimmed.descriptor(&mut other)?,0)?;
    assert!(other.vm.cpu.mem.read::<4>((alias+124).into(),icicle_vm::cpu::mem::perm::READ).is_err());
    let sentinel=m.read(address+125,1)?;
    assert!(other.vm.cpu.mem.write::<4>((alias+124).into(),[33;4],icicle_vm::cpu::mem::perm::WRITE).is_err());
    assert_eq!(m.read(address+125,1)?,sentinel);
    other.put(header+8,&7u32.to_le_bytes())?;assert_eq!(s.seed(),7);
    assert!(m.wrap_image(7,4,BGRA,4,32,123,address).is_none());
    other.release_surface_mapping(s.id);assert!(other.read(base,1).is_err());
    m.release_surface_mapping(s.id);assert_eq!(m.read(address-1,4)?,[0xc1,1,2,3]);
    Ok(())
}

#[cfg(test)]
#[test]
fn immutable_bitmap_exports_pixels_without_granting_write_access() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut owner = Machine::empty(crate::pack::Pack::empty(), &resources, "/creator", false)?;
    let mut reader = Machine::empty(crate::pack::Pack::empty(), &resources, "/reader", false)?;
    reader.process.pid = owner.process.pid + 1;
    let page = owner.allocate(4096, 3)?;
    owner.put(page + 32, b"rgba")?;
    owner.protect_pages(page.into(), 4096, 1, true).unwrap();
    let image = owner.wrap_image(1, 1, BGRA, 4, 4, 4, page + 32).unwrap();
    let descriptor = image.descriptor(&mut reader)?;
    let addr = crate::macho::word(&descriptor, 0)?;
    assert_eq!(reader.read(addr, 4)?, b"rgba");
    assert!(reader.put(addr, b"edit").is_err());
    assert!(owner.put(page + 32, b"edit").is_err());
    assert_eq!(reader.protect_pages(addr.into(), 4096, 3, false), Err(2));
    Ok(())
}

#[cfg(test)]
#[test]
fn copy_opaque_frame_matches_scalar_for_bgra_and_rgba() {
    let src: Vec<u8> = (0..132u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    for is_rgba in [false, true] {
        let fast = copy_opaque_frame(&src, is_rgba);
        let expected: Vec<u8> = src
            .chunks_exact(4)
            .flat_map(|px| {
                let (r, b) = if is_rgba { (px[0], px[2]) } else { (px[2], px[0]) };
                [r, px[1], b, 255]
            })
            .collect();
        assert_eq!(fast, expected);
    }
}
