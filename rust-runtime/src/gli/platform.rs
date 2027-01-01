use anyhow::{Result,ensure};
use std::{ffi::{CStr,c_void},ptr};
type Handle=*mut c_void;

#[cfg(target_os="macos")]
mod host {
    use super::*;
    #[link(name="OpenGL",kind="framework")]
    unsafe extern "C" {fn CGLChoosePixelFormat(attr:*const i32,pix:*mut Handle,n:*mut i32)->i32;fn CGLCreateContext(pix:Handle,share:Handle,ctx:*mut Handle)->i32;fn CGLSetCurrentContext(ctx:Handle)->i32;fn CGLGetCurrentContext()->Handle;fn CGLReleaseContext(ctx:Handle);fn CGLReleasePixelFormat(pix:Handle);}
    pub struct Platform{ctx:Handle,lib:libloading::Library}
    impl Platform{
        pub fn new(share:Option<&Self>)->Result<Self>{unsafe{
            let lib=libloading::Library::new("/System/Library/Frameworks/OpenGL.framework/OpenGL")?;
            let mut pixel=ptr::null_mut();let mut count=0;
            ensure!(CGLChoosePixelFormat([73,96,8,24,11,8,0].as_ptr(),&mut pixel,&mut count)==0 && !pixel.is_null(),"CGL pixel format unavailable");
            let mut ctx=ptr::null_mut();let code=CGLCreateContext(pixel,share.map_or(ptr::null_mut(),|s|s.ctx),&mut ctx);CGLReleasePixelFormat(pixel);ensure!(code==0&&!ctx.is_null(),"CGLCreateContext returned {code}");
            let out=Self{ctx,lib};out.make_current()?;Ok(out)
        }}
        pub fn make_current(&self) -> Result<()> {
            if unsafe { CGLGetCurrentContext() } != self.ctx {
                super::super::readback::issue_pending()?;
                ensure!(unsafe { CGLSetCurrentContext(self.ctx) } == 0, "CGL context unavailable");
            }
            Ok(())
        }
        #[cfg(test)]
        pub fn raw_ctx(&self) -> *mut c_void { self.ctx }
        pub fn symbol(&self,n:&CStr)->*const c_void{unsafe{self.lib.get::<*const c_void>(n.to_bytes_with_nul()).map_or(ptr::null(),|s|*s)}}
    }
    impl Drop for Platform {fn drop(&mut self){unsafe{super::super::readback::finish_context(self.ctx);if CGLGetCurrentContext()==self.ctx {CGLSetCurrentContext(ptr::null_mut());}CGLReleaseContext(self.ctx);}}}
}
#[cfg(not(target_os="macos"))]
mod host {
    use super::*;
    use std::{cell::RefCell,ffi::c_char,rc::{Rc,Weak}};
    type Choose=unsafe extern "system" fn(Handle,*const i32,*mut Handle,i32,*mut i32)->i32;
    type Create=unsafe extern "system" fn(Handle,Handle,Handle,*const i32)->Handle;
    type Pbuffer=unsafe extern "system" fn(Handle,Handle,*const i32)->Handle;
    type Current=unsafe extern "system" fn(Handle,Handle,Handle,Handle)->i32;
    type Destroy=unsafe extern "system" fn(Handle,Handle)->i32;
    type Proc=unsafe extern "system" fn(*const c_char)->*const c_void;
    type PlatformDisplay=unsafe extern "system" fn(u32,Handle,*const i32)->Handle;
    struct Egl{_egl:libloading::Library,gles:libloading::Library,dpy:Handle,config:Handle,create:Create,pbuffer:Pbuffer,current:Current,drop_context:Destroy,drop_surface:Destroy,terminate:unsafe extern "system" fn(Handle)->i32,proc:Proc}
    thread_local!{static DRIVER:RefCell<Weak<Egl>>=RefCell::new(Weak::new());}
    impl Egl{
        fn open()->Result<Rc<Self>>{DRIVER.with(|cache|->Result<_>{if let Some(driver)=cache.borrow().upgrade(){return Ok(driver);}let driver=Rc::new(unsafe{Self::initialize()?});*cache.borrow_mut()=Rc::downgrade(&driver);Ok(driver)})}
        unsafe fn initialize()->Result<Self>{unsafe{
            #[cfg(windows)]let (egl,gles)={let root=std::env::current_exe()?;let libs=root.parent().unwrap().join("graphics");(libloading::Library::new(libs.join("libEGL.dll"))?,libloading::Library::new(libs.join("libGLESv2.dll"))?)};
            #[cfg(not(windows))]let (egl,gles)=(libloading::Library::new("libEGL.so.1")?,libloading::Library::new("libGLESv2.so.2")?);
            let get=*egl.get::<unsafe extern "system" fn(Handle)->Handle>(b"eglGetDisplay\0")?;
            let init=*egl.get::<unsafe extern "system" fn(Handle,*mut i32,*mut i32)->i32>(b"eglInitialize\0")?;
            let choose=*egl.get::<Choose>(b"eglChooseConfig\0")?;let proc=*egl.get::<Proc>(b"eglGetProcAddress\0")?;
            let platform=proc(c"eglGetPlatformDisplayEXT".as_ptr());let mut displays=vec![];
            if !platform.is_null(){let p:PlatformDisplay=std::mem::transmute(platform);
                #[cfg(not(windows))] displays.push(p(0x31dd,ptr::null_mut(),ptr::null()));
                #[cfg(windows)] {displays.push(p(0x3202,ptr::null_mut(),[0x3203,0x3208,0x3038].as_ptr())); displays.push(p(0x3202,ptr::null_mut(),[0x3203,0x3208,0x3209,0x320b,0x3038].as_ptr()));}
            }
            displays.push(get(ptr::null_mut()));let dpy=displays.into_iter().find(|d|!d.is_null() && init(*d,ptr::null_mut(),ptr::null_mut())!=0).ok_or_else(||anyhow::anyhow!("no EGL display initialized"))?;
            let mut config=ptr::null_mut();let mut count=0;let attrs=[0x3033,1,0x3040,4,0x3024,8,0x3023,8,0x3022,8,0x3021,8,0x3038];ensure!(choose(dpy,attrs.as_ptr(),&mut config,1,&mut count)!=0&&count>0,"EGL ES2 config unavailable");
            Ok(Self{dpy,config,create:*egl.get(b"eglCreateContext\0")?,pbuffer:*egl.get(b"eglCreatePbufferSurface\0")?,current:*egl.get(b"eglMakeCurrent\0")?,drop_context:*egl.get(b"eglDestroyContext\0")?,drop_surface:*egl.get(b"eglDestroySurface\0")?,terminate:*egl.get(b"eglTerminate\0")?,proc,gles,_egl:egl})
        }}
    }
    impl Drop for Egl{fn drop(&mut self){unsafe{(self.terminate)(self.dpy);}}}
    pub struct Platform{egl:Rc<Egl>,ctx:Handle,surface:Handle}
    impl Platform{
        pub fn new(share:Option<&Self>)->Result<Self>{unsafe{let egl=Egl::open()?;let ctx=(egl.create)(egl.dpy,egl.config,share.map_or(ptr::null_mut(),|s|s.ctx),[0x3098,2,0x3038].as_ptr());ensure!(!ctx.is_null(),"EGL ES2 context unavailable");let surface=(egl.pbuffer)(egl.dpy,egl.config,[0x3057,1,0x3056,1,0x3038].as_ptr());let platform=Self{egl,ctx,surface};ensure!(!surface.is_null(),"EGL pbuffer unavailable");platform.make_current()?;Ok(platform)}}
        pub fn make_current(&self)->Result<()>{ensure!(unsafe{(self.egl.current)(self.egl.dpy,self.surface,self.surface,self.ctx)}!=0,"eglMakeCurrent failed");Ok(())}
        pub fn symbol(&self,n:&CStr)->*const c_void{unsafe{self.egl.gles.get::<*const c_void>(n.to_bytes_with_nul()).map_or_else(|_|(self.egl.proc)(n.as_ptr()),|s|*s)}}
    }
    impl Drop for Platform{fn drop(&mut self){unsafe{(self.egl.current)(self.egl.dpy,ptr::null_mut(),ptr::null_mut(),ptr::null_mut());if !self.surface.is_null(){(self.egl.drop_surface)(self.egl.dpy,self.surface);}(self.egl.drop_context)(self.egl.dpy,self.ctx);}}}
}
pub use host::Platform;
