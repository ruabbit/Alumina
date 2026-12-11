use crate::input::{Input, push};
use std::{cell::RefCell, ffi::c_void};

thread_local! { static ACTIVE: RefCell<Option<Input>> = const {RefCell::new(None)}; }

unsafe extern "C" {
    fn armv7_input_view(view: *mut c_void, x: f32, y: f32, w: f32, h: f32,
        left: f32, top: f32, right: f32, bottom: f32, active: bool);
    fn armv7_wake_event_loop();
}

#[unsafe(no_mangle)]
extern "C" fn armv7_input_packet(kind: u32, a: u32, b: u32, c: u32, d: u32) {
    if std::env::var_os("ARMV7_TRACE_UI_INPUT").is_some() { eprintln!("native-input kind={kind}"); }
    ACTIVE.with_borrow(|input| {
        if let Some(input) = input {
            let mut packet = [0; 20];
            for (out, word) in packet.chunks_exact_mut(4).zip([kind,a,b,c,d]) {
                out.copy_from_slice(&word.to_le_bytes());
            }
            push(input, packet);
        }
    });
}

pub fn update(input: &Input, rect: egui::Rect, clip: egui::Rect, active: bool, scale: f32) {
    let hit = rect.intersect(clip);
    unsafe { armv7_input_view(miniquad::window::apple_view().cast(), rect.min.x*scale, rect.min.y*scale,
        rect.width()*scale, rect.height()*scale, hit.min.x*scale, hit.min.y*scale, hit.max.x*scale,
        hit.max.y*scale, active); }
    ACTIVE.with_borrow_mut(|slot| {
        if active && slot.as_ref().is_none_or(|current| !std::sync::Arc::ptr_eq(current, input)) {
            *slot = Some(input.clone());
        } else if !active { *slot = None; }
    });
}

pub fn wake_event_loop() {
    unsafe { armv7_wake_event_loop(); }
}
