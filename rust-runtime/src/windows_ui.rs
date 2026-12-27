use crate::{Paths, run};
use std::{
    ffi::c_void,
    mem::zeroed,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, WindowsAndMessaging::*},
};
const PROGRAMS: [&str; 7] = [
    "/sbin/launchd",
    "/Developer/host/hello_dyn",
                                    "/Developer/host/gles2",
                                    "/Developer/host/procs",
                                    "/Developer/host/machipc",
    "/Developer/host/hello_static_arm",
    "/Developer/host/hello_static_thumb",
];
const PROGRAM: u16 = 100;
const JIT: u16 = 101;
const RUN: u16 = 102;
const STOP: u16 = 103;
const HOME_KEY: u16 = 106;
const POWER_KEY: u16 = 107;
const LOG: u16 = 104;
const STATUS: u16 = 105;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
struct Window {
    frame_seq:u64,rect:RECT,bgra:Vec<u8>,asleep:bool,touch:bool,
    paths: Paths,
    initial_jit: bool,
    limit: u64,
    smoke: bool,
    input: crate::input::Input,
    screen: crate::display::Monitor,
    size: crate::display::ScreenSize,
    stop: Arc<AtomicBool>,
    inbox: Option<Receiver<Result<String, Result<u32, String>>>>,
}
unsafe fn text(h: HWND, s: &str) {
    unsafe {
        SetWindowTextW(h, wide(s).as_ptr());
    }
}
unsafe fn control(h: HWND, id: u16) -> HWND {
    unsafe { GetDlgItem(h, id as i32) }
}
unsafe fn add(h: HWND, id: u16, class: &str, title: &str, style: u32) {
    unsafe {
        let v = CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(title).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            10,
            10,
            h,
            id as usize as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        SendMessageW(v, WM_SETFONT, GetStockObject(DEFAULT_GUI_FONT) as usize, 1);
    }
}
unsafe fn append(h: HWND, value: &str) {
    unsafe {
        let value = format!("{}\r\n", value.trim_end().replace('\n', "\r\n"));
        SendMessageW(h, EM_SETSEL as u32, usize::MAX, -1);
        SendMessageW(h, EM_REPLACESEL as u32, 0, wide(&value).as_ptr() as isize);
        SendMessageW(h, EM_SCROLLCARET as u32, 0, 0);
    }
}
impl Window {
    unsafe fn launch(&mut self, h: HWND) {
        unsafe {
            if self.inbox.is_some() {
                return;
            }
            let index = SendMessageW(control(h, PROGRAM), CB_GETCURSEL, 0, 0) as usize;
            let Some(&guest) = PROGRAMS.get(index) else {
                return;
            };
            let jit = SendMessageW(control(h, JIT), BM_GETCHECK, 0, 0) != 0;
            let (tx, rx) = mpsc::channel();
            self.inbox = Some(rx);
            self.stop = Arc::new(AtomicBool::new(false));
            let stop = self.stop.clone();
            let paths = self.paths.clone();
            let limit = self.limit;
            text(control(h, LOG), "");
            text(control(h, STATUS), "Running");
            for id in [PROGRAM, JIT, RUN] {
                EnableWindow(control(h, id), 0);
            }
            EnableWindow(control(h, STOP), 1);
            SetTimer(h, 1, 30, None);
            self.input = Default::default();
            let input = self.input.clone();
        self.frame_seq=0; self.bgra.clear();self.touch=false;self.screen=Default::default(); let screen=self.screen.clone();
            thread::spawn(move || {
                let v = run(&paths, guest, jit, limit, &stop, input, screen, |s| {
                    let _ = tx.send(Ok(s));
                })
                .map_err(|e| format!("{e:#}"));
                let _ = tx.send(Err(v));
            });
        }
    }
    unsafe fn refresh_frame(&mut self,h:HWND) { unsafe {
        let f=self.screen.lock().unwrap().clone();if self.frame_seq==f.sequence{return;}
        self.frame_seq=f.sequence;self.asleep=f.asleep;if let Some(size)=f.size{self.size=size;}
        if let Some(pixels)=f.pixels {let first=self.bgra.is_empty();self.bgra.clear();self.bgra.extend_from_slice(&pixels);for p in self.bgra.chunks_exact_mut(4){p.swap(0,2);} if first {let mut r:RECT=zeroed();GetClientRect(h,&mut r);SendMessageW(h,WM_SIZE,0,((r.bottom as isize)<<16)|r.right as isize);}}
        InvalidateRect(h,&self.rect,0);
    }}
    unsafe fn collect(&mut self, h: HWND) {
        unsafe {
            let Some(rx) = &self.inbox else { return };
            let console = control(h, LOG);
            for event in rx.try_iter() {
                match event {
                    Ok(s) => append(console, &s),
                    Err(result) => {
                        let status = match &result {
                            Ok(n) => format!("Exited · {n}"),
                            Err(_) if self.stop.load(Ordering::Relaxed) => "Stopped".into(),
                            Err(e) => {
                                append(console, e);
                                "Stopped on guest error".into()
                            }
                        };
                        text(control(h, STATUS), &status);
                        KillTimer(h, 1);
                        for id in [PROGRAM, JIT, RUN] {
                            EnableWindow(control(h, id), 1);
                        }
                        EnableWindow(control(h, STOP), 0);
                        self.inbox = None;
                        if self.smoke {
                            UpdateWindow(console);
                            let mut buf = vec![0; GetWindowTextLengthW(console) as usize + 1];
                            let n = GetWindowTextW(console, buf.as_mut_ptr(), buf.len() as i32);
                            let output = String::from_utf16_lossy(&buf[..n as usize]);
                            let ok = matches!(result, Ok(42))
                                && output.contains("hello from armv7 (static, arm)")
                                && output.contains("Guest exited with status 42");
                            if ok {
                                println!(
                                    "Win32 console control verified guest stdout and exit status"
                                );
                            } else {
                                eprintln!("Win32 console verification failed: {output}");
                            }
                            PostQuitMessage(if ok { 0 } else { 1 });
                        }
                        break;
                    }
                }
            }
        }
    }
}
unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(h, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Window;
        if ptr.is_null() {
            return DefWindowProcW(h, msg, w, l);
        }
        match msg {
            WM_CREATE => {
                add(
                    h,
                    PROGRAM,
                    "COMBOBOX",
                    "",
                    CBS_DROPDOWNLIST as u32 | WS_TABSTOP | WS_VSCROLL,
                );
                for s in PROGRAMS {
                    SendMessageW(
                        control(h, PROGRAM),
                        CB_ADDSTRING,
                        0,
                        wide(s).as_ptr() as isize,
                    );
                }
                SendMessageW(
                    control(h, PROGRAM),
                    CB_SETCURSEL,
                    if (*ptr).smoke { PROGRAMS.iter().position(|s|*s=="/Developer/host/hello_static_arm").unwrap() } else { 0 },
                    0,
                );
                add(h, JIT, "BUTTON", "JIT", BS_AUTOCHECKBOX as u32 | WS_TABSTOP);
                SendMessageW(control(h, JIT), BM_SETCHECK, (*ptr).initial_jit as usize, 0);
                add(h, RUN, "BUTTON", "Run", WS_TABSTOP);
                add(h, STOP, "BUTTON", "Stop", WS_TABSTOP);
                add(h, HOME_KEY, "BUTTON", "Home", WS_TABSTOP);
                add(h, POWER_KEY, "BUTTON", "Sleep / Wake", WS_TABSTOP);
                add(
                    h,
                    LOG,
                    "EDIT",
                    "",
                    WS_VSCROLL
                        | WS_HSCROLL
                        | ES_READONLY as u32
                        | ES_MULTILINE as u32
                        | ES_AUTOVSCROLL as u32
                        | ES_AUTOHSCROLL as u32,
                );
                SendMessageW(control(h, LOG), EM_SETLIMITTEXT as u32, 4 << 20, 0);
                add(h, STATUS, "STATIC", "", 0);
                PostMessageW(h, WM_COMMAND, RUN as usize, 0);
                0
            }
            WM_SIZE => {
                let width = (l & 65535) as i32;
                let height = ((l >> 16) & 65535) as i32;
                let (screen_w,screen_h)=((*ptr).size.width as i32,(*ptr).size.height as i32);
                let display=if (*ptr).bgra.is_empty(){0}else{((height-80).max(0)*screen_w/screen_h).min(width/2)};
                (*ptr).rect=RECT{left:8,top:42,right:8+display,bottom:42+display*screen_h/screen_w};
                let selector = (width - 365).clamp(40, 360);
                for (id, x, y, cx, cy) in [
                    (PROGRAM, 8, 8, selector, 160),
                    (JIT, selector + 16, 8, 48, 26),
                    (RUN, selector + 70, 8, 52, 26),
                    (STOP, selector + 128, 8, 52, 26),
                    (HOME_KEY, selector + 186, 8, 55, 26),
                    (POWER_KEY, selector + 247, 8, 105, 26),
                    (LOG, 8+display, 42, (width - display - 16).max(1), (height - 76).max(1)),
                    (STATUS, 8, height - 27, (width - 16).max(1), 22),
                ] {
                    MoveWindow(control(h, id), x, y, cx, cy, 1);
                }
                0
            }
            WM_COMMAND => {
                match (w & 65535) as u16 {
                    RUN => (*ptr).launch(h),
                    id @ (HOME_KEY | POWER_KEY) if (*ptr).inbox.is_some() => {
                        let k = if id == HOME_KEY { 4 } else { 6 };
                        crate::input::enqueue(&(*ptr).input, k, 0., 0.);
                        crate::input::enqueue(&(*ptr).input, k + 1, 0., 0.);
                    }
                    STOP => (*ptr).stop.store(true, Ordering::Relaxed),
                    _ => {}
                }
                0
            }
            WM_PAINT if !(*ptr).bgra.is_empty()=>{
                let state=&*ptr;let mut ps:PAINTSTRUCT=zeroed();let dc=BeginPaint(h,&mut ps);let r=&state.rect;
                if state.asleep{FillRect(dc,r,GetStockObject(BLACK_BRUSH) as HBRUSH);}else{
                    let mut bitmap:BITMAPINFO=zeroed();bitmap.bmiHeader.biSize=size_of::<BITMAPINFOHEADER>() as u32;bitmap.bmiHeader.biWidth=state.size.width as i32;bitmap.bmiHeader.biHeight=-(state.size.height as i32);bitmap.bmiHeader.biPlanes=1;bitmap.bmiHeader.biBitCount=32;bitmap.bmiHeader.biCompression=BI_RGB;
                    StretchDIBits(dc,r.left,r.top,r.right-r.left,r.bottom-r.top,0,0,state.size.width as i32,state.size.height as i32,state.bgra.as_ptr().cast(),&bitmap,DIB_RGB_COLORS,SRCCOPY);
                }EndPaint(h,&ps);0
            }
            WM_LBUTTONDOWN|WM_MOUSEMOVE|WM_LBUTTONUP=>{let st=&mut *ptr;let x=l as i16 as i32;let y=(l>>16)as i16 as i32;let r=&st.rect;let w=r.right-r.left;
                if w>0 && ((msg==WM_LBUTTONDOWN && x>=r.left && x<r.right && y>=r.top && y<r.bottom)||st.touch){let kind=match msg{WM_LBUTTONDOWN=>{windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(h);st.touch=true;1},WM_LBUTTONUP=>{windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();st.touch=false;3},_=>2};let (px,py)=st.size.point_at((x-r.left)as f32,(y-r.top)as f32,w as f32);crate::input::enqueue(&st.input,kind,px,py);}0}
            WM_TIMER => {
                (*ptr).refresh_frame(h);
                (*ptr).collect(h);
                0
            }
            WM_DESTROY => {
                (*ptr).stop.store(true, Ordering::Relaxed);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}
pub fn open(paths: Paths, jit: bool, limit: u64, smoke: bool) {
    unsafe {
        let name = wide("Armv7RustWindow");
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as HBRUSH,
            ..zeroed()
        };
        assert_ne!(RegisterClassW(&class), 0, "cannot register Win32 window");
        let mut state = Box::new(Window {
            frame_seq:0,rect:zeroed(),bgra:vec![],asleep:false,touch:false,
            paths,
            initial_jit: jit,
            limit,
            smoke,
            input: Default::default(),
            screen:Default::default(),
            size:crate::display::ScreenSize::RETINA_3_5,
            stop: Arc::new(AtomicBool::new(false)),
            inbox: None,
        });
        let h = CreateWindowExW(
            0,
            name.as_ptr(),
            wide("Alumina").as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            820,
            570,
            null_mut(),
            null_mut(),
            instance,
            (&mut *state as *mut Window).cast::<c_void>(),
        );
        assert!(!h.is_null(), "cannot create Win32 window");
        if !smoke {
            ShowWindow(h, SW_SHOW);
            UpdateWindow(h);
        }
        let mut m: MSG = zeroed();
        loop {
            let result = GetMessageW(&mut m, null_mut(), 0, 0);
            if result <= 0 {
                if result < 0 || m.wParam != 0 {
                    std::process::exit(1)
                }
                break;
            }
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        if IsWindow(h) != 0 {
            DestroyWindow(h);
        }
    }
}

pub fn attach_console() {
    use windows_sys::Win32::System::Console::*;
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
