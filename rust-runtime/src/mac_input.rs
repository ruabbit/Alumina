use crate::input::{Input, push};
use std::{cell::RefCell, ffi::c_void};

thread_local! { static ACTIVE: RefCell<Option<Input>> = const {RefCell::new(None)}; }

unsafe extern "C" {
    fn armv7_input_view(view: *mut c_void, x: f32, y: f32, w: f32, h: f32, guest_w: f32, guest_h: f32,
        left: f32, top: f32, right: f32, bottom: f32, active: bool);
    fn armv7_wake_event_loop();
    #[cfg(test)]
    fn armv7_guest_point(x: f64, y: f64, left: f64, top: f64, w: f64, h: f64, guest_w: f64, guest_h: f64, out: *mut f64);
    #[cfg(test)]
    fn armv7_scale_wheel_delta(delta: f64, precise: bool, guest_w: f64, rect_w: f64) -> f64;
    #[cfg(test)]
    fn armv7_test_horizontal_swipe(
        guest_w: f64, guest_h: f64, start_x: f64, start_y: f64,
        dxs: *const f64, dys: *const f64, count: i32,
        out_kinds: *mut u32, out_xs: *mut f64, out_ys: *mut f64, cap: i32,
    ) -> i32;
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

pub fn update(input: &Input, rect: egui::Rect, clip: egui::Rect, active: bool, scale: f32,
    screen: crate::display::ScreenSize) {
    let hit = rect.intersect(clip);
    let (guest_w, guest_h) = screen.points();
    unsafe { armv7_input_view(miniquad::window::apple_view().cast(), rect.min.x*scale, rect.min.y*scale,
        rect.width()*scale, rect.height()*scale, guest_w, guest_h, hit.min.x*scale, hit.min.y*scale, hit.max.x*scale,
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

#[cfg(test)]
#[test]
fn native_events_map_to_points_of_the_shown_panel() {
    use crate::display::ScreenSize;
    for (screen, bottom) in [(ScreenSize::RETINA_3_5, 479.), (ScreenSize::RETINA_4, 567.)] {
        let (guest_w, guest_h) = screen.points();
        for width in [320f32, 480., 640.] {
            let height = screen.height_for_width(width);
            let map = |x: f32, y: f32| {
                let mut out = [0f64; 2];
                unsafe { armv7_guest_point((20. + x).into(), (50. + y).into(), 20., 50., width.into(), height.into(),
                    guest_w.into(), guest_h.into(), out.as_mut_ptr()); }
                out
            };
            assert_eq!(map(0., 0.), [0., 0.]);
            assert_eq!(map(width / 2., height / 2.), [160., f64::from(guest_h) / 2.]);
            // The two host paths agree on a point near the bottom edge.
            let (x, y) = screen.point_at(width / 4., height * 0.95, width);
            let native = map(width / 4., height * 0.95);
            assert!((native[0] - f64::from(x)).abs() < 0.01 && (native[1] - f64::from(y)).abs() < 0.01);
            assert_eq!(map(width + 9., height + 9.), [319., bottom]);
        }
    }
}

#[cfg(test)]
#[test]
fn horizontal_wheel_swipe_locks_axis_avoids_keyboard_and_does_not_reanchor() {
    // 4-inch iPod touch 5 / iPhone 5: cursor starts in lower icon/keyboard area (y=400)
    // and swipes right past x=319 with slight downward drift (dy > 0).
    let dxs = [30.0, 60.0, 80.0, 80.0, 80.0];
    let dys = [6.0, 12.0, 15.0, 15.0, 15.0];
    let mut kinds = [0u32; 32];
    let mut xs = [0f64; 32];
    let mut ys = [0f64; 32];
    let n = unsafe {
        armv7_test_horizontal_swipe(
            320.0, 568.0, 180.0, 400.0,
            dxs.as_ptr(), dys.as_ptr(), dxs.len() as i32,
            kinds.as_mut_ptr(), xs.as_mut_ptr(), ys.as_mut_ptr(), 32,
        )
    } as usize;
    assert!(n >= 3);
    // Exactly one touch-down (1) and one touch-up (3): never lifts & re-anchors at x=319.
    assert_eq!(kinds[..n].iter().filter(|&&k| k == 1).count(), 1);
    assert_eq!(kinds[..n].iter().filter(|&&k| k == 3).count(), 1);
    // Y stays strictly above the portrait keyboard band (568 - 216 = 352) and never drifts.
    let y0 = ys[0];
    assert!(y0 <= 338.0, "expected y above keyboard, got {y0}");
    for &y in &ys[..n] {
        assert_eq!(y, y0, "horizontal axis lock should prevent vertical drift");
    }
    assert_eq!(xs[n - 1], 319.0);
}

#[cfg(test)]
#[test]
fn precise_trackpad_wheel_damps_small_swipes_and_preserves_continuous_scroll() {
    // Small precise deltas are damped to 50% so micro-swipes stay controllable.
    let small = unsafe { armv7_scale_wheel_delta(2.0, true, 320.0, 320.0) };
    assert!((small - 1.0).abs() < 1e-6, "expected 1.0, got {small}");
    let neg_small = unsafe { armv7_scale_wheel_delta(-3.0, true, 320.0, 320.0) };
    assert!((neg_small + 1.5).abs() < 1e-6, "expected -1.5, got {neg_small}");
    // Mid-range deltas ramp smoothly toward 1:1.
    let mid = unsafe { armv7_scale_wheel_delta(12.0, true, 320.0, 320.0) };
    assert!(mid > 8.0 && mid < 10.5, "expected smooth ramp around 9.0, got {mid}");
    // Large continuous swipes stay 1:1 (full guest displacement).
    let large = unsafe { armv7_scale_wheel_delta(24.0, true, 320.0, 320.0) };
    assert!((large - 24.0).abs() < 1e-6, "expected 24.0, got {large}");
    // Non-precise stepped mouse wheel keeps 32x per detent.
    let stepped = unsafe { armv7_scale_wheel_delta(1.0, false, 320.0, 320.0) };
    assert!((stepped - 32.0).abs() < 1e-6, "expected 32.0, got {stepped}");
}
