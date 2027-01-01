use crate::{Paths, RunOutcome, ShutdownStage, display::ScreenSize, run_with_lifecycle};
use egui::{
    Align, CentralPanel, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, SidePanel, Stroke, StrokeKind,
    TextStyle, TopBottomPanel, Vec2,
};
use miniquad as mq;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

static UI_ACTIVE: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

pub fn request_redraw() {
    if !UI_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    if !WAKE_PENDING.swap(true, Ordering::AcqRel) {
        mq::window::schedule_update();
        #[cfg(target_os = "macos")]
        crate::mac_input::wake_event_loop();
    }
}

// ---------------------------------------------------------------------------
// Design tokens (Graphite workbench ramp + transitions-polish motion scale)
// ---------------------------------------------------------------------------

mod theme {
    use egui::{Color32, CornerRadius, Stroke};

    // Neutral graphite ramp
    pub const BG_STAGE: Color32 = Color32::from_rgb(15, 15, 16); // #0f0f10
    pub const BG_CHROME: Color32 = Color32::from_rgb(21, 21, 23); // #151517
    pub const BG_CARD: Color32 = Color32::from_rgb(27, 27, 30); // #1b1b1e
    pub const BG_CONTROL: Color32 = Color32::from_rgb(36, 36, 40); // #242428
    pub const BG_CONTROL_HOVER: Color32 = Color32::from_rgb(46, 46, 51); // #2e2e33
    pub const BG_CONTROL_ACTIVE: Color32 = Color32::from_rgb(56, 56, 62); // #38383e
    pub const BG_POPUP: Color32 = Color32::from_rgb(30, 30, 34); // #1e1e22

    // Quiet hairlines
    pub const HAIRLINE_SOLID: Color32 = Color32::from_rgb(40, 40, 44);
    pub const HAIRLINE_STRONG: Color32 = Color32::from_rgb(58, 58, 64);

    // Three neutral text roles
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(237, 237, 238); // #ededee
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(161, 161, 168); // #a1a1a8
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(117, 117, 125); // #75757d
    pub const TEXT_CONSOLE: Color32 = Color32::from_rgb(212, 212, 218);

    // Primary CTA on dark (off-white surface + dark ink)
    pub const PRIMARY_BG: Color32 = Color32::from_rgb(237, 237, 238);
    pub const PRIMARY_BG_HOVER: Color32 = Color32::from_rgb(255, 255, 255);
    pub const PRIMARY_BG_ACTIVE: Color32 = Color32::from_rgb(214, 214, 218);
    pub const PRIMARY_TEXT: Color32 = Color32::from_rgb(18, 18, 20);

    // Single restrained selection accent (cobalt)
    pub const ACCENT: Color32 = Color32::from_rgb(76, 141, 246);
    pub const ACCENT_FILL: Color32 = Color32::from_rgb(28, 41, 64);
    pub const ACCENT_FILL_HOVER: Color32 = Color32::from_rgb(35, 52, 82);
    pub const ACCENT_STROKE: Color32 = Color32::from_rgb(66, 112, 188);

    // Toned semantic colors
    pub const LIVE: Color32 = Color32::from_rgb(76, 195, 138); // #4cc38a
    pub const WARN: Color32 = Color32::from_rgb(229, 169, 60); // #e5a93c
    pub const WARN_BG: Color32 = Color32::from_rgb(44, 36, 22);
    pub const WARN_STROKE: Color32 = Color32::from_rgb(102, 78, 34);
    pub const DANGER: Color32 = Color32::from_rgb(235, 94, 98); // #eb5e62
    pub const DANGER_BG: Color32 = Color32::from_rgb(44, 25, 27);
    pub const DANGER_BG_HOVER: Color32 = Color32::from_rgb(66, 30, 34);
    pub const DANGER_BG_ACTIVE: Color32 = Color32::from_rgb(84, 34, 39);
    pub const DANGER_STROKE: Color32 = Color32::from_rgb(112, 48, 52);

    // Nested radii (control 6px, card/popup 10px)
    pub const RADIUS_CONTROL: CornerRadius = CornerRadius::same(6);
    pub const RADIUS_CARD: CornerRadius = CornerRadius::same(10);
    pub const RADIUS_TAG: CornerRadius = CornerRadius::same(4);

    // Motion durations (transitions-polish tokens)
    pub const DUR_MICRO: f32 = 0.08; // 80ms tooltip intent delay
    pub const DUR_QUICK: f32 = 0.15; // 150ms hover / panel close
    pub const DUR_FAST: f32 = 0.25; // 250ms panel open (asymmetric open > close)

    pub fn hairline() -> Stroke {
        Stroke::new(1.0_f32, HAIRLINE_SOLID)
    }

    /// Approximates cubic-bezier(0.22, 1.0, 0.36, 1.0) smooth-out curve.
    pub fn ease_smooth_out(t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }

    pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0);
        let mix = |x: u8, y: u8| -> u8 { (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8 };
        Color32::from_rgba_unmultiplied(
            mix(a.r(), b.r()),
            mix(a.g(), b.g()),
            mix(a.b(), b.b()),
            mix(a.a(), b.a()),
        )
    }
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    #[cfg(target_os = "macos")]
    {
        if let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFNS.ttf") {
            fonts
                .font_data
                .insert("sf_pro".to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "sf_pro".to_owned());
        }
        if let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFNSMono.ttf") {
            fonts
                .font_data
                .insert("sf_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "sf_mono".to_owned());
        }
        // Load a crisp macOS CJK fallback after SF Pro / SF Mono so Chinese carrier names,
        // profile names, and Wi-Fi SSIDs render natively without missing-glyph boxes.
        for path in [
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                let mut data = FontData::from_owned(bytes);
                data.index = 0;
                fonts.font_data.insert("mac_cjk".to_owned(), Arc::new(data));
                let prop = fonts.families.entry(FontFamily::Proportional).or_default();
                let prop_idx = usize::from(prop.first().is_some_and(|n| n == "sf_pro"));
                prop.insert(prop_idx, "mac_cjk".to_owned());
                let mono = fonts.families.entry(FontFamily::Monospace).or_default();
                let mono_idx = usize::from(mono.first().is_some_and(|n| n == "sf_mono"));
                mono.insert(mono_idx, "mac_cjk".to_owned());
                break;
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    // Type scale
    style.text_styles = [
        (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(12.5, FontFamily::Proportional)),
        (TextStyle::Heading, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
    ]
    .into();

    // 4px grid spacing
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.menu_margin = Margin::same(8);
    style.spacing.window_margin = Margin::same(12);
    style.spacing.interact_size = Vec2::new(32.0, 28.0);
    style.spacing.combo_height = 240.0;
    style.spacing.indent = 16.0;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = true;

    // Motion & tooltip intent delay (80ms per transitions-polish)
    style.animation_time = theme::DUR_QUICK;
    style.interaction.tooltip_delay = theme::DUR_MICRO;
    style.interaction.tooltip_grace_time = 0.25;

    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(theme::TEXT_PRIMARY);
    visuals.panel_fill = theme::BG_CHROME;
    visuals.window_fill = theme::BG_POPUP;
    visuals.window_stroke = Stroke::new(1.0_f32, theme::HAIRLINE_STRONG);
    visuals.window_corner_radius = theme::RADIUS_CARD;
    visuals.menu_corner_radius = theme::RADIUS_CARD;
    visuals.extreme_bg_color = theme::BG_STAGE;
    visuals.faint_bg_color = theme::BG_CARD;
    visuals.code_bg_color = theme::BG_CONTROL;
    visuals.warn_fg_color = theme::WARN;
    visuals.error_fg_color = theme::DANGER;
    visuals.hyperlink_color = theme::ACCENT;
    visuals.selection.bg_fill = theme::ACCENT_FILL;
    visuals.selection.stroke = Stroke::new(1.0_f32, theme::ACCENT_STROKE);
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };
    visuals.window_shadow = visuals.popup_shadow;

    // Widget states: quiet depth via surface steps + hairlines, zero glow
    visuals.widgets.noninteractive.bg_fill = theme::BG_CHROME;
    visuals.widgets.noninteractive.weak_bg_fill = theme::BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = theme::hairline();
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, theme::TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = theme::RADIUS_CONTROL;

    visuals.widgets.inactive.bg_fill = theme::BG_CONTROL;
    visuals.widgets.inactive.weak_bg_fill = theme::BG_CONTROL;
    visuals.widgets.inactive.bg_stroke = theme::hairline();
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, theme::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = theme::RADIUS_CONTROL;
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = theme::BG_CONTROL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = theme::BG_CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, theme::HAIRLINE_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, theme::TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = theme::RADIUS_CONTROL;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = theme::BG_CONTROL_ACTIVE;
    visuals.widgets.active.weak_bg_fill = theme::BG_CONTROL_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, theme::ACCENT_STROKE);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, theme::TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = theme::RADIUS_CONTROL;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = theme::BG_CONTROL_ACTIVE;
    visuals.widgets.open.weak_bg_fill = theme::BG_CONTROL_ACTIVE;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, theme::ACCENT_STROKE);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, theme::TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = theme::RADIUS_CONTROL;
    visuals.widgets.open.expansion = 0.0;

    style.visuals = visuals;
    ctx.set_style(style);
}

// ---------------------------------------------------------------------------
// Custom 1.5px-stroke geometric vector icons & calm toolbar controls
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Play,
    Stop,
    Restart,
    Home,
    Lock,
    Console,
    Device,
    Copy,
    Clear,
}

fn paint_icon(painter: &egui::Painter, center: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    match icon {
        Icon::Play => {
            let pts = vec![
                Pos2::new(center.x - 3.0, center.y - 4.5),
                Pos2::new(center.x + 4.5, center.y),
                Pos2::new(center.x - 3.0, center.y + 4.5),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Stop => {
            let r = Rect::from_center_size(center, Vec2::splat(8.0));
            painter.rect_filled(r, CornerRadius::same(2), color);
        }
        Icon::Restart => {
            let r = 4.6;
            let mut pts = Vec::with_capacity(14);
            let start = -std::f32::consts::FRAC_PI_2 + 0.45;
            let end = start + std::f32::consts::TAU - 1.15;
            for i in 0..=12 {
                let a = start + (end - start) * (i as f32 / 12.0);
                pts.push(Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r));
            }
            painter.add(egui::Shape::line(pts, stroke));
            let tip = Pos2::new(center.x + start.cos() * r, center.y + start.sin() * r);
            painter.line_segment([tip, Pos2::new(tip.x - 3.0, tip.y - 0.8)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x - 0.6, tip.y + 3.0)], stroke);
        }
        Icon::Home => {
            let outer = Rect::from_center_size(center, Vec2::splat(11.0));
            painter.rect_stroke(outer, CornerRadius::same(5), stroke, StrokeKind::Inside);
            let inner = Rect::from_center_size(center, Vec2::splat(4.5));
            painter.rect_stroke(inner, CornerRadius::same(1), Stroke::new(1.2_f32, color), StrokeKind::Inside);
        }
        Icon::Lock => {
            // Clean sleep/power arc + top stem
            let r = 4.6;
            let mut pts = Vec::with_capacity(13);
            let start = -std::f32::consts::FRAC_PI_2 + 0.55;
            let end = start + std::f32::consts::TAU - 1.1;
            for i in 0..=12 {
                let a = start + (end - start) * (i as f32 / 12.0);
                pts.push(Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r));
            }
            painter.add(egui::Shape::line(pts, stroke));
            painter.line_segment(
                [Pos2::new(center.x, center.y - 5.5), Pos2::new(center.x, center.y - 1.2)],
                stroke,
            );
        }
        Icon::Console => {
            let box_rect = Rect::from_center_size(center, Vec2::new(12.0, 10.0));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(center.x - 3.2, center.y - 1.8), Pos2::new(center.x - 1.2, center.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x - 1.2, center.y), Pos2::new(center.x - 3.2, center.y + 1.8)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x + 0.4, center.y + 1.8), Pos2::new(center.x + 3.4, center.y + 1.8)],
                stroke,
            );
        }
        Icon::Device => {
            let body = Rect::from_center_size(center, Vec2::new(8.5, 12.5));
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.circle_filled(Pos2::new(center.x, center.y + 3.8), 0.9, color);
        }
        Icon::Copy => {
            let back = Rect::from_center_size(Pos2::new(center.x - 1.5, center.y - 1.5), Vec2::splat(7.5));
            let front = Rect::from_center_size(Pos2::new(center.x + 1.5, center.y + 1.5), Vec2::splat(7.5));
            painter.rect_stroke(back, CornerRadius::same(1), Stroke::new(1.3_f32, color), StrokeKind::Inside);
            painter.rect_filled(front, CornerRadius::same(1), theme::BG_CARD);
            painter.rect_stroke(front, CornerRadius::same(1), Stroke::new(1.3_f32, color), StrokeKind::Inside);
        }
        Icon::Clear => {
            let d = 3.5;
            painter.line_segment([Pos2::new(center.x - d, center.y - d), Pos2::new(center.x + d, center.y + d)], stroke);
            painter.line_segment([Pos2::new(center.x + d, center.y - d), Pos2::new(center.x - d, center.y + d)], stroke);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonTone {
    Primary,
    Secondary,
    Toggle(bool),
    Danger,
    Ghost,
}

fn toolbar_button(
    ui: &mut egui::Ui,
    id_salt: &str,
    icon: Option<Icon>,
    label: &str,
    tone: ButtonTone,
    badge_dot: Option<Color32>,
) -> egui::Response {
    let font = FontId::new(12.5, FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, theme::TEXT_PRIMARY);
    let pad_x = 10.0;
    let icon_w = if icon.is_some() { 14.0 } else { 0.0 };
    let icon_gap = if icon.is_some() && !label.is_empty() { 6.0 } else { 0.0 };
    let dot_w = if badge_dot.is_some() { 9.0 } else { 0.0 };
    let width = (pad_x * 2.0 + icon_w + icon_gap + galley.size().x + dot_w).ceil();
    let height = 28.0;

    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let enabled = ui.is_enabled();
    let hover_t = ui.ctx().animate_bool_with_time_and_easing(
        ui.make_persistent_id(("btn_hover", id_salt)),
        enabled && response.hovered(),
        theme::DUR_QUICK,
        theme::ease_smooth_out,
    );
    let pressed = enabled && response.is_pointer_button_down_on();

    let (bg_idle, bg_hover, bg_active, border_idle, border_hover, fg_base, icon_base) = match tone {
        ButtonTone::Primary => (
            theme::PRIMARY_BG,
            theme::PRIMARY_BG_HOVER,
            theme::PRIMARY_BG_ACTIVE,
            theme::PRIMARY_BG,
            theme::PRIMARY_BG_HOVER,
            theme::PRIMARY_TEXT,
            theme::PRIMARY_TEXT,
        ),
        ButtonTone::Secondary => (
            theme::BG_CONTROL,
            theme::BG_CONTROL_HOVER,
            theme::BG_CONTROL_ACTIVE,
            theme::HAIRLINE_SOLID,
            theme::HAIRLINE_STRONG,
            theme::TEXT_PRIMARY,
            theme::TEXT_SECONDARY,
        ),
        ButtonTone::Toggle(true) => (
            theme::ACCENT_FILL,
            theme::ACCENT_FILL_HOVER,
            theme::ACCENT_FILL_HOVER,
            theme::ACCENT_STROKE,
            theme::ACCENT,
            theme::TEXT_PRIMARY,
            theme::ACCENT,
        ),
        ButtonTone::Toggle(false) => (
            Color32::TRANSPARENT,
            theme::BG_CONTROL,
            theme::BG_CONTROL_ACTIVE,
            Color32::TRANSPARENT,
            theme::HAIRLINE_SOLID,
            theme::TEXT_SECONDARY,
            theme::TEXT_MUTED,
        ),
        ButtonTone::Danger => (
            theme::DANGER_BG,
            theme::DANGER_BG_HOVER,
            theme::DANGER_BG_ACTIVE,
            theme::DANGER_STROKE,
            theme::DANGER,
            theme::DANGER,
            theme::DANGER,
        ),
        ButtonTone::Ghost => (
            Color32::TRANSPARENT,
            theme::BG_CONTROL,
            theme::BG_CONTROL_ACTIVE,
            Color32::TRANSPARENT,
            theme::HAIRLINE_SOLID,
            theme::TEXT_SECONDARY,
            theme::TEXT_MUTED,
        ),
    };

    let bg = if !enabled {
        theme::BG_CARD
    } else if pressed {
        bg_active
    } else {
        theme::lerp_color(bg_idle, bg_hover, hover_t)
    };
    let border = if !enabled {
        theme::HAIRLINE_SOLID
    } else if pressed {
        border_hover
    } else {
        theme::lerp_color(border_idle, border_hover, hover_t)
    };
    let fg = if !enabled {
        theme::TEXT_MUTED
    } else if matches!(tone, ButtonTone::Toggle(false) | ButtonTone::Ghost) {
        theme::lerp_color(fg_base, theme::TEXT_PRIMARY, hover_t)
    } else {
        fg_base
    };
    let icon_color = if !enabled {
        theme::TEXT_MUTED
    } else if matches!(tone, ButtonTone::Toggle(false) | ButtonTone::Ghost | ButtonTone::Secondary) {
        theme::lerp_color(icon_base, theme::TEXT_PRIMARY, hover_t)
    } else {
        icon_base
    };

    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, theme::RADIUS_CONTROL, bg);
    }
    if border != Color32::TRANSPARENT {
        painter.rect_stroke(rect, theme::RADIUS_CONTROL, Stroke::new(1.0_f32, border), StrokeKind::Inside);
    }
    if response.has_focus() {
        painter.rect_stroke(rect, theme::RADIUS_CONTROL, Stroke::new(1.5_f32, theme::ACCENT), StrokeKind::Outside);
    }

    let mut x = rect.left() + pad_x;
    if let Some(ic) = icon {
        paint_icon(painter, Pos2::new(x + 7.0, rect.center().y), ic, icon_color);
        x += icon_w + icon_gap;
    }
    if !label.is_empty() {
        let text_galley = painter.layout_no_wrap(label.to_owned(), FontId::new(12.5, FontFamily::Proportional), fg);
        let text_pos = Pos2::new(x, rect.center().y - text_galley.size().y * 0.5);
        painter.galley(text_pos, text_galley, fg);
        x += galley.size().x;
    }
    if let Some(dot) = badge_dot {
        painter.circle_filled(Pos2::new(x + 6.0, rect.center().y), 3.0, dot);
    }

    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn toolbar_divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, 20.0), Sense::hover());
    let x = rect.center().x.round() + 0.5;
    ui.painter().line_segment(
        [Pos2::new(x, rect.top() + 2.0), Pos2::new(x, rect.bottom() - 2.0)],
        Stroke::new(1.0_f32, theme::HAIRLINE_SOLID),
    );
}

#[cfg(target_os = "macos")]
fn inspector_panel_width(available_width: f32, show_console: bool) -> f32 {
    if show_console {
        (available_width * 0.31).clamp(264.0, 324.0)
    } else {
        (available_width * 0.40).clamp(280.0, 336.0)
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Debug)]
struct InspectorSessionView {
    state_label: String,
    state_glyph: &'static str,
    state_color: Color32,
    is_running: bool,
    locked: bool,
    lock_reason: Option<String>,
}

#[cfg(target_os = "macos")]
impl InspectorSessionView {
    fn from_session(session: &SessionController, precompiling: bool) -> Self {
        if precompiling {
            return Self {
                state_label: "Precompiling".to_owned(),
                state_glyph: "◐",
                state_color: theme::WARN,
                is_running: false,
                locked: true,
                lock_reason: Some(
                    "Read-only while precompiling JIT cache — controls unlock when finished".to_owned(),
                ),
            };
        }
        match &session.state {
            SessionState::Idle => Self {
                state_label: "Ready".to_owned(),
                state_glyph: "○",
                state_color: theme::TEXT_MUTED,
                is_running: false,
                locked: false,
                lock_reason: None,
            },
            SessionState::Running { .. } => Self {
                state_label: "Running".to_owned(),
                state_glyph: "●",
                state_color: theme::LIVE,
                is_running: true,
                locked: true,
                lock_reason: Some(
                    "Read-only while guest is running — effective values remain visible; stop the guest to change startup settings".to_owned(),
                ),
            },
            SessionState::Stopping { stage, .. } => Self {
                state_label: "Stopping".to_owned(),
                state_glyph: "◐",
                state_color: theme::WARN,
                is_running: false,
                locked: true,
                lock_reason: Some(format!(
                    "Read-only while stopping ({}) — controls unlock after clean shutdown",
                    stage.short_label()
                )),
            },
            SessionState::Stopped { .. } => Self {
                state_label: "Stopped".to_owned(),
                state_glyph: "○",
                state_color: theme::TEXT_SECONDARY,
                is_running: false,
                locked: false,
                lock_reason: None,
            },
            SessionState::Error { kind, .. } => match kind {
                SessionErrorKind::StopTimeout { worker_alive: true } => Self {
                    state_label: "Timed out".to_owned(),
                    state_glyph: "▲",
                    state_color: theme::WARN,
                    is_running: false,
                    locked: true,
                    lock_reason: Some(
                        "Read-only — previous instance is still shutting down".to_owned(),
                    ),
                },
                SessionErrorKind::Unknown { worker_alive: true } => Self {
                    state_label: "Unknown".to_owned(),
                    state_glyph: "✕",
                    state_color: theme::DANGER,
                    is_running: false,
                    locked: true,
                    lock_reason: Some(
                        "Read-only — waiting for previous instance to exit".to_owned(),
                    ),
                },
                SessionErrorKind::AbnormalExit { .. } => Self {
                    state_label: "Error".to_owned(),
                    state_glyph: "✕",
                    state_color: theme::DANGER,
                    is_running: false,
                    locked: false,
                    lock_reason: None,
                },
                SessionErrorKind::StopTimeout { worker_alive: false }
                | SessionErrorKind::Unknown { worker_alive: false } => Self {
                    state_label: "Error".to_owned(),
                    state_glyph: "✕",
                    state_color: theme::DANGER,
                    is_running: false,
                    locked: false,
                    lock_reason: None,
                },
            },
        }
    }

    #[cfg(test)]
    fn stopped() -> Self {
        Self {
            state_label: "Stopped".to_owned(),
            state_glyph: "○",
            state_color: theme::TEXT_SECONDARY,
            is_running: false,
            locked: false,
            lock_reason: None,
        }
    }

    #[cfg(test)]
    fn running() -> Self {
        Self {
            state_label: "Running".to_owned(),
            state_glyph: "●",
            state_color: theme::LIVE,
            is_running: true,
            locked: true,
            lock_reason: Some(
                "Read-only while guest is running — effective values remain visible; stop the guest to change startup settings".to_owned(),
            ),
        }
    }
}

#[cfg(target_os = "macos")]
fn quiet_tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    let font = FontId::new(10.5, FontFamily::Monospace);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let pad_x = 6.0;
    let width = (galley.size().x + pad_x * 2.0).ceil();
    let height = 18.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, theme::RADIUS_TAG, bg);
        let pos = Pos2::new(rect.min.x + pad_x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley, fg);
    }
    response
}

#[cfg(target_os = "macos")]
fn inspector_section(
    ui: &mut egui::Ui,
    id_salt: &str,
    title: &str,
    badge: Option<(&str, Color32, Color32)>,
    default_open: bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    let state_id = egui::Id::new(("inspector_sec", id_salt));
    let mut open = ui.ctx().data_mut(|d| *d.get_temp_mut_or(state_id, default_open));
    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(theme::hairline())
        .corner_radius(theme::RADIUS_CARD)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let header = ui.horizontal(|ui| {
                let arrow = if open { "▾" } else { "▸" };
                ui.label(RichText::new(arrow).size(11.0).color(theme::TEXT_MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some((tag_text, tag_fg, tag_bg)) = badge {
                        quiet_tag(ui, tag_text, tag_fg, tag_bg);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(title)
                                    .size(13.0)
                                    .color(theme::TEXT_PRIMARY)
                                    .strong(),
                            )
                            .truncate(),
                        );
                    });
                });
            });
            let click = ui.interact(
                header.response.rect,
                state_id.with("hdr"),
                Sense::click(),
            );
            if click.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if click.clicked() {
                open = !open;
                ui.ctx().data_mut(|d| d.insert_temp(state_id, open));
            }
            if open {
                ui.add_space(8.0);
                body(ui);
            }
        });
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn copyable_mono_row(
    ui: &mut egui::Ui,
    copy_id: &str,
    key: &str,
    display_value: &str,
    copy_value: &str,
    copy_hover: &str,
    value_color: Color32,
    status: &mut String,
    copied_status: &str,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(12.0).color(theme::TEXT_MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let copy_resp = toolbar_button(ui, copy_id, Some(Icon::Copy), "", ButtonTone::Ghost, None)
                .on_hover_text(copy_hover);
            #[cfg(test)]
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new(("test_copy_btn_rect", copy_id)), copy_resp.rect);
            });
            if copy_resp.clicked() {
                ui.ctx().copy_text(copy_value.to_owned());
                *status = copied_status.into();
            }
            let lbl = ui.add(
                egui::Label::new(
                    RichText::new(display_value)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .color(value_color),
                )
                .truncate(),
            );
            if !copy_value.is_empty() {
                lbl.on_hover_text(copy_value);
            }
        });
    });
}

#[cfg(target_os = "macos")]
fn kv_row(ui: &mut egui::Ui, key: &str, value: &str, value_color: Color32) {
    let key_font = FontId::new(12.0, FontFamily::Proportional);
    let key_galley = ui.painter().layout_no_wrap(key.to_owned(), key_font, theme::TEXT_MUTED);
    let key_w = key_galley.size().x;
    ui.horizontal(|ui| {
        let total_w = ui.available_width();
        ui.label(RichText::new(key).size(12.0).color(theme::TEXT_MUTED));
        let val_w = (total_w - key_w - 12.0).max(40.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.set_max_width(val_w);
            ui.add(
                egui::Label::new(
                    RichText::new(value)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .color(value_color),
                )
                .truncate(),
            )
            .on_hover_text(value);
        });
    });
}

// ---------------------------------------------------------------------------
// Cached disk inspection for Device panel (eliminates per-frame filesystem I/O)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
struct WifiInspectorDraft {
    scope_key: String,
    source: crate::wifi_config::WifiSourceMode,
    ssid: String,
    bssid: String,
    device_mac: String,
    rssi_dbm: i16,
    channel: u16,
    security: crate::wifi_config::WifiSecurity,
    state: crate::wifi_config::WifiConnectionState,
    ipv4: String,
    gateway: String,
    dns: String,
    dirty: bool,
    errors: Vec<(String, String)>,
}

#[cfg(target_os = "macos")]
impl WifiInspectorDraft {
    fn load_from(&mut self, scope_key: String, cfg: &crate::wifi_config::WifiConfig) {
        self.scope_key = scope_key;
        self.source = cfg.source;
        self.ssid = cfg.ssid.clone();
        self.bssid = cfg.bssid.clone();
        self.device_mac = cfg.device_mac.clone().unwrap_or_default();
        self.rssi_dbm = cfg.rssi_dbm;
        self.channel = cfg.channel;
        self.security = cfg.security;
        self.state = cfg.state;
        self.ipv4 = cfg.ipv4.clone().unwrap_or_default();
        self.gateway = cfg.gateway.clone().unwrap_or_default();
        self.dns = cfg.dns.clone().unwrap_or_default();
        self.dirty = false;
        self.errors.clear();
    }

    fn to_config(&self) -> crate::wifi_config::WifiConfig {
        let opt = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        };
        crate::wifi_config::WifiConfig {
            source: self.source,
            ssid: self.ssid.clone(),
            bssid: self.bssid.trim().to_owned(),
            device_mac: opt(&self.device_mac),
            rssi_dbm: self.rssi_dbm,
            channel: self.channel,
            security: self.security,
            state: self.state,
            ipv4: opt(&self.ipv4),
            gateway: opt(&self.gateway),
            dns: opt(&self.dns),
        }
    }

    fn field_error(&self, field: &str) -> Option<&str> {
        self.errors
            .iter()
            .find(|(f, _)| f == field)
            .map(|(_, m)| m.as_str())
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
struct LocationInspectorDraft {
    scope_key: String,
    mode: crate::location_config::LocationMode,
    source: crate::location_config::LocationSource,
    signal_lost: bool,
    latitude: String,
    longitude: String,
    altitude: String,
    horizontal_accuracy: String,
    vertical_accuracy: String,
    speed: String,
    course: String,
    gpx_path: String,
    gpx_name: Option<String>,
    gpx_points: Vec<crate::location_config::GpxPoint>,
    gpx_playing: bool,
    gpx_loop: bool,
    gpx_speed_multiplier: f64,
    gpx_interval_secs: f64,
    dirty: bool,
    error: Option<String>,
}

#[cfg(target_os = "macos")]
impl LocationInspectorDraft {
    fn load_from(&mut self, scope_key: String, cfg: &crate::location_config::LocationConfig) {
        self.scope_key = scope_key;
        self.mode = cfg.mode;
        self.source = cfg.source;
        self.signal_lost = cfg.signal_lost;
        self.latitude = format!("{:.5}", cfg.latitude);
        self.longitude = format!("{:.5}", cfg.longitude);
        self.altitude = format!("{:.1}", cfg.altitude);
        self.horizontal_accuracy = format!("{:.1}", cfg.horizontal_accuracy);
        self.vertical_accuracy = format!("{:.1}", cfg.vertical_accuracy);
        self.speed = format!("{:.1}", cfg.speed);
        self.course = format!("{:.1}", cfg.course);
        self.gpx_path = cfg.gpx_path.clone().unwrap_or_default();
        self.gpx_name = cfg.gpx_name.clone();
        self.gpx_points = cfg.gpx_points.clone();
        self.gpx_playing = cfg.gpx_playing;
        self.gpx_loop = cfg.gpx_loop;
        self.gpx_speed_multiplier = cfg.gpx_speed_multiplier;
        self.gpx_interval_secs = cfg.gpx_interval_secs;
        self.dirty = false;
        self.error = None;
    }

    fn build_config(&self, device: crate::pack::Device) -> Result<crate::location_config::LocationConfig, String> {
        let parse_f = |label: &str, raw: &str| -> Result<f64, String> {
            raw.trim()
                .parse::<f64>()
                .map_err(|_| format!("{label}: expected a valid number (got {:?})", raw.trim()))
        };
        let cfg = crate::location_config::LocationConfig {
            mode: self.mode,
            source: self.source,
            signal_lost: self.signal_lost,
            latitude: parse_f("Latitude", &self.latitude)?,
            longitude: parse_f("Longitude", &self.longitude)?,
            altitude: parse_f("Altitude", &self.altitude)?,
            horizontal_accuracy: parse_f("H-Accuracy", &self.horizontal_accuracy)?,
            vertical_accuracy: parse_f("V-Accuracy", &self.vertical_accuracy)?,
            speed: parse_f("Speed", &self.speed)?,
            course: parse_f("Course", &self.course)?,
            gpx_path: (!self.gpx_path.trim().is_empty()).then(|| self.gpx_path.trim().to_owned()),
            gpx_name: self.gpx_name.clone(),
            gpx_points: self.gpx_points.clone(),
            gpx_playing: self.gpx_playing,
            gpx_loop: self.gpx_loop,
            gpx_speed_multiplier: self.gpx_speed_multiplier,
            gpx_interval_secs: self.gpx_interval_secs,
        };
        cfg.validate_for_device(device).map_err(|e| e.to_string())?;
        Ok(cfg)
    }
}

#[cfg(target_os = "macos")]
fn draw_location_map_picker(
    ui: &mut egui::Ui,
    lat: &mut String,
    lon: &mut String,
    gpx_points: &[crate::location_config::GpxPoint],
    gpx_active_idx: Option<usize>,
) -> bool {
    let width = ui.available_width().clamp(180.0, 260.0);
    let height = (width * 0.50).clamp(92.0, 128.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Ocean backdrop + border
    painter.rect_filled(rect, 6.0, Color32::from_rgb(18, 28, 42));
    painter.rect_stroke(
        rect,
        6.0,
        egui::Stroke::new(1.0_f32, theme::HAIRLINE_STRONG),
        egui::StrokeKind::Inside,
    );

    let project = |la: f64, lo: f64| -> egui::Pos2 {
        let nx = ((lo.clamp(-180.0, 180.0) + 180.0) / 360.0) as f32;
        let ny = ((90.0 - la.clamp(-90.0, 90.0)) / 180.0) as f32;
        egui::pos2(rect.left() + nx * rect.width(), rect.top() + ny * rect.height())
    };

    // Subtle graticule lines
    let grid = Color32::from_rgba_unmultiplied(120, 150, 185, 34);
    for deg_lat in [-60.0, -30.0, 0.0, 30.0, 60.0] {
        let y = project(deg_lat, 0.0).y;
        painter.line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)], egui::Stroke::new(0.75_f32, grid));
    }
    for deg_lon in [-120.0, -60.0, 0.0, 60.0, 120.0] {
        let x = project(0.0, deg_lon).x;
        painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], egui::Stroke::new(0.75_f32, grid));
    }

    // Stylized offline landmass silhouettes (no external tile fetch)
    let land = Color32::from_rgb(42, 62, 58);
    let land_stroke = egui::Stroke::new(0.75_f32, Color32::from_rgb(66, 94, 86));
    let continents: &[&[(f64, f64)]] = &[
        // North America
        &[(68.0, -162.0), (62.0, -135.0), (52.0, -130.0), (32.0, -118.0), (16.0, -92.0), (25.0, -80.0), (45.0, -62.0), (62.0, -76.0), (70.0, -125.0)],
        // South America
        &[(10.0, -75.0), (4.0, -52.0), (-6.0, -35.0), (-24.0, -44.0), (-54.0, -68.0), (-40.0, -73.0), (-15.0, -76.0), (2.0, -80.0)],
        // Europe + Asia
        &[(36.0, -9.0), (52.0, -5.0), (68.0, 16.0), (71.0, 70.0), (66.0, 170.0), (40.0, 142.0), (22.0, 120.0), (8.0, 102.0), (10.0, 76.0), (24.0, 56.0), (30.0, 34.0), (38.0, 22.0)],
        // Africa
        &[(35.0, -6.0), (31.0, 32.0), (12.0, 50.0), (-34.0, 20.0), (-20.0, 12.0), (5.0, -10.0), (20.0, -17.0)],
        // Australia
        &[(-12.0, 130.0), (-16.0, 146.0), (-37.0, 150.0), (-35.0, 115.0), (-20.0, 114.0)],
    ];
    for poly in continents {
        let pts: Vec<egui::Pos2> = poly.iter().map(|&(la, lo)| project(la, lo)).collect();
        painter.add(egui::Shape::convex_polygon(pts, land, land_stroke));
    }

    // GPX route polyline preview (if loaded)
    if gpx_points.len() >= 2 {
        let step = (gpx_points.len() / 200).max(1);
        let route_pts: Vec<egui::Pos2> = gpx_points
            .iter()
            .step_by(step)
            .map(|p| project(p.latitude, p.longitude))
            .collect();
        painter.add(egui::Shape::line(
            route_pts,
            egui::Stroke::new(1.8_f32, Color32::from_rgb(80, 195, 255)),
        ));
    }

    // Active pin (either active GPX point or fixed coordinate)
    let active_coords = gpx_active_idx
        .and_then(|idx| gpx_points.get(idx))
        .map(|p| (p.latitude, p.longitude))
        .or_else(|| {
            let la = lat.trim().parse::<f64>().ok()?;
            let lo = lon.trim().parse::<f64>().ok()?;
            (la.is_finite() && lo.is_finite()).then_some((la, lo))
        });

    if let Some((la, lo)) = active_coords {
        let p = project(la, lo);
        painter.circle_filled(p, 5.5, Color32::from_rgba_unmultiplied(64, 156, 255, 70));
        painter.circle_filled(p, 3.0, theme::ACCENT);
        painter.circle_stroke(p, 3.0, egui::Stroke::new(1.0_f32, Color32::WHITE));
    }

    let mut picked = false;
    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let nx = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
        let ny = ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0) as f64;
        let new_lon = nx * 360.0 - 180.0;
        let new_lat = 90.0 - ny * 180.0;
        *lat = format!("{new_lat:.5}");
        *lon = format!("{new_lon:.5}");
        picked = true;
    }
    picked
}

#[derive(Default)]
struct DeviceInspectorCache {
    key: String,
    refreshed_at: Option<Instant>,
    volume_exists: bool,
    volume_mb: f64,
    has_system: bool,
    has_ipsw: bool,
    cydia_source: Option<Result<std::path::PathBuf, String>>,
    donor_identity: Option<Result<(String, Option<String>, Vec<String>), String>>,
    donor_records: Option<(bool, Option<(Color32, String)>)>,
    resolved_sim: Option<crate::modem_usb::ResolvedSim>,
    #[cfg(target_os = "macos")]
    wifi_draft: WifiInspectorDraft,
    #[cfg(target_os = "macos")]
    location_draft: LocationInspectorDraft,
    #[cfg(all(unix, target_os = "macos"))]
    discovered_instances: Vec<crate::instances::DiscoveredInstance>,
    #[cfg(all(unix, target_os = "macos"))]
    active_volume_lock_owner: Option<String>,
    #[cfg(all(unix, target_os = "macos"))]
    last_clone_notice: Option<String>,
}

#[cfg(target_os = "macos")]
impl DeviceInspectorCache {
    fn invalidate(&mut self) {
        self.refreshed_at = None;
    }

    fn refresh_if_needed(&mut self, paths: &Paths, active_profile: Option<&crate::profiles::Profile>) {
        let storage_str = paths
            .storage_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let profile_id = active_profile.map(|p| p.id.as_str()).unwrap_or("");
        let device = paths.release.device;
        let bb_cfg = paths.baseband_config_for(device);
        let bb_on = paths.baseband_enabled();
        let virtual_mode = paths.activation_mode() == crate::settings::ActivationMode::VirtualHactivate;
        let key = format!(
            "{}:{}:{}:{:?}:{}:{}",
            paths.release.fingerprint(),
            storage_str,
            profile_id,
            bb_cfg,
            bb_on,
            virtual_mode
        );
        let stale = self.key != key
            || self
                .refreshed_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if !stale {
            return;
        }
        self.key = key;
        self.refreshed_at = Some(Instant::now());

        let volume = paths.data_volume().filter(|path| path.is_file());
        self.volume_exists = volume.is_some();
        self.volume_mb = volume
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map_or(0.0, |meta| meta.len() as f64 / 1e6);

        if let Some(storage) = paths.storage_dir() {
            self.has_system = paths.release.has_system_image(&storage);
            self.has_ipsw = paths.release.has_cached_ipsw(&storage);
            #[cfg(all(unix, target_os = "macos"))]
            {
                self.discovered_instances = crate::instances::list_instances(&storage);
            }
        } else {
            self.has_system = false;
            self.has_ipsw = false;
            #[cfg(all(unix, target_os = "macos"))]
            {
                self.discovered_instances.clear();
            }
        }
        #[cfg(all(unix, target_os = "macos"))]
        {
            self.active_volume_lock_owner = paths
                .active_volume_dir()
                .as_deref()
                .and_then(crate::pack::user_volume::UserVolume::active_lock_owner);
        }
        self.cydia_source = Some(
            crate::dev_overlay::resolve_source_dir_for(
                paths.dev_overlay.source_dir.as_deref(),
                false,
                true,
            )
            .map_err(|e| format!("{e:#}")),
        );

        self.donor_identity = None;
        self.donor_records = None;
        if let (Some(dir), Some(profile)) = (paths.config_dir.as_deref(), active_profile)
            && profile.kind == crate::profiles::ProfileKind::Donor
        {
            if let Ok(id_path) = crate::profiles::identity_path(dir, &profile.id) {
                self.donor_identity = Some(match crate::donor::identity(&id_path) {
                    Ok(id) => Ok((id.serial, id.udid, id.missing.into_iter().map(str::to_owned).collect())),
                    Err(err) => Err(format!("{err:#}")),
                });
            }
            let managed = crate::profiles::existing_records_dir(dir, &profile.id).ok().flatten();
            let status = managed.as_deref().map(|rec_path| {
                match crate::pack::activation_prefix(rec_path)
                    .and_then(|_| crate::donor::records(rec_path, profile.udid.as_deref()))
                {
                    Ok(crate::donor::Records::Matching(count)) => (theme::LIVE, format!("Matches device · {count}")),
                    Ok(crate::donor::Records::Foreign) => (theme::DANGER, "Belongs to another device".to_owned()),
                    Ok(crate::donor::Records::Unverified) => (theme::WARN, "Cannot verify device ownership".to_owned()),
                    Ok(crate::donor::Records::Missing) => (theme::DANGER, "No activation record found".to_owned()),
                    Err(error) => (theme::DANGER, format!("{error:#}")),
                }
            });
            self.donor_records = Some((managed.is_some(), status));
        }
        self.resolved_sim = if device.has_baseband() {
            let records = paths.activation_records().filter(|_| !virtual_mode);
            let launch_has_card = crate::modem_mdm9615::launch_has_card(
                device,
                virtual_mode,
                paths.activation_records().is_some(),
                bb_on,
            );
            Some(crate::modem_usb::resolve_sim_for_baseband(
                launch_has_card,
                records.as_deref(),
                &bb_cfg,
            ))
        } else {
            None
        };
    }
}

struct Desktop {
    texture: Option<egui::TextureHandle>,
    grayscale_texture: Option<egui::TextureHandle>,
    grayscale_frame_seq: u64,
    last_frame: u64,
    touch: Option<(f32, f32)>,
    uploaded_pixels: Option<Arc<[u8]>>,
    display_percent: f32,
    display_fit: bool,
    splitter: DisplaySplitter,
    traced_viewport: Option<[i32; 7]>,
    graphics: Box<dyn mq::RenderingBackend>,
    ui: egui_miniquad::EguiMq,
    paths: Paths,
    guest: String,
    jit: bool,
    limit: u64,
    session: SessionController,
    input: crate::input::Input,
    screen: crate::display::Monitor,
    log: ConsoleLog,
    status: String,
    started: Instant,
    smoke: bool,
    show_console: bool,
    device_panel: bool,
    confirm_erase: bool,
    #[cfg(target_os = "macos")]
    precompile: Option<PrecompileJob>,
    #[cfg(target_os = "macos")]
    cache_status: Option<(String, crate::startup::DiskCacheStatus)>,
    #[cfg(target_os = "macos")]
    profile_panel: ProfilePanelState,
    #[cfg(target_os = "macos")]
    inspector_cache: DeviceInspectorCache,
}

#[cfg(target_os = "macos")]
enum PendingImportSource {
    LocalFiles {
        device: crate::pack::Device,
        identity_src: std::path::PathBuf,
        records_src: Option<std::path::PathBuf>,
    },
    UsbExport(crate::device_export::PendingUsbExport),
}

#[cfg(target_os = "macos")]
struct PendingDonorImport {
    inspection: crate::profiles::ImportInspection,
    source: PendingImportSource,
    reuse_target_id: Option<String>,
    new_env_name: String,
}

#[cfg(target_os = "macos")]
impl PendingDonorImport {
    fn from_usb_export(pending: crate::device_export::PendingUsbExport) -> Self {
        let inspection = pending.inspection.clone();
        let reuse_target_id = inspection.matching_environments.first().map(|e| e.profile.id.clone());
        let new_env_name = format!(
            "{} Donor Env {}",
            pending.device.display_name(),
            inspection.matching_environments.len() + 1
        );
        Self {
            inspection,
            source: PendingImportSource::UsbExport(pending),
            reuse_target_id,
            new_env_name,
        }
    }

    fn is_usb_export(&self) -> bool {
        matches!(self.source, PendingImportSource::UsbExport(_))
    }

    fn cancel(self) {
        if let PendingImportSource::UsbExport(pending) = self.source {
            crate::device_export::cancel_pending_usb_export(pending);
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct ProfilePanelState {
    cached_device: Option<crate::pack::Device>,
    cached_storage: Option<std::path::PathBuf>,
    profiles: Vec<crate::profiles::Profile>,
    groups: Vec<crate::profiles::IdentityGroup>,
    expanded_groups: std::collections::BTreeSet<String>,
    virtual_identity: Option<(String, Result<crate::donor::VirtualIdentity, String>)>,
    editing_name: Option<(String, String)>,
    new_env_for: Option<(String, String)>,
    confirm_delete: Option<String>,
    import_open: bool,
    import_name: String,
    import_identity: Option<std::path::PathBuf>,
    import_records: Option<std::path::PathBuf>,
    pending_import: Option<PendingDonorImport>,
    export_devices: Vec<crate::device_export::UsbDevice>,
    export_selected: Option<String>,
    export_password: String,
    export_status: String,
    export_job: Option<Receiver<ExportEvent>>,
    dfu_guide: Option<DfuGuide>,
    telephony_target: String,
    telephony_sms_text: String,
    telephony_feedback: String,
}

#[cfg(target_os = "macos")]
impl ProfilePanelState {
    fn invalidate(&mut self) {
        self.cached_device = None;
        self.cached_storage = None;
        self.virtual_identity = None;
    }
    fn clear_pending_import(&mut self) {
        if let Some(pending) = self.pending_import.take() {
            pending.cancel();
        }
    }
    fn ensure_loaded(
        &mut self,
        config_dir: &std::path::Path,
        storage_dir: Option<&std::path::Path>,
        device: crate::pack::Device,
        active_id: &str,
    ) {
        let storage_owned = storage_dir.map(std::path::Path::to_path_buf);
        if self.cached_device == Some(device) && self.cached_storage == storage_owned {
            return;
        }
        let device_changed = self.cached_device.is_some() && self.cached_device != Some(device);
        self.profiles = crate::profiles::list(config_dir, device).unwrap_or_default();
        self.groups = crate::profiles::group_profiles(config_dir, storage_dir, device).unwrap_or_default();
        for group in &self.groups {
            if group.contains(active_id) || group.environments.len() > 1 {
                self.expanded_groups.insert(group.stable_id());
            }
        }
        if self.export_password.is_empty() {
            self.export_password = "alpine".into();
        }
        self.cached_device = Some(device);
        self.cached_storage = storage_owned;
        self.virtual_identity = None;
        if device_changed {
            self.confirm_delete = None;
            self.editing_name = None;
            self.new_env_for = None;
            self.clear_pending_import();
        }
    }
}

#[cfg(target_os = "macos")]
struct DfuGuide {
    step: u8,
    deadline: Instant,
    found_dfu: bool,
    failed: bool,
    rx: Receiver<Vec<crate::device_export::UsbDevice>>,
    stop: Arc<AtomicBool>,
}

#[cfg(target_os = "macos")]
enum ExportEvent {
    Progress(String),
    Done(Result<crate::device_export::ExportImportResult, String>),
}

#[cfg(target_os = "macos")]
struct PrecompileJob {
    rx: Receiver<Result<crate::aot::Summary, String>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<crate::aot::Progress>,
}

#[cfg(target_os = "macos")]
enum CacheAction {
    None,
    Start,
    Cancel,
}

#[derive(Default)]
struct DisplaySplitter {
    edge: Option<egui::Rect>,
    drag: Option<(f32, f32)>,
}

impl DisplaySplitter {
    fn begin(&mut self, pos: egui::Pos2, percent: f32) -> bool {
        if self.edge.is_some_and(|rect| rect.contains(pos)) {
            self.drag = Some((pos.x, percent));
        }
        self.drag.is_some()
    }

    fn percent_at(&self, x: f32, screen: ScreenSize) -> Option<f32> {
        self.drag.map(|(origin, percent)| {
            percent + (x - origin) * 100. / screen.width as f32
        })
    }
}

#[derive(Clone, Copy)]
enum DisplayZoomChoice {
    Fit,
    Percent(f32),
}

fn fit_display_percent(
    screen: ScreenSize,
    available: egui::Vec2,
    stage_margin: Margin,
    reserve_right: f32,
) -> f32 {
    // Account for the stage padding and the 1px outside bezel stroke on top/bottom.
    let usable_h = (available.y - stage_margin.sum().y - 2.0).max(160.0);
    let usable_w = (available.x - stage_margin.sum().x - reserve_right).max(160.0);
    let fitted_w = usable_w
        .min(usable_h * screen.width as f32 / screen.height as f32)
        .max(160.0);
    (100.0 * fitted_w / screen.width as f32).clamp(25.0, 200.0)
}

const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
const RELAUNCH_GUARD_WINDOW: Duration = Duration::from_millis(450);
const STOPPING_DIM_DURATION_SECS: f32 = 0.25;
const STOPPING_DIM_MAX_ALPHA: f32 = 0.58;

enum Event {
    Text(String),
    Stage(ShutdownStage),
    Finished(Result<RunOutcome, String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionErrorKind {
    AbnormalExit { during_stop: bool },
    StopTimeout { worker_alive: bool },
    Unknown { worker_alive: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionState {
    Idle,
    Running {
        started_at: Instant,
    },
    Stopping {
        requested_at: Instant,
        stage: ShutdownStage,
        restart_after: bool,
    },
    Stopped {
        stopped_at: Instant,
        exit_code: Option<u32>,
    },
    Error {
        kind: SessionErrorKind,
        reason: String,
        occurred_at: Instant,
        last_stage: Option<ShutdownStage>,
    },
}

struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
        request_redraw();
    }
}

struct WorkerTracker {
    alive: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    ticker_stop: Option<Arc<AtomicBool>>,
}

impl WorkerTracker {
    fn from_thread(alive: Arc<AtomicBool>, handle: thread::JoinHandle<()>) -> Self {
        Self {
            alive,
            handle: Some(handle),
            ticker_stop: None,
        }
    }

    #[cfg(test)]
    fn mock(alive: Arc<AtomicBool>) -> Self {
        Self {
            alive,
            handle: None,
            ticker_stop: None,
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) || self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    fn start_stopping_ticker(&mut self) {
        if self.ticker_stop.is_some() {
            return;
        }
        let alive = self.alive.clone();
        let stop_ticker = Arc::new(AtomicBool::new(false));
        let stop_flag = stop_ticker.clone();
        let _ = thread::Builder::new()
            .name("alumina-stop-tick".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) && alive.load(Ordering::Acquire) {
                    request_redraw();
                    thread::sleep(Duration::from_millis(80));
                }
                request_redraw();
            });
        self.ticker_stop = Some(stop_ticker);
    }

    fn reap(mut self) {
        if let Some(flag) = self.ticker_stop.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(handle) = self.handle.take()
            && handle.is_finished()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkerTracker {
    fn drop(&mut self) {
        if let Some(flag) = self.ticker_stop.take() {
            flag.store(true, Ordering::Release);
        }
    }
}

struct PollResult {
    finalized: bool,
    outcome: Option<Result<RunOutcome, String>>,
    needs_redraw: bool,
}

struct SessionController {
    state: SessionState,
    stop: Arc<AtomicBool>,
    messages: Option<Receiver<Event>>,
    worker: Option<WorkerTracker>,
    pending_outcome: Option<Result<RunOutcome, String>>,
    stop_timeout: Duration,
    relaunch_guard: Duration,
    last_stop_click_at: Option<Instant>,
    stop_signal_count: u64,
    quit_after_stop: bool,
    restart_after_stop: bool,
}

impl Default for SessionController {
    fn default() -> Self {
        Self::new(DEFAULT_STOP_TIMEOUT, RELAUNCH_GUARD_WINDOW)
    }
}

impl SessionController {
    fn new(stop_timeout: Duration, relaunch_guard: Duration) -> Self {
        Self {
            state: SessionState::Idle,
            stop: Arc::new(AtomicBool::new(false)),
            messages: None,
            worker: None,
            pending_outcome: None,
            stop_timeout,
            relaunch_guard,
            last_stop_click_at: None,
            stop_signal_count: 0,
            quit_after_stop: false,
            restart_after_stop: false,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.state, SessionState::Running { .. })
    }

    fn is_stopping(&self) -> bool {
        matches!(self.state, SessionState::Stopping { .. })
    }

    fn is_stopped(&self) -> bool {
        matches!(self.state, SessionState::Stopped { .. })
    }

    fn worker_alive(&self) -> bool {
        self.worker.as_ref().is_some_and(WorkerTracker::is_alive)
    }

    /// True whenever an instance is running, shutting down, or its previous worker thread is still alive.
    fn is_busy(&self) -> bool {
        self.is_running() || self.is_stopping() || self.worker_alive() || self.messages.is_some()
    }

    /// Guest touch/pointer/keyboard/hardware-key input is strictly restricted to Running.
    fn accepts_guest_input(&self) -> bool {
        self.is_running()
    }

    fn in_relaunch_guard(&self, now: Instant) -> bool {
        self.last_stop_click_at
            .is_some_and(|t| now.saturating_duration_since(t) < self.relaunch_guard)
    }

    fn can_launch_at(&self, now: Instant, external_busy: bool) -> bool {
        !external_busy && !self.is_busy() && !self.in_relaunch_guard(now)
    }

    /// Continuous repainting is only needed for active lifecycle transitions
    /// (stopping fade/timeout, relaunch guard countdown, or post-running worker
    /// liveness tracking). Normal `Running` stays event-driven via `request_redraw()`.
    fn needs_continuous_repaint(&self, now: Instant) -> bool {
        self.is_stopping()
            || self.in_relaunch_guard(now)
            || (!self.is_running() && self.worker_alive())
    }

    fn show_grayscale_frame(&self) -> bool {
        matches!(self.state, SessionState::Stopped { .. } | SessionState::Error { .. })
    }

    fn current_stage(&self) -> Option<ShutdownStage> {
        match &self.state {
            SessionState::Stopping { stage, .. } => Some(stage.clone()),
            SessionState::Error { last_stage, .. } => last_stage.clone(),
            _ => None,
        }
    }

    fn begin_session(
        &mut self,
        now: Instant,
        rx: Receiver<Event>,
        stop: Arc<AtomicBool>,
        worker: WorkerTracker,
    ) -> bool {
        if self.is_busy() {
            return false;
        }
        self.messages = Some(rx);
        self.stop = stop;
        self.worker = Some(worker);
        self.pending_outcome = None;
        self.restart_after_stop = false;
        self.last_stop_click_at = None;
        self.state = SessionState::Running { started_at: now };
        true
    }

    /// Single-click Stop / Restart request. Idempotent: duplicate calls while Stopping/Stopped/Error are ignored.
    fn request_stop(&mut self, now: Instant, restart_after: bool, spawn_ticker: bool) -> bool {
        if !self.is_running() {
            return false;
        }
        self.stop.store(true, Ordering::Release);
        self.stop_signal_count += 1;
        self.restart_after_stop = restart_after;
        if !restart_after {
            self.last_stop_click_at = Some(now);
        }
        self.state = SessionState::Stopping {
            requested_at: now,
            stage: ShutdownStage::StoppingGuest,
            restart_after,
        };
        if spawn_ticker && let Some(worker) = &mut self.worker {
            worker.start_stopping_ticker();
        }
        true
    }

    fn continue_waiting(&mut self, now: Instant, spawn_ticker: bool) -> bool {
        if let SessionState::Error {
            kind: SessionErrorKind::StopTimeout { worker_alive: true },
            last_stage,
            ..
        } = &self.state
        {
            let stage = last_stage.clone().unwrap_or(ShutdownStage::StoppingGuest);
            self.state = SessionState::Stopping {
                requested_at: now,
                stage,
                restart_after: self.restart_after_stop,
            };
            if spawn_ticker && let Some(worker) = &mut self.worker {
                worker.start_stopping_ticker();
            }
            return true;
        }
        false
    }

    fn poll(&mut self, now: Instant, smoke: bool, log: &mut ConsoleLog, spawn_ticker: bool) -> PollResult {
        let mut finalized = false;
        let mut final_outcome: Option<Result<RunOutcome, String>> = None;
        let mut needs_redraw = false;

        // Reflect external stop requests (e.g. control socket) immediately in the UI state.
        if self.is_running() && self.stop.load(Ordering::Acquire) {
            self.state = SessionState::Stopping {
                requested_at: now,
                stage: ShutdownStage::StoppingGuest,
                restart_after: self.restart_after_stop,
            };
            if spawn_ticker && let Some(worker) = &mut self.worker {
                worker.start_stopping_ticker();
            }
            needs_redraw = true;
        }

        let mut channel_disconnected = false;
        if let Some(rx) = &self.messages {
            loop {
                match rx.try_recv() {
                    Ok(Event::Text(s)) => {
                        log.append(&s);
                        needs_redraw = true;
                    }
                    Ok(Event::Stage(stage)) => {
                        match &mut self.state {
                            SessionState::Running { .. } => {
                                self.state = SessionState::Stopping {
                                    requested_at: now,
                                    stage,
                                    restart_after: self.restart_after_stop,
                                };
                                if spawn_ticker && let Some(worker) = &mut self.worker {
                                    worker.start_stopping_ticker();
                                }
                            }
                            SessionState::Stopping { stage: cur, .. } => {
                                *cur = stage;
                            }
                            SessionState::Error {
                                kind: SessionErrorKind::StopTimeout { .. },
                                last_stage,
                                ..
                            } => {
                                *last_stage = Some(stage);
                            }
                            _ => {}
                        }
                        needs_redraw = true;
                    }
                    Ok(Event::Finished(res)) => {
                        if let Err(e) = &res {
                            log.append(e);
                        }
                        self.pending_outcome = Some(res);
                        needs_redraw = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        channel_disconnected = true;
                        break;
                    }
                }
            }
        }

        let alive = self.worker_alive();
        if !alive && let Some(worker) = self.worker.take() {
            worker.reap();
        }

        if let Some(outcome) = self.pending_outcome.take() {
            if alive {
                // Keep waiting until the worker thread actually exits so we never claim Stopped prematurely.
                self.pending_outcome = Some(outcome);
                needs_redraw = true;
            } else {
                self.messages = None;
                let during_stop = matches!(
                    self.state,
                    SessionState::Stopping { .. }
                        | SessionState::Error {
                            kind: SessionErrorKind::StopTimeout { .. },
                            ..
                        }
                ) || self.stop.load(Ordering::Acquire);
                let last_stage = self.current_stage();
                match &outcome {
                    Ok(RunOutcome::Stopped) => {
                        self.state = SessionState::Stopped {
                            stopped_at: now,
                            exit_code: None,
                        };
                    }
                    Ok(RunOutcome::Exited(code)) if *code == 0 || smoke => {
                        self.state = SessionState::Stopped {
                            stopped_at: now,
                            exit_code: Some(*code),
                        };
                    }
                    Ok(RunOutcome::Exited(code)) => {
                        self.restart_after_stop = false;
                        self.state = SessionState::Error {
                            kind: SessionErrorKind::AbnormalExit { during_stop },
                            reason: format!("Guest exited unexpectedly with status {code}"),
                            occurred_at: now,
                            last_stage,
                        };
                    }
                    Err(err) => {
                        self.restart_after_stop = false;
                        self.state = SessionState::Error {
                            kind: SessionErrorKind::AbnormalExit { during_stop },
                            reason: err.clone(),
                            occurred_at: now,
                            last_stage,
                        };
                    }
                }
                finalized = true;
                final_outcome = Some(outcome);
                needs_redraw = true;
            }
        } else if channel_disconnected {
            self.messages = None;
            self.restart_after_stop = false;
            let last_stage = self.current_stage();
            let reason = if alive {
                "Runtime event channel closed unexpectedly while worker is still running".to_owned()
            } else {
                "Runtime exited without reporting final status (status unknown)".to_owned()
            };
            self.state = SessionState::Error {
                kind: SessionErrorKind::Unknown { worker_alive: alive },
                reason,
                occurred_at: now,
                last_stage,
            };
            if !alive {
                finalized = true;
            }
            needs_redraw = true;
        } else {
            // Check stop timeout & keep worker_alive synchronized for timeout/unknown states.
            if let SessionState::Stopping { requested_at, stage, .. } = &self.state {
                if now.saturating_duration_since(*requested_at) >= self.stop_timeout {
                    let stage_clone = stage.clone();
                    let secs = self.stop_timeout.as_secs();
                    let reason = if secs > 0 {
                        format!("Stop timed out after {secs}s ({})", stage_clone.short_label())
                    } else {
                        format!("Stop timed out ({})", stage_clone.short_label())
                    };
                    self.restart_after_stop = false;
                    self.state = SessionState::Error {
                        kind: SessionErrorKind::StopTimeout { worker_alive: alive },
                        reason,
                        occurred_at: now,
                        last_stage: Some(stage_clone),
                    };
                    needs_redraw = true;
                } else {
                    needs_redraw = true;
                }
            } else if let SessionState::Error {
                kind: SessionErrorKind::StopTimeout { worker_alive } | SessionErrorKind::Unknown { worker_alive },
                ..
            } = &mut self.state
            {
                if *worker_alive && !alive {
                    *worker_alive = false;
                    finalized = true;
                    needs_redraw = true;
                } else if *worker_alive {
                    needs_redraw = true;
                }
            } else if self.in_relaunch_guard(now) {
                needs_redraw = true;
            }
        }

        PollResult {
            finalized,
            outcome: final_outcome,
            needs_redraw,
        }
    }

    fn stopping_dim_alpha(&self, now: Instant) -> f32 {
        match &self.state {
            SessionState::Stopping { requested_at, .. } => {
                let elapsed = now.saturating_duration_since(*requested_at).as_secs_f32();
                let t = (elapsed / STOPPING_DIM_DURATION_SECS).clamp(0.0, 1.0);
                STOPPING_DIM_MAX_ALPHA * theme::ease_smooth_out(t)
            }
            _ => 0.0,
        }
    }

    fn status_dot_color(&self, precompiling: bool, notice_is_error: bool) -> Color32 {
        match &self.state {
            SessionState::Running { .. } => theme::LIVE,
            SessionState::Stopping { .. } => theme::WARN,
            SessionState::Error {
                kind: SessionErrorKind::StopTimeout { .. },
                ..
            } => theme::WARN,
            SessionState::Error { .. } => theme::DANGER,
            SessionState::Idle | SessionState::Stopped { .. } => {
                if precompiling {
                    theme::WARN
                } else if notice_is_error {
                    theme::DANGER
                } else {
                    theme::TEXT_MUTED
                }
            }
        }
    }

    fn status_bar_text(&self, now: Instant, notice: &str) -> String {
        match &self.state {
            SessionState::Idle => {
                if notice.is_empty() {
                    "Ready".to_owned()
                } else {
                    notice.to_owned()
                }
            }
            SessionState::Running { .. } => "Running".to_owned(),
            SessionState::Stopping {
                requested_at,
                stage,
                restart_after,
            } => {
                let secs = now.saturating_duration_since(*requested_at).as_secs_f32();
                let verb = if *restart_after { "Restarting" } else { "Stopping" };
                format!("{verb} · {} ({secs:.1}s)", stage.detail_label())
            }
            SessionState::Stopped { exit_code, .. } => {
                if let Some(code) = exit_code {
                    format!("Exited · {code}")
                } else {
                    "Stopped".to_owned()
                }
            }
            SessionState::Error { kind, reason, .. } => {
                let prefix = match kind {
                    SessionErrorKind::AbnormalExit { during_stop: true } => "Error · Stop failed",
                    SessionErrorKind::AbnormalExit { during_stop: false } => "Error · Abnormal exit",
                    SessionErrorKind::StopTimeout { worker_alive: true } => {
                        "Error · Stop timed out (instance still running)"
                    }
                    SessionErrorKind::StopTimeout { worker_alive: false } => {
                        "Error · Stop timed out (exited)"
                    }
                    SessionErrorKind::Unknown { worker_alive: true } => {
                        "Error · Status unknown (instance still running)"
                    }
                    SessionErrorKind::Unknown { worker_alive: false } => "Error · Status unknown",
                };
                let brief = truncate_single_line(reason, 68);
                if matches!(
                    kind,
                    SessionErrorKind::StopTimeout { .. } | SessionErrorKind::Unknown { .. }
                ) {
                    prefix.to_owned()
                } else {
                    format!("{prefix}: {brief}")
                }
            }
        }
    }

    fn status_tooltip(&self, default_tip: &str) -> String {
        match &self.state {
            SessionState::Error { reason, .. } => format!("{reason}\n{default_tip}"),
            SessionState::Stopping { stage, .. } => format!("{}\n{default_tip}", stage.detail_label()),
            _ => default_tip.to_owned(),
        }
    }
}

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let first = s.lines().next().unwrap_or(s).trim();
    if first.chars().count() <= max_chars {
        first.to_owned()
    } else {
        let mut out: String = first.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn rgba_to_grayscale(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let luma = ((77u32 * u32::from(px[0])
            + 150u32 * u32::from(px[1])
            + 29u32 * u32::from(px[2])
            + 128)
            >> 8) as u8;
        out.extend_from_slice(&[luma, luma, luma, px[3]]);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionUiAction {
    None,
    Run,
    Stop,
    Restart,
    KeepWaiting,
}

fn toolbar_status_pill(
    ui: &mut egui::Ui,
    show_spinner: bool,
    label: &str,
    fill: Color32,
    stroke: Color32,
    text_color: Color32,
) -> egui::Response {
    let font = FontId::new(12.0, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, text_color);
    let pad_x = 10.0;
    let spin_w = if show_spinner { 14.0 } else { 0.0 };
    let spin_gap = if show_spinner { 6.0 } else { 0.0 };
    let width = (pad_x * 2.0 + spin_w + spin_gap + galley.size().x).ceil();
    let height = 28.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, theme::RADIUS_CONTROL, fill);
        ui.painter().rect_stroke(
            rect,
            theme::RADIUS_CONTROL,
            Stroke::new(1.0_f32, stroke),
            StrokeKind::Inside,
        );
        let mut x = rect.min.x + pad_x;
        if show_spinner {
            let spin_rect = Rect::from_center_size(Pos2::new(x + spin_w * 0.5, rect.center().y), Vec2::splat(12.0));
            ui.put(spin_rect, egui::Spinner::new().size(12.0).color(text_color));
            x += spin_w + spin_gap;
        }
        let text_pos = Pos2::new(x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, text_color);
    }
    response
}

fn render_toolbar_power_zone(
    u: &mut egui::Ui,
    session: &SessionController,
    now: Instant,
) -> SessionUiAction {
    let mut action = SessionUiAction::None;
    match &session.state {
        SessionState::Running { .. } => {
            // Stop isolated at the far right edge with crimson danger semantics (single-click).
            if toolbar_button(u, "sess_stop", Some(Icon::Stop), "Stop", ButtonTone::Danger, None)
                .on_hover_text("Stop running guest and save data volume")
                .clicked()
            {
                action = SessionUiAction::Stop;
            }
            if toolbar_button(
                u,
                "sess_restart",
                Some(Icon::Restart),
                "Restart",
                ButtonTone::Secondary,
                None,
            )
            .on_hover_text("Stop and relaunch guest")
            .clicked()
            {
                action = SessionUiAction::Restart;
            }
            toolbar_divider(u);
        }
        SessionState::Stopping {
            requested_at,
            stage,
            restart_after,
        } => {
            let secs = now.saturating_duration_since(*requested_at).as_secs_f32();
            let text = if *restart_after {
                format!("Restarting · {}", stage.short_label())
            } else {
                stage.short_label()
            };
            toolbar_status_pill(
                u,
                true,
                &text,
                theme::WARN_BG,
                theme::WARN_STROKE,
                theme::WARN,
            )
            .on_hover_text(format!(
                "{} ({secs:.1}s elapsed)\nWaiting for clean shutdown before allowing relaunch.",
                stage.detail_label()
            ));
            toolbar_divider(u);
        }
        SessionState::Error { kind, reason, .. } => {
            match kind {
                SessionErrorKind::StopTimeout { worker_alive: true } => {
                    if toolbar_button(
                        u,
                        "sess_keep_waiting",
                        Some(Icon::Restart),
                        "Keep waiting",
                        ButtonTone::Secondary,
                        Some(theme::WARN),
                    )
                    .on_hover_text("Continue waiting for the active instance to finish saving and exit")
                    .clicked()
                    {
                        action = SessionUiAction::KeepWaiting;
                    }
                    toolbar_status_pill(
                        u,
                        false,
                        "Stop timed out",
                        theme::WARN_BG,
                        theme::WARN_STROKE,
                        theme::WARN,
                    )
                    .on_hover_text(format!(
                        "{reason}\nPrevious instance is still alive; launch is blocked to prevent duplicates."
                    ));
                    toolbar_divider(u);
                }
                SessionErrorKind::Unknown { worker_alive: true } => {
                    toolbar_status_pill(
                        u,
                        true,
                        "Status unknown · still running",
                        theme::DANGER_BG,
                        theme::DANGER_STROKE,
                        theme::DANGER,
                    )
                    .on_hover_text(format!(
                        "{reason}\nLaunch is disabled while the previous worker thread is still alive."
                    ));
                    toolbar_divider(u);
                }
                SessionErrorKind::AbnormalExit { during_stop } => {
                    let badge = if *during_stop { "Stop failed" } else { "Abnormal exit" };
                    toolbar_status_pill(
                        u,
                        false,
                        badge,
                        theme::DANGER_BG,
                        theme::DANGER_STROKE,
                        theme::DANGER,
                    )
                    .on_hover_text(reason);
                    toolbar_divider(u);
                }
                SessionErrorKind::StopTimeout { worker_alive: false }
                | SessionErrorKind::Unknown { worker_alive: false } => {
                    let badge = if matches!(kind, SessionErrorKind::StopTimeout { .. }) {
                        "Timed out (exited)"
                    } else {
                        "Status unknown"
                    };
                    toolbar_status_pill(
                        u,
                        false,
                        badge,
                        theme::DANGER_BG,
                        theme::DANGER_STROKE,
                        theme::DANGER,
                    )
                    .on_hover_text(reason);
                    toolbar_divider(u);
                }
            }
        }
        SessionState::Idle | SessionState::Stopped { .. } => {}
    }
    action
}

fn render_viewport_overlay(
    u: &mut egui::Ui,
    rect: Rect,
    session: &SessionController,
    now: Instant,
    external_busy: bool,
    idle_title: &str,
    screen: ScreenSize,
    has_frame: bool,
) -> SessionUiAction {
    let mut action = SessionUiAction::None;
    let card_w = (rect.width() - 32.0).clamp(180.0, 280.0);

    match &session.state {
        SessionState::Idle => {
            if !has_frame {
                let dims = format!("{} × {}", screen.width, screen.height);
                let painter = u.painter();
                let c = rect.center();
                painter.text(
                    Pos2::new(c.x, c.y - 12.0),
                    egui::Align2::CENTER_CENTER,
                    idle_title,
                    FontId::new(14.0, FontFamily::Proportional),
                    theme::TEXT_SECONDARY,
                );
                painter.text(
                    Pos2::new(c.x, c.y + 8.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{dims} · Press Run to boot"),
                    FontId::new(12.0, FontFamily::Monospace),
                    theme::TEXT_MUTED,
                );
            }
        }
        SessionState::Running { .. } => {}
        SessionState::Stopping {
            requested_at,
            stage,
            restart_after,
        } => {
            let alpha = (session.stopping_dim_alpha(now) * 255.0).round().clamp(0.0, 220.0) as u8;
            u.painter()
                .rect_filled(rect, 0.0, Color32::from_black_alpha(alpha));
            let secs = now.saturating_duration_since(*requested_at).as_secs_f32();
            let title = if *restart_after { "Restarting…" } else { "Stopping…" };
            let card_rect = Rect::from_center_size(rect.center(), Vec2::new(card_w, 118.0));
            let mut card_ui = u.new_child(egui::UiBuilder::new().max_rect(card_rect));
            card_ui.vertical_centered(|u| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 24, 28, 238))
                    .stroke(Stroke::new(1.0_f32, theme::WARN_STROKE))
                    .corner_radius(theme::RADIUS_CARD)
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(u, |u| {
                        u.set_width((card_w - 28.0).max(140.0));
                        u.with_layout(Layout::top_down(Align::LEFT), |u| {
                            u.horizontal(|u| {
                                u.add(egui::Spinner::new().size(13.0).color(theme::WARN));
                                u.label(
                                    RichText::new(title)
                                        .size(13.5)
                                        .color(theme::TEXT_PRIMARY)
                                        .strong(),
                                );
                                u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                    u.label(
                                        RichText::new(format!("{secs:.1}s"))
                                            .font(FontId::new(11.5, FontFamily::Monospace))
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                            });
                            u.add_space(6.0);
                            u.label(
                                RichText::new(stage.detail_label())
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            if let Some(frac) = stage.progress_fraction() {
                                u.add_space(6.0);
                                u.add(
                                    egui::ProgressBar::new(frac)
                                        .desired_height(6.0)
                                        .fill(theme::WARN),
                                );
                            }
                            u.add_space(4.0);
                            u.label(
                                RichText::new("Input paused until shutdown completes")
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                            );
                        });
                    });
            });
        }
        SessionState::Stopped { exit_code, .. } => {
            u.painter()
                .rect_filled(rect, 0.0, Color32::from_black_alpha(120));
            let subtitle = match exit_code {
                Some(code) => format!("Exited cleanly (code {code})"),
                None => "Session stopped · Data saved".to_owned(),
            };
            let can_run = session.can_launch_at(now, external_busy);
            let card_rect = Rect::from_center_size(rect.center(), Vec2::new(card_w, 128.0));
            let mut card_ui = u.new_child(egui::UiBuilder::new().max_rect(card_rect));
            card_ui.vertical_centered(|u| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 24, 28, 242))
                    .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_STRONG))
                    .corner_radius(theme::RADIUS_CARD)
                    .inner_margin(Margin::symmetric(16, 14))
                    .show(u, |u| {
                        u.set_width((card_w - 32.0).max(140.0));
                        u.vertical_centered(|u| {
                            u.label(
                                RichText::new("Stopped")
                                    .size(15.0)
                                    .color(theme::TEXT_PRIMARY)
                                    .strong(),
                            );
                            u.add_space(4.0);
                            u.label(
                                RichText::new(subtitle)
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            u.add_space(10.0);
                            u.add_enabled_ui(can_run, |u| {
                                if toolbar_button(
                                    u,
                                    "overlay_run_cta",
                                    Some(Icon::Play),
                                    "Run",
                                    ButtonTone::Primary,
                                    None,
                                )
                                .on_hover_text("Start guest session")
                                .clicked()
                                {
                                    action = SessionUiAction::Run;
                                }
                            });
                        });
                    });
            });
        }
        SessionState::Error {
            kind,
            reason,
            last_stage,
            ..
        } => {
            u.painter()
                .rect_filled(rect, 0.0, Color32::from_black_alpha(152));
            let (title, stroke_col, title_col, worker_alive) = match kind {
                SessionErrorKind::AbnormalExit { during_stop: true } => (
                    "Stop Failed",
                    theme::DANGER_STROKE,
                    theme::DANGER,
                    false,
                ),
                SessionErrorKind::AbnormalExit { during_stop: false } => (
                    "Abnormal Exit",
                    theme::DANGER_STROKE,
                    theme::DANGER,
                    false,
                ),
                SessionErrorKind::StopTimeout { worker_alive } => (
                    "Stop Timed Out",
                    theme::WARN_STROKE,
                    theme::WARN,
                    *worker_alive,
                ),
                SessionErrorKind::Unknown { worker_alive } => (
                    "Status Unknown",
                    theme::DANGER_STROKE,
                    theme::DANGER,
                    *worker_alive,
                ),
            };
            let can_run = session.can_launch_at(now, external_busy);
            let card_rect = Rect::from_center_size(rect.center(), Vec2::new(card_w, 186.0));
            let mut card_ui = u.new_child(egui::UiBuilder::new().max_rect(card_rect));
            card_ui.vertical_centered(|u| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 24, 28, 246))
                    .stroke(Stroke::new(1.0_f32, stroke_col))
                    .corner_radius(theme::RADIUS_CARD)
                    .inner_margin(Margin::symmetric(16, 14))
                    .show(u, |u| {
                        u.set_width((card_w - 32.0).max(140.0));
                        u.vertical_centered(|u| {
                            u.label(RichText::new(title).size(14.5).color(title_col).strong());
                            u.add_space(5.0);
                            u.label(
                                RichText::new(truncate_single_line(reason, 120))
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            if let Some(stage) = last_stage
                                && worker_alive
                            {
                                u.add_space(4.0);
                                u.label(
                                    RichText::new(format!("Last stage: {}", stage.detail_label()))
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                );
                            }
                            if worker_alive {
                                u.add_space(6.0);
                                u.label(
                                    RichText::new(
                                        "Previous instance is still running. Launch is disabled to prevent duplicate instances.",
                                    )
                                    .size(11.0)
                                    .color(theme::WARN),
                                );
                            }
                            u.add_space(10.0);
                            match kind {
                                SessionErrorKind::StopTimeout { worker_alive: true } => {
                                    if toolbar_button(
                                        u,
                                        "overlay_keep_waiting",
                                        Some(Icon::Restart),
                                        "Keep Waiting",
                                        ButtonTone::Secondary,
                                        Some(theme::WARN),
                                    )
                                    .clicked()
                                    {
                                        action = SessionUiAction::KeepWaiting;
                                    }
                                }
                                SessionErrorKind::Unknown { worker_alive: true } => {
                                    u.horizontal(|u| {
                                        u.add(egui::Spinner::new().size(12.0).color(theme::DANGER));
                                        u.label(
                                            RichText::new("Waiting for previous instance to exit…")
                                                .size(11.5)
                                                .color(theme::TEXT_MUTED),
                                        );
                                    });
                                }
                                _ => {
                                    u.add_enabled_ui(can_run, |u| {
                                        if toolbar_button(
                                            u,
                                            "overlay_retry_run",
                                            Some(Icon::Play),
                                            "Run Again",
                                            ButtonTone::Primary,
                                            None,
                                        )
                                        .clicked()
                                        {
                                            action = SessionUiAction::Run;
                                        }
                                    });
                                }
                            }
                        });
                    });
            });
        }
    }
    action
}

#[derive(Debug)]
struct LogRow {
    text: String,
    count: usize,
    missing_tables: Vec<String>,
    cg_invalid_proc: Option<String>,
    cg_invalid_funcs: Vec<String>,
}

fn missing_drop_table(line: &str) -> Option<&str> {
    let (table, missing) = line
        .strip_prefix("Could not prepare statement DROP TABLE ")?
        .split_once(", error code = 1, error message = no such table: ")?;
    (!table.is_empty()
        && table == missing
        && table.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(table)
}

fn invalid_cg_context(line: &str) -> Option<(&str, &str)> {
    let (head, body) = line.split_once(" <Error>: ")?;
    let func = body.strip_suffix(": invalid context 0x0")?;
    (func.starts_with("CGContext") && func.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| (head.rsplit(' ').next().unwrap_or(head), func))
}

impl LogRow {
    fn label(&self) -> String {
        if self.missing_tables.len() > 1 {
            format!("DROP TABLE: no such table  ×{}", self.missing_tables.len())
        } else if self.count > 1
            && let Some(proc) = &self.cg_invalid_proc
        {
            format!("{proc} <Error>: CGContext: invalid context 0x0  ×{}", self.count)
        } else if self.count == 1 {
            self.text.clone()
        } else {
            format!("{}  ×{}", self.text, self.count)
        }
    }
}

#[derive(Default)]
struct ConsoleLog {
    rows: Vec<LogRow>,
    metrics: Option<(f32, f32, egui::FontId, f32)>,
    ends: Vec<f32>,
}

impl ConsoleLog {
    fn clear(&mut self) {
        self.rows.clear();
        self.ends.clear();
    }

    fn append(&mut self, message: &str) {
        // Events delimit console entries, and a single write can contain multiple lines.
        for line in message.lines().chain(message.is_empty().then_some("")) {
            let missing = missing_drop_table(line);
            let cg = invalid_cg_context(line);
            if let Some(last) = self.rows.last_mut()
                && (last.text == line
                    || (missing.is_some() && !last.missing_tables.is_empty())
                    || cg.is_some_and(|(proc, _)| last.cg_invalid_proc.as_deref() == Some(proc)))
            {
                if let Some(table) = missing {
                    last.missing_tables.push(table.to_owned());
                }
                if let Some((_, func)) = cg
                    && !last.cg_invalid_funcs.iter().any(|seen| seen == func)
                {
                    last.cg_invalid_funcs.push(func.to_owned());
                }
                last.count += 1;
                // The new count can wrap the label onto another line.
                self.ends.truncate(self.rows.len() - 1);
            } else {
                self.rows.push(LogRow {
                    text: line.to_owned(),
                    count: 1,
                    missing_tables: missing.into_iter().map(str::to_owned).collect(),
                    cg_invalid_proc: cg.map(|(proc, _)| proc.to_owned()),
                    cg_invalid_funcs: cg.map(|(_, func)| func.to_owned()).into_iter().collect(),
                });
            }
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        let log = &self.rows;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show_viewport(ui, |ui, viewport| {
            let width = ui.available_width().max(1.);
            ui.set_width(width);
            let spacing = 3.0;
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let metrics = (width, ui.ctx().pixels_per_point(), font.clone(), spacing);
            if self.metrics.as_ref() != Some(&metrics) {
                self.metrics = Some(metrics);
                self.ends.clear();
            }
            let layout = |ui: &egui::Ui, row: &LogRow| {
                ui.painter().layout(row.label(), font.clone(), theme::TEXT_CONSOLE, width)
            };
            let mut height = self.ends.last().copied().unwrap_or(0.);
            for entry in &log[self.ends.len()..] {
                height += layout(ui, entry).size().y + spacing;
                self.ends.push(height);
            }
            ui.set_height((height - spacing).max(0.));
            let first = self.ends.partition_point(|&end| end <= viewport.min.y);
            let end = (self.ends.partition_point(|&end| end < viewport.max.y) + 1).min(log.len());
            let top = ui.max_rect().top();
            let offset = if first == 0 { 0. } else { self.ends[first - 1] };
            let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top + offset..=top + height);
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |visible| {
                visible.spacing_mut().item_spacing.y = spacing;
                visible.skip_ahead_auto_ids(first);
                for entry in &log[first..end] {
                    let response = visible.label(layout(visible, entry));
                    if entry.missing_tables.len() > 1 {
                        response.on_hover_ui(|ui| {
                            ui.label(entry.missing_tables.join(", "));
                        });
                    } else if entry.count > 1 && !entry.cg_invalid_funcs.is_empty() {
                        response.on_hover_ui(|ui| {
                            ui.label(entry.cg_invalid_funcs.join(", "));
                        });
                    }
                }
            });
        });
    }
}

impl Desktop {
    fn new(paths: Paths, jit: bool, limit: u64, smoke: bool) -> Self {
        let mut graphics = mq::window::new_rendering_backend();
        let ui = egui_miniquad::EguiMq::new(&mut *graphics);
        install_fonts(ui.egui_ctx());
        apply_theme(ui.egui_ctx());
        UI_ACTIVE.store(true, Ordering::Release);
        let guest = if smoke {
            "/Developer/host/hello_static_arm"
        } else {
            "/sbin/launchd"
        }
        .to_owned();
        let mut app = Self {
            texture: None,
            grayscale_texture: None,
            grayscale_frame_seq: 0,
            last_frame: 0,
            touch: None,
            uploaded_pixels: None,
            traced_viewport: None,
            display_percent: if cfg!(target_os = "macos") { 75.0 } else { 50.0 },
            display_fit: cfg!(target_os = "macos"),
            splitter: Default::default(),
            graphics,
            ui,
            paths,
            guest,
            jit,
            limit,
            session: SessionController::default(),
            input: Default::default(),
            screen: Default::default(),
            log: Default::default(),
            status: String::new(),
            started: Instant::now(),
            smoke,
            show_console: true,
            device_panel: false,
            confirm_erase: false,
            #[cfg(target_os = "macos")]
            precompile: None,
            #[cfg(target_os = "macos")]
            cache_status: None,
            #[cfg(target_os = "macos")]
            profile_panel: ProfilePanelState::default(),
            #[cfg(target_os = "macos")]
            inspector_cache: DeviceInspectorCache::default(),
        };
        #[cfg(target_os = "macos")]
        let auto_start = app.paths.system_image().is_none_or(|path| path.is_file()) || smoke;
        #[cfg(not(target_os = "macos"))]
        let auto_start = true;
        if auto_start {
            app.launch();
        }
        #[cfg(target_os = "macos")]
        if let Some(directory) = std::env::var_os("ARMV7_QA_WINDOW_MOTION") {
            let (screen, input) = (app.screen.clone(), app.input.clone());
            thread::spawn(move || {
                let result = crate::display_acceptance::measure_window_motion(screen, input, directory.into());
                if let Err(e) = result {
                    eprintln!("Window motion check failed: {e:#}");
                    std::process::exit(1);
                }
                std::process::exit(0);
            });
        }

        app
    }

    /// The panel of the guest on screen, or of the selected model before one runs.
    fn screen_size(&self) -> ScreenSize {
        self.screen.lock().unwrap().size.unwrap_or({
            #[cfg(target_os = "macos")]
            {
                self.paths.release.device.screen_size()
            }
            #[cfg(not(target_os = "macos"))]
            {
                ScreenSize::RETINA_3_5
            }
        })
    }

    fn launch(&mut self) {
        self.launch_internal(false);
    }

    fn launch_internal(&mut self, bypass_guard: bool) {
        let now = Instant::now();
        #[cfg(target_os = "macos")]
        let external_busy = self.precompile.is_some();
        #[cfg(not(target_os = "macos"))]
        let external_busy = false;
        let allowed = if bypass_guard {
            !external_busy && !self.session.is_busy()
        } else {
            self.session.can_launch_at(now, external_busy)
        };
        if !allowed {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(reason) = self.paths.record_mismatch() {
            self.status = reason;
            return;
        }
        #[cfg(target_os = "macos")]
        if let Err(error) = self.paths.remember() {
            self.status = error.to_string();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_alive = Arc::new(AtomicBool::new(true));
        self.log = ConsoleLog::default();
        self.started = now;
        self.status.clear();
        let (paths, guest, jit, limit, stop_worker) = (
            self.paths.clone(),
            self.guest.clone(),
            self.jit,
            self.limit,
            stop.clone(),
        );
        self.input = Default::default();
        let input = self.input.clone();
        self.last_frame = 0;
        self.texture = None;
        self.grayscale_texture = None;
        self.grayscale_frame_seq = 0;
        self.uploaded_pixels = None;
        self.touch = None;
        self.screen = Default::default();
        let screen = self.screen.clone();
        let alive_for_worker = worker_alive.clone();
        let handle = thread::spawn(move || {
            let _guard = AliveGuard(alive_for_worker);
            let notify = |ev| {
                let _ = tx.send(ev);
                request_redraw();
            };
            let res = run_with_lifecycle(
                &paths,
                &guest,
                jit,
                limit,
                &stop_worker,
                input,
                screen,
                |s| notify(Event::Text(s)),
                |stage| notify(Event::Stage(stage)),
            )
            .map_err(|e| format!("{e:#}"));
            notify(Event::Finished(res));
        });
        self.session
            .begin_session(now, rx, stop, WorkerTracker::from_thread(worker_alive, handle));
    }

    fn request_stop(&mut self, restart_after: bool) {
        if let Some((x, y)) = self.touch.take() {
            crate::input::enqueue(&self.input, 3, x, y);
        }
        if self.session.request_stop(Instant::now(), restart_after, true) {
            mq::window::schedule_update();
        }
    }

    fn collect(&mut self) {
        let poll = self.session.poll(Instant::now(), self.smoke, &mut self.log, true);
        if !self.session.accepts_guest_input()
            && let Some((x, y)) = self.touch.take()
        {
            crate::input::enqueue(&self.input, 3, x, y);
        }
        if poll.finalized {
            if self.smoke {
                if matches!(poll.outcome, Some(Ok(RunOutcome::Exited(42))))
                    && self
                        .log
                        .rows
                        .iter()
                        .any(|row| row.text == "hello from armv7 (static, arm)")
                {
                    mq::window::schedule_update();
                } else {
                    eprintln!("Native window smoke failed: {:?}", self.log.rows);
                    std::process::exit(1);
                }
            }
            #[cfg(target_os = "macos")]
            {
                self.cache_status = None;
                self.inspector_cache.invalidate();
            }
            #[cfg(unix)]
            match self
                .paths
                .external_action
                .swap(crate::control_socket::ACTION_NONE, Ordering::AcqRel)
            {
                crate::control_socket::ACTION_STOP_QUIT => self.session.quit_after_stop = true,
                crate::control_socket::ACTION_REBOOT => self.session.restart_after_stop = true,
                _ => {}
            }
            if self.session.quit_after_stop {
                mq::window::quit();
            } else if self.session.restart_after_stop {
                self.session.restart_after_stop = false;
                if self.session.is_stopped() {
                    self.launch_internal(true);
                    mq::window::schedule_update();
                }
            }
        } else if poll.needs_redraw {
            mq::window::schedule_update();
        }
        #[cfg(target_os = "macos")]
        if let Some(job) = &self.precompile
            && let Ok(result) = job.rx.try_recv()
        {
            let cancelled = job.cancel.load(Ordering::Relaxed);
            self.precompile = None;
            self.cache_status = None;
            self.inspector_cache.invalidate();
            match result {
                Ok(summary) => {
                    let msg = format!(
                        "Precompiled {} native blocks ({:.1} MB) in {:.1}s",
                        summary.saved_native,
                        summary.bytes as f64 / 1e6,
                        summary.elapsed_secs
                    );
                    self.log.append(&msg);
                    self.status = msg;
                }
                Err(_) if cancelled => {
                    self.status = "Cache precompile cancelled".into();
                }
                Err(err) => {
                    self.log.append(&err);
                    self.status = "Cache precompile failed".into();
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn start_precompile(&mut self) {
        if self.session.is_busy() || self.precompile.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(crate::aot::Progress::with_notifier(Arc::new(request_redraw)));
        self.status = format!(
            "Precompiling {} iOS {}…",
            self.paths.release.device.display_name(),
            self.paths.release.version
        );
        self.precompile = Some(PrecompileJob {
            rx,
            cancel: cancel.clone(),
            progress: progress.clone(),
        });
        let paths = self.paths.clone();
        thread::spawn(move || {
            let result = crate::precompile_cache(&paths, &cancel, &progress, |msg| {
                progress.set_stage(msg);
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            request_redraw();
        });
    }
}

/// Options that used to exist only as command-line switches. Every change is
/// saved with the firmware cache and applies to the next launch.
fn format_count(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
fn format_perf_compact(perf: &crate::display::PerfSnapshot) -> String {
    let mut parts = vec![
        format!("{:.1} FPS", perf.fps),
        format!("{:.1} MIPS", perf.mips),
    ];
    if perf.native_blocks > 0 || perf.sync_compiles > 0 {
        parts.push(format!("JIT {}", format_count(perf.native_blocks)));
    }
    if perf.lift_hits + perf.lift_misses > 0 {
        parts.push(format!("Hit {:.1}%", perf.lift_hit_rate));
    }
    parts.join(" · ")
}

fn format_perf_tooltip(perf: &crate::display::PerfSnapshot) -> String {
    let lift_total = perf.lift_hits + perf.lift_misses;
    let fallback_line = if perf.fallback_sources > 0 {
        format!(
            "\nShared fallback: {:.1}% hit ({}/{} · {} native · {} sources)",
            perf.fallback_hit_rate,
            perf.fallback_hits,
            perf.fallback_lookups,
            perf.fallback_native_hits,
            perf.fallback_sources,
        )
    } else {
        String::new()
    };
    format!(
        "Frame rate: {:.1} FPS (last interval {:.1} ms)\nGuest CPU: {:.2} MIPS · {:.0} syscalls/s\nLift cache: {:.1}% hit ({}/{})\nJIT cache: {:.1}% hit ({} native · {} sync compiles){}\nProcesses: {} · Frames: {} · Uptime: {:.0}s",
        perf.fps,
        perf.frame_ms,
        perf.mips,
        perf.syscalls_per_sec,
        perf.lift_hit_rate,
        perf.lift_hits,
        lift_total,
        perf.jit_hit_rate,
        perf.native_blocks,
        perf.sync_compiles,
        fallback_line,
        perf.processes,
        perf.frames,
        perf.elapsed_secs,
    )
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn device_panel(
    ui: &mut egui::Ui,
    paths: &mut Paths,
    status: &mut String,
    confirm_erase: &mut bool,
    session: &InspectorSessionView,
    precompile: Option<&PrecompileJob>,
    cache_status: &mut Option<(String, crate::startup::DiskCacheStatus)>,
    profile_state: &mut ProfilePanelState,
    inspector_cache: &mut DeviceInspectorCache,
    guest: &mut String,
    jit: &mut bool,
) -> CacheAction {
    fn saved(paths: &Paths, status: &mut String, cache: &mut DeviceInspectorCache) {
        cache.invalidate();
        *status = paths
            .save_settings()
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_else(|| "Options saved".into());
    }

    let busy = session.locked || precompile.is_some();
    let mut cache_action = CacheAction::None;
    let device = paths.release.device;
    let config_dir = paths.config_dir.clone();
    let storage_dir = paths.storage_dir();

    let active_profile = paths.active_profile();
    let active_profile_id = active_profile
        .as_ref()
        .map(|p| p.id.clone())
        .unwrap_or_else(|| crate::profiles::default_virtual_id(device));
    if let Some(dir) = config_dir.as_deref() {
        profile_state.ensure_loaded(dir, storage_dir.as_deref(), device, &active_profile_id);
    }
    inspector_cache.refresh_if_needed(paths, active_profile.as_ref());

    // Header: calm title + non-color-only state badge + hardware identifier
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Device Inspector")
                .size(14.5)
                .color(theme::TEXT_PRIMARY)
                .strong(),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            quiet_tag(ui, device.product_type(), theme::TEXT_SECONDARY, theme::BG_CONTROL);
            let badge_bg = if session.is_running {
                Color32::from_rgb(20, 38, 30)
            } else if session.locked {
                theme::WARN_BG
            } else {
                theme::BG_CONTROL
            };
            quiet_tag(
                ui,
                &format!("{} {}", session.state_glyph, session.state_label),
                session.state_color,
                badge_bg,
            );
        });
    });

    if let Some(reason) = session.lock_reason.as_deref() {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(theme::WARN_BG)
            .stroke(Stroke::new(1.0_f32, theme::WARN_STROKE))
            .corner_radius(theme::RADIUS_CONTROL)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    egui::Label::new(RichText::new(reason).size(11.5).color(theme::WARN)).wrap(),
                );
            });
    }

    // 1. Device Identity (always shown, default open)
    ui.add_space(8.0);
    let identity_badge = if session.is_running {
        Some(("Live", theme::LIVE, Color32::from_rgb(20, 38, 30)))
    } else {
        Some(("Active", theme::TEXT_SECONDARY, theme::BG_CONTROL))
    };
    let mut active_serial_rendered_in_identity: Option<String> = None;
    inspector_section(ui, "device_identity", "Device Identity", identity_badge, true, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        let screen_sz = device.screen_size();
        kv_row(
            ui,
            "Target",
            &format!("{} · iOS {} ({})", device.display_name(), paths.release.version, paths.release.build),
            theme::TEXT_PRIMARY,
        );
        kv_row(
            ui,
            "Display",
            &format!("{} × {}", screen_sz.width, screen_sz.height),
            theme::TEXT_MUTED,
        );
        kv_row(
            ui,
            "Session",
            &format!("{} {}", session.state_glyph, session.state_label),
            session.state_color,
        );

        if let (Some(dir), Some(profile)) = (config_dir.as_deref(), active_profile.as_ref()) {
            ui.add_space(4.0);
            ui.painter().line_segment(
                [
                    Pos2::new(ui.max_rect().left(), ui.cursor().top()),
                    Pos2::new(ui.max_rect().right(), ui.cursor().top()),
                ],
                theme::hairline(),
            );
            ui.add_space(4.0);

            let editing_this = !busy
                && profile_state
                    .editing_name
                    .as_ref()
                    .is_some_and(|(id, _)| id == &profile.id);
            if editing_this {
                let mut draft = profile_state.editing_name.as_ref().unwrap().1.clone();
                ui.text_edit_singleline(&mut draft);
                let mut done_edit = false;
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        match crate::profiles::rename(dir, &profile.id, &draft) {
                            Ok(updated) => {
                                *status = format!("Renamed to {}", updated.name);
                                profile_state.invalidate();
                                inspector_cache.invalidate();
                                done_edit = true;
                            }
                            Err(error) => {
                                *status = format!("{error:#}");
                            }
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        done_edit = true;
                    }
                });
                if done_edit {
                    profile_state.editing_name = None;
                } else {
                    profile_state.editing_name = Some((profile.id.clone(), draft));
                }
            } else {
                let detail_title =
                    crate::profiles::strip_redundant_serial(&profile.name, &profile.serial);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Rename").small())
                            .on_hover_text("Rename active profile (applies now)")
                            .on_disabled_hover_text("Stop the guest to rename this profile")
                            .clicked()
                        {
                            profile_state.editing_name = Some((profile.id.clone(), profile.name.clone()));
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&detail_title)
                                        .size(12.5)
                                        .color(theme::TEXT_PRIMARY)
                                        .strong(),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&profile.name);
                        });
                    });
                });
            }

            if profile.kind == crate::profiles::ProfileKind::Virtual {
                ui.label(
                    RichText::new("Virtual (Hactivation) · Retail board")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                let needs_vid = !matches!(
                    profile_state.virtual_identity.as_ref(),
                    Some((cached_id, _)) if cached_id == &profile.id
                );
                if needs_vid {
                    let loaded = crate::profiles::load_virtual_identity(dir, &profile.id, device)
                        .map_err(|error| format!("{error:#}"));
                    profile_state.virtual_identity = Some((profile.id.clone(), loaded));
                }
                if let Some((_, result)) = profile_state.virtual_identity.as_ref() {
                    match result {
                        Ok(identity) => {
                            let udid = identity.udid();
                            if !identity.serial.is_empty() {
                                active_serial_rendered_in_identity = Some(identity.serial.clone());
                            }
                            copyable_mono_row(
                                ui,
                                "copy_serial",
                                "Serial",
                                &identity.serial,
                                &identity.serial,
                                "Copy serial (applies now)",
                                theme::TEXT_PRIMARY,
                                status,
                                "Copied serial",
                            );
                            let udid_short = if udid.len() > 16 {
                                format!("{}…{}", &udid[..8], &udid[udid.len() - 6..])
                            } else {
                                udid.clone()
                            };
                            copyable_mono_row(
                                ui,
                                "copy_udid",
                                "UDID",
                                &udid_short,
                                &udid,
                                "Copy full UDID (applies now)",
                                theme::TEXT_SECONDARY,
                                status,
                                "Copied UDID",
                            );
                            kv_row(
                                ui,
                                "Wi-Fi MAC",
                                &crate::donor::VirtualIdentity::format_mac(identity.wifi_mac),
                                theme::TEXT_MUTED,
                            );
                            kv_row(
                                ui,
                                "BT MAC",
                                &crate::donor::VirtualIdentity::format_mac(identity.bt_mac),
                                theme::TEXT_MUTED,
                            );
                        }
                        Err(error) => {
                            ui.label(RichText::new(error).size(12.0).color(theme::DANGER));
                        }
                    }
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!busy, egui::Button::new("Regenerate identity"))
                        .on_hover_text("Generate new synthetic serial, UDID and MAC pair (next boot)")
                        .on_disabled_hover_text("Stop the guest to regenerate virtual identity")
                        .clicked()
                    {
                        match crate::profiles::regenerate_virtual(dir, &profile.id) {
                            Ok(updated) => {
                                profile_state.invalidate();
                                inspector_cache.invalidate();
                                *status = format!("Generated new serial {}", updated.serial);
                            }
                            Err(error) => {
                                *status = format!("{error:#}");
                            }
                        }
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Export backup…"))
                        .on_hover_text("Export profile metadata and activation records")
                        .clicked()
                        && let Some(dest) = crate::settings::choose_path(true)
                    {
                        match crate::profiles::export_backup(dir, &profile.id, &dest) {
                            Ok(written) => {
                                *status = format!("Exported backup to {}", written.display());
                            }
                            Err(error) => {
                                *status = format!("{error:#}");
                            }
                        }
                    }
                });
            } else {
                ui.label(
                    RichText::new("Real device (Donor) · Stock unmodified lockdownd")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                if let Some(id_res) = inspector_cache.donor_identity.as_ref() {
                    match id_res {
                        Ok((serial, Some(udid), _)) => {
                            if !serial.is_empty() {
                                active_serial_rendered_in_identity = Some(serial.clone());
                            }
                            copyable_mono_row(
                                ui,
                                "copy_serial",
                                "Serial",
                                serial,
                                serial,
                                "Copy serial (applies now)",
                                theme::TEXT_PRIMARY,
                                status,
                                "Copied serial",
                            );
                            let udid_short = if udid.len() > 16 {
                                format!("{}…{}", &udid[..8], &udid[udid.len() - 6..])
                            } else {
                                udid.clone()
                            };
                            copyable_mono_row(
                                ui,
                                "copy_udid",
                                "UDID",
                                &udid_short,
                                udid,
                                "Copy full UDID (applies now)",
                                theme::TEXT_SECONDARY,
                                status,
                                "Copied UDID",
                            );
                        }
                        Ok((_, None, missing)) => {
                            ui.label(
                                RichText::new(format!("Incomplete identity: missing {}", missing.join(", ")))
                                    .size(12.0)
                                    .color(theme::DANGER),
                            );
                        }
                        Err(err) => {
                            ui.label(RichText::new(err).size(12.0).color(theme::DANGER));
                        }
                    }
                }
                let (has_records, rec_status) = inspector_cache
                    .donor_records
                    .as_ref()
                    .map(|(has, st)| (*has, st.as_ref()))
                    .unwrap_or((false, None));
                if let Some((color, text)) = rec_status {
                    kv_row(ui, "Activation", text, *color);
                } else {
                    kv_row(ui, "Activation", "None", theme::TEXT_MUTED);
                }
                ui.add_space(4.0);
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Replace identity…")
                            .on_hover_text("Replace donor identity JSON (next boot)")
                            .clicked()
                            && let Some(path) = crate::settings::choose_path(false)
                        {
                            match crate::profiles::replace_donor_identity(dir, &profile.id, &path) {
                                Ok(_) => {
                                    profile_state.invalidate();
                                    inspector_cache.invalidate();
                                    *status = "Replaced donor identity".into();
                                }
                                Err(error) => {
                                    *status = format!("{error:#}");
                                }
                            }
                        }
                        let btn = if has_records { "Replace records…" } else { "Import records…" };
                        if ui
                            .button(btn)
                            .on_hover_text("Update managed activation records (next boot)")
                            .clicked()
                            && let Some(path) = crate::settings::choose_path(true)
                        {
                            match crate::profiles::replace_donor_records(dir, &profile.id, Some(&path)) {
                                Ok(_) => {
                                    profile_state.invalidate();
                                    inspector_cache.invalidate();
                                    *status = "Imported activation records".into();
                                }
                                Err(error) => {
                                    *status = format!("{error:#}");
                                }
                            }
                        }
                        if has_records && ui.button("Clear").clicked() {
                            match crate::profiles::replace_donor_records(dir, &profile.id, None) {
                                Ok(_) => {
                                    profile_state.invalidate();
                                    inspector_cache.invalidate();
                                    *status = "Cleared activation records".into();
                                }
                                Err(error) => {
                                    *status = format!("{error:#}");
                                }
                            }
                        }
                        if ui.button("Export backup…").clicked()
                            && let Some(dest) = crate::settings::choose_path(true)
                        {
                            match crate::profiles::export_backup(dir, &profile.id, &dest) {
                                Ok(written) => {
                                    *status = format!("Exported backup to {}", written.display());
                                }
                                Err(error) => {
                                    *status = format!("{error:#}");
                                }
                            }
                        }
                    });
                });
            }
        }
    });

    // 2. Profiles (always shown, default open)
    ui.add_space(8.0);
    let profiles_badge = if busy {
        Some(("Read-only", theme::WARN, theme::WARN_BG))
    } else {
        Some(("Next boot", theme::TEXT_MUTED, theme::BG_CONTROL))
    };
    inspector_section(ui, "profiles", "Profiles", profiles_badge, true, |ui| {
        ui.add(
            egui::Label::new(
                RichText::new("Grouped by device identity with isolated data volumes")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            )
            .wrap(),
        );
        ui.add_space(8.0);

        if let Some(dir) = config_dir.as_deref() {
            // Drain async USB export events
            let mut finished: Option<Result<crate::device_export::ExportImportResult, String>> = None;
            if let Some(rx) = &profile_state.export_job {
                while let Ok(event) = rx.try_recv() {
                    match event {
                        ExportEvent::Progress(message) => profile_state.export_status = message,
                        ExportEvent::Done(result) => finished = Some(result),
                    }
                }
            }
            if let Some(result) = finished {
                profile_state.export_job = None;
                match result {
                    Ok(crate::device_export::ExportImportResult::Imported(outcome)) => {
                        profile_state.export_status = format!(
                            "Imported {} ({}) · {} · {}",
                            outcome.profile_id, outcome.serial, outcome.records, outcome.mode
                        );
                        profile_state.invalidate();
                        inspector_cache.invalidate();
                    }
                    Ok(crate::device_export::ExportImportResult::NeedsDuplicateDecision(pending)) => {
                        profile_state.clear_pending_import();
                        profile_state.export_status = format!(
                            "Exported {} — identity already exists; choose Reuse, Create new, or Cancel",
                            pending.serial
                        );
                        profile_state.pending_import = Some(PendingDonorImport::from_usb_export(pending));
                    }
                    Err(error) => profile_state.export_status = format!("Export failed: {error}"),
                }
            }

            let active_id = active_profile_id.clone();
            let current_build = paths.release.build;

            // Grouped identity -> environments selector
            let mut switch_to: Option<(String, crate::profiles::ProfileKind)> = None;
            let mut toggle_group: Option<String> = None;
            let mut clone_env_req: Option<(String, String)> = None;
            for group in &profile_state.groups {
                let group_id = group.stable_id();
                let group_has_active = group.contains(&active_id);
                let expanded = profile_state.expanded_groups.contains(&group_id);
                let (badge_text, badge_fg, badge_bg) = match group.kind {
                    crate::profiles::ProfileKind::Virtual => ("Virtual", theme::TEXT_SECONDARY, theme::BG_CONTROL),
                    crate::profiles::ProfileKind::Donor => ("Donor", theme::ACCENT, theme::ACCENT_FILL),
                };
                let group_fill = if group_has_active && !expanded {
                    theme::ACCENT_FILL
                } else {
                    theme::BG_CHROME
                };
                let group_stroke = if group_has_active {
                    Stroke::new(1.0_f32, theme::ACCENT_STROKE)
                } else {
                    theme::hairline()
                };
                egui::Frame::new()
                    .fill(group_fill)
                    .stroke(group_stroke)
                    .corner_radius(theme::RADIUS_CONTROL)
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        // Identity header: keep active identity's serial displayed strictly ONCE
                        // across the expanded inspector (shown in Device Identity with Copy button when
                        // Device Identity is expanded; automatically falls back to the Profiles group
                        // header when Device Identity is collapsed or did not render it). Non-active
                        // identity groups always display their serial here for disambiguation.
                        let show_header_serial = !group.serial.is_empty()
                            && !(group_has_active
                                && active_serial_rendered_in_identity.as_deref()
                                    == Some(group.serial.as_str()));
                        let header = ui.horizontal(|ui| {
                            let arrow = if expanded { "▾" } else { "▸" };
                            ui.label(RichText::new(arrow).size(11.0).color(theme::TEXT_MUTED));
                            quiet_tag(ui, badge_text, badge_fg, badge_bg);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if show_header_serial {
                                    ui.label(
                                        RichText::new(&group.serial)
                                            .font(FontId::new(10.5, FontFamily::Monospace))
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                                if !expanded && group.environments.len() > 1 {
                                    quiet_tag(
                                        ui,
                                        &format!("{} envs", group.environments.len()),
                                        theme::TEXT_SECONDARY,
                                        theme::BG_CONTROL,
                                    );
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&group.title)
                                                .size(12.5)
                                                .color(if group_has_active {
                                                    theme::TEXT_PRIMARY
                                                } else {
                                                    theme::TEXT_SECONDARY
                                                }),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&group.title);
                                });
                            });
                        });
                        let header_click = ui.interact(
                            header.response.rect,
                            ui.make_persistent_id(("id_group_hdr", &group_id)),
                            Sense::click(),
                        );
                        if header_click.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if header_click.clicked() {
                            if !expanded {
                                toggle_group = Some(group_id.clone());
                            } else if group.environments.len() == 1 && !busy && !group_has_active {
                                let only = &group.environments[0].profile;
                                switch_to = Some((only.id.clone(), only.kind));
                            } else {
                                toggle_group = Some(group_id.clone());
                            }
                        }

                        if expanded {
                            ui.add_space(4.0);
                            let distinct_records = group.has_distinct_activation_sets();
                            for env in &group.environments {
                                let selected = env.profile.id == active_id;
                                let collision = group.has_environment_name_collision(&env.profile);
                                let env_label = env.display_label(collision);
                                let env_fill = if selected {
                                    theme::ACCENT_FILL
                                } else {
                                    Color32::TRANSPARENT
                                };
                                let env_stroke = if selected {
                                    Stroke::new(1.0_f32, theme::ACCENT_STROKE)
                                } else {
                                    Stroke::new(1.0_f32, Color32::TRANSPARENT)
                                };
                                let env_row = egui::Frame::new()
                                    .fill(env_fill)
                                    .stroke(env_stroke)
                                    .corner_radius(theme::RADIUS_CONTROL)
                                    .inner_margin(Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            let dot_color = if selected { theme::ACCENT } else { theme::TEXT_MUTED };
                                            let dot = if selected { "●" } else { "○" };
                                            ui.label(RichText::new(dot).size(10.0).color(dot_color));
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if let Some(cur_vol) = env.volume_for_build(current_build) {
                                                    let mb = cur_vol.bytes as f64 / (1024.0 * 1024.0);
                                                    quiet_tag(
                                                        ui,
                                                        &format!("{:.1} MB", mb),
                                                        if selected { theme::ACCENT } else { theme::TEXT_SECONDARY },
                                                        theme::BG_CONTROL,
                                                    );
                                                }
                                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&env_label)
                                                                .size(12.0)
                                                                .color(if selected {
                                                                    theme::TEXT_PRIMARY
                                                                } else {
                                                                    theme::TEXT_SECONDARY
                                                                }),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(&env.profile.name);
                                                });
                                            });
                                        });
                                        // Secondary metadata line: saved OS versions + activation record distinction
                                        let mut meta_parts: Vec<String> = Vec::new();
                                        if env.volumes.is_empty() {
                                            meta_parts.push("No saved volume".into());
                                        } else {
                                            let vers: Vec<String> = env
                                                .volumes
                                                .iter()
                                                .map(|v| {
                                                    if v.build == current_build {
                                                        format!("iOS {}*", v.ios_version)
                                                    } else {
                                                        format!("iOS {}", v.ios_version)
                                                    }
                                                })
                                                .collect();
                                            meta_parts.push(vers.join(" · "));
                                        }
                                        if env.profile.kind == crate::profiles::ProfileKind::Donor {
                                            if env.activation.has_records {
                                                if distinct_records
                                                    && let Some(fp) = env.activation.fingerprint.as_deref()
                                                {
                                                    meta_parts.push(format!(
                                                        "Records ({}) #{}",
                                                        env.activation.file_count,
                                                        &fp[..fp.len().min(6)]
                                                    ));
                                                } else {
                                                    meta_parts.push(format!(
                                                        "Records ({})",
                                                        env.activation.file_count
                                                    ));
                                                }
                                            } else {
                                                meta_parts.push("No records".into());
                                            }
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(meta_parts.join(" · "))
                                                    .size(10.5)
                                                    .color(theme::TEXT_MUTED),
                                            )
                                            .truncate(),
                                        );
                                    });
                                let env_click = ui.interact(
                                    env_row.response.rect,
                                    ui.make_persistent_id(("prof_row", &env.profile.id)),
                                    Sense::click(),
                                );
                                if !busy && env_click.hovered() && !selected {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if !busy && env_click.clicked() && !selected {
                                    switch_to = Some((env.profile.id.clone(), env.profile.kind));
                                }
                                ui.add_space(2.0);
                            }

                            // Allow adding an independent test environment under the same identity
                            if !busy
                                && let Some(seed) = group
                                    .environments
                                    .iter()
                                    .find(|e| e.profile.id == active_id)
                                    .or_else(|| group.environments.first())
                            {
                                let seed_id = seed.profile.id.clone();
                                let adding_here = profile_state
                                    .new_env_for
                                    .as_ref()
                                    .is_some_and(|(gid, _)| gid == &group_id);
                                if adding_here {
                                    let mut draft = profile_state.new_env_for.as_ref().unwrap().1.clone();
                                    let mut done = false;
                                    ui.add_space(2.0);
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut draft)
                                                .hint_text("Environment name")
                                                .desired_width(140.0),
                                        );
                                        if ui.small_button("Add").clicked() {
                                            clone_env_req = Some((seed_id.clone(), draft.clone()));
                                            done = true;
                                        }
                                        if ui.small_button("×").clicked() {
                                            done = true;
                                        }
                                    });
                                    if done {
                                        profile_state.new_env_for = None;
                                    } else {
                                        profile_state.new_env_for = Some((group_id.clone(), draft));
                                    }
                                } else {
                                    ui.horizontal(|ui| {
                                        if ui
                                            .small_button("+ New env")
                                            .on_hover_text(
                                                "Create an independent data volume sharing this device identity",
                                            )
                                            .clicked()
                                        {
                                            let default_draft = format!(
                                                "{} Env {}",
                                                group.title,
                                                group.environments.len() + 1
                                            );
                                            profile_state.new_env_for = Some((group_id.clone(), default_draft));
                                        }
                                    });
                                }
                            }
                        }
                    });
                ui.add_space(4.0);
            }
            if let Some(gid) = toggle_group {
                if !profile_state.expanded_groups.remove(&gid) {
                    profile_state.expanded_groups.insert(gid);
                }
            }
            if let Some((seed_id, env_name)) = clone_env_req {
                match crate::profiles::clone_identity_environment(dir, &seed_id, Some(&env_name)) {
                    Ok(created) => {
                        paths.settings.set_active_profile(device, Some(created.id.clone()));
                        paths.settings.set_activation_mode(
                            device,
                            match created.kind {
                                crate::profiles::ProfileKind::Virtual => crate::settings::ActivationMode::VirtualHactivate,
                                crate::profiles::ProfileKind::Donor => crate::settings::ActivationMode::RealDonor,
                            },
                        );
                        *confirm_erase = false;
                        profile_state.invalidate();
                        saved(paths, status, inspector_cache);
                        *status = format!("Created environment {}", created.name);
                    }
                    Err(error) => {
                        *status = format!("{error:#}");
                    }
                }
            }
            if let Some((new_id, kind)) = switch_to {
                paths.settings.set_active_profile(device, Some(new_id));
                paths.settings.set_activation_mode(
                    device,
                    match kind {
                        crate::profiles::ProfileKind::Virtual => crate::settings::ActivationMode::VirtualHactivate,
                        crate::profiles::ProfileKind::Donor => crate::settings::ActivationMode::RealDonor,
                    },
                );
                *confirm_erase = false;
                profile_state.confirm_delete = None;
                profile_state.editing_name = None;
                profile_state.virtual_identity = None;
                saved(paths, status, inspector_cache);
            }

            // Profile creation actions
            ui.add_space(4.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("+ New virtual").clicked() {
                        match crate::profiles::create_virtual(dir, device, None) {
                            Ok(created) => {
                                paths.settings.set_active_profile(device, Some(created.id));
                                paths.settings.set_activation_mode(device, crate::settings::ActivationMode::VirtualHactivate);
                                *confirm_erase = false;
                                profile_state.invalidate();
                                saved(paths, status, inspector_cache);
                                *status = format!("Created virtual profile {}", created.name);
                            }
                            Err(error) => {
                                *status = format!("{error:#}");
                            }
                        }
                    }
                    let import_label = if profile_state.import_open {
                        "Close import"
                    } else {
                        "+ Import donor…"
                    };
                    if ui.button(import_label).clicked() {
                        profile_state.import_open = !profile_state.import_open;
                        if !profile_state.import_open {
                            profile_state.import_name.clear();
                            profile_state.import_identity = None;
                            profile_state.import_records = None;
                            if profile_state.pending_import.as_ref().is_some_and(|p| !p.is_usb_export()) {
                                profile_state.clear_pending_import();
                            }
                        }
                    }
                });
            });

            // Unified duplicate-identity confirmation panel (handles BOTH local import & USB device export!)
            if !busy && profile_state.pending_import.is_some() {
                let mut commit_policy: Option<crate::profiles::DuplicateImportPolicy> = None;
                let mut cancel_pending = false;
                ui.add_space(8.0);
                if let Some(pending) = profile_state.pending_import.as_mut() {
                    egui::Frame::new()
                        .fill(theme::WARN_BG)
                        .stroke(Stroke::new(1.0_f32, theme::WARN_STROKE))
                        .corner_radius(theme::RADIUS_CONTROL)
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let prefix = if pending.is_usb_export() { "USB export: " } else { "" };
                            ui.label(
                                RichText::new(format!(
                                    "{prefix}Identity already exists ({} env{})",
                                    pending.inspection.matching_environments.len(),
                                    if pending.inspection.matching_environments.len() == 1 { "" } else { "s" }
                                ))
                                .size(12.0)
                                .color(theme::WARN)
                                .strong(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Choose to reuse an existing environment (never overwrites existing volumes or activation records), create a separate environment under the same identity, or cancel without changing your library.",
                                    )
                                    .size(11.0)
                                    .color(theme::TEXT_SECONDARY),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            for env in &pending.inspection.matching_environments {
                                let is_target = pending.reuse_target_id.as_deref() == Some(env.profile.id.as_str());
                                let differs = pending.inspection.records_differ_from(env);
                                let label = format!(
                                    "{}{}",
                                    env.display_label(pending.inspection.matching_environments.len() > 1),
                                    if differs { " (records differ)" } else { "" }
                                );
                                if ui.radio(is_target, label).clicked() {
                                    pending.reuse_target_id = Some(env.profile.id.clone());
                                }
                            }
                            if let Some(target_id) = pending.reuse_target_id.as_deref()
                                && let Some(env) = pending
                                    .inspection
                                    .matching_environments
                                    .iter()
                                    .find(|e| e.profile.id == target_id)
                                && pending.inspection.records_differ_from(env)
                            {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "Incoming activation records differ from the selected environment; reusing keeps existing records untouched. Create a new environment to keep both record sets.",
                                        )
                                        .size(10.5)
                                        .color(theme::WARN),
                                    )
                                    .wrap(),
                                );
                            }
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("New env name").size(11.0).color(theme::TEXT_MUTED));
                                ui.text_edit_singleline(&mut pending.new_env_name);
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let can_reuse = pending.reuse_target_id.is_some();
                                if ui.add_enabled(can_reuse, egui::Button::new("Reuse identity")).clicked()
                                    && let Some(tid) = pending.reuse_target_id.clone()
                                {
                                    commit_policy = Some(
                                        crate::profiles::DuplicateImportPolicy::ReuseExistingEnvironment {
                                            target_id: tid,
                                        },
                                    );
                                }
                                if ui.button("Create new environment").clicked() {
                                    let custom = pending.new_env_name.trim().to_owned();
                                    commit_policy = Some(
                                        crate::profiles::DuplicateImportPolicy::CreateNewEnvironment {
                                            name: (!custom.is_empty()).then_some(custom),
                                        },
                                    );
                                }
                                if ui.button("Cancel").clicked() {
                                    cancel_pending = true;
                                }
                            });
                        });
                }
                if cancel_pending {
                    let was_usb = profile_state.pending_import.as_ref().is_some_and(|p| p.is_usb_export());
                    profile_state.clear_pending_import();
                    if was_usb {
                        profile_state.export_status = "Import cancelled; profile library unchanged".into();
                    }
                    *status = "Import cancelled".into();
                } else if let Some(policy) = commit_policy
                    && let Some(pending) = profile_state.pending_import.take()
                {
                    match pending.source {
                        PendingImportSource::LocalFiles {
                            device: target_device,
                            identity_src,
                            records_src,
                        } => match crate::profiles::import_donor_with_policy(
                            dir,
                            storage_dir.as_deref(),
                            target_device,
                            &identity_src,
                            records_src.as_deref(),
                            policy,
                        ) {
                            Ok((imported, outcome)) => {
                                paths.settings.set_active_profile(target_device, Some(imported.id.clone()));
                                paths
                                    .settings
                                    .set_activation_mode(target_device, crate::settings::ActivationMode::RealDonor);
                                *confirm_erase = false;
                                profile_state.import_open = false;
                                profile_state.import_name.clear();
                                profile_state.import_identity = None;
                                profile_state.import_records = None;
                                profile_state.invalidate();
                                saved(paths, status, inspector_cache);
                                *status = match outcome {
                                    crate::profiles::ImportOutcome::CreatedNew => {
                                        format!("Created environment {}", imported.name)
                                    }
                                    crate::profiles::ImportOutcome::ReusedPreservedExistingRecords => {
                                        format!("Reused {} (existing volumes & records kept)", imported.name)
                                    }
                                    crate::profiles::ImportOutcome::ReusedFilledMissingRecords => {
                                        format!("Reused {} and attached activation records", imported.name)
                                    }
                                };
                            }
                            Err(error) => {
                                *status = format!("{error:#}");
                            }
                        },
                        PendingImportSource::UsbExport(usb_pending) => {
                            let target_device = usb_pending.device;
                            match crate::device_export::resolve_pending_usb_export(
                                dir,
                                storage_dir.as_deref(),
                                usb_pending,
                                policy,
                            ) {
                                Ok((outcome, import_outcome)) => {
                                    paths.settings.set_active_profile(target_device, Some(outcome.profile_id.clone()));
                                    paths
                                        .settings
                                        .set_activation_mode(target_device, crate::settings::ActivationMode::RealDonor);
                                    *confirm_erase = false;
                                    profile_state.invalidate();
                                    saved(paths, status, inspector_cache);
                                    let msg = match import_outcome {
                                        crate::profiles::ImportOutcome::CreatedNew => format!(
                                            "USB export created {} ({}) · {} · {}",
                                            outcome.profile_id, outcome.serial, outcome.records, outcome.mode
                                        ),
                                        crate::profiles::ImportOutcome::ReusedPreservedExistingRecords => format!(
                                            "USB export reused {} (existing volumes & records kept)",
                                            outcome.profile_id
                                        ),
                                        crate::profiles::ImportOutcome::ReusedFilledMissingRecords => format!(
                                            "USB export reused {} and attached missing activation records",
                                            outcome.profile_id
                                        ),
                                    };
                                    profile_state.export_status = msg.clone();
                                    *status = msg;
                                }
                                Err(error) => {
                                    let msg = format!("USB export failed: {error:#}");
                                    profile_state.export_status = msg.clone();
                                    *status = msg;
                                }
                            }
                        }
                    }
                }
            }

            // Inline local donor import form
            if profile_state.import_open && !busy {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(theme::BG_CHROME)
                    .stroke(theme::hairline())
                    .corner_radius(theme::RADIUS_CONTROL)
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Import real device dump").size(12.5).color(theme::TEXT_PRIMARY));
                        ui.label(
                            RichText::new("Files are copied into Alumina's managed library")
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Name").size(12.0).color(theme::TEXT_SECONDARY));
                            ui.text_edit_singleline(&mut profile_state.import_name);
                        });
                        ui.horizontal(|ui| {
                            if ui.button("Identity JSON…").clicked()
                                && let Some(path) = crate::settings::choose_path(false)
                            {
                                profile_state.import_identity = Some(path);
                                if profile_state.pending_import.as_ref().is_some_and(|p| !p.is_usb_export()) {
                                    profile_state.clear_pending_import();
                                }
                            }
                            match profile_state.import_identity.as_ref() {
                                Some(path) => {
                                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("identity.json");
                                    ui.add(egui::Label::new(RichText::new(name).size(12.0).color(theme::TEXT_PRIMARY)).truncate());
                                }
                                None => {
                                    ui.label(RichText::new("Required").size(11.5).color(theme::TEXT_MUTED));
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.button("Activation records…").clicked()
                                && let Some(path) = crate::settings::choose_path(true)
                            {
                                profile_state.import_records = Some(path);
                                if profile_state.pending_import.as_ref().is_some_and(|p| !p.is_usb_export()) {
                                    profile_state.clear_pending_import();
                                }
                            }
                            match profile_state.import_records.as_ref() {
                                Some(path) => {
                                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("records");
                                    ui.add(egui::Label::new(RichText::new(name).size(12.0).color(theme::TEXT_PRIMARY)).truncate());
                                    if ui.small_button("×").clicked() {
                                        profile_state.import_records = None;
                                        if profile_state.pending_import.as_ref().is_some_and(|p| !p.is_usb_export()) {
                                            profile_state.clear_pending_import();
                                        }
                                    }
                                }
                                None => {
                                    ui.label(RichText::new("Optional").size(11.5).color(theme::TEXT_MUTED));
                                }
                            }
                        });

                        if profile_state.pending_import.is_none() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let can_import = profile_state.import_identity.is_some();
                                if ui.add_enabled(can_import, egui::Button::new("Import")).clicked()
                                    && let Some(id_src) = profile_state.import_identity.clone()
                                {
                                    let rec_src = profile_state.import_records.clone();
                                    match crate::profiles::inspect_donor_import(
                                        dir,
                                        storage_dir.as_deref(),
                                        device,
                                        &id_src,
                                        rec_src.as_deref(),
                                    ) {
                                        Ok(inspection) if inspection.has_exact_identity_match() => {
                                            let default_target = inspection
                                                .matching_environments
                                                .first()
                                                .map(|e| e.profile.id.clone());
                                            let suggested_name = if !profile_state.import_name.trim().is_empty() {
                                                profile_state.import_name.trim().to_owned()
                                            } else {
                                                format!(
                                                    "{} Donor Env {}",
                                                    device.display_name(),
                                                    inspection.matching_environments.len() + 1
                                                )
                                            };
                                            profile_state.pending_import = Some(PendingDonorImport {
                                                inspection,
                                                source: PendingImportSource::LocalFiles {
                                                    device,
                                                    identity_src: id_src,
                                                    records_src: rec_src,
                                                },
                                                reuse_target_id: default_target,
                                                new_env_name: suggested_name,
                                            });
                                        }
                                        Ok(inspection) => {
                                            let serial_note = !inspection.serial_only_matches.is_empty();
                                            match crate::profiles::import_donor(
                                                dir,
                                                device,
                                                Some(&profile_state.import_name),
                                                &id_src,
                                                rec_src.as_deref(),
                                            ) {
                                                Ok(imported) => {
                                                    paths.settings.set_active_profile(device, Some(imported.id.clone()));
                                                    paths.settings.set_activation_mode(device, crate::settings::ActivationMode::RealDonor);
                                                    *confirm_erase = false;
                                                    profile_state.import_open = false;
                                                    profile_state.import_name.clear();
                                                    profile_state.import_identity = None;
                                                    profile_state.import_records = None;
                                                    profile_state.invalidate();
                                                    saved(paths, status, inspector_cache);
                                                    *status = if serial_note {
                                                        format!(
                                                            "Imported {} as separate identity (serial matched a different UDID; not merged)",
                                                            imported.name
                                                        )
                                                    } else {
                                                        format!("Imported profile {}", imported.name)
                                                    };
                                                }
                                                Err(error) => {
                                                    *status = format!("{error:#}");
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            *status = format!("{error:#}");
                                        }
                                    }
                                }
                                if ui.button("Cancel").clicked() {
                                    profile_state.import_open = false;
                                    if profile_state.pending_import.as_ref().is_some_and(|p| !p.is_usb_export()) {
                                        profile_state.clear_pending_import();
                                    }
                                }
                            });
                        }
                    });
            }

            // Profile delete action (active profile identity fields now live in Device Identity above)
            if let Some(profile) = active_profile.as_ref()
                && !profile.is_default_virtual()
            {
                ui.add_space(4.0);
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal(|ui| {
                        if profile_state.confirm_delete.as_deref() == Some(profile.id.as_str()) {
                            if toolbar_button(ui, "confirm_del_prof", None, "Confirm delete", ButtonTone::Danger, None)
                                .clicked()
                            {
                                match crate::profiles::delete(dir, storage_dir.as_deref(), &profile.id) {
                                    Ok(()) => {
                                        let fallback = crate::profiles::default_virtual_id(device);
                                        paths.settings.set_active_profile(device, Some(fallback));
                                        paths.settings.set_activation_mode(
                                            device,
                                            crate::settings::ActivationMode::VirtualHactivate,
                                        );
                                        profile_state.confirm_delete = None;
                                        profile_state.invalidate();
                                        *confirm_erase = false;
                                        saved(paths, status, inspector_cache);
                                        *status = format!("Deleted profile {}", profile.name);
                                    }
                                    Err(error) => {
                                        *status = format!("{error:#}");
                                    }
                                }
                            }
                            if ui.button("Cancel").clicked() {
                                profile_state.confirm_delete = None;
                            }
                        } else if toolbar_button(ui, "del_prof", None, "Delete active profile…", ButtonTone::Danger, None).clicked() {
                            profile_state.confirm_delete = Some(profile.id.clone());
                        }
                    });
                });
            }

            // Secondary USB tools tucked cleanly into collapsed disclosures
            ui.add_space(8.0);
            egui::CollapsingHeader::new(RichText::new("Export from connected USB device").size(12.5).color(theme::TEXT_SECONDARY))
                .id_salt("usb_export_disclosure")
                .default_open(profile_state.export_job.is_some())
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Read-only USB export (jailbroken Normal or SSHRD). Nothing is written to the device")
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Refresh").clicked() {
                                match crate::device_export::list_devices() {
                                    Ok(devices) => {
                                        let found = devices.len();
                                        if profile_state.export_selected.is_none() {
                                            profile_state.export_selected = devices.first().map(|d| d.udid.clone());
                                        }
                                        profile_state.export_devices = devices;
                                        profile_state.export_status = format!("{found} USB device(s) found");
                                    }
                                    Err(error) => {
                                        profile_state.export_status = format!("{error:#}");
                                    }
                                }
                            }
                            ui.label(RichText::new("SSH").size(12.0).color(theme::TEXT_MUTED));
                            ui.add(
                                egui::TextEdit::singleline(&mut profile_state.export_password)
                                    .password(true)
                                    .desired_width(96.0),
                            );
                        });
                        for device_info in &profile_state.export_devices {
                            let selected = profile_state.export_selected.as_deref() == Some(device_info.udid.as_str());
                            let label = format!(
                                "{} ({})",
                                device_info.udid,
                                if device_info.connection.is_empty() { "USB" } else { &device_info.connection }
                            );
                            if ui.selectable_label(selected, label).clicked() {
                                profile_state.export_selected = Some(device_info.udid.clone());
                            }
                        }
                        if !profile_state.export_status.is_empty() {
                            ui.label(RichText::new(&profile_state.export_status).size(12.0).color(theme::TEXT_SECONDARY));
                        }
                        let can_export = profile_state.export_selected.is_some() && profile_state.export_job.is_none();
                        if ui.add_enabled(can_export, egui::Button::new("Export profile")).clicked() {
                            let udid = profile_state.export_selected.clone().unwrap();
                            let password = profile_state.export_password.clone();
                            let config_dir_owned = dir.to_owned();
                            let storage_dir_owned = storage_dir.clone();
                            let (tx, rx) = mpsc::channel();
                            profile_state.export_job = Some(rx);
                            profile_state.export_status = "Starting export…".into();
                            std::thread::spawn(move || {
                                let progress_tx = tx.clone();
                                let request = crate::device_export::ExportRequest {
                                    udid,
                                    password,
                                    config_dir: config_dir_owned,
                                    storage_dir: storage_dir_owned,
                                    name: None,
                                };
                                let result = crate::device_export::export_from_device(&request, &move |message| {
                                    let _ = progress_tx.send(ExportEvent::Progress(message));
                                })
                                .map_err(|error| format!("{error:#}"));
                                let _ = tx.send(ExportEvent::Done(result));
                            });
                            request_redraw();
                        }
                    });
                    if profile_state.export_job.is_some() {
                        ui.ctx().request_repaint();
                    }
                });

            egui::CollapsingHeader::new(RichText::new("Manual DFU mode guide").size(12.5).color(theme::TEXT_SECONDARY))
                .id_salt("dfu_guide_disclosure")
                .default_open(profile_state.dfu_guide.is_some())
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Guided Top + Home button countdown with live USB DFU detection")
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    let mut guide_action = 0;
                    if let Some(guide) = &mut profile_state.dfu_guide {
                        while let Ok(devices) = guide.rx.try_recv() {
                            if devices.iter().any(|d| crate::device_export::is_dfu_product(d.product_id)) {
                                guide.found_dfu = true;
                            }
                        }
                        let now = Instant::now();
                        if guide.found_dfu {
                            ui.label(RichText::new("Device detected in DFU mode").color(theme::LIVE));
                            if ui.button("Done").clicked() {
                                guide.stop.store(true, Ordering::Relaxed);
                                guide_action = 1;
                            }
                        } else if guide.failed {
                            ui.label(
                                RichText::new("DFU not detected. Keep USB connected and hold Home until the screen stays black")
                                    .size(12.0)
                                    .color(theme::DANGER),
                            );
                            ui.horizontal(|ui| {
                                if ui.button("Retry").clicked() {
                                    guide.step = 0;
                                    guide.failed = false;
                                    guide.deadline = Instant::now() + Duration::from_secs(10);
                                }
                                if ui.button("Cancel").clicked() {
                                    guide.stop.store(true, Ordering::Relaxed);
                                    guide_action = 1;
                                }
                            });
                        } else {
                            let remaining = guide.deadline.saturating_duration_since(now).as_secs() + 1;
                            let instruction = match guide.step {
                                0 => "Hold Top (Power) and Home buttons",
                                1 => "Release Top and keep holding Home",
                                _ => "Keep holding Home until DFU is detected…",
                            };
                            ui.label(instruction);
                            ui.label(
                                RichText::new(format!("{remaining}s"))
                                    .font(FontId::new(20.0, FontFamily::Monospace))
                                    .color(theme::TEXT_PRIMARY),
                            );
                            if now >= guide.deadline {
                                match guide.step {
                                    0 => {
                                        guide.step = 1;
                                        guide.deadline = now + Duration::from_secs(8);
                                    }
                                    1 => {
                                        guide.step = 2;
                                        guide.deadline = now + Duration::from_secs(10);
                                    }
                                    _ => {
                                        guide.failed = true;
                                        guide.stop.store(true, Ordering::Relaxed);
                                    }
                                }
                            }
                            if ui.button("Cancel").clicked() {
                                guide.stop.store(true, Ordering::Relaxed);
                                guide_action = 1;
                            }
                        }
                    } else if ui.add_enabled(!busy, egui::Button::new("Start DFU guide")).clicked() {
                        let (tx, rx) = mpsc::channel();
                        let stop = Arc::new(AtomicBool::new(false));
                        let stop_thread = stop.clone();
                        std::thread::spawn(move || crate::device_export::watch_modes(stop_thread, tx));
                        profile_state.dfu_guide = Some(DfuGuide {
                            step: 0,
                            deadline: Instant::now() + Duration::from_secs(10),
                            found_dfu: false,
                            failed: false,
                            rx,
                            stop,
                        });
                    }
                    if guide_action == 1 {
                        if let Some(guide) = &profile_state.dfu_guide {
                            guide.stop.store(true, Ordering::Relaxed);
                        }
                        profile_state.dfu_guide = None;
                    }
                    if profile_state.dfu_guide.is_some() {
                        ui.ctx().request_repaint();
                    }
                });
        } else {
            ui.label(
                RichText::new("Profile library requires the packaged app")
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
        }
    });

    // 3. Baseband Emulation (cellular devices ONLY; completely hidden with zero blank space on iPod touch)
    if device.has_baseband() {
        ui.add_space(8.0);
        let mut baseband = paths.baseband_enabled();
        let bb_badge = if baseband {
            Some(("ON · Next boot", theme::LIVE, Color32::from_rgb(20, 38, 30)))
        } else {
            Some(("OFF · Next boot", theme::TEXT_MUTED, theme::BG_CONTROL))
        };
        inspector_section(ui, "baseband_emulation", "Baseband Emulation", bb_badge, true, |ui| {
            use crate::baseband::{
                CARRIER_PRESETS, RadioAccessTech, RegistrationState, SimCardSource, SimCardState,
                default_region_for_mcc, find_preset, signal_field_applicability, supported_rats,
                valid_mcc, valid_mnc,
            };
            ui.add_enabled_ui(!busy, |ui| {
                if ui.checkbox(&mut baseband, "Enable Baseband Emulation").changed() {
                    paths.settings.offline_baseband = Some(baseband);
                    saved(paths, status, inspector_cache);
                }
            });
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Virtual modem for {}; changes take effect on next boot",
                        device.display_name()
                    ))
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
                )
                .wrap(),
            );
            if paths.release.offline_baseband_default() && !baseband {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("iOS 6 cannot report its baseband version or SIM status while off")
                            .size(11.5)
                            .color(theme::DANGER),
                    )
                    .wrap(),
                );
            }

            let mut bb = paths.baseband_config_for(device);
            let mut bb_changed = false;
            let mut cell_live_changed = false;
            let (eff_rat_opt, rat_warning) = bb.resolved_rat(device);
            let eff_rat = eff_rat_opt.unwrap_or(RadioAccessTech::Umts);
            let allowed_rats = supported_rats(device);

            if let Some(warn) = rat_warning.as_deref() {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(RichText::new(warn).size(11.0).color(theme::WARN)).wrap(),
                );
            }

            // --- Group 1: SIM (Donor / Virtual / Custom; Inserted / Not inserted / PIN locked) ---
            ui.add_space(8.0);
            ui.label(RichText::new("SIM").size(11.5).color(theme::TEXT_SECONDARY).strong());
            ui.add_space(4.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for src in [SimCardSource::Donor, SimCardSource::Virtual, SimCardSource::Custom] {
                        if ui.selectable_label(bb.sim_source == src, src.label()).clicked()
                            && bb.sim_source != src
                        {
                            bb.sim_source = src;
                            bb_changed = true;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for st in SimCardState::ALL {
                        if ui.selectable_label(bb.sim_state == st, st.label()).clicked()
                            && bb.sim_state != st
                        {
                            bb.sim_state = st;
                            bb_changed = true;
                        }
                    }
                });
            });

            // --- Group 2: Carrier & Presets (MCC, MNC preserving leading zeros, Long/Short/SPN) ---
            ui.add_space(8.0);
            ui.label(RichText::new("Carrier").size(11.5).color(theme::TEXT_SECONDARY).strong());
            ui.add_space(4.0);
            let current_plmn = bb.carrier.plmn();
            let active_preset = find_preset(&current_plmn);
            let preset_label = if let Some(p) = active_preset
                && bb.carrier.matches_preset(p)
            {
                format!("{} · {}", p.plmn, p.display_name)
            } else {
                format!("Custom ({current_plmn})")
            };
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Preset").size(12.0).color(theme::TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("bb_carrier_preset")
                            .width(148.0)
                            .selected_text(preset_label)
                            .show_ui(ui, |ui| {
                                for preset in &CARRIER_PRESETS {
                                    let text = format!("{} · {}", preset.plmn, preset.display_name);
                                    let selected = active_preset == Some(preset)
                                        && bb.carrier.matches_preset(preset);
                                    if ui.selectable_label(selected, text).clicked() {
                                        bb.apply_preset(preset);
                                        bb_changed = true;
                                    }
                                }
                                if ui
                                    .selectable_label(bb.sim_source == SimCardSource::Custom, "Custom")
                                    .clicked()
                                {
                                    bb.sim_source = SimCardSource::Custom;
                                    bb_changed = true;
                                }
                            });
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("MCC").size(12.0).color(theme::TEXT_MUTED));
                    let mut mcc = bb.carrier.mcc.clone();
                    let r_mcc = ui.add(
                        egui::TextEdit::singleline(&mut mcc)
                            .id_salt("bb_mcc")
                            .desired_width(40.0)
                            .font(TextStyle::Monospace),
                    );
                    if r_mcc.changed() && mcc.len() <= 3 && mcc.bytes().all(|b| b.is_ascii_digit()) {
                        bb.carrier.mcc = mcc;
                        if valid_mcc(&bb.carrier.mcc) {
                            bb.signal.region = default_region_for_mcc(&bb.carrier.mcc).to_owned();
                            bb_changed = true;
                        }
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new("MNC").size(12.0).color(theme::TEXT_MUTED));
                    let mut mnc = bb.carrier.mnc.clone();
                    let r_mnc = ui.add(
                        egui::TextEdit::singleline(&mut mnc)
                            .id_salt("bb_mnc")
                            .desired_width(42.0)
                            .font(TextStyle::Monospace),
                    );
                    if r_mnc.changed() && mnc.len() <= 3 && mnc.bytes().all(|b| b.is_ascii_digit()) {
                        bb.carrier.mnc = mnc;
                        if valid_mnc(&bb.carrier.mnc) {
                            bb_changed = true;
                        }
                    }
                });
                if !bb.carrier.is_valid() {
                    ui.label(
                        RichText::new("Use 3-digit MCC and 2- or 3-digit MNC (leading zeros preserved)")
                            .size(11.0)
                            .color(theme::DANGER),
                    );
                }
                ui.add_space(4.0);
                egui::CollapsingHeader::new(
                    RichText::new("Operator names (Long / Short / SPN)")
                        .size(11.5)
                        .color(theme::TEXT_SECONDARY),
                )
                .id_salt("bb_operator_names")
                .default_open(bb.sim_source == SimCardSource::Custom || bb.carrier.has_custom_names())
                .show(ui, |ui| {
                    for (id_s, label, field) in [
                        ("bb_long_name", "Long", &mut bb.carrier.long_name),
                        ("bb_short_name", "Short", &mut bb.carrier.short_name),
                        ("bb_spn", "SPN", &mut bb.carrier.spn),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).size(11.5).color(theme::TEXT_MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(field)
                                        .id_salt(id_s)
                                        .hint_text("Auto")
                                        .desired_width(132.0),
                                );
                                if resp.changed() {
                                    bb_changed = true;
                                }
                            });
                        });
                    }
                });
            });

            // --- Group 3: Radio Tech & Registration (device-gated RATs!) ---
            ui.add_space(8.0);
            ui.label(RichText::new("Radio & Registration").size(11.5).color(theme::TEXT_SECONDARY).strong());
            ui.add_space(4.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for &rat in allowed_rats {
                        if ui.selectable_label(eff_rat == rat, rat.label()).clicked()
                            && bb.rat != Some(rat)
                        {
                            bb.rat = Some(rat);
                            bb.invalid_rat_raw = None;
                            bb_changed = true;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for reg in RegistrationState::ALL {
                        if ui.selectable_label(bb.registration == reg, reg.label()).clicked()
                            && bb.registration != reg
                        {
                            bb.registration = reg;
                            bb_changed = true;
                        }
                    }
                });
            });

            // --- Group 4: Signal & Cell (per-RAT applicable RF metrics, LAC/TAC, Cell ID, host Region metadata) ---
            let sig_app = signal_field_applicability(device, eff_rat);
            ui.add_space(8.0);
            egui::CollapsingHeader::new(
                RichText::new("Signal & Cell")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY)
                    .strong(),
            )
            .id_salt("bb_signal_cell")
            .default_open(!bb.signal.is_default())
            .show(ui, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Bars").size(11.5).color(theme::TEXT_MUTED));
                        for b in 0..=5u8 {
                            if ui.selectable_label(bb.signal.bars == b, b.to_string()).clicked()
                                && bb.signal.bars != b
                            {
                                bb.signal.set_bars(b);
                                bb_changed = true;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("RSSI").size(11.5).color(theme::TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(egui::DragValue::new(&mut bb.signal.rssi_dbm).range(-113..=-51).suffix(" dBm"))
                                .changed()
                            {
                                bb_changed = true;
                            }
                        });
                    });
                    if let Some((lbl, unit, lo, hi)) = sig_app.secondary {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(lbl).size(11.5).color(theme::TEXT_MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(egui::DragValue::new(&mut bb.signal.rscp_dbm).range(lo..=hi).suffix(unit))
                                    .changed()
                                {
                                    bb_changed = true;
                                }
                            });
                        });
                    } else {
                        ui.add_enabled_ui(false, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(sig_app.secondary_na_label).size(11.0).color(theme::TEXT_MUTED));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new("—").size(11.0).color(theme::TEXT_MUTED));
                                });
                            });
                        });
                    }
                    if let Some((lbl, unit, lo, hi)) = sig_app.tertiary {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(lbl).size(11.5).color(theme::TEXT_MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(egui::DragValue::new(&mut bb.signal.ecio_db).range(lo..=hi).suffix(unit))
                                    .changed()
                                {
                                    bb_changed = true;
                                }
                            });
                        });
                    } else {
                        ui.add_enabled_ui(false, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(sig_app.tertiary_na_label).size(11.0).color(theme::TEXT_MUTED));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new("—").size(11.0).color(theme::TEXT_MUTED));
                                });
                            });
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(sig_app.area_code_label).size(11.5).color(theme::TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(egui::DragValue::new(&mut bb.signal.lac).range(0..=u16::MAX))
                                .changed()
                            {
                                bb_changed = true;
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Cell ID").size(11.5).color(theme::TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(egui::DragValue::new(&mut bb.signal.cell_id).range(0..=0x0fff_ffff))
                                .changed()
                            {
                                bb_changed = true;
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Region (host meta)").size(11.5).color(theme::TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut bb.signal.region)
                                        .id_salt("bb_region")
                                        .desired_width(64.0),
                                )
                                .changed()
                            {
                                bb_changed = true;
                            }
                        });
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new("Host metadata only; Guest derives ISO country from MCC")
                                .size(10.5)
                                .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
            });

            // --- Group 5: Cellular Data (Item 09: real pdp_ip0 data plane + 2G/3G/4G shaping) ---
            ui.add_space(4.0);
            let live_net = crate::cellular_net::telemetry_snapshot(true);
            let apn_check = crate::cellular_net::validate_apn(&bb.data.apn);
            let preview_rt = crate::baseband::BasebandRuntime::from_config(device, &bb);
            let preview_link = crate::cellular_net::CellularLinkProfile::from_runtime(&preview_rt);
            egui::CollapsingHeader::new(
                RichText::new("Cellular Data")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY)
                    .strong(),
            )
            .id_salt("bb_data_group")
            .default_open(!bb.data.is_default() || session.is_running)
            .show(ui, |ui| {
                // Live transport & strict separation of Simulated PS Attach vs Real pdp_ip0 IP plane.
                let (tr_label, tr_color) = if session.is_running {
                    match live_net.active_transport {
                        crate::cellular_net::ActiveTransport::Cellular => ("● Cellular (pdp_ip0)", theme::LIVE),
                        crate::cellular_net::ActiveTransport::Wifi => ("● Wi-Fi (en0)", theme::ACCENT),
                        crate::cellular_net::ActiveTransport::Offline => ("○ Offline", theme::WARN),
                    }
                } else if !baseband {
                    ("Baseband off", theme::TEXT_MUTED)
                } else if bb.data.enabled && apn_check.is_ok() {
                    ("Ready on launch (pdp_ip0)", theme::TEXT_SECONDARY)
                } else {
                    ("Disabled / blocked", theme::WARN)
                };
                kv_row(ui, "Active transport", tr_label, tr_color);
                if session.is_running {
                    kv_row(
                        ui,
                        "Simulated PS attach",
                        if live_net.simulated_ps_attached { "Attached (QMI/AT)" } else { "Detached" },
                        if live_net.simulated_ps_attached { theme::LIVE } else { theme::TEXT_MUTED },
                    );
                    let pdp_ip = live_net.pdp_ipv4;
                    let pdp_text = if live_net.pdp_ip0_up {
                        format!("UP · {}.{}.{}.{}", pdp_ip[0], pdp_ip[1], pdp_ip[2], pdp_ip[3])
                    } else {
                        "DOWN (blocked)".to_owned()
                    };
                    kv_row(
                        ui,
                        "Real data plane",
                        &pdp_text,
                        if live_net.pdp_ip0_up { theme::LIVE } else { theme::WARN },
                    );
                    kv_row(
                        ui,
                        "Cellular TX / RX",
                        &format!(
                            "{} B / {} B ({} conns)",
                            live_net.cellular_tx_bytes,
                            live_net.cellular_rx_bytes,
                            live_net.cellular_connects
                        ),
                        theme::TEXT_SECONDARY,
                    );
                }
                let link_summary = if preview_link.shaping_enabled {
                    format!(
                        "{} · {} / {} kbps · {} ms RTT",
                        eff_rat.label(),
                        preview_link.downlink_kbps,
                        preview_link.uplink_kbps,
                        preview_link.rtt_ms
                    )
                } else {
                    format!("{} · Unthrottled (shaping off)", eff_rat.label())
                };
                kv_row(ui, "Link profile", &link_summary, theme::TEXT_SECONDARY);
                ui.add_space(4.0);

                // Cellular Data controls apply LIVE (even while Running) and persist per-profile.
                if ui.checkbox(&mut bb.data.enabled, "Cellular data").changed() {
                    bb_changed = true;
                    cell_live_changed = true;
                }
                if ui.checkbox(&mut bb.data.data_roaming, "Data roaming").changed() {
                    bb_changed = true;
                    cell_live_changed = true;
                }
                if ui.checkbox(&mut bb.data.shaping_enabled, "2G/3G/4G speed & latency shaping").changed() {
                    bb_changed = true;
                    cell_live_changed = true;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("APN").size(11.5).color(theme::TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut bb.data.apn)
                                    .id_salt("bb_apn")
                                    .hint_text("Auto")
                                    .desired_width(120.0),
                            )
                            .changed()
                        {
                            bb_changed = true;
                            cell_live_changed = true;
                        }
                    });
                });
                if let Err(err_msg) = &apn_check {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Invalid APN: {err_msg}"))
                                .size(11.0)
                                .color(theme::DANGER),
                        )
                        .wrap(),
                    );
                }
                // Optional custom bandwidth/RTT overrides (0 = RAT preset).
                let mut dl_val = bb.data.downlink_kbps.unwrap_or(0);
                let mut ul_val = bb.data.uplink_kbps.unwrap_or(0);
                let mut lat_val = bb.data.latency_ms.unwrap_or(0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("DL / UL kbps (0=RAT)").size(11.0).color(theme::TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::DragValue::new(&mut ul_val).range(0..=100_000).speed(32))
                            .changed()
                        {
                            bb.data.uplink_kbps = (ul_val > 0).then_some(ul_val.max(16));
                            bb_changed = true;
                            cell_live_changed = true;
                        }
                        if ui
                            .add(egui::DragValue::new(&mut dl_val).range(0..=200_000).speed(64))
                            .changed()
                        {
                            bb.data.downlink_kbps = (dl_val > 0).then_some(dl_val.max(16));
                            bb_changed = true;
                            cell_live_changed = true;
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("RTT ms (0=RAT)").size(11.0).color(theme::TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::DragValue::new(&mut lat_val).range(0..=5000).speed(5))
                            .changed()
                        {
                            bb.data.latency_ms = (lat_val > 0).then_some(lat_val);
                            bb_changed = true;
                            cell_live_changed = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Real pdp_ip0 cellular IP data plane (active when Wi-Fi is off, QMI WDS 0x27/0x28/0x2D & AT+CGDCONT?) with non-blocking 2G/3G/4G shaping; isolated per profile",
                        )
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                    )
                    .wrap(),
                );
            });

            // --- Group 6: Local Voice & SMS (Item 10: Inter-Instance Simulated Bus Only) ---
            ui.add_space(4.0);
            let tel_snap = crate::telephony_bus::snapshot();
            let tel_default_open = tel_snap.active
                && (tel_snap.active_call.is_some()
                    || !tel_snap.call_history.is_empty()
                    || !tel_snap.sms_history.is_empty());
            egui::CollapsingHeader::new(
                RichText::new("Local Voice & SMS")
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY)
                    .strong(),
            )
            .id_salt("bb_voice_sms_group")
            .default_open(tel_default_open)
            .show(ui, |ui| {
                kv_row(
                    ui,
                    "Scope",
                    "Local simulated only",
                    theme::ACCENT,
                );
                let eff_vnum = if tel_snap.active {
                    tel_snap.virtual_number.clone()
                } else {
                    bb.virtual_number
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Auto (55501xx)")
                        .to_owned()
                };
                kv_row(ui, "Virtual number", &eff_vnum, theme::TEXT_PRIMARY);
                let (vs_label, vs_col) = if !baseband {
                    ("Baseband off", theme::TEXT_MUTED)
                } else if session.is_running {
                    if tel_snap.voice_sms_ready {
                        if !tel_snap.cellular_data_enabled {
                            ("Ready (Data OFF)", theme::LIVE)
                        } else {
                            ("Ready (Camped)", theme::LIVE)
                        }
                    } else {
                        ("No Service / No SIM", theme::WARN)
                    }
                } else {
                    ("Starts on launch", theme::TEXT_SECONDARY)
                };
                kv_row(ui, "Voice / SMS", vs_label, vs_col);
                let peers_text = if tel_snap.peers.is_empty() {
                    "None detected".to_owned()
                } else {
                    tel_snap.peers.join(", ")
                };
                kv_row(ui, "Local peers", &peers_text, theme::TEXT_SECONDARY);

                let mut vnum_edit = bb.virtual_number.clone().unwrap_or_default();
                ui.add_enabled_ui(!session.is_running, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Number (local)").size(11.0).color(theme::TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut vnum_edit)
                                        .id_salt("bb_virtual_number")
                                        .hint_text("5550101")
                                        .desired_width(110.0),
                                )
                                .changed()
                            {
                                let trimmed = vnum_edit.trim().to_owned();
                                bb.virtual_number = if trimmed.is_empty() { None } else { Some(trimmed) };
                                bb_changed = true;
                            }
                        });
                    });
                });

                if let Some(call) = &tel_snap.active_call {
                    ui.add_space(4.0);
                    let dir_tag = if call.direction == crate::telephony_bus::CallDirection::Incoming {
                        "MT"
                    } else {
                        "MO"
                    };
                    let state_str = if call.duration_ms > 0 {
                        format!(
                            "{dir_tag} {} · {} {:.1}s",
                            call.peer_number,
                            call.state.as_str(),
                            call.duration_ms as f64 / 1000.0
                        )
                    } else {
                        format!("{dir_tag} {} · {}", call.peer_number, call.state.as_str())
                    };
                    let st_col = match call.state {
                        crate::telephony_bus::CallState::Active => theme::LIVE,
                        crate::telephony_bus::CallState::Incoming | crate::telephony_bus::CallState::Alerting => theme::ACCENT,
                        _ => theme::WARN,
                    };
                    kv_row(ui, "Active call", &state_str, st_col);
                    let tx_line = format!(
                        "{:.0} Hz{} · {}f",
                        call.audio.tx_freq_hz,
                        if call.audio.muted { " [MUTE]" } else { "" },
                        call.audio.tx_frames,
                    );
                    let rx_line = format!(
                        "{:.0} Hz · rms {:.2} · {}f",
                        call.audio.rx_dominant_freq_hz,
                        call.audio.rx_rms,
                        call.audio.rx_frames,
                    );
                    kv_row(ui, "TX PCM", &tx_line, theme::TEXT_SECONDARY);
                    kv_row(ui, "RX PCM", &rx_line, theme::TEXT_SECONDARY);
                    ui.horizontal(|ui| {
                        if call.state == crate::telephony_bus::CallState::Incoming {
                            if ui.small_button("Answer").clicked() {
                                profile_state.telephony_feedback = match crate::telephony_bus::answer(Some(call.call_id), None) {
                                    Ok(_) => "Answered".into(),
                                    Err(e) => e,
                                };
                            }
                            if ui.small_button("Reject").clicked() {
                                profile_state.telephony_feedback = match crate::telephony_bus::reject(Some(call.call_id)) {
                                    Ok(_) => "Rejected".into(),
                                    Err(e) => e,
                                };
                            }
                        } else {
                            if ui.small_button("Hang Up").clicked() {
                                profile_state.telephony_feedback = match crate::telephony_bus::hangup(Some(call.call_id)) {
                                    Ok(_) => "Ended call".into(),
                                    Err(e) => e,
                                };
                            }
                            let mute_lbl = if call.audio.muted { "Unmute" } else { "Mute" };
                            if ui.small_button(mute_lbl).clicked() {
                                crate::telephony_bus::set_muted(!call.audio.muted);
                            }
                        }
                    });
                } else if session.is_running && tel_snap.active {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Target").size(11.0).color(theme::TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut profile_state.telephony_target)
                                .id_salt("bb_tel_target")
                                .hint_text("5550102")
                                .desired_width(96.0),
                        );
                        if ui.small_button("Dial").clicked() {
                            profile_state.telephony_feedback =
                                match crate::telephony_bus::dial(&profile_state.telephony_target, None) {
                                    Ok(cid) => format!("Dialing (call {cid})"),
                                    Err(e) => e,
                                };
                        }
                    });
                }

                if session.is_running && tel_snap.active {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("SMS").size(11.0).color(theme::TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut profile_state.telephony_sms_text)
                                .id_salt("bb_tel_sms")
                                .hint_text("Local message")
                                .desired_width(110.0),
                        );
                        if ui.small_button("Send").clicked() {
                            profile_state.telephony_feedback = match crate::telephony_bus::send_sms(
                                &profile_state.telephony_target,
                                &profile_state.telephony_sms_text,
                            ) {
                                Ok(rec) => {
                                    profile_state.telephony_sms_text.clear();
                                    format!("SMS #{} delivered", rec.seq)
                                }
                                Err(e) => e,
                            };
                        }
                    });
                }

                if !profile_state.telephony_feedback.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&profile_state.telephony_feedback)
                                .size(10.5)
                                .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                }

                if !tel_snap.call_history.is_empty() || !tel_snap.sms_history.is_empty() {
                    kv_row(
                        ui,
                        "Records",
                        &format!(
                            "{} calls · {} SMS",
                            tel_snap.call_history.len(),
                            tel_snap.sms_history.len()
                        ),
                        theme::TEXT_SECONDARY,
                    );
                }
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Bidirectional QMI Voice/WMS + 8 kHz synthetic PCM stream over local Unix bus (never dials real numbers or uses host mic/speaker)",
                        )
                        .size(10.5)
                        .color(theme::TEXT_MUTED),
                    )
                    .wrap(),
                );
            });

            if bb_changed && bb.carrier.is_valid() {
                if let Err(err) = paths.save_baseband_config(device, &bb) {
                    *status = format!("Failed to save baseband config: {err}");
                } else {
                    inspector_cache.invalidate();
                }
                if cell_live_changed && session.is_running {
                    let mut live_rt = crate::modem_usb::active_profile();
                    live_rt.data = bb.data.clone();
                    let plmn = crate::modem_usb::active_sim()
                        .map(|s| s.carrier)
                        .unwrap_or_else(|| bb.carrier.plmn());
                    crate::modem_usb::set_profile(live_rt.clone());
                    crate::cellular_net::configure_runtime(device.has_baseband(), &plmn, &live_rt.data);
                }
            }

            // --- Effective Summary Readout (always visible, including while Running) ---
            if let Some(resolved) = inspector_cache.resolved_sim.clone() {
                ui.add_space(8.0);
                let configured_text = format!(
                    "{} · {} · {}",
                    bb.sim_source.label(),
                    bb.carrier.plmn(),
                    eff_rat.label()
                );
                let (effective_text, effective_color) = if !baseband {
                    ("Baseband off".to_owned(), theme::TEXT_MUTED)
                } else if bb.sim_state == SimCardState::NotInserted {
                    ("No SIM (Not inserted)".to_owned(), theme::WARN)
                } else if let Some(sim) = resolved.sim.as_ref() {
                    let custom_disp = if !bb.carrier.long_name.trim().is_empty() {
                        Some(bb.carrier.long_name.trim().to_owned())
                    } else {
                        crate::modem_usb::known_carrier_names(&sim.carrier).map(|(_, d)| d.to_owned())
                    };
                    let base = match custom_disp {
                        Some(display) => format!("{} · {display}", sim.carrier),
                        None => sim.carrier.clone(),
                    };
                    if bb.sim_state == SimCardState::PinLocked {
                        (format!("PIN locked · {base}"), theme::WARN)
                    } else {
                        (base, theme::TEXT_PRIMARY)
                    }
                } else {
                    ("No SIM (Virtual)".to_owned(), theme::TEXT_MUTED)
                };
                let (source_text, source_color) = if !baseband {
                    ("Disabled".to_owned(), theme::TEXT_MUTED)
                } else {
                    match resolved.source {
                        crate::modem_usb::SimSource::DonorExport => {
                            ("Donor exported SIM".to_owned(), theme::LIVE)
                        }
                        crate::modem_usb::SimSource::TestOverride => {
                            if let Some(donor) = resolved.donor_carrier.as_deref() {
                                (format!("Virtual override (Donor {donor} kept)"), theme::WARN)
                            } else {
                                ("Virtual SIM".to_owned(), theme::WARN)
                            }
                        }
                        crate::modem_usb::SimSource::Custom => {
                            if let Some(donor) = resolved.donor_carrier.as_deref() {
                                (format!("Custom SIM (Donor {donor} kept)"), theme::WARN)
                            } else {
                                ("Custom SIM".to_owned(), theme::WARN)
                            }
                        }
                        crate::modem_usb::SimSource::TestFallback => {
                            ("Virtual fallback".to_owned(), theme::TEXT_SECONDARY)
                        }
                        crate::modem_usb::SimSource::Absent => {
                            if bb.sim_state == SimCardState::NotInserted {
                                ("SIM slot empty".to_owned(), theme::WARN)
                            } else {
                                ("Virtual (No SIM)".to_owned(), theme::TEXT_MUTED)
                            }
                        }
                    }
                };
                let runtime_preview = crate::baseband::BasebandRuntime::from_config(device, &bb);
                let net_text = if !baseband {
                    "Off".to_owned()
                } else if !runtime_preview.is_camped(resolved.sim.is_some()) {
                    match bb.sim_state {
                        SimCardState::NotInserted => "No SIM".to_owned(),
                        SimCardState::PinLocked => "Locked SIM".to_owned(),
                        SimCardState::Inserted => bb.registration.label().to_owned(),
                    }
                } else {
                    format!(
                        "{} · {} · {} bars ({} dBm)",
                        eff_rat.label(),
                        bb.registration.label(),
                        bb.signal.bars,
                        bb.signal.rssi_dbm
                    )
                };
                kv_row(ui, "Configured", &configured_text, theme::TEXT_SECONDARY);
                kv_row(ui, "Effective SIM", &effective_text, effective_color);
                kv_row(ui, "SIM source", &source_text, source_color);
                kv_row(ui, "Network", &net_text, theme::TEXT_SECONDARY);

                if baseband
                    && resolved.source == crate::modem_usb::SimSource::DonorExport
                    && resolved.donor_carrier.as_deref() != Some(resolved.configured_carrier.as_str())
                {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Donor SIM ({}) takes precedence in Donor (Auto) mode; switch to Virtual or Custom to use {} without altering exported records",
                                resolved.donor_carrier.as_deref().unwrap_or(""),
                                resolved.configured_carrier
                            ))
                            .size(11.0)
                            .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                } else if (bb.sim_source != SimCardSource::Donor || bb.sim_state != SimCardState::Inserted)
                    && let Some(donor) = resolved.donor_carrier.as_deref()
                {
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        if ui.button(format!("Restore Donor SIM ({donor})")).clicked() {
                            bb.restore_donor_sim();
                            if let Err(err) = paths.save_baseband_config(device, &bb) {
                                *status = format!("Failed to save baseband config: {err}");
                            } else {
                                inspector_cache.invalidate();
                            }
                        }
                    });
                }
            }
        });
    }

    // 4. Wi-Fi (configurable AP & independent Device NIC, isolated per environment)
    ui.add_space(8.0);
    {
        use crate::wifi_config::{
            DEFAULT_GATEWAY, DEFAULT_IPV4, VALID_CHANNELS, WifiConfig, WifiConnectionState,
            WifiSecurity, WifiSourceMode,
        };
        let wifi_scope = format!("{}:{}", device.product_type(), active_profile_id);
        let saved_wifi = paths.wifi_config();
        if inspector_cache.wifi_draft.scope_key != wifi_scope {
            inspector_cache.wifi_draft.load_from(wifi_scope.clone(), &saved_wifi);
            if !session.is_running {
                crate::wireless::set_config(saved_wifi.clone());
            }
        }
        let live_wifi = crate::wireless::snapshot();
        let effective_state = if session.is_running {
            live_wifi.state
        } else {
            saved_wifi.state
        };
        let wifi_badge = match effective_state {
            WifiConnectionState::Connected => {
                Some(("● Connected", theme::LIVE, Color32::from_rgb(20, 38, 30)))
            }
            WifiConnectionState::Searching => {
                Some(("◐ Searching", theme::WARN, theme::WARN_BG))
            }
            WifiConnectionState::Disconnected => {
                Some(("○ Disconnected", theme::TEXT_MUTED, theme::BG_CONTROL))
            }
        };
        let active_env_name = active_profile
            .as_ref()
            .map(|p| crate::profiles::strip_redundant_serial(&p.name, &p.serial))
            .unwrap_or_else(|| device.display_name().to_owned());
        let default_identity_mac = if let Some((_, Ok(id))) = profile_state.virtual_identity.as_ref() {
            crate::donor::VirtualIdentity::format_mac(id.wifi_mac)
        } else {
            crate::wireless::adapter_mac_string()
        };

        let mut invalidate_wifi_cache = false;
        inspector_section(ui, "wifi", "Wi-Fi", wifi_badge, false, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            let draft = &mut inspector_cache.wifi_draft;

            // Per-environment isolation note
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Environment: {active_env_name} · saved per profile (never overwrites other environments)"
                    ))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                )
                .wrap(),
            );

            // Explicit simulated vs traffic-affecting legend
            egui::Frame::new()
                .fill(theme::BG_CONTROL)
                .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                .corner_radius(theme::RADIUS_CONTROL)
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Traffic impact: Connection state (Live) gates Guest outbound sockets; custom DNS (Next boot) routes Guest DNS lookups."
                            )
                            .size(10.5)
                            .color(theme::TEXT_SECONDARY),
                        )
                        .wrap(),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Simulated only: SSID, BSSID, Security, RSSI, Channel (Live) and Device MAC, IPv4, Gateway (Next boot) are Guest-visible and do not alter host macOS Wi-Fi or NAT."
                            )
                            .size(10.5)
                            .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });

            // Source mode selector
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Source").size(11.5).color(theme::TEXT_MUTED));
                for mode in [WifiSourceMode::Simulated, WifiSourceMode::HostMac] {
                    if ui
                        .selectable_label(draft.source == mode, mode.label())
                        .clicked()
                    {
                        draft.source = mode;
                        draft.dirty = true;
                    }
                }
            });

            if draft.source == WifiSourceMode::HostMac {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Request Mac Wi-Fi access…")
                        .on_hover_text("Request macOS Wi-Fi scan permission (applies now)")
                        .clicked()
                    {
                        crate::wireless::request_access();
                    }
                });
            }

            // Connection state (Live + affects Guest traffic)
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("State (Live · traffic)")
                        .size(11.5)
                        .color(theme::TEXT_SECONDARY),
                );
                for st in WifiConnectionState::ALL {
                    if ui
                        .selectable_label(draft.state == st, st.label())
                        .clicked()
                    {
                        draft.state = st;
                        draft.dirty = true;
                    }
                }
            });

            // Access Point group (Live · Simulated)
            ui.add_space(2.0);
            ui.label(
                RichText::new("Access Point · Live (Simulated)")
                    .size(11.5)
                    .color(theme::TEXT_PRIMARY)
                    .strong(),
            );
            let ap_editable = draft.source == WifiSourceMode::Simulated;
            ui.add_enabled_ui(ap_editable, |ui| {
                let ssid_bytes = draft.ssid.len();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("SSID").size(11.5).color(theme::TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let byte_col = if ssid_bytes == 0 || ssid_bytes > 32 {
                            theme::DANGER
                        } else {
                            theme::TEXT_MUTED
                        };
                        ui.label(
                            RichText::new(format!("{ssid_bytes}/32 B"))
                                .font(FontId::new(10.5, FontFamily::Monospace))
                                .color(byte_col),
                        );
                    });
                });
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut draft.ssid)
                            .desired_width(f32::INFINITY)
                            .hint_text("UTF-8 / Chinese SSID (1–32 bytes)"),
                    )
                    .changed()
                {
                    draft.dirty = true;
                }
                if let Some(err) = draft.field_error("ssid") {
                    ui.add(
                        egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap(),
                    );
                }

                ui.label(
                    RichText::new("AP BSSID (independent; never alters Device MAC)")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut draft.bssid)
                            .font(FontId::new(11.5, FontFamily::Monospace))
                            .desired_width(f32::INFINITY)
                            .hint_text("02:00:00:00:00:01"),
                    )
                    .changed()
                {
                    draft.dirty = true;
                }
                if let Some(err) = draft.field_error("bssid") {
                    ui.add(
                        egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap(),
                    );
                }

                // Security type
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Security").size(11.5).color(theme::TEXT_MUTED));
                    for sec in WifiSecurity::ALL {
                        if ui
                            .selectable_label(draft.security == sec, sec.label())
                            .clicked()
                        {
                            draft.security = sec;
                            draft.dirty = true;
                        }
                    }
                });

                // RSSI and Channel (separate horizontal rows so narrow windows never overlap)
                ui.horizontal(|ui| {
                    ui.label(RichText::new("RSSI").size(11.5).color(theme::TEXT_MUTED));
                    let mut rssi_i32 = i32::from(draft.rssi_dbm);
                    if ui
                        .add(
                            egui::DragValue::new(&mut rssi_i32)
                                .range(-100..=-20)
                                .suffix(" dBm"),
                        )
                        .changed()
                    {
                        draft.rssi_dbm = rssi_i32 as i16;
                        draft.dirty = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Channel").size(11.5).color(theme::TEXT_MUTED));
                    let band = if draft.channel <= 14 { "2.4G" } else { "5G" };
                    egui::ComboBox::from_id_salt("wifi_channel_combo")
                        .selected_text(format!("Ch {} ({band})", draft.channel))
                        .width(112.0)
                        .show_ui(ui, |ui| {
                            for &ch in VALID_CHANNELS {
                                let b = if ch <= 14 { "2.4G" } else { "5G" };
                                if ui
                                    .selectable_label(draft.channel == ch, format!("Ch {ch} ({b})"))
                                    .clicked()
                                {
                                    draft.channel = ch;
                                    draft.dirty = true;
                                }
                            }
                        });
                });
                if let Some(err) = draft.field_error("rssi_dbm").or_else(|| draft.field_error("channel")) {
                    ui.add(
                        egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap(),
                    );
                }
            });

            // Device NIC & Optional IPv4/Gateway/DNS group (Next boot)
            ui.add_space(4.0);
            ui.label(
                RichText::new(if session.is_running {
                    "Device NIC & IPv4 · Applies on next boot"
                } else {
                    "Device NIC & IPv4 · Next boot"
                })
                .size(11.5)
                .color(theme::TEXT_PRIMARY)
                .strong(),
            );

            ui.label(
                RichText::new("Device Wi-Fi MAC (optional; blank uses profile identity)")
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
            if ui
                .add(
                    egui::TextEdit::singleline(&mut draft.device_mac)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .desired_width(f32::INFINITY)
                        .hint_text(format!("{default_identity_mac} (identity default)")),
                )
                .changed()
            {
                draft.dirty = true;
            }
            if let Some(err) = draft.field_error("device_mac") {
                ui.add(egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap());
            }

            ui.label(
                RichText::new("IPv4 Address (optional · simulated)")
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
            if ui
                .add(
                    egui::TextEdit::singleline(&mut draft.ipv4)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .desired_width(f32::INFINITY)
                        .hint_text(format!(
                            "{}.{}.{}.{} (default)",
                            DEFAULT_IPV4[0], DEFAULT_IPV4[1], DEFAULT_IPV4[2], DEFAULT_IPV4[3]
                        )),
                )
                .changed()
            {
                draft.dirty = true;
            }
            if let Some(err) = draft.field_error("ipv4") {
                ui.add(egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap());
            }

            ui.label(
                RichText::new("Gateway / Router (optional · simulated)")
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
            if ui
                .add(
                    egui::TextEdit::singleline(&mut draft.gateway)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .desired_width(f32::INFINITY)
                        .hint_text(format!(
                            "{}.{}.{}.{} (default)",
                            DEFAULT_GATEWAY[0], DEFAULT_GATEWAY[1], DEFAULT_GATEWAY[2], DEFAULT_GATEWAY[3]
                        )),
                )
                .changed()
            {
                draft.dirty = true;
            }
            if let Some(err) = draft.field_error("gateway") {
                ui.add(egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap());
            }

            ui.label(
                RichText::new("DNS Servers (optional · affects Guest DNS traffic)")
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
            if ui
                .add(
                    egui::TextEdit::singleline(&mut draft.dns)
                        .font(FontId::new(11.5, FontFamily::Monospace))
                        .desired_width(f32::INFINITY)
                        .hint_text("Host /etc/resolv.conf (e.g. 1.1.1.1, 8.8.8.8)"),
                )
                .changed()
            {
                draft.dirty = true;
            }
            if let Some(err) = draft.field_error("dns") {
                ui.add(egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap());
            }

            // Action row: Apply & Reset
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let apply_label = if session.is_running {
                    "Apply Wi-Fi"
                } else {
                    "Save Wi-Fi"
                };
                if ui.button(apply_label).clicked() {
                    let candidate = draft.to_config();
                    match candidate.validate() {
                        Ok(valid) => {
                            let nic_changed = valid.device_mac != saved_wifi.device_mac
                                || valid.ipv4 != saved_wifi.ipv4
                                || valid.gateway != saved_wifi.gateway
                                || valid.dns != saved_wifi.dns;
                            match paths.save_wifi_config(&valid) {
                                Ok(()) => {
                                    crate::wireless::set_config(valid.clone());
                                    draft.load_from(wifi_scope.clone(), &valid);
                                    invalidate_wifi_cache = true;
                                    *status = if session.is_running && nic_changed {
                                        "Wi-Fi AP/state applied live; Device MAC & IPv4/Gateway/DNS apply on next boot".into()
                                    } else if session.is_running {
                                        "Wi-Fi settings applied live".into()
                                    } else {
                                        "Wi-Fi settings saved for active environment".into()
                                    };
                                }
                                Err(err) => {
                                    draft.errors = vec![("save".into(), format!("{err:#}"))];
                                }
                            }
                        }
                        Err(errs) => {
                            draft.errors = errs;
                            *status = "Fix invalid Wi-Fi address fields before applying".into();
                        }
                    }
                }
                if ui.button("Reset defaults").clicked() {
                    let def = WifiConfig::default();
                    if let Err(err) = paths.save_wifi_config(&def) {
                        draft.errors = vec![("save".into(), format!("{err:#}"))];
                    } else {
                        crate::wireless::set_config(def.clone());
                        draft.load_from(wifi_scope.clone(), &def);
                        invalidate_wifi_cache = true;
                        *status = "Wi-Fi reset to environment defaults".into();
                    }
                }
            });
            if let Some(err) = draft.field_error("save") {
                ui.add(egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER)).wrap());
            }

            // Effective summary block (read-only truth)
            ui.add_space(4.0);
            let eff_cfg = if session.is_running {
                crate::wireless::config()
            } else {
                saved_wifi.clone()
            };
            let eff_ip = eff_cfg.effective_ipv4();
            let eff_gw = eff_cfg.effective_gateway();
            let eff_dns = eff_cfg.dns.as_deref().unwrap_or("Host DNS");
            let eff_mac = if session.is_running {
                crate::wireless::adapter_mac_string()
            } else {
                eff_cfg
                    .device_mac
                    .clone()
                    .unwrap_or_else(|| format!("{default_identity_mac} (identity)"))
            };
            let outbound_text = if effective_state == WifiConnectionState::Connected {
                "Allowed (en0 UP)"
            } else {
                "Blocked (ENETUNREACH)"
            };
            let outbound_col = if effective_state == WifiConnectionState::Connected {
                theme::LIVE
            } else {
                theme::WARN
            };
            let ap_summary = match effective_state {
                WifiConnectionState::Connected => format!(
                    "{} · {} · Ch {} · {} dBm",
                    eff_cfg.ssid,
                    eff_cfg.security.label(),
                    eff_cfg.channel,
                    eff_cfg.rssi_dbm
                ),
                WifiConnectionState::Searching => format!("Searching (target {})", eff_cfg.ssid),
                WifiConnectionState::Disconnected => "Not connected".to_owned(),
            };
            kv_row(ui, "Effective AP", &ap_summary, theme::TEXT_PRIMARY);
            kv_row(ui, "Effective BSSID", &eff_cfg.bssid, theme::TEXT_SECONDARY);
            kv_row(ui, "Device Wi-Fi MAC", &eff_mac, theme::TEXT_SECONDARY);
            kv_row(
                ui,
                "IPv4 / Gateway",
                &format!(
                    "{}.{}.{}.{} / {}.{}.{}.{}",
                    eff_ip[0], eff_ip[1], eff_ip[2], eff_ip[3],
                    eff_gw[0], eff_gw[1], eff_gw[2], eff_gw[3]
                ),
                theme::TEXT_SECONDARY,
            );
            kv_row(ui, "DNS", eff_dns, theme::TEXT_SECONDARY);
            kv_row(ui, "Outbound traffic", outbound_text, outbound_col);
        });
        if invalidate_wifi_cache {
            inspector_cache.invalidate();
        }
    }

    // 5. Location & GPS (capability-aware Fixed / Map Picker / GPX Route / Signal Loss + live locationd observer)
    ui.add_space(8.0);
    {
        use crate::location_config::{
            LOCATION_PRESETS, LocationConfig, LocationMode, LocationSource,
            SAMPLE_GPX_CUPERTINO, parse_gpx_file, parse_gpx_xml,
        };
        use crate::location_sim::{
            LocationdState, SignalAvailability, evaluate_signal_availability,
        };

        let loc_scope = format!("{}:{}", device.product_type(), active_profile_id);
        let persisted_loc = paths.location_config();
        if inspector_cache.location_draft.scope_key != loc_scope {
            inspector_cache
                .location_draft
                .load_from(loc_scope.clone(), &persisted_loc);
        }
        let loc_snap = crate::location_sim::runtime_snapshot();
        let wifi_connected = if session.is_running {
            crate::wireless::outbound_traffic_allowed(true)
        } else {
            paths.wifi_config().state == crate::wifi_config::WifiConnectionState::Connected
        };
        let cellular_registered = device.has_baseband()
            && crate::modem_usb::enabled()
            && crate::modem_usb::active_profile().is_camped(true);
        let effective_avail = evaluate_signal_availability(
            device,
            &persisted_loc,
            wifi_connected,
            cellular_registered,
        );

        let loc_badge: Option<(&str, Color32, Color32)> = match &effective_avail {
            SignalAvailability::Active(_) => {
                if loc_snap.locationd_state == LocationdState::Ready && loc_snap.sim_applied {
                    Some(("● Live", theme::LIVE, Color32::from_rgb(22, 44, 34)))
                } else {
                    Some(("Configured", theme::ACCENT, theme::ACCENT_FILL))
                }
            }
            SignalAvailability::SignalLost => Some(("○ Signal lost", theme::DANGER, theme::DANGER_BG)),
            SignalAvailability::Unavailable(_) => Some(("◐ No signal", theme::WARN, theme::WARN_BG)),
            SignalAvailability::Disabled => Some(("Off", theme::TEXT_MUTED, theme::BG_CONTROL)),
        };

        let mut invalidate_loc_cache = false;
        inspector_section(
            ui,
            "location_gps",
            "Location & GPS",
            loc_badge,
            false,
            |ui| {
                let cap = if device.has_baseband() {
                    "GPS · Wi-Fi · Cellular"
                } else {
                    "Wi-Fi / Network (no GPS)"
                };
                kv_row(ui, "Hardware", cap, theme::TEXT_SECONDARY);

                // Honest live locationd observation — NEVER inferred from session.is_running!
                let (locd_text, locd_col) = match &loc_snap.locationd_state {
                    LocationdState::Ready => (
                        format!(
                            "● Checked in (PID {})",
                            loc_snap.locationd_pid.unwrap_or(0)
                        ),
                        theme::LIVE,
                    ),
                    LocationdState::Starting => (
                        format!(
                            "◐ Starting (PID {})",
                            loc_snap.locationd_pid.unwrap_or(0)
                        ),
                        theme::WARN,
                    ),
                    LocationdState::Exited(code) => (
                        format!("○ Exited ({code})"),
                        theme::DANGER,
                    ),
                    LocationdState::NotStarted => ("Not started".to_string(), theme::TEXT_MUTED),
                };
                kv_row(ui, "locationd", &locd_text, locd_col);
                let avail_summary = effective_avail.summary();
                kv_row(
                    ui,
                    "Signal",
                    &avail_summary,
                    match &effective_avail {
                        SignalAvailability::Active(_) => theme::LIVE,
                        SignalAvailability::SignalLost => theme::DANGER,
                        SignalAvailability::Unavailable(_) => theme::WARN,
                        SignalAvailability::Disabled => theme::TEXT_MUTED,
                    },
                );

                ui.add_space(4.0);
                let draft = &mut inspector_cache.location_draft;

                // Mode selector (Live via locationd com.apple.locationd.simulation)
                ui.label(RichText::new("Mode (Live)").size(11.0).color(theme::TEXT_MUTED));
                ui.horizontal_wrapped(|ui| {
                    for mode in [LocationMode::Disabled, LocationMode::Fixed, LocationMode::GpxRoute] {
                        if ui.selectable_label(draft.mode == mode, mode.label()).clicked() {
                            draft.mode = mode;
                            draft.dirty = true;
                        }
                    }
                });

                // Source selector (strictly capability-gated: iPod only offers Auto / Wi-Fi)
                ui.add_space(2.0);
                ui.label(RichText::new("Source").size(11.0).color(theme::TEXT_MUTED));
                ui.horizontal_wrapped(|ui| {
                    for src in LocationSource::allowed_for_device(device) {
                        if ui.selectable_label(draft.source == *src, src.label()).clicked() {
                            draft.source = *src;
                            draft.dirty = true;
                        }
                    }
                });
                if !device.has_baseband() {
                    ui.label(
                        RichText::new("iPod has no GPS/Cellular; Wi-Fi / Network requires Wi-Fi Connected.")
                            .size(10.5)
                            .color(theme::TEXT_MUTED),
                    );
                }

                // Signal loss toggle (Live)
                ui.add_space(2.0);
                if ui
                    .checkbox(&mut draft.signal_lost, "Simulate signal loss (Live)")
                    .changed()
                {
                    draft.dirty = true;
                }

                // Interactive offline world map picker + quick presets
                if draft.mode != LocationMode::Disabled {
                    ui.add_space(4.0);
                    let active_gpx_idx = (draft.mode == LocationMode::GpxRoute && !draft.gpx_points.is_empty())
                        .then_some(loc_snap.gpx_index.min(draft.gpx_points.len().saturating_sub(1)));
                    if draw_location_map_picker(
                        ui,
                        &mut draft.latitude,
                        &mut draft.longitude,
                        &draft.gpx_points,
                        active_gpx_idx,
                    ) {
                        if draft.mode == LocationMode::Disabled {
                            draft.mode = LocationMode::Fixed;
                        }
                        draft.dirty = true;
                    }
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        for preset in LOCATION_PRESETS {
                            if ui.small_button(preset.label).clicked() {
                                draft.mode = LocationMode::Fixed;
                                draft.latitude = format!("{:.5}", preset.latitude);
                                draft.longitude = format!("{:.5}", preset.longitude);
                                draft.altitude = format!("{:.1}", preset.altitude);
                                draft.dirty = true;
                            }
                        }
                    });
                }

                // Fixed coordinates & kinematics fields
                if draft.mode == LocationMode::Fixed {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Lat").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.latitude).desired_width(82.0)).changed() {
                            draft.dirty = true;
                        }
                        ui.label(RichText::new("Lon").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.longitude).desired_width(86.0)).changed() {
                            draft.dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Alt m").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.altitude).desired_width(60.0)).changed() {
                            draft.dirty = true;
                        }
                        ui.label(RichText::new("H-Acc").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.horizontal_accuracy).desired_width(52.0)).changed() {
                            draft.dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("V-Acc").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.vertical_accuracy).desired_width(52.0)).changed() {
                            draft.dirty = true;
                        }
                        ui.label(RichText::new("Spd m/s").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.speed).desired_width(48.0)).changed() {
                            draft.dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Course °").size(11.0).color(theme::TEXT_MUTED));
                        if ui.add(egui::TextEdit::singleline(&mut draft.course).desired_width(62.0)).changed() {
                            draft.dirty = true;
                        }
                        ui.label(RichText::new("(-1 = N/A)").size(10.0).color(theme::TEXT_MUTED));
                    });
                }

                // GPX route playback controls
                if draft.mode == LocationMode::GpxRoute {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.small_button("Sample Route").clicked() {
                            if let Ok(parsed) = parse_gpx_xml(SAMPLE_GPX_CUPERTINO) {
                                draft.gpx_path.clear();
                                draft.gpx_name = parsed.name;
                                draft.gpx_points = parsed.points;
                                draft.gpx_playing = true;
                                draft.dirty = true;
                                draft.error = None;
                            }
                        }
                        if ui.small_button("Browse GPX...").clicked() {
                            if let Ok(out) = std::process::Command::new("osascript")
                                .args([
                                    "-e",
                                    "POSIX path of (choose file with prompt \"Select GPX route\" of type {\"gpx\", \"xml\"})",
                                ])
                                .output()
                                && out.status.success()
                            {
                                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                                if !path.is_empty() {
                                    match parse_gpx_file(std::path::Path::new(&path)) {
                                        Ok(parsed) => {
                                            draft.gpx_path = path;
                                            draft.gpx_name = parsed.name;
                                            draft.gpx_points = parsed.points;
                                            draft.gpx_playing = true;
                                            draft.dirty = true;
                                            draft.error = None;
                                        }
                                        Err(e) => draft.error = Some(format!("GPX load failed: {e}")),
                                    }
                                }
                            }
                        }
                    });
                    let route_label = if draft.gpx_points.is_empty() {
                        "No GPX route loaded".to_string()
                    } else {
                        let name = draft.gpx_name.as_deref().unwrap_or("GPX Route");
                        let cur = if loc_snap.gpx_total > 0 {
                            (loc_snap.gpx_index + 1).min(loc_snap.gpx_total)
                        } else {
                            1
                        };
                        format!("{name} ({cur}/{})", draft.gpx_points.len())
                    };
                    kv_row(ui, "Route", &route_label, theme::TEXT_SECONDARY);

                    ui.horizontal(|ui| {
                        let play_lbl = if draft.gpx_playing { "Pause" } else { "Play" };
                        if ui
                            .add_enabled(!draft.gpx_points.is_empty(), egui::Button::new(play_lbl).small())
                            .clicked()
                        {
                            draft.gpx_playing = !draft.gpx_playing;
                            draft.dirty = true;
                        }
                        if ui.checkbox(&mut draft.gpx_loop, "Loop").changed() {
                            draft.dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Playback").size(11.0).color(theme::TEXT_MUTED));
                        for mult in [0.5_f64, 1.0, 2.0, 5.0] {
                            let selected = (draft.gpx_speed_multiplier - mult).abs() < 0.05;
                            if ui.selectable_label(selected, format!("{mult}x")).clicked() {
                                draft.gpx_speed_multiplier = mult;
                                draft.dirty = true;
                            }
                        }
                    });
                }

                // Inline validation error (never clobbers saved config)
                if let Some(err) = draft.error.as_deref() {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(err).size(11.0).color(theme::DANGER))
                            .wrap(),
                    );
                }

                // Apply / Save & Reset buttons
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let save_label = if session.is_running {
                        "Apply Location"
                    } else {
                        "Save Location"
                    };
                    if ui.button(save_label).clicked() {
                        match draft.build_config(device) {
                            Ok(cfg) => {
                                draft.error = None;
                                draft.dirty = false;
                                if let Err(e) = paths.save_location_config(&cfg) {
                                    draft.error = Some(format!("Save failed: {e}"));
                                } else {
                                    crate::location_sim::set_runtime_config(cfg);
                                    *status = "Location settings updated".into();
                                    invalidate_loc_cache = true;
                                }
                            }
                            Err(e) => {
                                draft.error = Some(e);
                            }
                        }
                    }
                    if ui.button("Reset").clicked() {
                        let def = LocationConfig::default();
                        draft.load_from(loc_scope.clone(), &def);
                        if let Err(e) = paths.save_location_config(&def) {
                            draft.error = Some(format!("Reset failed: {e}"));
                        } else {
                            crate::location_sim::set_runtime_config(def);
                            *status = "Location reset to off".into();
                            invalidate_loc_cache = true;
                        }
                    }
                });

                // Live readout of active fix + MIG ack counts
                if let Some(fix) = &loc_snap.current_fix {
                    ui.add_space(4.0);
                    let fix_str = format!("{:.5}, {:.5}", fix.latitude, fix.longitude);
                    let kin_str = format!("alt {:.0}m · ±{:.0}m · {:.1}m/s", fix.altitude, fix.horizontal_accuracy, fix.speed);
                    kv_row(ui, "Active fix", &fix_str, theme::LIVE);
                    kv_row(ui, "Kinematics", &kin_str, theme::TEXT_SECONDARY);
                }
                if loc_snap.mig_ok_count > 0 || loc_snap.mig_err_count > 0 {
                    let mig_str = format!("{} ok / {} err", loc_snap.mig_ok_count, loc_snap.mig_err_count);
                    kv_row(
                        ui,
                        "locationd MIG",
                        &mig_str,
                        if loc_snap.mig_err_count == 0 { theme::LIVE } else { theme::WARN },
                    );
                }
            },
        );
        if invalidate_loc_cache {
            inspector_cache.invalidate();
        }
    }

    // 5b. Instances (Multi-instance registry, volume-lock conflict recovery, copy & parallel launch)
    #[cfg(all(unix, target_os = "macos"))]
    {
        ui.add_space(8.0);
        let live_peers = inspector_cache
            .discovered_instances
            .iter()
            .filter(|i| i.alive)
            .count();
        let inst_badge_text = if live_peers > 0 {
            format!("{live_peers} live")
        } else if session.is_running {
            "1 live".to_owned()
        } else {
            "Single".to_owned()
        };
        let inst_badge = if live_peers >= 2 {
            Some((inst_badge_text.as_str(), theme::LIVE, Color32::from_rgb(20, 38, 30)))
        } else if inspector_cache.active_volume_lock_owner.is_some() && !session.is_running {
            Some(("Volume locked", theme::WARN, theme::WARN_BG))
        } else {
            Some((inst_badge_text.as_str(), theme::TEXT_SECONDARY, theme::BG_CONTROL))
        };
        let mut trigger_clone_copy = false;
        let mut trigger_launch_parallel: Option<bool> = None; // Some(false) = windowed, Some(true) = headless
        let mut refresh_instances = false;
        let current_inst_name = paths
            .instance_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                active_profile
                    .as_ref()
                    .map(|p| format!("{} ({})", p.name, paths.release.version))
                    .unwrap_or_else(|| format!("{} ({})", device.display_name(), paths.release.version))
            });
        let current_profile_label = active_profile
            .as_ref()
            .map(|p| format!("{} [{}]", p.name, &p.id[..p.id.len().min(16)]))
            .unwrap_or_else(|| "Default".to_owned());

        inspector_section(ui, "instances", "Instances", inst_badge, false, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            kv_row(ui, "Instance", &current_inst_name, theme::TEXT_PRIMARY);
            kv_row(
                ui,
                "Device / iOS",
                &format!("{} · iOS {}", device.display_name(), paths.release.version),
                theme::TEXT_SECONDARY,
            );
            kv_row(ui, "Profile", &current_profile_label, theme::TEXT_SECONDARY);
            kv_row(
                ui,
                "State / PID",
                &format!("{} {} · PID {}", session.state_glyph, session.state_label, std::process::id()),
                session.state_color,
            );
            kv_row(
                ui,
                "Mode",
                if paths.background_priority {
                    "Windowed · Background priority"
                } else {
                    "Windowed · Foreground priority"
                },
                theme::TEXT_MUTED,
            );

            if let Some(owner) = inspector_cache.active_volume_lock_owner.as_deref()
                && !session.is_running
            {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(theme::WARN_BG)
                    .stroke(Stroke::new(1.0_f32, theme::WARN_STROKE))
                    .corner_radius(theme::RADIUS_CONTROL)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Volume in use by another instance ({owner}). Two instances cannot write the same user volume."
                                ))
                                .size(11.5)
                                .color(theme::WARN),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        if ui.button("Create Volume Copy").clicked() {
                            trigger_clone_copy = true;
                        }
                    });
            }

            if let Some(notice) = inspector_cache.last_clone_notice.as_deref() {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(RichText::new(notice).size(11.0).color(theme::LIVE)).wrap(),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                if ui.button("Clone Volume Copy").clicked() {
                    trigger_clone_copy = true;
                }
                if ui.button("New Window").clicked() {
                    trigger_launch_parallel = Some(false);
                }
                if ui.button("Launch Headless").clicked() {
                    trigger_launch_parallel = Some(true);
                }
                if ui.button("Refresh").clicked() {
                    refresh_instances = true;
                }
            });

            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "System images share read-only; JIT caches share read and isolate write; each running instance owns an exclusive Profile volume.",
                    )
                    .size(10.5)
                    .color(theme::TEXT_MUTED),
                )
                .wrap(),
            );

            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Registered instances ({})",
                    inspector_cache.discovered_instances.len()
                ))
                .size(11.5)
                .color(theme::TEXT_SECONDARY)
                .strong(),
            );
            if inspector_cache.discovered_instances.is_empty() {
                ui.label(
                    RichText::new("No sibling instances registered in storage yet.")
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );
            } else {
                for disc in &inspector_cache.discovered_instances {
                    let rec = &disc.record;
                    let (st_label, st_color, st_bg) = match (disc.alive, rec.state.as_str()) {
                        (true, "starting") => ("Starting", theme::WARN, theme::WARN_BG),
                        (true, "stopping") => ("Stopping", theme::WARN, theme::WARN_BG),
                        (true, _) => ("Running", theme::LIVE, Color32::from_rgb(20, 38, 30)),
                        (false, "crashed") => ("Crashed", theme::DANGER, Color32::from_rgb(48, 22, 22)),
                        (false, "error") => ("Error", theme::DANGER, Color32::from_rgb(48, 22, 22)),
                        (false, _) => ("Stopped", theme::TEXT_MUTED, theme::BG_CONTROL),
                    };
                    egui::Frame::new()
                        .fill(theme::BG_STAGE)
                        .stroke(theme::hairline())
                        .corner_radius(theme::RADIUS_CONTROL)
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&rec.instance_name)
                                        .size(11.5)
                                        .color(theme::TEXT_PRIMARY)
                                        .strong(),
                                )
                                .wrap(),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                                quiet_tag(ui, st_label, st_color, st_bg);
                                quiet_tag(ui, &rec.mode, theme::TEXT_MUTED, theme::BG_CONTROL);
                            });
                            let prof_disp = rec
                                .profile_name
                                .as_deref()
                                .or(rec.profile_id.as_deref())
                                .unwrap_or("default");
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} · iOS {} · Profile: {} · PID {}",
                                        rec.device, rec.ios, prof_disp, rec.pid
                                    ))
                                    .size(10.5)
                                    .color(theme::TEXT_SECONDARY),
                                )
                                .wrap(),
                            );
                            let mut eps = Vec::new();
                            if let Some(p) = rec.ssh_port {
                                eps.push(format!("SSH:{p}"));
                            }
                            if let Some(g) = rec.gdb_addr.as_deref() {
                                eps.push(format!("GDB:{g}"));
                            }
                            if rec.control_socket.is_some() {
                                eps.push("MCP sock".to_owned());
                            }
                            if rec.usbmuxd_socket.is_some() {
                                eps.push("usbmuxd".to_owned());
                            }
                            eps.push(format!("BG:{}w", rec.bg_workers));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(eps.join(" · "))
                                        .size(10.0)
                                        .color(theme::TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                }
            }
        });

        if trigger_clone_copy
            && let Some(dir) = config_dir.as_deref()
        {
            match crate::profiles::clone_environment_with_volume(
                dir,
                storage_dir.as_deref(),
                &active_profile_id,
                paths.release,
                None,
                true,
            ) {
                Ok(res) => {
                    let msg = if res.volume_copied {
                        let mb = res.copied_volume_bytes as f64 / 1e6;
                        format!(
                            "Created copy '{}' ({:.1} MB snapshot{})",
                            res.profile.name,
                            mb,
                            if res.source_locked { ", from last saved snapshot" } else { "" }
                        )
                    } else {
                        format!("Created fresh sibling environment '{}'", res.profile.name)
                    };
                    if !busy {
                        paths.settings.set_active_profile(device, Some(res.profile.id.clone()));
                        let _ = paths.save_settings();
                    }
                    inspector_cache.last_clone_notice = Some(msg.clone());
                    *status = msg;
                    profile_state.invalidate();
                    inspector_cache.invalidate();
                }
                Err(err) => {
                    *status = format!("Clone volume failed: {err:#}");
                }
            }
        }
        if let Some(headless) = trigger_launch_parallel
            && let (Some(dir), Some(storage)) = (config_dir.as_deref(), storage_dir.as_deref())
        {
            // Always clone an isolated sibling copy when spawning a parallel instance
            // so the new instance never collides on the current window's data volume.
            match crate::profiles::clone_environment_with_volume(
                dir,
                Some(storage),
                &active_profile_id,
                paths.release,
                None,
                true,
            ) {
                Ok(res) => {
                    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("armv7-runtime"));
                    let inst_label = format!(
                        "{} {}",
                        res.profile.name,
                        if headless { "Headless" } else { "Window" }
                    );
                    let inst_id = crate::instances::sanitize_id(&format!(
                        "{}-{}",
                        res.profile.id,
                        crate::instances::unix_now_ms() % 100_000
                    ));
                    let sock = crate::instances::default_control_socket_path(storage, &inst_id);
                    let log_p = crate::instances::default_log_path(storage, &inst_id);
                    let mut cmd = std::process::Command::new(exe);
                    cmd.args([
                        "--device",
                        paths.release.device.product_type(),
                        "--ios",
                        paths.release.version,
                        "--profile",
                        &res.profile.id,
                        "--instance",
                        &inst_label,
                    ]);
                    cmd.arg("--control-socket").arg(&sock);
                    cmd.arg("--log-file").arg(&log_p);
                    if headless {
                        cmd.args(["--background", "--run", "/sbin/launchd"]);
                        cmd.env("ALUMINA_NO_DISPLAY", "1");
                    }
                    match cmd.spawn() {
                        Ok(child) => {
                            let msg = format!(
                                "Launched {} instance '{}' (PID {}, profile {})",
                                if headless { "headless" } else { "windowed" },
                                inst_label,
                                child.id(),
                                res.profile.id
                            );
                            inspector_cache.last_clone_notice = Some(msg.clone());
                            *status = msg;
                            profile_state.invalidate();
                            inspector_cache.invalidate();
                        }
                        Err(err) => {
                            *status = format!("Failed to spawn parallel instance: {err}");
                        }
                    }
                }
                Err(err) => {
                    *status = format!("Prepare parallel profile failed: {err:#}");
                }
            }
        }
        if refresh_instances {
            inspector_cache.invalidate();
        }
    }

    // 6. Developer Options (Cydia overlay + Data & Storage + Compiled Cache)
    ui.add_space(8.0);
    let dev_badge = if paths.cydia_enabled() {
        Some(("Cydia ON · Next boot", theme::WARN, theme::WARN_BG))
    } else {
        Some(("Next boot", theme::TEXT_MUTED, theme::BG_CONTROL))
    };
    inspector_section(ui, "developer_options", "Developer Options", dev_badge, true, |ui| {
        let cli_forced = paths.dev_overlay.cydia;
        let mut cydia = paths.cydia_enabled();
        ui.add_enabled_ui(!busy && !cli_forced, |ui| {
            if ui.checkbox(&mut cydia, "Enable Cydia developer overlay").changed() {
                paths.settings.cydia_overlay = cydia;
                saved(paths, status, inspector_cache);
            }
        });
        if cli_forced {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Enabled for this launch by --cydia")
                    .size(11.5)
                    .color(theme::WARN),
            );
        }
        match inspector_cache.cydia_source.as_ref() {
            Some(Ok(_)) => kv_row(ui, "Archive", "freeze.tar.gz ready", theme::LIVE),
            Some(Err(_)) => kv_row(ui, "Archive", "freeze.tar.gz not found", theme::WARN),
            None => {}
        }
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "In-memory overlay (Cydia.app, dpkg, apt). Does not modify system.raw; stop and restart the guest to apply. Turning it off removes Cydia on the next boot and clears its SpringBoard icon cache without erasing your data volume.",
                )
                .size(11.0)
                .color(theme::TEXT_MUTED),
            )
            .wrap(),
        );

        ui.add_space(8.0);
        ui.painter().line_segment(
            [
                Pos2::new(ui.max_rect().left(), ui.cursor().top()),
                Pos2::new(ui.max_rect().right(), ui.cursor().top()),
            ],
            theme::hairline(),
        );
        ui.add_space(8.0);
        ui.label(RichText::new("Data & Storage").size(12.0).color(theme::TEXT_PRIMARY).strong());
        ui.add_space(4.0);
        let vol_text = match (inspector_cache.volume_exists, session.is_running) {
            (true, _) => format!("Saved · {:.1} MB", inspector_cache.volume_mb),
            (false, true) => "New · saves on stop".to_owned(),
            (false, false) => "New · on next launch".to_owned(),
        };
        kv_row(
            ui,
            "Data volume",
            &vol_text,
            if inspector_cache.volume_exists { theme::TEXT_PRIMARY } else { theme::TEXT_MUTED },
        );
        kv_row(
            ui,
            "System image",
            if inspector_cache.has_system { "Installed" } else { "Not installed" },
            if inspector_cache.has_system { theme::LIVE } else { theme::TEXT_MUTED },
        );
        kv_row(
            ui,
            "IPSW cache",
            if inspector_cache.has_ipsw { "Cached" } else { "None" },
            if inspector_cache.has_ipsw { theme::TEXT_SECONDARY } else { theme::TEXT_MUTED },
        );
        if let Some(storage) = storage_dir.as_ref() {
            let full = storage.display().to_string();
            let short = if paths.settings.storage_dir.is_none() {
                "Default (~Library/Application Support/Alumina)".to_owned()
            } else {
                full.clone()
            };
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(short)
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(theme::TEXT_MUTED),
                )
                .truncate(),
            )
            .on_hover_text(full);
        }
        ui.add_space(8.0);
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Choose folder…").clicked()
                    && let Some(path) = crate::settings::choose_path(true)
                {
                    paths.settings.storage_dir = if paths.config_dir.as_deref() == Some(path.as_path()) {
                        None
                    } else {
                        Some(path)
                    };
                    *confirm_erase = false;
                    *cache_status = None;
                    saved(paths, status, inspector_cache);
                }
                if paths.settings.storage_dir.is_some() && ui.button("Use default").clicked() {
                    paths.settings.storage_dir = None;
                    *confirm_erase = false;
                    *cache_status = None;
                    saved(paths, status, inspector_cache);
                }
                if inspector_cache.volume_exists && !*confirm_erase
                    && toolbar_button(ui, "erase_vol", None, "Erase data…", ButtonTone::Danger, None).clicked()
                {
                    *confirm_erase = true;
                }
            });
            if inspector_cache.volume_exists && *confirm_erase {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("Erase apps, settings and activation state for this profile?")
                            .size(11.5)
                            .color(theme::WARN),
                    )
                    .wrap(),
                );
                ui.horizontal(|ui| {
                    if toolbar_button(ui, "confirm_erase_vol", None, "Confirm erase", ButtonTone::Danger, None).clicked() {
                        *status = paths
                            .erase_data_volume()
                            .err()
                            .map(|error| format!("{error:#}"))
                            .unwrap_or_else(|| "Data volume erased".into());
                        *confirm_erase = false;
                        inspector_cache.invalidate();
                    }
                    if ui.button("Cancel").clicked() {
                        *confirm_erase = false;
                    }
                });
            }
        });

        ui.add_space(8.0);
        ui.painter().line_segment(
            [
                Pos2::new(ui.max_rect().left(), ui.cursor().top()),
                Pos2::new(ui.max_rect().right(), ui.cursor().top()),
            ],
            theme::hairline(),
        );
        ui.add_space(8.0);
        ui.label(RichText::new("Compiled Cache").size(12.0).color(theme::TEXT_PRIMARY).strong());
        ui.add_space(4.0);
        let bundled = device == crate::pack::Device::IPhone4_1 && paths.release.build == "9A334";
        if bundled {
            kv_row(ui, "Status", "Built-in native cache", theme::LIVE);
        } else if let Some(job) = precompile {
            let (done, total, groups, native, stage) = job.progress.snapshot();
            ui.add(egui::Label::new(RichText::new(stage).size(12.0).color(theme::TEXT_SECONDARY)).wrap());
            let frac = if total > 0 { (done as f32 / total as f32).clamp(0., 1.) } else { 0. };
            ui.add(egui::ProgressBar::new(frac).show_percentage());
            if groups > 0 {
                ui.label(
                    RichText::new(format!("{native} native / {groups} blocks · {done}/{total} functions"))
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(theme::TEXT_MUTED),
                );
            }
            if ui.button("Cancel").clicked() {
                cache_action = CacheAction::Cancel;
            }
        } else if let Some(storage) = storage_dir.as_ref() {
            let key = format!("{}:{}", storage.display(), paths.release.fingerprint());
            if cache_status.as_ref().is_none_or(|(k, _)| k != &key) {
                let inspected = crate::startup::inspect_disk_cache(
                    &paths.release.jit_cache_dir(storage),
                    &paths.release.fingerprint(),
                );
                *cache_status = Some((key, inspected));
            }
            let info = &cache_status.as_ref().unwrap().1;
            if info.valid {
                let mb = info.bytes as f64 / 1e6;
                let (state_label, color) = if info.precompiled {
                    ("Precompiled", theme::LIVE)
                } else {
                    ("Warm", theme::TEXT_PRIMARY)
                };
                kv_row(ui, "Status", state_label, color);
                kv_row(
                    ui,
                    "Blocks",
                    &format!("{} · {mb:.1} MB", format_count(info.native)),
                    theme::TEXT_SECONDARY,
                );
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new("Not built · precompile for faster first boot")
                            .size(11.5)
                            .color(theme::TEXT_MUTED),
                    )
                    .wrap(),
                );
            }
            ui.add_space(4.0);
            let label = if info.valid && info.precompiled {
                "Rebuild cache"
            } else {
                "Precompile cache"
            };
            if ui
                .add_enabled(!busy, egui::Button::new(label))
                .on_hover_text("Builds compiled JIT cache immediately while stopped")
                .on_disabled_hover_text("Stop the guest before rebuilding the cache")
                .clicked()
            {
                cache_action = CacheAction::Start;
            }
        }
    });

    // 7. Advanced (collapsed by default)
    ui.add_space(8.0);
    inspector_section(
        ui,
        "advanced",
        "Advanced",
        Some(("Next boot", theme::TEXT_MUTED, theme::BG_CONTROL)),
        false,
        |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                ui.label(RichText::new("Guest program").size(12.0).color(theme::TEXT_MUTED));
                ui.add_space(4.0);
                egui::ComboBox::from_id_salt("program")
                    .selected_text(RichText::new(guest.as_str()).font(FontId::new(11.5, FontFamily::Monospace)))
                    .width((ui.available_width() - 4.0).max(160.0))
                    .show_ui(ui, |u| {
                        for name in [
                            "/sbin/launchd",
                            "/Developer/host/hello_dyn",
                            "/Developer/host/gles2",
                            "/Developer/host/procs",
                            "/Developer/host/machipc",
                            "/Developer/host/hello_static_arm",
                            "/Developer/host/hello_static_thumb",
                        ] {
                            u.selectable_value(guest, name.into(), name);
                        }
                    });
                ui.add_space(4.0);
                ui.checkbox(jit, "Enable JIT");
            });
        },
    );

    ui.add_space(8.0);
    cache_action
}

impl mq::EventHandler for Desktop {
    fn update(&mut self) {
        WAKE_PENDING.store(false, Ordering::Release);
        self.collect()
    }

    fn draw(&mut self) {
        let now = Instant::now();
        let previous_frame = self.last_frame;
        self.graphics
            .begin_default_pass(mq::PassAction::clear_color(0.059, 0.059, 0.063, 1.));
        self.graphics.end_render_pass();
        let mut session_action = SessionUiAction::None;
        let running = self.session.is_running();
        let session_busy = self.session.is_busy();
        let accepts_input = self.session.accepts_guest_input();
        #[cfg(target_os = "macos")]
        let precompiling = self.precompile.is_some();
        #[cfg(not(target_os = "macos"))]
        let precompiling = false;
        let can_launch = self.session.can_launch_at(now, precompiling);
        #[cfg(target_os = "macos")]
        let mut cache_action = CacheAction::None;
        let screen = self.screen_size();

        self.ui.run(&mut *self.graphics, |_, ctx| {
            if self.session.needs_continuous_repaint(now) {
                ctx.request_repaint();
            }
            if self.smoke && !session_busy {
                let dpi = mq::window::dpi_scale();
                let (width, height) = mq::window::screen_size();
                let px = ctx.screen_rect().size() * ctx.pixels_per_point();
                assert_eq!(ctx.native_pixels_per_point(), Some(dpi));
                assert!((px.x - width).abs() <= 1.0 && (px.y - height).abs() <= 1.0);
                println!(
                    "Native window scale {dpi}, framebuffer {width} × {height}, viewport {} × {} points",
                    ctx.screen_rect().width(),
                    ctx.screen_rect().height()
                );
            }
            let frame = self.screen.lock().unwrap().clone();
            #[cfg(target_os = "macos")]
            let mut selected_zoom: Option<DisplayZoomChoice> = None;

            // =================================================================
            // TOP BAR: 3-zone calibrated workbench toolbar (44px, zero wrap)
            // Left: Target & Run | Center: Safe hardware + zoom | Right: Panels + isolated Restart/Stop
            // =================================================================
            TopBottomPanel::top("controls")
                .exact_height(44.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_CHROME)
                        .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_centered(|u| {
                        // --- ZONE 1 (Left): Target selection / active target pill + primary Run CTA ---
                        #[cfg(target_os = "macos")]
                        if self.paths.config_dir.is_some() {
                            if session_busy {
                                let pill_dot = self.session.status_dot_color(precompiling, false);
                                egui::Frame::new()
                                    .fill(theme::BG_CARD)
                                    .stroke(theme::hairline())
                                    .corner_radius(theme::RADIUS_CONTROL)
                                    .inner_margin(Margin::symmetric(10, 4))
                                    .show(u, |u| {
                                        u.set_height(18.0);
                                        u.horizontal_centered(|u| {
                                            let (dot_rect, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                            u.painter().circle_filled(dot_rect.center(), 3.5, pill_dot);
                                            u.label(
                                                RichText::new(self.paths.release.device.display_name())
                                                    .size(12.5)
                                                    .color(theme::TEXT_PRIMARY)
                                                    .strong(),
                                            );
                                            u.label(
                                                RichText::new("·")
                                                    .size(12.5)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                            u.label(
                                                RichText::new(format!("iOS {}", self.paths.release.version))
                                                    .size(12.5)
                                                    .color(theme::TEXT_SECONDARY),
                                            );
                                        });
                                    })
                                    .response
                                    .on_hover_text(format!(
                                        "{} · {} ({})\nWait until the guest stops cleanly to switch device or iOS version",
                                        self.paths.release.device.product_type(),
                                        self.paths.release.version,
                                        self.paths.release.build,
                                    ));
                            } else {
                                u.add_enabled_ui(!precompiling, |u| {
                                    egui::ComboBox::from_id_salt("device-model")
                                        .selected_text(self.paths.release.device.display_name())
                                        .show_ui(u, |u| {
                                            for device in crate::pack::Device::ALL {
                                                if crate::firmware::Release::offered(device).next().is_none() {
                                                    continue;
                                                }
                                                if u.selectable_label(
                                                    self.paths.release.device == device,
                                                    device.display_name(),
                                                )
                                                .on_hover_text(device.product_type())
                                                .clicked()
                                                    && self.paths.release.device != device
                                                {
                                                    let screen_changed = self.paths.release.device.screen_size() != device.screen_size();
                                                    let next = crate::firmware::Release::offered(device)
                                                        .find(|release| release.version == self.paths.release.version)
                                                        .or_else(|| crate::firmware::Release::default_for_device(device));
                                                    if let Some(next) = next {
                                                        self.paths.select(next);
                                                    }
                                                    if screen_changed {
                                                        self.display_fit = true;
                                                    }
                                                    self.texture = None;
                                                    self.grayscale_texture = None;
                                                    self.grayscale_frame_seq = 0;
                                                    self.uploaded_pixels = None;
                                                    self.confirm_erase = false;
                                                    self.cache_status = None;
                                                    self.inspector_cache.invalidate();
                                                }
                                            }
                                        });
                                    egui::ComboBox::from_id_salt("ios-version")
                                        .selected_text(format!("iOS {}", self.paths.release.version))
                                        .show_ui(u, |u| {
                                            for release in crate::firmware::Release::offered(self.paths.release.device) {
                                                if u.selectable_label(
                                                    std::ptr::eq(self.paths.release, release),
                                                    format!("iOS {} ({})", release.version, release.build),
                                                )
                                                .clicked()
                                                {
                                                    self.paths.select(release);
                                                    self.confirm_erase = false;
                                                    self.cache_status = None;
                                                    self.inspector_cache.invalidate();
                                                }
                                            }
                                        });
                                });
                            }
                        }

                        if !session_busy {
                            u.add_enabled_ui(can_launch, |u| {
                                let resp = toolbar_button(
                                    u,
                                    "run_cta",
                                    Some(Icon::Play),
                                    "Run",
                                    ButtonTone::Primary,
                                    None,
                                );
                                let resp = if self.session.in_relaunch_guard(now) {
                                    resp.on_disabled_hover_text("Recently stopped — brief guard prevents accidental double-click launch")
                                } else {
                                    resp.on_hover_text("Start guest session")
                                };
                                if resp.clicked() {
                                    session_action = SessionUiAction::Run;
                                }
                            });
                        }

                        // --- ZONE 2 (Center-Left): Frequent safe hardware keys & display scale ---
                        toolbar_divider(u);
                        if accepts_input && self.guest == "/sbin/launchd" {
                            if toolbar_button(u, "hw_home", Some(Icon::Home), "Home", ButtonTone::Secondary, None)
                                .on_hover_text("Press Home button")
                                .clicked()
                            {
                                crate::input::enqueue(&self.input, 4, 0., 0.);
                                crate::input::enqueue(&self.input, 5, 0., 0.);
                            }
                            if toolbar_button(u, "hw_lock", Some(Icon::Lock), "Lock", ButtonTone::Secondary, None)
                                .on_hover_text("Sleep / Wake button")
                                .clicked()
                            {
                                crate::input::enqueue(&self.input, 6, 0., 0.);
                                crate::input::enqueue(&self.input, 7, 0., 0.);
                            }
                        }
                        #[cfg(target_os = "macos")]
                        egui::ComboBox::from_id_salt("guest-display-scale")
                            .selected_text(
                                RichText::new(if self.display_fit {
                                    format!("Fit {}%", self.display_percent.round() as i32)
                                } else {
                                    format!("{}%", (self.display_percent * 10.).round() / 10.)
                                })
                                .font(FontId::new(12.0, FontFamily::Monospace)),
                            )
                            .width(86.)
                            .show_ui(u, |u| {
                                if u.selectable_label(self.display_fit, "Fit").clicked() {
                                    selected_zoom = Some(DisplayZoomChoice::Fit);
                                }
                                for percent in [50., 75., 100.] {
                                    if u.selectable_label(
                                        !self.display_fit && (self.display_percent - percent).abs() < 0.05,
                                        format!("{percent}%"),
                                    )
                                    .clicked()
                                    {
                                        selected_zoom = Some(DisplayZoomChoice::Percent(percent));
                                    }
                                }
                            });

                        // --- ZONE 3 (Right): Isolated Session Power (far right!) + Workspace Toggles ---
                        u.with_layout(Layout::right_to_left(Align::Center), |u| {
                            let power_action = render_toolbar_power_zone(u, &self.session, now);
                            if power_action != SessionUiAction::None {
                                session_action = power_action;
                            }

                            #[cfg(target_os = "macos")]
                            u.menu_button(
                                RichText::new("Wi-Fi").size(12.5).color(theme::TEXT_SECONDARY),
                                |u| {
                                    let wifi = crate::wireless::snapshot();
                                    let state_text = wifi.state.label();
                                    u.label(
                                        RichText::new(format!(
                                            "{} · {state_text}",
                                            if wifi.simulated { "Simulated Wi-Fi" } else { "Mac Wi-Fi" }
                                        ))
                                        .size(12.5)
                                        .color(theme::TEXT_PRIMARY)
                                        .strong(),
                                    );
                                    if !wifi.simulated && wifi.current.is_none() {
                                        u.label(
                                            RichText::new("Mac Wi-Fi disconnected")
                                                .size(12.0)
                                                .color(theme::TEXT_MUTED),
                                        );
                                    }
                                    if !wifi.networks.is_empty() {
                                        u.add_space(4.0);
                                        for (name, ap) in &wifi.networks {
                                            let connected = wifi.current.as_ref() == Some(name);
                                            u.horizontal(|u| {
                                                let col = if connected { theme::LIVE } else { theme::TEXT_SECONDARY };
                                                u.label(RichText::new(name).size(12.0).color(col));
                                                u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                                    let meta = if connected {
                                                        format!("{} · {} dBm · connected", ap.security.label(), ap.rssi)
                                                    } else {
                                                        format!("{} · {} dBm", ap.security.label(), ap.rssi)
                                                    };
                                                    u.label(
                                                        RichText::new(meta)
                                                            .font(FontId::new(11.5, FontFamily::Monospace))
                                                            .color(theme::TEXT_MUTED),
                                                    );
                                                });
                                            });
                                        }
                                    }
                                    u.add_space(4.0);
                                    u.label(
                                        RichText::new(format!(
                                            "Device MAC: {} · Edit in Device → Wi-Fi",
                                            crate::wireless::adapter_mac_string()
                                        ))
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                    );
                                },
                            );

                            #[cfg(target_os = "macos")]
                            if self.paths.config_dir.is_some() {
                                let custom_flag = self.guest != "/sbin/launchd" || !self.jit;
                                let dot = custom_flag.then_some(theme::WARN);
                                let resp = toolbar_button(
                                    u,
                                    "toggle_device",
                                    Some(Icon::Device),
                                    "Device",
                                    ButtonTone::Toggle(self.device_panel),
                                    dot,
                                );
                                let resp = if custom_flag {
                                    resp.on_hover_text("Device inspector (custom guest or JIT disabled)")
                                } else {
                                    resp.on_hover_text("Toggle device inspector")
                                };
                                if resp.clicked() {
                                    self.device_panel = !self.device_panel;
                                    if self.device_panel {
                                        self.inspector_cache.invalidate();
                                    }
                                }
                            }

                            if toolbar_button(
                                u,
                                "toggle_console",
                                Some(Icon::Console),
                                "Console",
                                ButtonTone::Toggle(self.show_console),
                                None,
                            )
                            .on_hover_text("Toggle guest console")
                            .clicked()
                            {
                                self.show_console = !self.show_console;
                            }
                        });
                    });
                });

            // =================================================================
            // BOTTOM STATUS BAR: Single calm 28px instrument strip
            // Left: Live dot + status + baseband state | Right: Unified mono telemetry
            // =================================================================
            TopBottomPanel::bottom("status")
                .exact_height(28.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_CHROME)
                        .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                        .inner_margin(Margin::symmetric(12, 4)),
                )
                .show(ctx, |u| {
                    u.horizontal_centered(|u| {
                        let notice_is_error =
                            self.status.contains("error") || self.status.contains("failed");
                        let dot_color = self.session.status_dot_color(precompiling, notice_is_error);
                        let (dot_rect, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        u.painter().circle_filled(dot_rect.center(), 3.2, dot_color);

                        let status_text = self.session.status_bar_text(now, &self.status);
                        let status_tip = self.session.status_tooltip(&self.paths.pack.display().to_string());
                        u.label(RichText::new(&status_text).size(12.0).color(theme::TEXT_PRIMARY))
                            .on_hover_text(status_tip);
                        if !self.status.is_empty() && !matches!(self.session.state, SessionState::Idle) {
                            toolbar_divider(u);
                            u.label(
                                RichText::new(&self.status)
                                    .size(11.5)
                                    .color(if notice_is_error {
                                        theme::DANGER
                                    } else {
                                        theme::TEXT_MUTED
                                    }),
                            );
                        }

                        #[cfg(target_os = "macos")]
                        if self.paths.config_dir.is_some() && self.paths.release.device.has_baseband() {
                            toolbar_divider(u);
                            let bb_on = self.paths.baseband_enabled();
                            u.label(
                                RichText::new(if bb_on { "Baseband on" } else { "Baseband off" })
                                    .size(11.5)
                                    .color(if bb_on { theme::TEXT_SECONDARY } else { theme::TEXT_MUTED }),
                            );
                        }
                        #[cfg(target_os = "macos")]
                        if self.paths.cydia_enabled() {
                            toolbar_divider(u);
                            u.label(
                                RichText::new("Cydia overlay")
                                    .size(11.5)
                                    .color(theme::WARN),
                            );
                        }

                        // Single unified telemetry readout on the right (no top-bar duplication)
                        if running || frame.perf.active {
                            u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                let recording = crate::perf_trace::active();
                                let rec_label = if let Some(secs) = crate::perf_trace::elapsed_secs() {
                                    format!("● Rec {:.0}s", secs)
                                } else {
                                    "Profile".to_string()
                                };
                                let rec_btn = egui::Button::new(
                                    RichText::new(rec_label)
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(if recording { theme::DANGER } else { theme::TEXT_SECONDARY }),
                                )
                                .fill(if recording { theme::DANGER_BG } else { theme::BG_CONTROL })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if recording { theme::DANGER_STROKE } else { theme::HAIRLINE_SOLID },
                                ))
                                .corner_radius(CornerRadius::same(4));
                                let rec_resp = u.add(rec_btn).on_hover_text(
                                    if let Some((path, frames, hitches, stalls, _)) = crate::perf_trace::current_stats() {
                                        format!(
                                            "Recording perf trace to:\n{}\nFrames: {} · Hitches ≥50ms: {} · Stalls: {}\nClick to stop and save",
                                            path.display(),
                                            frames,
                                            hitches,
                                            stalls,
                                        )
                                    } else {
                                        "Record per-frame stutter, JIT/GL/syscall & touch trace to JSONL".to_string()
                                    },
                                );
                                if rec_resp.clicked() {
                                    if recording {
                                        if let Some(summary) = crate::perf_trace::stop() {
                                            let file_name = summary
                                                .path
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("perf.jsonl");
                                            self.status = format!(
                                                "Saved {file_name} ({} frames, {} hitches)",
                                                summary.frames, summary.hitches_50ms
                                            );
                                            eprintln!(
                                                "perf-trace saved {} ({} frames, {} hitches>=50ms, {} stalls, {:.1}s)",
                                                summary.path.display(),
                                                summary.frames,
                                                summary.hitches_50ms,
                                                summary.stalls,
                                                summary.elapsed_secs,
                                            );
                                        }
                                    } else {
                                        #[cfg(target_os = "macos")]
                                        let (base, dev, build) = (
                                            self.paths.storage_dir(),
                                            self.paths.release.device.product_type(),
                                            self.paths.release.build,
                                        );
                                        #[cfg(not(target_os = "macos"))]
                                        let (base, dev, build) = (None::<std::path::PathBuf>, "guest", "unknown");
                                        let path = crate::perf_trace::default_profile_path(base.as_deref(), dev, build);
                                        match crate::perf_trace::start(path, dev, build, screen) {
                                            Ok(saved) => {
                                                let file_name = saved
                                                    .file_name()
                                                    .and_then(|n| n.to_str())
                                                    .unwrap_or("perf.jsonl");
                                                self.status = format!("Profiling → {file_name}");
                                                eprintln!("perf-trace recording to {}", saved.display());
                                            }
                                            Err(err) => {
                                                self.status = format!("Profile error: {err}");
                                            }
                                        }
                                    }
                                }
                                u.add_space(8.0);
                                let perf_color = if running {
                                    if frame.perf.fps >= 55.0 {
                                        theme::LIVE
                                    } else {
                                        theme::TEXT_PRIMARY
                                    }
                                } else {
                                    theme::TEXT_MUTED
                                };
                                let detail = format!(
                                    "{:.1} FPS · {:.1} ms · {:.1} MIPS · JIT {} · Hit {:.1}%",
                                    frame.perf.fps,
                                    frame.perf.frame_ms,
                                    frame.perf.mips,
                                    format_count(frame.perf.native_blocks),
                                    frame.perf.lift_hit_rate,
                                );
                                u.label(
                                    RichText::new(detail)
                                        .font(FontId::new(11.5, FontFamily::Monospace))
                                        .color(perf_color),
                                )
                                .on_hover_text(format_perf_tooltip(&frame.perf));
                            });
                        }
                    });
                });

            #[cfg(target_os = "macos")]
            if let Some(choice) = selected_zoom {
                match choice {
                    DisplayZoomChoice::Fit => self.display_fit = true,
                    DisplayZoomChoice::Percent(percent) => {
                        self.display_fit = false;
                        self.display_percent = percent;
                    }
                }
            }

            if self.last_frame != frame.sequence {
                self.last_frame = frame.sequence;
                let ui_perf = crate::perf_trace::active();
                let ui_start = ui_perf.then(Instant::now);
                let present_to_ui_ms = if ui_perf {
                    frame
                        .last_present
                        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0)
                } else {
                    0.0
                };
                if let Some(pixels) = &frame.pixels {
                    let width = screen.width;
                    let stride = screen.stride();
                    let mut diff_ms = 0.0;
                    let mut upload_ms = 0.0;
                    let mut uploaded_rows = 0usize;
                    if let (Some(texture), Some(previous)) = (&mut self.texture, &self.uploaded_pixels) {
                        let t_diff = ui_perf.then(Instant::now);
                        let rows = changed_rows(previous, pixels, stride);
                        if let Some(t) = t_diff {
                            diff_ms = t.elapsed().as_secs_f64() * 1000.0;
                        }
                        if let Some(rows) = rows {
                            uploaded_rows = rows.len();
                            let t_up = ui_perf.then(Instant::now);
                            let region = &pixels[rows.start * stride..rows.end * stride];
                            let image = egui::ColorImage::from_rgba_premultiplied([width, rows.len()], region);
                            texture.set_partial([0, rows.start], image, egui::TextureOptions::LINEAR);
                            if let Some(t) = t_up {
                                upload_ms = t.elapsed().as_secs_f64() * 1000.0;
                            }
                            if crate::display::trace_time().is_some() {
                                eprintln!("window-upload {} {}", frame.sequence, region.len());
                            }
                        }
                    } else {
                        uploaded_rows = screen.height;
                        let t_up = ui_perf.then(Instant::now);
                        let image = egui::ColorImage::from_rgba_premultiplied([width, screen.height], pixels);
                        self.texture = Some(ctx.load_texture("Guest display", image, egui::TextureOptions::LINEAR));
                        if let Some(t) = t_up {
                            upload_ms = t.elapsed().as_secs_f64() * 1000.0;
                        }
                        if crate::display::trace_time().is_some() {
                            eprintln!("window-upload {} {}", frame.sequence, pixels.len());
                        }
                    }
                    self.uploaded_pixels = Some(pixels.clone());
                    if let Some(t0) = ui_start {
                        crate::perf_trace::record_ui_frame(
                            frame.sequence,
                            present_to_ui_ms,
                            diff_ms,
                            upload_ms,
                            uploaded_rows,
                            screen.height,
                            t0.elapsed().as_secs_f64() * 1000.0,
                        );
                    }
                }
            }

            // =================================================================
            // LEFT PANEL: Dark hardware stage framing the Retina iOS display
            // =================================================================
            {
                if self.session.show_grayscale_frame()
                    && let Some(pixels) = &self.uploaded_pixels
                    && (self.grayscale_texture.is_none() || self.grayscale_frame_seq != self.last_frame)
                {
                    let gray = rgba_to_grayscale(pixels);
                    let image = egui::ColorImage::from_rgba_premultiplied([screen.width, screen.height], &gray);
                    self.grayscale_texture = Some(ctx.load_texture(
                        "Guest display grayscale",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                    self.grayscale_frame_seq = self.last_frame;
                }
                let display_texture = if self.session.show_grayscale_frame() {
                    self.grayscale_texture.clone().or_else(|| self.texture.clone())
                } else {
                    self.texture.clone()
                };
                #[cfg(target_os = "macos")]
                let idle_title = format!(
                    "{} · iOS {}",
                    self.paths.release.device.display_name(),
                    self.paths.release.version
                );
                #[cfg(not(target_os = "macos"))]
                let idle_title = "Alumina".to_owned();
                let stage_margin = Margin::symmetric(12, 12);
                let panel_frame = egui::Frame::new()
                    .fill(theme::BG_STAGE)
                    .inner_margin(stage_margin);
                #[cfg(target_os = "macos")]
                if self.display_fit {
                    let target_inspector_w = inspector_panel_width(ctx.available_rect().width(), self.show_console);
                    let reserve_right = if self.device_panel { target_inspector_w } else { 0.0 }
                        + if self.show_console { 100.0 } else { 0.0 };
                    self.display_percent = fit_display_percent(
                        screen,
                        ctx.available_rect().size(),
                        stage_margin,
                        reserve_right,
                    );
                }
                let requested_width = screen.width as f32 * self.display_percent / 100.;
                let panel_width = requested_width + stage_margin.sum().x;
                let panel = egui::SidePanel::left("display").frame(panel_frame);
                let panel = panel.default_width(panel_width).resizable(true);
                #[cfg(target_os = "macos")]
                let panel = panel.resizable(false).exact_width(panel_width.clamp(
                    160. + stage_margin.sum().x,
                    (ctx.available_rect().width() - 100.).max(200.),
                ));
                let mut draw_guest = |u: &mut egui::Ui, w: f32| {
                    let stage_sense = if accepts_input { Sense::drag() } else { Sense::hover() };
                    let (rect, _) = u.allocate_exact_size(egui::vec2(w, screen.height_for_width(w)), stage_sense);
                    #[cfg(target_os = "macos")]
                    crate::mac_input::update(
                        &self.input,
                        rect,
                        u.clip_rect(),
                        accepts_input && self.guest == "/sbin/launchd" && !ctx.memory(|m| m.any_popup_open()),
                        ctx.pixels_per_point() / mq::window::dpi_scale(),
                        screen,
                    );
                    if std::env::var_os("ARMV7_TRACE_UI_INPUT").is_some() {
                        let scale = ctx.pixels_per_point();
                        let size = ctx.screen_rect().size();
                        let viewport = [size.x, size.y, rect.min.x, rect.min.y, rect.width(), rect.height(), scale]
                            .map(|v| (v * 100.).round() as i32);
                        if self.traced_viewport != Some(viewport) {
                            eprintln!("guest-viewport {viewport:?}");
                            self.traced_viewport = Some(viewport);
                        }
                    }
                    let has_frame = if let Some(tex) = display_texture.as_ref()
                        && (!frame.asleep || self.session.show_grayscale_frame() || self.session.is_stopping())
                    {
                        u.painter().image(
                            tex.id(),
                            rect,
                            Rect::from_min_max(Pos2::new(0., 0.), Pos2::new(1., 1.)),
                            Color32::WHITE,
                        );
                        true
                    } else {
                        u.painter().rect_filled(rect, 0., Color32::BLACK);
                        false
                    };
                    let overlay_action = render_viewport_overlay(
                        u,
                        rect,
                        &self.session,
                        now,
                        precompiling,
                        &idle_title,
                        screen,
                        has_frame,
                    );
                    if overlay_action != SessionUiAction::None {
                        session_action = overlay_action;
                    }
                    // Subtle 1px hardware bezel hairline around the guest screen (outside pixel rect)
                    u.painter().rect_stroke(
                        rect.expand(1.0),
                        CornerRadius::same(2),
                        Stroke::new(1.0_f32, theme::HAIRLINE_STRONG),
                        StrokeKind::Outside,
                    );

                    if accepts_input {
                        let events = ctx.input(|i| i.events.clone());
                        for ev in events {
                            match ev {
                                egui::Event::PointerButton {
                                    pos,
                                    button: egui::PointerButton::Primary,
                                    pressed,
                                    ..
                                } if (pressed && rect.intersect(u.clip_rect()).contains(pos))
                                    || (!pressed && self.touch.is_some()) =>
                                {
                                    let (x, y) = screen.point_at(pos.x - rect.min.x, pos.y - rect.min.y, w);
                                    if std::env::var_os("ARMV7_TRACE_UI_INPUT").is_some() {
                                        eprintln!(
                                            "touch pressed={pressed} xy={x:.1},{y:.1} frame={} t={:.3}",
                                            frame.sequence,
                                            self.started.elapsed().as_secs_f64()
                                        );
                                    }
                                    if !pressed && self.touch.is_some_and(|last| last != (x, y)) {
                                        crate::input::enqueue(&self.input, 2, x, y);
                                    }
                                    crate::input::enqueue(&self.input, if pressed { 1 } else { 3 }, x, y);
                                    self.touch = pressed.then_some((x, y));
                                }
                                egui::Event::PointerMoved(pos) if self.touch.is_some() => {
                                    let (x, y) = screen.point_at(pos.x - rect.min.x, pos.y - rect.min.y, w);
                                    crate::input::enqueue(&self.input, 2, x, y);
                                    self.touch = Some((x, y));
                                }
                                egui::Event::PointerGone => {
                                    if let Some((x, y)) = self.touch.take() {
                                        crate::input::enqueue(&self.input, 3, x, y);
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if let Some((x, y)) = self.touch.take() {
                        crate::input::enqueue(&self.input, 3, x, y);
                    }
                };
                let shown = panel.show(ctx, |u| {
                    if cfg!(target_os = "macos") {
                        let width = u.available_width().max(1.);
                        if !self.display_fit {
                            self.display_percent = 100. * width / screen.width as f32;
                            ScrollArea::vertical().drag_to_scroll(false).show(u, |u| draw_guest(u, width));
                        } else {
                            let fitted = width
                                .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                                .max(1.);
                            self.display_percent = 100. * fitted / screen.width as f32;
                            draw_guest(u, fitted);
                        }
                    } else {
                        let width = u
                            .available_width()
                            .min(u.available_height() * screen.width as f32 / screen.height as f32)
                            .max(1.);
                        draw_guest(u, width);
                    }
                });
                if cfg!(target_os = "macos") {
                    let panel_rect = shown.response.rect;
                    let edge = Rect::from_x_y_ranges(panel_rect.right() - 5. ..=panel_rect.right() + 5., panel_rect.y_range());
                    self.splitter.edge = Some(edge);
                    let splitter_hot = self.splitter.drag.is_some()
                        || ctx.pointer_hover_pos().is_some_and(|p| edge.contains(p));
                    let hot_t = ctx.animate_bool_with_time_and_easing(
                        egui::Id::new("splitter_hot"),
                        splitter_hot,
                        theme::DUR_QUICK,
                        theme::ease_smooth_out,
                    );
                    let line_col = theme::lerp_color(theme::HAIRLINE_SOLID, theme::ACCENT, hot_t);
                    let line_w = 1.0 + hot_t;
                    ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("splitter_line")))
                        .line_segment(
                            [
                                Pos2::new(panel_rect.right(), panel_rect.top()),
                                Pos2::new(panel_rect.right(), panel_rect.bottom()),
                            ],
                            Stroke::new(line_w, line_col),
                        );
                    if splitter_hot {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                }
            }

            // =================================================================
            // RIGHT PANEL: Card-grouped Device Inspector (asymmetric 250ms open / 150ms close)
            // =================================================================
            #[cfg(target_os = "macos")]
            {
                let panel_dur = if self.device_panel { theme::DUR_FAST } else { theme::DUR_QUICK };
                let panel_t = ctx.animate_bool_with_time_and_easing(
                    egui::Id::new("device_panel_open"),
                    self.device_panel,
                    panel_dur,
                    theme::ease_smooth_out,
                );
                if panel_t > 0.01 {
                    let target_w = inspector_panel_width(ctx.available_rect().width(), self.show_console);
                    let animated_width = (target_w * panel_t).max(1.0);
                    let session_view = InspectorSessionView::from_session(&self.session, precompiling);
                    let (paths, status, confirm_erase, precompile, cache_status, profile_panel, inspector_cache, guest, jit) = (
                        &mut self.paths,
                        &mut self.status,
                        &mut self.confirm_erase,
                        self.precompile.as_ref(),
                        &mut self.cache_status,
                        &mut self.profile_panel,
                        &mut self.inspector_cache,
                        &mut self.guest,
                        &mut self.jit,
                    );
                    SidePanel::right("device")
                        .resizable(false)
                        .exact_width(animated_width)
                        .frame(
                            egui::Frame::new()
                                .fill(theme::BG_CHROME)
                                .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                                .inner_margin(Margin::symmetric(12, 8)),
                        )
                        .show(ctx, |u| {
                            if animated_width >= 160.0 {
                                ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                                    cache_action = device_panel(
                                        u,
                                        paths,
                                        status,
                                        confirm_erase,
                                        &session_view,
                                        precompile,
                                        cache_status,
                                        profile_panel,
                                        inspector_cache,
                                        guest,
                                        jit,
                                    );
                                });
                            }
                        });
                }
            }

            // =================================================================
            // CENTER PANEL: Firmware progress & calm Console workspace
            // =================================================================
            CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(if self.show_console { theme::BG_STAGE } else { theme::BG_STAGE })
                        .inner_margin(Margin::symmetric(16, 12)),
                )
                .show(ctx, |u| {
                    #[cfg(target_os = "macos")]
                    if let Some(progress) = self.paths.firmware_progress.snapshot() {
                        egui::Frame::new()
                            .fill(theme::BG_CARD)
                            .stroke(theme::hairline())
                            .corner_radius(theme::RADIUS_CARD)
                            .inner_margin(Margin::same(12))
                            .show(u, |u| {
                                u.set_width(u.available_width());
                                u.label(
                                    RichText::new(format!(
                                        "{} · iOS {}",
                                        self.paths.release.device.display_name(),
                                        self.paths.release.version
                                    ))
                                    .size(14.0)
                                    .color(theme::TEXT_PRIMARY)
                                    .strong(),
                                );
                                u.add_space(4.0);
                                u.horizontal(|u| {
                                    if progress.total.is_none() {
                                        u.spinner();
                                    }
                                    u.label(RichText::new(progress.stage).size(12.5).color(theme::TEXT_SECONDARY));
                                });
                                if let Some(total) = progress.total {
                                    u.add_space(6.0);
                                    let fraction = (progress.completed as f64 / total as f64).clamp(0., 1.);
                                    let label = format!(
                                        "{:.1}%  ·  {:.1} / {:.1} MB",
                                        fraction * 100.,
                                        progress.completed as f64 / 1e6,
                                        total as f64 / 1e6
                                    );
                                    u.add(egui::ProgressBar::new(fraction as f32).text(label));
                                }
                            });
                        u.add_space(12.0);
                    }
                    if self.show_console {
                        u.horizontal(|u| {
                            u.label(RichText::new("Console").size(14.0).color(theme::TEXT_PRIMARY).strong());
                            let n = self.log.rows.len();
                            u.label(
                                RichText::new(if n == 1 { "1 line".to_owned() } else { format!("{n} lines") })
                                    .font(FontId::new(11.5, FontFamily::Monospace))
                                    .color(theme::TEXT_MUTED),
                            );
                            u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                if !self.log.rows.is_empty()
                                    && toolbar_button(u, "clear_console", Some(Icon::Clear), "Clear", ButtonTone::Ghost, None)
                                        .on_hover_text("Clear console output")
                                        .clicked()
                                {
                                    self.log.clear();
                                }
                            });
                        });
                        u.add_space(6.0);
                        u.painter().line_segment(
                            [
                                Pos2::new(u.max_rect().left(), u.cursor().top()),
                                Pos2::new(u.max_rect().right(), u.cursor().top()),
                            ],
                            theme::hairline(),
                        );
                        u.add_space(8.0);
                        self.log.show(u);
                    }
                });
        });

        self.ui.draw(&mut *self.graphics);
        self.graphics.commit_frame();
        if self.last_frame != previous_frame && let Some(time) = crate::display::trace_time() {
            eprintln!("window-frame {time:.6} {}", self.last_frame);
        }
        if self.smoke
            && self.session.is_stopped()
            && self.session.status_bar_text(now, &self.status) == "Exited · 42"
        {
            println!("Native window submitted guest stdout and exit status in the final frame");
            mq::window::quit();
        }
        match session_action {
            SessionUiAction::Run => {
                self.launch_internal(false);
                mq::window::schedule_update();
            }
            SessionUiAction::Stop => {
                self.request_stop(false);
            }
            SessionUiAction::Restart => {
                self.request_stop(true);
            }
            SessionUiAction::KeepWaiting => {
                if self.session.continue_waiting(Instant::now(), true) {
                    mq::window::schedule_update();
                }
            }
            SessionUiAction::None => {}
        }
        #[cfg(target_os = "macos")]
        match cache_action {
            CacheAction::Start => {
                self.start_precompile();
                mq::window::schedule_update();
            }
            CacheAction::Cancel => {
                if let Some(job) = &self.precompile {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                mq::window::schedule_update();
            }
            CacheAction::None => {}
        }
        if self.ui.egui_ctx().has_requested_repaint() {
            mq::window::schedule_update();
        }
    }

    fn resize_event(&mut self, _: f32, _: f32) {
        mq::window::schedule_update()
    }

    fn mouse_motion_event(&mut self, x: f32, y: f32) {
        if let Some(percent) = self
            .splitter
            .percent_at(x / self.ui.egui_ctx().pixels_per_point(), self.screen_size())
        {
            self.display_fit = false;
            self.display_percent = percent;
        } else {
            self.ui.mouse_motion_event(x, y);
        }
        mq::window::schedule_update()
    }

    fn mouse_wheel_event(&mut self, x: f32, y: f32) {
        #[cfg(target_os = "macos")]
        {
            let (dx, dy) = scale_panel_scroll_delta(x, y);
            self.ui.mouse_wheel_points(dx, dy);
        }
        #[cfg(not(target_os = "macos"))]
        self.ui.mouse_wheel_event(x, y);
        mq::window::schedule_update()
    }

    fn mouse_button_down_event(&mut self, b: mq::MouseButton, x: f32, y: f32) {
        let pos = egui::pos2(x, y) / self.ui.egui_ctx().pixels_per_point();
        if b != mq::MouseButton::Left || !self.splitter.begin(pos, self.display_percent) {
            self.ui.mouse_button_down_event(b, x, y);
        }
        mq::window::schedule_update()
    }

    fn mouse_button_up_event(&mut self, b: mq::MouseButton, x: f32, y: f32) {
        if b == mq::MouseButton::Left
            && let Some(percent) = self
                .splitter
                .percent_at(x / self.ui.egui_ctx().pixels_per_point(), self.screen_size())
        {
            self.display_fit = false;
            self.display_percent = percent;
            self.splitter.drag = None;
            self.ui.mouse_motion_event(x, y);
        } else {
            self.ui.mouse_button_up_event(b, x, y);
        }
        mq::window::schedule_update()
    }

    fn key_down_event(&mut self, k: mq::KeyCode, m: mq::KeyMods, _: bool) {
        self.ui.key_down_event(k, m);
        mq::window::schedule_update()
    }

    fn key_up_event(&mut self, k: mq::KeyCode, m: mq::KeyMods) {
        self.ui.key_up_event(k, m);
        mq::window::schedule_update()
    }

    fn char_event(&mut self, c: char, _: mq::KeyMods, _: bool) {
        self.ui.char_event(c);
        mq::window::schedule_update()
    }

    fn quit_requested_event(&mut self) {
        if self.session.is_running() {
            self.request_stop(false);
        } else {
            self.session.stop.store(true, Ordering::Release);
        }
        #[cfg(target_os = "macos")]
        if let Some(job) = &self.precompile {
            job.cancel.store(true, Ordering::Relaxed);
        }
        #[cfg(target_os = "macos")]
        if self.paths.config_dir.is_some() && self.session.is_busy() {
            // Let an in-progress save or installer stop cleanly before closing.
            self.session.quit_after_stop = true;
            mq::window::cancel_quit();
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn scale_panel_scroll_delta(dx: f32, dy: f32) -> (f32, f32) {
    fn damp(v: f32) -> f32 {
        let mag = v.abs();
        if mag == 0.0 || !mag.is_finite() {
            return 0.0;
        }
        // Gently damp tiny micro-swipes (<= 4 pt -> 0.65x) while keeping
        // sustained continuous scrolling 1:1 in native AppKit points.
        let factor = if mag < 4.0 {
            0.65
        } else if mag < 20.0 {
            0.65 + 0.35 * ((mag - 4.0) / 16.0)
        } else {
            1.0
        };
        v * factor
    }
    (damp(dx), damp(dy))
}

fn changed_rows(previous: &[u8], current: &[u8], stride: usize) -> Option<std::ops::Range<usize>> {
    let mut rows = previous.chunks_exact(stride).zip(current.chunks_exact(stride)).enumerate();
    let (first, _) = rows.find(|(_, (a, b))| a != b)?;
    let last = rows.rfind(|(_, (a, b))| a != b).map_or(first, |(index, _)| index);
    Some(first..last + 1)
}

pub fn open(paths: Paths, jit: bool, limit: u64, smoke: bool) {
    #[cfg(unix)]
    let window_title = paths
        .instance_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|n| format!("Alumina — {n}"))
        .unwrap_or_else(|| "Alumina".to_owned());
    #[cfg(not(unix))]
    let window_title = "Alumina".to_owned();
    mq::start(
        mq::conf::Conf {
            window_title,
            window_width: if cfg!(target_os = "macos") { 1160 } else { 780 },
            window_height: if cfg!(target_os = "macos") { 820 } else { 570 },
            high_dpi: true,
            // miniquad's default is its own logo, which replaces the bundle icon in the Dock.
            icon: None,
            platform: mq::conf::Platform {
                blocking_event_loop: cfg!(target_os = "macos"),
                ..Default::default()
            },
            ..Default::default()
        },
        move || Box::new(Desktop::new(paths, jit, limit, smoke)),
    )
}

#[cfg(test)]
#[test]
fn console_paints_consecutive_counts_across_frames() {
    let ctx = egui::Context::default();
    let mut log = ConsoleLog::default();
    let paint = |log: &mut ConsoleLog| {
        let frame = ctx.run(Default::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| log.show(ui));
        });
        frame
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::Shape::Text(label) => Some(label.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    log.append("A\r\n");
    assert_eq!(paint(&mut log), ["A"]);
    log.append("A\nA\nB\nA\n");
    assert!(log.ends.is_empty());
    assert_eq!(paint(&mut log), ["A  ×3", "B", "A"]);
    log.append("A ");
    log.append("\n\n");
    assert_eq!(paint(&mut log), ["A  ×3", "B", "A", "A ", "  ×2"]);
    log = ConsoleLog::default();
    log.append("Could not prepare statement DROP TABLE Cell, error code = 1, error message = no such table: Cell");
    log.append("Could not prepare statement DROP TABLE Wifi, error code = 1, error message = no such table: Wifi");
    log.append("database disk image is malformed");
    assert_eq!(paint(&mut log), ["DROP TABLE: no such table  ×2", "database disk image is malformed"]);
    assert_eq!(log.rows[0].missing_tables, ["Cell", "Wifi"]);
    log = ConsoleLog::default();
    log.append("Dec 26 13:04:41 iPod-touch MobileSafari[153] <Error>: CGContextSaveGState: invalid context 0x0");
    log.append("Dec 26 13:04:41 iPod-touch MobileSafari[153] <Error>: CGContextDrawLinearGradient: invalid context 0x0");
    log.append("Dec 26 13:04:42 iPod-touch MobileSafari[153] <Error>: CGContextFillRects: invalid context 0x0");
    log.append("Dec 26 13:04:42 iPod-touch MobileSafari[153] <Error>: CGContextFillRects: invalid context 0x0");
    log.append("Dec 26 13:04:42 iPod-touch SpringBoard[131] <Error>: CGContextSaveGState: invalid context 0x0");
    assert_eq!(
        paint(&mut log),
        [
            "MobileSafari[153] <Error>: CGContext: invalid context 0x0  ×4",
            "Dec 26 13:04:42 iPod-touch SpringBoard[131] <Error>: CGContextSaveGState: invalid context 0x0",
        ]
    );
    assert_eq!(
        log.rows[0].cg_invalid_funcs,
        ["CGContextSaveGState", "CGContextDrawLinearGradient", "CGContextFillRects"]
    );
    log = ConsoleLog::default();
    log.append("A");
    assert_eq!(paint(&mut log), ["A"]);
}

#[cfg(test)]
#[test]
fn display_fit_scales_4_inch_and_3_5_inch_panels_to_window_height() {
    let margin = Margin::symmetric(12, 12);
    let default_stage = egui::vec2(1160.0, 748.0);
    let pct_35 = fit_display_percent(ScreenSize::RETINA_3_5, default_stage, margin, 100.0);
    let pct_4 = fit_display_percent(ScreenSize::RETINA_4, default_stage, margin, 100.0);
    assert!((pct_35 - 75.2).abs() < 0.2, "3.5-inch fit should stay near 75%, got {pct_35}");
    assert!((pct_4 - 63.6).abs() < 0.2, "4-inch fit should shrink to ~63.6%, got {pct_4}");
    let w4 = ScreenSize::RETINA_4.width as f32 * pct_4 / 100.0;
    assert!(ScreenSize::RETINA_4.height_for_width(w4) <= default_stage.y - margin.sum().y);
    let taller = fit_display_percent(ScreenSize::RETINA_4, egui::vec2(1160.0, 920.0), margin, 100.0);
    assert!(taller > pct_4, "taller window should increase fitted zoom");
    let narrow = fit_display_percent(ScreenSize::RETINA_4, egui::vec2(460.0, 920.0), margin, 100.0);
    let w_narrow = ScreenSize::RETINA_4.width as f32 * narrow / 100.0;
    assert!(w_narrow <= 460.0 - margin.sum().x - 100.0 + 0.5);
}

#[cfg(test)]
#[test]
fn texture_upload_covers_all_changed_rows() {
    let original = [0; 16];
    let mut next = original;
    assert_eq!(changed_rows(&original, &next, 4), None);
    next[15] = 1;
    assert_eq!(changed_rows(&original, &next, 4), Some(3..4));
    next[0] = 1;
    assert_eq!(changed_rows(&original, &next, 4), Some(0..4));
}

#[cfg(test)]
#[test]
fn perf_summary_formats_compact_and_detail_metrics() {
    let perf = crate::display::PerfSnapshot {
        active: true,
        fps: 42.34,
        frame_ms: 23.6,
        mips: 148.25,
        syscalls_per_sec: 12400.0,
        native_blocks: 195_400,
        sync_compiles: 12,
        lift_hits: 99_200,
        lift_misses: 800,
        lift_hit_rate: 99.2,
        jit_hit_rate: 99.9,
        fallback_sources: 2,
        fallback_hits: 420,
        fallback_lookups: 1000,
        fallback_hit_rate: 42.0,
        fallback_native_hits: 310,
        processes: 18,
        frames: 320,
        elapsed_secs: 64.0,
    };
    assert_eq!(format_perf_compact(&perf), "42.3 FPS · 148.2 MIPS · JIT 195.4k · Hit 99.2%");
    let tip = format_perf_tooltip(&perf);
    assert!(tip.contains("42.3 FPS (last interval 23.6 ms)"));
    assert!(tip.contains("148.25 MIPS"));
    assert!(tip.contains("Lift cache: 99.2% hit (99200/100000)"));
    assert!(tip.contains("JIT cache: 99.9% hit (195400 native · 12 sync compiles)"));
    assert!(tip.contains("Shared fallback: 42.0% hit (420/1000 · 310 native · 2 sources)"));
    assert!(tip.contains("Processes: 18"));
}

#[cfg(test)]
#[test]
fn theme_fonts_and_smooth_out_easing_are_valid() {
    let ctx = egui::Context::default();
    install_fonts(&ctx);
    apply_theme(&ctx);
    assert_eq!(theme::ease_smooth_out(0.0), 0.0);
    assert_eq!(theme::ease_smooth_out(1.0), 1.0);
    assert!(theme::ease_smooth_out(0.5) > 0.8);
    assert_eq!(ctx.style().interaction.tooltip_delay, theme::DUR_MICRO);
    assert_eq!(ctx.style().visuals.panel_fill, theme::BG_CHROME);
}

#[cfg(test)]
#[test]
fn panel_scroll_damps_small_swipes_and_preserves_continuous_scrolling() {
    let (dx0, dy0) = scale_panel_scroll_delta(0.0, 0.0);
    assert_eq!((dx0, dy0), (0.0, 0.0));
    let (_, small) = scale_panel_scroll_delta(0.0, -2.0);
    assert!((small + 1.3).abs() < 1e-5, "expected -1.3, got {small}");
    let (_, mid) = scale_panel_scroll_delta(0.0, -12.0);
    assert!(mid < -9.0 && mid > -11.0, "expected smooth ramp around -9.9, got {mid}");
    let (_, large) = scale_panel_scroll_delta(0.0, -24.0);
    assert!((large + 24.0).abs() < 1e-5, "expected 1:1 continuous scroll -24.0, got {large}");
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn device_panel_hides_baseband_card_on_ipod_and_exposes_cydia_overlay_toggle() {
    let root = std::env::temp_dir().join(format!("alumina-ui-panel-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let make_paths = |release: &'static crate::firmware::Release| -> Paths {
        Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings: Default::default(),
            profile_override: None,
            baseband_switch: false,
            hactivate_override: None,
            instance_name: None,
            log_file: None,
            background_priority: false,
            port_forwards: Vec::new(),
            dev_overlay: Default::default(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        }
    };

    let render_panel = |ctx: &egui::Context, paths: &mut Paths| -> (Vec<String>, f32) {
        let mut status = String::new();
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut profile_panel = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        let mut guest = String::from("/sbin/launchd");
        let mut jit = true;
        let mut content_height = 0.0f32;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 2000.0))),
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let top = ui.cursor().top();
                let _ = device_panel(
                    ui,
                    paths,
                    &mut status,
                    &mut confirm_erase,
                    &InspectorSessionView::stopped(),
                    None,
                    &mut cache_status,
                    &mut profile_panel,
                    &mut inspector_cache,
                    &mut guest,
                    &mut jit,
                );
                content_height = ui.cursor().top() - top;
            });
        });
        let mut texts = Vec::new();
        for clipped in out.shapes {
            if let egui::epaint::Shape::Text(t) = clipped.shape {
                texts.push(t.galley.text().to_owned());
            }
        }
        (texts, content_height)
    };

    let ctx = egui::Context::default();
    install_fonts(&ctx);
    apply_theme(&ctx);

    // 1. iPhone 4s: Baseband Emulation section present, Developer Options (Cydia) present and default OFF.
    let mut iphone_paths = make_paths(&crate::firmware::IOS_613);
    assert!(!iphone_paths.cydia_enabled());
    let (iphone_texts, iphone_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(iphone_texts.iter().any(|t| t == "Baseband Emulation"), "iPhone must show Baseband Emulation section");
    assert!(iphone_texts.iter().any(|t| t == "Developer Options"), "Device panel must show Developer Options section");
    assert!(iphone_texts.iter().any(|t| t.contains("Enable Cydia developer overlay")));

    // 2. Dynamic switch to iPod touch 5: Baseband Emulation section + placeholder + spacing completely gone.
    iphone_paths.select(&crate::firmware::IPOD5_613);
    let (ipod5_texts, ipod5_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(!ipod5_texts.iter().any(|t| t == "Baseband Emulation"), "iPod touch 5 must hide Baseband Emulation section");
    assert!(!ipod5_texts.iter().any(|t| t.contains("No cellular baseband")), "iPod touch 5 must hide baseband placeholder");
    assert!(ipod5_h + 60.0 < iphone_h, "hiding Baseband Emulation must reclaim vertical space (iphone={iphone_h}, ipod5={ipod5_h})");

    // 3. Dynamic switch to iPod touch 4: Baseband Emulation section also hidden.
    iphone_paths.select(&crate::firmware::IPOD4_41);
    let (ipod4_texts, ipod4_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(!ipod4_texts.iter().any(|t| t == "Baseband Emulation"), "iPod touch 4 must hide Baseband Emulation section");
    assert!((ipod4_h - ipod5_h).abs() < 20.0, "iPod 4 and iPod 5 layout height should match without empty baseband gap");

    // 4. Dynamic switch back to iPhone 4s restores Baseband Emulation cleanly.
    iphone_paths.select(&crate::firmware::IOS_613);
    let (back_texts, back_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(back_texts.iter().any(|t| t == "Baseband Emulation"));
    assert!((back_h - iphone_h).abs() < 2.0);

    // 5. Cydia setting propagates into effective_dev_overlay() and defaults OFF.
    assert!(!iphone_paths.effective_dev_overlay().cydia);
    iphone_paths.settings.cydia_overlay = true;
    assert!(iphone_paths.cydia_enabled());
    assert!(iphone_paths.effective_dev_overlay().cydia);
    assert!(iphone_paths.effective_dev_overlay().any_enabled());

    let _ = std::fs::remove_dir_all(&root);
}


#[cfg(all(test, target_os = "macos"))]
#[test]
fn profile_grouping_ui_shows_serial_once_without_overlap_and_renders_duplicate_import_prompt() {
    let root = std::env::temp_dir().join(format!("alumina-ui-profile-group-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // Seed two Donor environments sharing identical UDID + Serial with legacy "<Device> (<SERIAL>)" names,
    // cross-version & same-version volumes, and differing activation record sets.
    let make_bundle = |sub: &str, extra: Option<(&str, &[u8])>| -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = root.join(sub);
        let ld = dir.join("Lockdown");
        std::fs::create_dir_all(ld.join("activation_records")).unwrap();
        let serial = "C39UITEST001";
        let ecid: u64 = 4003045371199;
        let wifi = "44:d8:84:11:22:33";
        let bt = "44:d8:84:11:22:34";
        let id_json = serde_json::json!({
            "IODeviceTree:/": {"serial-number": serial, "model-number": "MD235", "region-info": "LL/A"},
            "IODeviceTree:/chosen": {"unique-chip-id": ecid},
            "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": wifi},
            "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": bt}
        });
        let id_src = dir.join("identity.json");
        std::fs::write(&id_src, serde_json::to_vec(&id_json).unwrap()).unwrap();
        let udid = crate::donor::udid(serial, ecid, wifi, bt);
        let rec = [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
        std::fs::write(ld.join("activation_records/activation_record.plist"), &rec).unwrap();
        if let Some((name, bytes)) = extra {
            std::fs::write(ld.join(name), bytes).unwrap();
        }
        (id_src, ld)
    };

    let (id_a, rec_a) = make_bundle("src-a", None);
    let (id_b, rec_b) = make_bundle("src-b", Some(("IC-Info.sidv", b"EXTRA_SIDV")));
    let prof_a = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("iPhone 4s (C39UITEST001)"),
        &id_a,
        Some(&rec_a),
    )
    .unwrap();
    let prof_b = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("iPhone 4s (C39UITEST001)"),
        &id_b,
        Some(&rec_b),
    )
    .unwrap();
    // Seed cross-version volumes (5.0 & 6.0 on prof_a; 5.1.1 on prof_b)
    for (build, pid) in [("9A334", &prof_a.id), ("10A403", &prof_a.id), ("9B206", &prof_b.id)] {
        let d = root.join(format!("volumes/iPhone4,1-{build}/{pid}"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("user-volume.bin"), vec![0u8; 2048]).unwrap();
    }

    let mut paths = Paths {
        pack: crate::firmware::IOS_613.system_dir(&root),
        spec: root.clone(),
        config_dir: Some(root.clone()),
        release: &crate::firmware::IOS_613,
        firmware_progress: Default::default(),
        settings: Default::default(),
        profile_override: None,
        baseband_switch: false,
        hactivate_override: None,
        instance_name: None,
        log_file: None,
        background_priority: false,
        port_forwards: Vec::new(),
        dev_overlay: Default::default(),
        usbmuxd_socket: None,
        gdb: None,
        control_socket: None,
        control_mode: "gui",
        external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
    };
    paths.settings.storage_dir = Some(root.clone());
    paths
        .settings
        .set_active_profile(crate::pack::Device::IPhone4_1, Some(prof_a.id.clone()));
    paths
        .settings
        .set_activation_mode(crate::pack::Device::IPhone4_1, crate::settings::ActivationMode::RealDonor);

    let ctx = egui::Context::default();
    install_fonts(&ctx);
    apply_theme(&ctx);

    let mut run_offscreen = |width: f32,
                             identity_open: bool,
                             session: &InspectorSessionView,
                             events: Vec<egui::Event>,
                             profile_panel: &mut ProfilePanelState|
     -> (Vec<(String, egui::Rect)>, String, Vec<egui::OutputCommand>) {
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(("inspector_sec", "device_identity")), identity_open);
            d.insert_temp(egui::Id::new(("inspector_sec", "profiles")), true);
        });
        let mut status = String::new();
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut inspector_cache = DeviceInspectorCache::default();
        let mut guest = String::from("/sbin/launchd");
        let mut jit = true;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 2400.0))),
            events,
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = device_panel(
                    ui,
                    &mut paths,
                    &mut status,
                    &mut confirm_erase,
                    session,
                    None,
                    &mut cache_status,
                    profile_panel,
                    &mut inspector_cache,
                    &mut guest,
                    &mut jit,
                );
            });
        });
        let mut placed = Vec::new();
        for clipped in out.shapes {
            if let egui::epaint::Shape::Text(t) = clipped.shape {
                let rect = t.galley.rect.translate(t.pos.to_vec2());
                placed.push((t.galley.text().to_owned(), rect));
            }
        }
        (placed, status, out.platform_output.commands)
    };

    // Render at NARROW 264px / 300px widths (stress-testing overlap prevention!) and standard 360px width.
    for width in [264.0_f32, 300.0_f32, 360.0_f32] {
        let mut panel = ProfilePanelState::default();
        let (placed, _, _) = run_offscreen(width, true, &InspectorSessionView::stopped(), Vec::new(), &mut panel);
        let profiles_y = placed.iter().find(|(t, _)| t == "Profiles").unwrap().1.top();

        // 1. Active Donor serial appears STRICTLY ONCE across the entire expanded inspector
        // (in Device Identity next to its Copy button; NOT duplicated in the Profiles group header).
        let serial_hits: Vec<_> = placed.iter().filter(|(t, _)| t.contains("C39UITEST001")).collect();
        assert_eq!(
            serial_hits.len(),
            1,
            "width={width}: expected active serial strictly once when Device Identity + Profiles are expanded, got {:?}",
            serial_hits
        );
        assert!(
            serial_hits[0].1.top() < profiles_y,
            "width={width}: expanded active serial should render in Device Identity (y={}) above Profiles (y={profiles_y})",
            serial_hits[0].1.top()
        );
        // Non-active identity group in Profiles still shows its serial for disambiguation.
        let non_active_virtual = panel
            .groups
            .iter()
            .find(|g| g.kind == crate::profiles::ProfileKind::Virtual)
            .unwrap()
            .serial
            .clone();
        assert!(
            placed.iter().any(|(t, r)| t.contains(&non_active_virtual) && r.top() > profiles_y),
            "width={width}: non-active Virtual group must keep showing its serial ({non_active_virtual}) in Profiles"
        );

        // 2. Both environments' OS version summaries are visible inside the expanded Donor group!
        assert!(placed.iter().any(|(t, _)| t.contains("iOS 5.0") && t.contains("iOS 6.0")));
        assert!(placed.iter().any(|(t, _)| t.contains("iOS 5.1.1")));
        // Distinct activation record fingerprints are surfaced.
        assert!(placed.iter().any(|(t, _)| t.contains("Records (1) #")));
        assert!(placed.iter().any(|(t, _)| t.contains("Records (2) #")));

        // 3. ZERO overlapping text bounding boxes across the ENTIRE rendered Device Inspector panel!
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let (ta, ra) = &placed[i];
                let (tb, rb) = &placed[j];
                let inter = ra.intersect(*rb);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "width={width}: text overlap detected between {ta:?} ({ra:?}) and {tb:?} ({rb:?})"
                );
            }
        }

        // 3b. When Device Identity is COLLAPSED, the active serial automatically appears ONCE in
        // the Profiles group header so identity distinguishability is preserved (zero overlap).
        let (collapsed_placed, _, _) =
            run_offscreen(width, false, &InspectorSessionView::stopped(), Vec::new(), &mut panel);
        let collapsed_profiles_y = collapsed_placed.iter().find(|(t, _)| t == "Profiles").unwrap().1.top();
        let collapsed_hits: Vec<_> = collapsed_placed
            .iter()
            .filter(|(t, _)| t.contains("C39UITEST001"))
            .collect();
        assert_eq!(
            collapsed_hits.len(),
            1,
            "width={width}: when Device Identity is collapsed, active serial must appear once in Profiles header, got {:?}",
            collapsed_hits
        );
        assert!(
            collapsed_hits[0].1.top() > collapsed_profiles_y,
            "width={width}: collapsed active serial should be in Profiles (y={}) below Profiles header (y={collapsed_profiles_y})",
            collapsed_hits[0].1.top()
        );
        for i in 0..collapsed_placed.len() {
            for j in (i + 1)..collapsed_placed.len() {
                let (ta, ra) = &collapsed_placed[i];
                let (tb, rb) = &collapsed_placed[j];
                let inter = ra.intersect(*rb);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "width={width} (identity collapsed): text overlap between {ta:?} ({ra:?}) and {tb:?} ({rb:?})"
                );
            }
        }
    }

    // 3c. Verify Copy Serial button in Device Identity works (even while Running / applies now!).
    {
        let mut panel_copy = ProfilePanelState::default();
        let (placed_run, _, _) = run_offscreen(
            300.0,
            true,
            &InspectorSessionView::running(),
            Vec::new(),
            &mut panel_copy,
        );
        let serial_rect = placed_run
            .iter()
            .find(|(t, _)| t.contains("C39UITEST001"))
            .unwrap()
            .1;
        let copy_rect: egui::Rect = ctx
            .data(|d| d.get_temp(egui::Id::new(("test_copy_btn_rect", "copy_serial"))))
            .expect("copy_serial button rect recorded");
        assert!(
            (copy_rect.center().y - serial_rect.center().y).abs() < 6.0 && copy_rect.left() > serial_rect.right(),
            "copy button ({copy_rect:?}) must sit immediately right of serial ({serial_rect:?}) without overlap"
        );
        let copy_pt = copy_rect.center();
        let _ = run_offscreen(
            300.0,
            true,
            &InspectorSessionView::running(),
            vec![
                egui::Event::PointerMoved(copy_pt),
                egui::Event::PointerButton {
                    pos: copy_pt,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut panel_copy,
        );
        let (_, status_after_copy, cmds) = run_offscreen(
            300.0,
            true,
            &InspectorSessionView::running(),
            vec![
                egui::Event::PointerMoved(copy_pt),
                egui::Event::PointerButton {
                    pos: copy_pt,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut panel_copy,
        );
        assert_eq!(status_after_copy, "Copied serial");
        assert!(
            cmds.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(s) if s == "C39UITEST001")),
            "expected CopyText(\"C39UITEST001\"), got {cmds:?}"
        );
    }

    // 4. Verify duplicate-import prompt renders both Reuse & Create New choices cleanly!
    let mut panel_dup = ProfilePanelState::default();
    let inspection = crate::profiles::inspect_donor_import(
        &root,
        Some(&root),
        crate::pack::Device::IPhone4_1,
        &id_b,
        Some(&rec_b),
    )
    .unwrap();
    assert!(inspection.has_exact_identity_match());
    panel_dup.import_open = true;
    panel_dup.import_identity = Some(id_b.clone());
    panel_dup.import_records = Some(rec_b.clone());
    panel_dup.pending_import = Some(PendingDonorImport {
        reuse_target_id: Some(prof_a.id.clone()),
        new_env_name: "5.1.1 Clean Env".into(),
        inspection,
        source: PendingImportSource::LocalFiles {
            device: crate::pack::Device::IPhone4_1,
            identity_src: id_b,
            records_src: Some(rec_b),
        },
    });
    let (dup_placed, _, _) = run_offscreen(340.0, true, &InspectorSessionView::stopped(), Vec::new(), &mut panel_dup);
    assert!(dup_placed.iter().any(|(t, _)| t.contains("Identity already exists (2 envs)")));
    assert!(dup_placed.iter().any(|(t, _)| t == "Reuse identity"));
    assert!(dup_placed.iter().any(|(t, _)| t == "Create new environment"));
    assert!(dup_placed.iter().any(|(t, _)| t.contains("records differ")));

    let _ = std::fs::remove_dir_all(&root);
}


#[cfg(all(test, target_os = "macos"))]
#[test]
fn usb_export_duplicate_offscreen_ui_flow_supports_cancel_reuse_target_and_create_new() {
    let root = std::env::temp_dir().join(format!("alumina-ui-usb-dup-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let make_bundle = |sub: &str, extra: Option<(&str, &[u8])>| -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = root.join(sub);
        let ld = dir.join("Lockdown");
        std::fs::create_dir_all(ld.join("activation_records")).unwrap();
        let serial = "C39UIUSB0001";
        let ecid: u64 = 4003045371401;
        let wifi = "44:d8:84:33:44:55";
        let bt = "44:d8:84:33:44:56";
        let id_json = serde_json::json!({
            "IODeviceTree:/": {"serial-number": serial, "model-number": "MD235", "region-info": "LL/A"},
            "IODeviceTree:/chosen": {"unique-chip-id": ecid},
            "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": wifi},
            "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": bt}
        });
        let id_src = dir.join("identity.json");
        std::fs::write(&id_src, serde_json::to_vec(&id_json).unwrap()).unwrap();
        let udid = crate::donor::udid(serial, ecid, wifi, bt);
        let rec = [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
        std::fs::write(ld.join("activation_records/activation_record.plist"), &rec).unwrap();
        if let Some((name, bytes)) = extra {
            std::fs::write(ld.join(name), bytes).unwrap();
        }
        (id_src, ld)
    };

    let (id_a, rec_a) = make_bundle("src-a", None);
    let (id_b, rec_b) = make_bundle("src-b", Some(("IC-Info.sidv", b"USB_ENV_B_SIDV")));
    let (id_in, rec_in) = make_bundle("src-usb-in", Some(("device_private_key.pem", b"USB_INCOMING_KEY")));

    let prof_a = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("Env Alpha"),
        &id_a,
        Some(&rec_a),
    )
    .unwrap();
    let prof_b = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("Env Beta"),
        &id_b,
        Some(&rec_b),
    )
    .unwrap();

    let vol_a = root.join(format!("volumes/iPhone4,1-10B329/{}/user-volume.bin", prof_a.id));
    let vol_b = root.join(format!("volumes/iPhone4,1-9B206/{}/user-volume.bin", prof_b.id));
    std::fs::create_dir_all(vol_a.parent().unwrap()).unwrap();
    std::fs::create_dir_all(vol_b.parent().unwrap()).unwrap();
    std::fs::write(&vol_a, b"ALPHA_VOL_BYTES").unwrap();
    std::fs::write(&vol_b, b"BETA_VOL_BYTES").unwrap();

    let mut paths = Paths {
        pack: crate::firmware::IOS_613.system_dir(&root),
        spec: root.clone(),
        config_dir: Some(root.clone()),
        release: &crate::firmware::IOS_613,
        firmware_progress: Default::default(),
        settings: Default::default(),
        profile_override: None,
        baseband_switch: false,
        hactivate_override: None,
        instance_name: None,
        log_file: None,
        background_priority: false,
        port_forwards: Vec::new(),
        dev_overlay: Default::default(),
        usbmuxd_socket: None,
        gdb: None,
        control_socket: None,
        control_mode: "gui",
        external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
    };
    paths.settings.storage_dir = Some(root.clone());
    paths
        .settings
        .set_active_profile(crate::pack::Device::IPhone4_1, Some(prof_a.id.clone()));
    paths
        .settings
        .set_activation_mode(crate::pack::Device::IPhone4_1, crate::settings::ActivationMode::RealDonor);
    paths.settings.save(&root).unwrap();
    let orig_settings_bytes = std::fs::read(root.join("settings.json")).unwrap();

    let ctx = egui::Context::default();
    install_fonts(&ctx);
    apply_theme(&ctx);

    let run_frame = |paths: &mut Paths,
                     panel: &mut ProfilePanelState,
                     status: &mut String,
                     events: Vec<egui::Event>|
     -> Vec<(String, egui::Rect)> {
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut inspector_cache = DeviceInspectorCache::default();
        let mut guest = String::from("/sbin/launchd");
        let mut jit = true;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(380.0, 2400.0))),
            events,
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = device_panel(
                    ui,
                    paths,
                    status,
                    &mut confirm_erase,
                    &InspectorSessionView::stopped(),
                    None,
                    &mut cache_status,
                    panel,
                    &mut inspector_cache,
                    &mut guest,
                    &mut jit,
                );
            });
        });
        let mut placed = Vec::new();
        for clipped in out.shapes {
            if let egui::epaint::Shape::Text(t) = clipped.shape {
                placed.push((t.galley.text().to_owned(), egui::Rect::from_min_size(t.pos, t.galley.size())));
            }
        }
        placed
    };

    let click_at = |paths: &mut Paths, panel: &mut ProfilePanelState, status: &mut String, pos: egui::Pos2| {
        let _ = run_frame(
            paths,
            panel,
            status,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let _ = run_frame(
            paths,
            panel,
            status,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    };

    let enqueue_usb_dup = |panel: &mut ProfilePanelState| -> std::path::PathBuf {
        let res = crate::device_export::finalize_exported_bundle(
            &root,
            Some(&root),
            crate::pack::Device::IPhone4_1,
            None,
            &id_in,
            Some(&rec_in),
            "2 activation files",
            "Normal",
        )
        .unwrap();
        let pending = match res {
            crate::device_export::ExportImportResult::NeedsDuplicateDecision(p) => p,
            crate::device_export::ExportImportResult::Imported(_) => panic!("expected duplicate decision"),
        };
        let staging = pending.staging_dir.clone();
        let (tx, rx) = mpsc::channel();
        tx.send(ExportEvent::Done(Ok(
            crate::device_export::ExportImportResult::NeedsDuplicateDecision(pending),
        )))
        .unwrap();
        panel.export_job = Some(rx);
        staging
    };

    // --- Flow 1: Cancel makes ZERO changes to profiles/, volumes/, exports/, or settings.json ---
    let mut panel = ProfilePanelState::default();
    let mut status = String::new();
    let cancel_staging = enqueue_usb_dup(&mut panel);
    let placed = run_frame(&mut paths, &mut panel, &mut status, vec![]);
    assert!(panel.pending_import.as_ref().is_some_and(|p| p.is_usb_export()));
    let dup_header_y = placed
        .iter()
        .find(|(t, _)| t.contains("USB export: Identity already exists (2 envs)"))
        .expect("USB duplicate header must be rendered")
        .1
        .bottom();
    let cancel_rect = placed
        .iter()
        .find(|(t, r)| t == "Cancel" && r.top() >= dup_header_y)
        .expect("Cancel button inside duplicate panel must be rendered")
        .1;
    click_at(&mut paths, &mut panel, &mut status, cancel_rect.center());
    assert!(panel.pending_import.is_none(), "Cancel must clear pending USB import");
    assert!(!cancel_staging.exists(), "Cancel must delete USB staging dir");
    let donor_profiles = |cfg: &std::path::Path| {
        crate::profiles::list(cfg, crate::pack::Device::IPhone4_1)
            .unwrap()
            .into_iter()
            .filter(|p| p.kind == crate::profiles::ProfileKind::Donor)
            .collect::<Vec<_>>()
    };
    assert_eq!(donor_profiles(&root).len(), 2);
    assert!(!root.join("exports").exists(), "Cancel must not create exports/");
    assert_eq!(std::fs::read(&vol_a).unwrap(), b"ALPHA_VOL_BYTES");
    assert_eq!(std::fs::read(&vol_b).unwrap(), b"BETA_VOL_BYTES");
    assert_eq!(std::fs::read(root.join("settings.json")).unwrap(), orig_settings_bytes);

    // --- Flow 2: Select specific 2nd environment (Env Beta) via radio button & click Reuse identity ---
    let reuse_staging = enqueue_usb_dup(&mut panel);
    let placed = run_frame(&mut paths, &mut panel, &mut status, vec![]);
    let dup_header_y = placed
        .iter()
        .find(|(t, _)| t.contains("USB export: Identity already exists (2 envs)"))
        .expect("USB duplicate header must be rendered")
        .1
        .bottom();
    let beta_radio_rect = placed
        .iter()
        .find(|(t, r)| t.contains("Env Beta") && r.top() >= dup_header_y)
        .expect("Env Beta radio label inside duplicate panel must be rendered")
        .1;
    click_at(&mut paths, &mut panel, &mut status, beta_radio_rect.center());
    assert_eq!(
        panel.pending_import.as_ref().and_then(|p| p.reuse_target_id.as_deref()),
        Some(prof_b.id.as_str())
    );
    let placed = run_frame(&mut paths, &mut panel, &mut status, vec![]);
    let reuse_btn_rect = placed
        .iter()
        .find(|(t, _)| t == "Reuse identity")
        .expect("Reuse identity button must be rendered")
        .1;
    click_at(&mut paths, &mut panel, &mut status, reuse_btn_rect.center());
    assert!(panel.pending_import.is_none());
    assert!(!reuse_staging.exists());
    assert_eq!(
        paths.settings.active_profile(crate::pack::Device::IPhone4_1),
        Some(prof_b.id.as_str()),
        "Reusing Env Beta must activate Env Beta specifically"
    );
    assert_eq!(donor_profiles(&root).len(), 2);
    assert_eq!(std::fs::read(&vol_a).unwrap(), b"ALPHA_VOL_BYTES");
    assert_eq!(std::fs::read(&vol_b).unwrap(), b"BETA_VOL_BYTES");
    // Existing Env Beta records remain intact (incoming device_private_key.pem was NOT written over them).
    assert!(
        crate::profiles::records_dir(&root, &prof_b.id)
            .unwrap()
            .join("private/var/root/Library/Lockdown/IC-Info.sidv")
            .is_file()
    );
    assert!(
        !crate::profiles::records_dir(&root, &prof_b.id)
            .unwrap()
            .join("private/var/root/Library/Lockdown/device_private_key.pem")
            .exists()
    );

    // --- Flow 3: Click Create new environment -> adds 3rd independent env in same identity group ---
    let create_staging = enqueue_usb_dup(&mut panel);
    let _ = run_frame(&mut paths, &mut panel, &mut status, vec![]);
    panel.pending_import.as_mut().unwrap().new_env_name = "USB Fresh Env".into();
    let placed = run_frame(&mut paths, &mut panel, &mut status, vec![]);
    let create_btn_rect = placed
        .iter()
        .find(|(t, _)| t == "Create new environment")
        .expect("Create new environment button must be rendered")
        .1;
    click_at(&mut paths, &mut panel, &mut status, create_btn_rect.center());
    assert!(panel.pending_import.is_none());
    assert!(!create_staging.exists());
    let all_donors = donor_profiles(&root);
    assert_eq!(all_donors.len(), 3);
    let created = all_donors
        .iter()
        .find(|p| p.name == "USB Fresh Env")
        .expect("newly created USB environment must exist");
    assert_eq!(
        paths.settings.active_profile(crate::pack::Device::IPhone4_1),
        Some(created.id.as_str())
    );
    assert_eq!(created.udid, prof_a.udid);
    assert_eq!(std::fs::read(&vol_a).unwrap(), b"ALPHA_VOL_BYTES");
    assert_eq!(std::fs::read(&vol_b).unwrap(), b"BETA_VOL_BYTES");

    let _ = std::fs::remove_dir_all(&root);
}


#[cfg(all(test, target_os = "macos"))]
#[test]
fn sim_source_ui_shows_configured_effective_source_and_supports_override_and_restore_offscreen() {
    let root = std::env::temp_dir().join(format!("alumina-ui-sim-source-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // Seed a Donor profile with exported com.apple.commcenter.plist (46007).
    let src_dir = root.join("src");
    let ld = src_dir.join("Lockdown");
    std::fs::create_dir_all(ld.join("activation_records")).unwrap();
    let serial = "C39SIMUI0001";
    let ecid: u64 = 4003045371501;
    let wifi = "44:d8:84:55:66:77";
    let bt = "44:d8:84:55:66:78";
    let id_json = serde_json::json!({
        "IODeviceTree:/": {"serial-number": serial, "model-number": "MD235", "region-info": "LL/A"},
        "IODeviceTree:/chosen": {"unique-chip-id": ecid},
        "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": wifi},
        "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": bt}
    });
    let id_src = src_dir.join("identity.json");
    std::fs::write(&id_src, serde_json::to_vec(&id_json).unwrap()).unwrap();
    let udid = crate::donor::udid(serial, ecid, wifi, bt);
    std::fs::write(
        ld.join("activation_records/activation_record.plist"),
        [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat(),
    )
    .unwrap();
    // Minimal bplist with CarrierBundleName = "46007" and synthetic ICCID.
    const DONOR_CC_46007: &[u8] = b"bplist00\xd2\x01\x02\x03\x04_\x10\x11CarrierBundleNameUICCIDU46007_\x10\x188986 0011 2233 4455 6677\x08\x0d!\x27-\x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00H";
    std::fs::write(ld.join("com.apple.commcenter.plist"), DONOR_CC_46007).unwrap();

    let prof = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("Donor 5.1.1"),
        &id_src,
        Some(&ld),
    )
    .unwrap();
    let managed_cc = crate::profiles::records_dir(&root, &prof.id)
        .unwrap()
        .join("private/var/root/Library/Lockdown/com.apple.commcenter.plist");
    let orig_cc_bytes = std::fs::read(&managed_cc).unwrap();

    let mut paths = Paths {
        pack: crate::firmware::IOS_511.system_dir(&root),
        spec: root.clone(),
        config_dir: Some(root.clone()),
        release: &crate::firmware::IOS_511,
        firmware_progress: Default::default(),
        settings: Default::default(),
        profile_override: None,
        baseband_switch: true,
        hactivate_override: None,
        instance_name: None,
        log_file: None,
        background_priority: false,
        port_forwards: Vec::new(),
        dev_overlay: Default::default(),
        usbmuxd_socket: None,
        gdb: None,
        control_socket: None,
        control_mode: "gui",
        external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
    };
    paths.settings.offline_baseband = Some(true);
    paths.settings.storage_dir = Some(root.clone());
    paths
        .settings
        .set_active_profile(crate::pack::Device::IPhone4_1, Some(prof.id.clone()));
    paths
        .settings
        .set_activation_mode(crate::pack::Device::IPhone4_1, crate::settings::ActivationMode::RealDonor);

    let ctx = egui::Context::default();
    install_fonts(&ctx);
    apply_theme(&ctx);
    let mut panel = ProfilePanelState::default();
    let mut inspector_cache = DeviceInspectorCache::default();
    let mut status = String::new();

    let run_frame = |paths: &mut Paths,
                     panel: &mut ProfilePanelState,
                     inspector_cache: &mut DeviceInspectorCache,
                     status: &mut String,
                     width: f32,
                     events: Vec<egui::Event>|
     -> Vec<(String, egui::Rect)> {
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut guest = String::from("/sbin/launchd");
        let mut jit = true;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 2400.0))),
            events,
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = device_panel(
                    ui,
                    paths,
                    status,
                    &mut confirm_erase,
                    &InspectorSessionView::stopped(),
                    None,
                    &mut cache_status,
                    panel,
                    inspector_cache,
                    &mut guest,
                    &mut jit,
                );
            });
        });
        out.shapes
            .into_iter()
            .filter_map(|c| match c.shape {
                egui::epaint::Shape::Text(t) => {
                    Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2())))
                }
                _ => None,
            })
            .collect()
    };

    let click_at = |paths: &mut Paths,
                    panel: &mut ProfilePanelState,
                    inspector_cache: &mut DeviceInspectorCache,
                    status: &mut String,
                    pos: egui::Pos2| {
        for pressed in [true, false] {
            let _ = run_frame(
                paths,
                panel,
                inspector_cache,
                status,
                340.0,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    };

    // 1. Default Donor (Auto) mode: unified "Enable Baseband Emulation" label (no old "Offline baseband"),
    //    Effective=46007 · 中国移动, Source=Donor exported SIM.
    let placed_auto = run_frame(&mut paths, &mut panel, &mut inspector_cache, &mut status, 300.0, vec![]);
    assert!(placed_auto.iter().any(|(t, _)| t == "Enable Baseband Emulation"));
    assert!(!placed_auto.iter().any(|(t, _)| t == "Offline baseband"));
    assert!(placed_auto.iter().any(|(t, _)| t.contains("Donor (Auto)") && t.contains("46001")));
    assert!(placed_auto.iter().any(|(t, _)| t.contains("46007") && t.contains("中国移动")));
    assert!(placed_auto.iter().any(|(t, _)| t == "Donor exported SIM"));
    // Zero text overlap at narrow 300px width.
    for i in 0..placed_auto.len() {
        for j in (i + 1)..placed_auto.len() {
            let inter = placed_auto[i].1.intersect(placed_auto[j].1);
            assert!(
                inter.width() <= 1.0 || inter.height() <= 1.0,
                "overlap between {:?} and {:?}",
                placed_auto[i],
                placed_auto[j]
            );
        }
    }

    // 2. Click "Virtual" -> effective immediately becomes 46001 · 中国联通 and Donor record stays untouched.
    let placed_340 = run_frame(&mut paths, &mut panel, &mut inspector_cache, &mut status, 340.0, vec![]);
    let bb_y = placed_340.iter().find(|(t, _)| t == "Baseband Emulation").unwrap().1.top();
    let override_rect = placed_340
        .iter()
        .find(|(t, r)| t == "Virtual" && r.top() > bb_y)
        .expect("Virtual SIM source button rendered inside Baseband Emulation")
        .1;
    click_at(&mut paths, &mut panel, &mut inspector_cache, &mut status, override_rect.center());
    assert_eq!(
        paths.settings.sim_source_mode(crate::pack::Device::IPhone4_1),
        crate::settings::SimSourceMode::TestOverride
    );
    let placed_over = run_frame(&mut paths, &mut panel, &mut inspector_cache, &mut status, 340.0, vec![]);
    assert!(placed_over.iter().any(|(t, _)| t.contains("Virtual · 46001")));
    assert!(placed_over.iter().any(|(t, _)| t.contains("46001") && t.contains("中国联通")));
    assert!(placed_over.iter().any(|(t, _)| t.contains("Virtual override") && t.contains("46007")));
    assert_eq!(std::fs::read(&managed_cc).unwrap(), orig_cc_bytes);

    // 3. Click "Restore Donor SIM (46007)" -> immediately restores Auto/Donor mode & Donor 46007.
    let restore_rect = placed_over
        .iter()
        .find(|(t, _)| t == "Restore Donor SIM (46007)")
        .expect("Restore Donor SIM button rendered")
        .1;
    click_at(&mut paths, &mut panel, &mut inspector_cache, &mut status, restore_rect.center());
    assert_eq!(
        paths.settings.sim_source_mode(crate::pack::Device::IPhone4_1),
        crate::settings::SimSourceMode::Auto
    );
    let placed_restored = run_frame(&mut paths, &mut panel, &mut inspector_cache, &mut status, 340.0, vec![]);
    assert!(placed_restored.iter().any(|(t, _)| t.contains("46007") && t.contains("中国移动")));
    assert!(placed_restored.iter().any(|(t, _)| t == "Donor exported SIM"));
    assert_eq!(std::fs::read(&managed_cc).unwrap(), orig_cc_bytes);

    let _ = std::fs::remove_dir_all(&root);
}


#[cfg(test)]
mod item03_stop_feedback_tests {
    use super::*;

    fn start_mock_session(
        ctrl: &mut SessionController,
        now: Instant,
    ) -> (mpsc::Sender<Event>, Arc<AtomicBool>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        assert!(ctrl.begin_session(now, rx, stop.clone(), WorkerTracker::mock(alive.clone())));
        (tx, stop, alive)
    }

    #[test]
    fn stop_single_click_rapid_double_click_and_relaunch_guard() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(15), Duration::from_millis(450));
        let mut log = ConsoleLog::default();
        let (tx, stop, alive) = start_mock_session(&mut ctrl, t0);

        assert!(ctrl.is_running());
        assert!(ctrl.accepts_guest_input());
        assert!(!stop.load(Ordering::Acquire));

        // First single click on Stop: immediate transition to Stopping, input blocked, stop flag set once.
        let t_click1 = t0 + Duration::from_millis(100);
        assert!(ctrl.request_stop(t_click1, false, false));
        assert!(ctrl.is_stopping());
        assert!(!ctrl.accepts_guest_input());
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(ctrl.stop_signal_count, 1);
        assert!(!ctrl.can_launch_at(t_click1, false));

        // Rapid double-click and repeated clicks while Stopping: strictly ignored.
        for ms in [120, 150, 200, 250] {
            let t = t0 + Duration::from_millis(ms);
            assert!(!ctrl.request_stop(t, false, false));
            assert!(!ctrl.request_stop(t, true, false));
            assert_eq!(ctrl.stop_signal_count, 1);
            assert!(!ctrl.can_launch_at(t, false));
        }

        // Fast clean exit happens 40ms after first click.
        tx.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx);
        alive.store(false, Ordering::Release);
        let t_done = t_click1 + Duration::from_millis(40);
        let poll = ctrl.poll(t_done, false, &mut log, false);
        assert!(poll.finalized);
        assert!(ctrl.is_stopped());
        assert!(!ctrl.accepts_guest_input());

        // Rapid second click arriving 120ms after the initial Stop click MUST NOT trigger accidental relaunch.
        let t_click2 = t_click1 + Duration::from_millis(120);
        assert!(ctrl.in_relaunch_guard(t_click2));
        assert!(!ctrl.can_launch_at(t_click2, false));

        // Once the brief guard window passes (500ms after Stop click), relaunch is enabled and works.
        let t_relaunch = t_click1 + Duration::from_millis(500);
        assert!(!ctrl.in_relaunch_guard(t_relaunch));
        assert!(ctrl.can_launch_at(t_relaunch, false));
        let (_tx2, stop2, _alive2) = start_mock_session(&mut ctrl, t_relaunch);
        assert!(ctrl.is_running());
        assert!(ctrl.accepts_guest_input());
        assert!(!stop2.load(Ordering::Acquire));
    }

    #[test]
    fn slow_save_stages_stay_stopping_until_confirmed_worker_exit() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(15), Duration::from_millis(450));
        let mut log = ConsoleLog::default();
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);

        let t_stop = t0 + Duration::from_secs(1);
        assert!(ctrl.request_stop(t_stop, false, false));
        assert_eq!(ctrl.stopping_dim_alpha(t_stop), 0.0);
        let mid_alpha = ctrl.stopping_dim_alpha(t_stop + Duration::from_millis(100));
        let full_alpha = ctrl.stopping_dim_alpha(t_stop + Duration::from_millis(300));
        assert!(mid_alpha > 0.1 && mid_alpha < full_alpha);
        assert!((full_alpha - STOPPING_DIM_MAX_ALPHA).abs() < 1e-4);

        // Real staged save progress.
        tx.send(Event::Stage(ShutdownStage::SavingVolume { written: 0, total: 200 }))
            .unwrap();
        ctrl.poll(t_stop + Duration::from_millis(500), false, &mut log, false);
        assert!(ctrl.is_stopping());
        assert!(
            ctrl.status_bar_text(t_stop + Duration::from_millis(500), "")
                .contains("Saving data volume (0/200)")
        );

        tx.send(Event::Stage(ShutdownStage::SavingVolume { written: 128, total: 200 }))
            .unwrap();
        ctrl.poll(t_stop + Duration::from_millis(1500), false, &mut log, false);
        assert_eq!(
            ctrl.current_stage(),
            Some(ShutdownStage::SavingVolume { written: 128, total: 200 })
        );
        assert_eq!(ctrl.current_stage().unwrap().short_label(), "Saving volume 64%");
        assert!((ctrl.current_stage().unwrap().progress_fraction().unwrap() - 0.64).abs() < 1e-4);

        tx.send(Event::Stage(ShutdownStage::SavingCache)).unwrap();
        ctrl.poll(t_stop + Duration::from_millis(2500), false, &mut log, false);
        assert_eq!(ctrl.current_stage(), Some(ShutdownStage::SavingCache));

        // Worker sends Finished(Ok(Stopped)), but thread has not yet exited (alive == true).
        // Must NOT display Stopped prematurely!
        tx.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx);
        let p_still_alive = ctrl.poll(t_stop + Duration::from_millis(3000), false, &mut log, false);
        assert!(!p_still_alive.finalized);
        assert!(ctrl.is_stopping());
        assert!(!ctrl.is_stopped());
        assert!(!ctrl.can_launch_at(t_stop + Duration::from_millis(4000), false));

        // Only after worker thread confirms exit does state become Stopped.
        alive.store(false, Ordering::Release);
        let p_exited = ctrl.poll(t_stop + Duration::from_millis(3050), false, &mut log, false);
        assert!(p_exited.finalized);
        assert!(ctrl.is_stopped());
        assert_eq!(ctrl.status_bar_text(t_stop + Duration::from_millis(3050), ""), "Stopped");
    }

    #[test]
    fn abnormal_exit_during_run_and_during_stop_never_reports_stopped() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(15), Duration::from_millis(450));
        let mut log = ConsoleLog::default();

        // Case A: Guest crashes while Running.
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);
        tx.send(Event::Finished(Err("guest fault at 0xdeadbeef".into()))).unwrap();
        drop(tx);
        alive.store(false, Ordering::Release);
        let p = ctrl.poll(t0 + Duration::from_secs(2), false, &mut log, false);
        assert!(p.finalized);
        assert!(!ctrl.is_stopped());
        assert!(!ctrl.accepts_guest_input());
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::AbnormalExit { during_stop: false },
                ..
            }
        ));
        assert!(ctrl.status_bar_text(t0 + Duration::from_secs(2), "").contains("Abnormal exit"));
        assert!(ctrl.can_launch_at(t0 + Duration::from_secs(2), false));

        // Case B: Save fails during Stop — MUST report Error (Stop failed), NEVER Stopped!
        let t1 = t0 + Duration::from_secs(3);
        let (tx2, _stop2, alive2) = start_mock_session(&mut ctrl, t1);
        assert!(ctrl.request_stop(t1 + Duration::from_millis(100), false, false));
        tx2.send(Event::Stage(ShutdownStage::SavingVolume { written: 12, total: 90 }))
            .unwrap();
        tx2.send(Event::Finished(Err("save iPhone data volume: No space left on device".into())))
            .unwrap();
        drop(tx2);
        alive2.store(false, Ordering::Release);
        ctrl.poll(t1 + Duration::from_secs(1), false, &mut log, false);
        assert!(!ctrl.is_stopped());
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::AbnormalExit { during_stop: true },
                ..
            }
        ));
        assert!(ctrl.status_bar_text(t1 + Duration::from_secs(1), "").contains("Stop failed"));
        assert!(ctrl.can_launch_at(t1 + Duration::from_secs(1), false));

        // Case C: Non-zero process exit code (non-smoke) is AbnormalExit, not Stopped.
        let t2 = t0 + Duration::from_secs(5);
        let (tx3, _stop3, alive3) = start_mock_session(&mut ctrl, t2);
        tx3.send(Event::Finished(Ok(RunOutcome::Exited(137)))).unwrap();
        drop(tx3);
        alive3.store(false, Ordering::Release);
        ctrl.poll(t2 + Duration::from_secs(1), false, &mut log, false);
        assert!(!ctrl.is_stopped());
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::AbnormalExit { during_stop: false },
                ..
            }
        ));
    }

    #[test]
    fn stop_timeout_blocks_duplicate_launch_and_recovers_on_eventual_exit() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(10), Duration::from_millis(450));
        let mut log = ConsoleLog::default();
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);

        let t_stop = t0 + Duration::from_secs(1);
        assert!(ctrl.request_stop(t_stop, false, false));
        tx.send(Event::Stage(ShutdownStage::SavingVolume { written: 40, total: 200 }))
            .unwrap();
        ctrl.poll(t_stop + Duration::from_secs(5), false, &mut log, false);
        assert!(ctrl.is_stopping());

        // Past 10s timeout while worker is still alive -> StopTimeout { worker_alive: true }.
        let t_to = t_stop + Duration::from_secs(11);
        ctrl.poll(t_to, false, &mut log, false);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::StopTimeout { worker_alive: true },
                ..
            }
        ));
        assert!(!ctrl.accepts_guest_input());
        // Duplicate launch strictly prevented while worker thread is alive!
        assert!(!ctrl.can_launch_at(t_to + Duration::from_secs(1), false));
        let (_tx_dup, rx_dup) = mpsc::channel();
        assert!(!ctrl.begin_session(
            t_to + Duration::from_secs(1),
            rx_dup,
            Arc::new(AtomicBool::new(false)),
            WorkerTracker::mock(Arc::new(AtomicBool::new(true))),
        ));

        // User chooses "Keep waiting": returns to Stopping with preserved stage and fresh timeout.
        let t_wait = t_to + Duration::from_secs(2);
        assert!(ctrl.continue_waiting(t_wait, false));
        assert!(ctrl.is_stopping());
        assert_eq!(
            ctrl.current_stage(),
            Some(ShutdownStage::SavingVolume { written: 40, total: 200 })
        );

        // Times out again at +11s, then worker finally finishes cleanly -> recovers to Stopped!
        let t_to2 = t_wait + Duration::from_secs(11);
        ctrl.poll(t_to2, false, &mut log, false);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::StopTimeout { worker_alive: true },
                ..
            }
        ));
        tx.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx);
        alive.store(false, Ordering::Release);
        let p = ctrl.poll(t_to2 + Duration::from_secs(1), false, &mut log, false);
        assert!(p.finalized);
        assert!(ctrl.is_stopped());
        assert!(ctrl.can_launch_at(t_to2 + Duration::from_secs(1), false));
    }

    #[test]
    fn unknown_status_on_unexpected_disconnect_tracks_worker_liveness() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(15), Duration::from_millis(450));
        let mut log = ConsoleLog::default();

        // Channel closes without Finished while worker is still alive -> Unknown { worker_alive: true }.
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);
        drop(tx);
        ctrl.poll(t0 + Duration::from_secs(1), false, &mut log, false);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::Unknown { worker_alive: true },
                ..
            }
        ));
        assert!(!ctrl.is_stopped());
        assert!(!ctrl.can_launch_at(t0 + Duration::from_secs(2), false));

        // Once worker thread actually exits, state updates to worker_alive: false and relaunch is re-enabled.
        alive.store(false, Ordering::Release);
        let p = ctrl.poll(t0 + Duration::from_secs(3), false, &mut log, false);
        assert!(p.finalized);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::Unknown { worker_alive: false },
                ..
            }
        ));
        assert!(ctrl.can_launch_at(t0 + Duration::from_secs(3), false));
    }

    #[test]
    fn running_session_is_event_driven_while_transitions_repaint() {
        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(10), Duration::from_millis(450));
        let mut log = ConsoleLog::default();

        // Idle: no continuous repaint.
        assert!(!ctrl.needs_continuous_repaint(t0));

        // Normal Running with live worker: strictly event-driven (no unconditional repaint).
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);
        assert!(ctrl.is_running());
        assert!(ctrl.worker_alive());
        assert!(!ctrl.needs_continuous_repaint(t0 + Duration::from_millis(100)));

        // Stopping: continuous repaint enabled for dim fade and timeout progression.
        let t_stop = t0 + Duration::from_secs(1);
        assert!(ctrl.request_stop(t_stop, false, false));
        assert!(ctrl.is_stopping());
        assert!(ctrl.needs_continuous_repaint(t_stop + Duration::from_millis(50)));

        // StopTimeout while worker is still alive: continuous repaint preserved.
        let t_to = t_stop + Duration::from_secs(11);
        ctrl.poll(t_to, false, &mut log, false);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::StopTimeout { worker_alive: true },
                ..
            }
        ));
        assert!(ctrl.needs_continuous_repaint(t_to + Duration::from_millis(50)));

        // Worker exits cleanly after timeout -> Stopped, outside guard -> no continuous repaint.
        tx.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx);
        alive.store(false, Ordering::Release);
        ctrl.poll(t_to + Duration::from_millis(100), false, &mut log, false);
        assert!(ctrl.is_stopped());
        assert!(!ctrl.needs_continuous_repaint(t_to + Duration::from_millis(100)));

        // Fast clean stop within relaunch guard window: continuous repaint stays active until guard expires.
        let t2 = t_to + Duration::from_secs(1);
        let (tx2, _stop2, alive2) = start_mock_session(&mut ctrl, t2);
        assert!(!ctrl.needs_continuous_repaint(t2 + Duration::from_millis(50)));
        let t2_stop = t2 + Duration::from_millis(100);
        assert!(ctrl.request_stop(t2_stop, false, false));
        tx2.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx2);
        alive2.store(false, Ordering::Release);
        ctrl.poll(t2_stop + Duration::from_millis(50), false, &mut log, false);
        assert!(ctrl.is_stopped());
        assert!(ctrl.in_relaunch_guard(t2_stop + Duration::from_millis(50)));
        assert!(ctrl.needs_continuous_repaint(t2_stop + Duration::from_millis(50)));
        assert!(!ctrl.needs_continuous_repaint(t2_stop + Duration::from_millis(500)));

        // Unexpected disconnect with worker still alive (Unknown { worker_alive: true }) repaints until exit.
        let t3 = t2_stop + Duration::from_secs(1);
        let (tx3, _stop3, alive3) = start_mock_session(&mut ctrl, t3);
        drop(tx3);
        ctrl.poll(t3 + Duration::from_millis(50), false, &mut log, false);
        assert!(matches!(
            ctrl.state,
            SessionState::Error {
                kind: SessionErrorKind::Unknown { worker_alive: true },
                ..
            }
        ));
        assert!(ctrl.needs_continuous_repaint(t3 + Duration::from_millis(100)));
        alive3.store(false, Ordering::Release);
        ctrl.poll(t3 + Duration::from_millis(200), false, &mut log, false);
        assert!(!ctrl.needs_continuous_repaint(t3 + Duration::from_millis(250)));
    }

    // -----------------------------------------------------------------------
    // Off-screen egui software rasterizer + minimal valid PNG encoder (test-only)
    // Generates pixel-accurate visual proofs of actual egui toolbar/viewport/status bar
    // without ever opening a desktop window or stealing focus.
    // -----------------------------------------------------------------------

    pub(super) fn synthetic_ios_frame(width: usize, height: usize) -> Vec<u8> {
        let mut px = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let idx = (y * width + x) * 4;
                // Classic linen/blue-teal wallpaper gradient
                let fy = y as f32 / height as f32;
                let fx = x as f32 / width as f32;
                let mut r = (24.0 + 30.0 * fx + 20.0 * (1.0 - fy)) as u8;
                let mut g = (62.0 + 75.0 * (1.0 - fy)) as u8;
                let mut b = (118.0 + 95.0 * (1.0 - fy)) as u8;
                // Status bar strip at top
                if y < 28 {
                    r = 16;
                    g = 18;
                    b = 22;
                }
                // Bright colorful app icon grid (4x3) so color vs dimmed vs grayscale is unmistakable
                if y >= 56 && y < height - 110 {
                    let gx = (x as i32 - 28).rem_euclid(70);
                    let gy = (y as i32 - 56).rem_euclid(82);
                    let col = (x as i32 - 28).div_euclid(70);
                    let row = (y as i32 - 56).div_euclid(82);
                    if (0..4).contains(&col) && (0..3).contains(&row) && gx >= 4 && gx < 56 && gy >= 4 && gy < 56 {
                        let palette: [(u8, u8, u8); 12] = [
                            (58, 198, 88),   // Phone green
                            (48, 146, 245),  // Mail blue
                            (236, 76, 62),   // Calendar red
                            (245, 166, 35),  // Notes amber
                            (162, 92, 238),  // iTunes purple
                            (38, 188, 212),  // Weather cyan
                            (235, 114, 52),  // Music orange
                            (84, 174, 242),  // App Store sky
                            (96, 206, 134),  // Messages mint
                            (228, 84, 134),  // Photos pink
                            (124, 146, 172), // Settings steel
                            (242, 202, 48),  // Compass gold
                        ];
                        let (ir, ig, ib) = palette[(row * 4 + col) as usize];
                        let gloss = if gy < 28 { 24i16 } else { 0 };
                        r = (ir as i16 + gloss).clamp(0, 255) as u8;
                        g = (ig as i16 + gloss).clamp(0, 255) as u8;
                        b = (ib as i16 + gloss).clamp(0, 255) as u8;
                    }
                }
                // Dock shelf at bottom
                if y >= height - 84 {
                    r = (r as u16 / 2 + 44).min(255) as u8;
                    g = (g as u16 / 2 + 52).min(255) as u8;
                    b = (b as u16 / 2 + 64).min(255) as u8;
                }
                px[idx] = r;
                px[idx + 1] = g;
                px[idx + 2] = b;
                px[idx + 3] = 255;
            }
        }
        px
    }

    pub(super) struct SoftwareTexture {
        w: usize,
        h: usize,
        rgba: Vec<u8>, // premultiplied RGBA
    }

    pub(super) fn apply_textures_delta(
        textures: &mut std::collections::HashMap<egui::TextureId, SoftwareTexture>,
        delta: &egui::TexturesDelta,
    ) {
        for (id, image_delta) in &delta.set {
            let (src_w, src_h, src_rgba): (usize, usize, Vec<u8>) = match &image_delta.image {
                egui::ImageData::Color(c) => {
                    let mut buf = Vec::with_capacity(c.pixels.len() * 4);
                    for p in &c.pixels {
                        buf.extend_from_slice(&p.to_array());
                    }
                    (c.size[0], c.size[1], buf)
                }
                egui::ImageData::Font(f) => {
                    let mut buf = Vec::with_capacity(f.pixels.len() * 4);
                    for p in f.srgba_pixels(None) {
                        buf.extend_from_slice(&p.to_array());
                    }
                    (f.size[0], f.size[1], buf)
                }
            };
            if let Some([ox, oy]) = image_delta.pos {
                if let Some(dst) = textures.get_mut(id) {
                    for y in 0..src_h {
                        for x in 0..src_w {
                            let dx = ox + x;
                            let dy = oy + y;
                            if dx < dst.w && dy < dst.h {
                                let si = (y * src_w + x) * 4;
                                let di = (dy * dst.w + dx) * 4;
                                dst.rgba[di..di + 4].copy_from_slice(&src_rgba[si..si + 4]);
                            }
                        }
                    }
                }
            } else {
                textures.insert(*id, SoftwareTexture { w: src_w, h: src_h, rgba: src_rgba });
            }
        }
        for id in &delta.free {
            textures.remove(id);
        }
    }

    fn sample_texture(tex: &SoftwareTexture, u: f32, v: f32) -> [f32; 4] {
        let fx = (u.clamp(0.0, 1.0) * (tex.w.saturating_sub(1)) as f32).round() as usize;
        let fy = (v.clamp(0.0, 1.0) * (tex.h.saturating_sub(1)) as f32).round() as usize;
        let i = (fy * tex.w + fx) * 4;
        [
            tex.rgba[i] as f32 / 255.0,
            tex.rgba[i + 1] as f32 / 255.0,
            tex.rgba[i + 2] as f32 / 255.0,
            tex.rgba[i + 3] as f32 / 255.0,
        ]
    }

    pub(super) fn rasterize_egui(
        w: usize,
        h: usize,
        primitives: &[egui::ClippedPrimitive],
        textures: &std::collections::HashMap<egui::TextureId, SoftwareTexture>,
    ) -> Vec<u8> {
        let mut fb = vec![0u8; w * h * 4];
        for px in fb.chunks_exact_mut(4) {
            px.copy_from_slice(&[15, 15, 16, 255]);
        }
        for prim in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            let tex = textures.get(&mesh.texture_id);
            let clip_min_x = prim.clip_rect.min.x.floor().max(0.0) as i32;
            let clip_min_y = prim.clip_rect.min.y.floor().max(0.0) as i32;
            let clip_max_x = prim.clip_rect.max.x.ceil().min(w as f32) as i32;
            let clip_max_y = prim.clip_rect.max.y.ceil().min(h as f32) as i32;
            for tri in mesh.indices.chunks_exact(3) {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                let min_x = v0.pos.x.min(v1.pos.x).min(v2.pos.x).floor() as i32;
                let max_x = v0.pos.x.max(v1.pos.x).max(v2.pos.x).ceil() as i32;
                let min_y = v0.pos.y.min(v1.pos.y).min(v2.pos.y).floor() as i32;
                let max_y = v0.pos.y.max(v1.pos.y).max(v2.pos.y).ceil() as i32;
                let x0 = min_x.max(clip_min_x);
                let x1 = max_x.min(clip_max_x - 1);
                let y0 = min_y.max(clip_min_y);
                let y1 = max_y.min(clip_max_y - 1);
                if x0 > x1 || y0 > y1 {
                    continue;
                }
                let denom = (v1.pos.y - v2.pos.y) * (v0.pos.x - v2.pos.x)
                    + (v2.pos.x - v1.pos.x) * (v0.pos.y - v2.pos.y);
                if denom.abs() < 1e-6 {
                    continue;
                }
                let inv_d = 1.0 / denom;
                let c0 = v0.color.to_array().map(|c| c as f32 / 255.0);
                let c1 = v1.color.to_array().map(|c| c as f32 / 255.0);
                let c2 = v2.color.to_array().map(|c| c as f32 / 255.0);
                for py in y0..=y1 {
                    let cy = py as f32 + 0.5;
                    for px_i in x0..=x1 {
                        let cx = px_i as f32 + 0.5;
                        let w0 = ((v1.pos.y - v2.pos.y) * (cx - v2.pos.x)
                            + (v2.pos.x - v1.pos.x) * (cy - v2.pos.y))
                            * inv_d;
                        let w1 = ((v2.pos.y - v0.pos.y) * (cx - v2.pos.x)
                            + (v0.pos.x - v2.pos.x) * (cy - v2.pos.y))
                            * inv_d;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                            continue;
                        }
                        let mut sr = w0 * c0[0] + w1 * c1[0] + w2 * c2[0];
                        let mut sg = w0 * c0[1] + w1 * c1[1] + w2 * c2[1];
                        let mut sb = w0 * c0[2] + w1 * c1[2] + w2 * c2[2];
                        let mut sa = w0 * c0[3] + w1 * c1[3] + w2 * c2[3];
                        if let Some(t) = tex {
                            let u = w0 * v0.uv.x + w1 * v1.uv.x + w2 * v2.uv.x;
                            let v = w0 * v0.uv.y + w1 * v1.uv.y + w2 * v2.uv.y;
                            let tc = sample_texture(t, u, v);
                            sr *= tc[0];
                            sg *= tc[1];
                            sb *= tc[2];
                            sa *= tc[3];
                        }
                        let di = (py as usize * w + px_i as usize) * 4;
                        let inv_a = (1.0 - sa).clamp(0.0, 1.0);
                        fb[di] = ((sr + (fb[di] as f32 / 255.0) * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                        fb[di + 1] = ((sg + (fb[di + 1] as f32 / 255.0) * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                        fb[di + 2] = ((sb + (fb[di + 2] as f32 / 255.0) * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                        fb[di + 3] = 255;
                    }
                }
            }
        }
        fb
    }

    pub(super) fn write_png_rgba(path: &std::path::Path, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xffff_ffffu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
            out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            let crc = crc32(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }
        // Raw scanlines with filter byte 0 per row.
        let row_bytes = (w as usize) * 4;
        let mut raw = Vec::with_capacity((row_bytes + 1) * (h as usize));
        for y in 0..(h as usize) {
            raw.push(0u8);
            raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
        }
        // Valid zlib stream using uncompressed DEFLATE stored blocks (RFC 1950 + RFC 1951).
        let mut z = Vec::with_capacity(raw.len() + 64);
        z.push(0x78);
        z.push(0x01);
        let mut pos = 0usize;
        while pos < raw.len() {
            let end = (pos + 65535).min(raw.len());
            let bfinal = u8::from(end == raw.len());
            let len = (end - pos) as u16;
            z.push(bfinal);
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(&raw[pos..end]);
            pos = end;
        }
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let mut png = Vec::with_capacity(z.len() + 128);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &z);
        chunk(&mut png, b"IEND", &[]);
        std::fs::write(path, png)
    }

    #[test]
    fn grayscale_conversion_and_offscreen_ui_consistency_all_states() {
        let color_px = synthetic_ios_frame(320, 480);
        let gray_px = rgba_to_grayscale(&color_px);
        assert_eq!(color_px.len(), gray_px.len());
        let mut color_chroma_max = 0u8;
        for (c, g) in color_px.chunks_exact(4).zip(gray_px.chunks_exact(4)) {
            let max_c = c[0].max(c[1]).max(c[2]);
            let min_c = c[0].min(c[1]).min(c[2]);
            color_chroma_max = color_chroma_max.max(max_c - min_c);
            assert_eq!(g[0], g[1], "grayscale pixel R!=G");
            assert_eq!(g[1], g[2], "grayscale pixel G!=B");
            assert_eq!(g[3], c[3], "grayscale pixel alpha changed");
        }
        assert!(color_chroma_max > 150, "synthetic frame should be vividly colored");

        let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM03_PNGS").map(std::path::PathBuf::from);
        if let Some(dir) = &dump_dir {
            std::fs::create_dir_all(dir).unwrap();
        }

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        let color_tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, 480], &color_px),
            egui::TextureOptions::LINEAR,
        );
        let gray_tex = ctx.load_texture(
            "Guest display grayscale",
            egui::ColorImage::from_rgba_premultiplied([320, 480], &gray_px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw_textures: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();

        let render_scene = |session: &SessionController,
                            now: Instant,
                            events: Vec<egui::Event>,
                            sw_textures: &mut std::collections::HashMap<egui::TextureId, SoftwareTexture>|
         -> (SessionUiAction, Vec<(String, Rect)>, Rect, Vec<u8>) {
            let mut action = SessionUiAction::None;
            let mut screen_rect_out = Rect::NOTHING;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(920.0, 620.0))),
                events,
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| {
                let session_busy = session.is_busy();
                let accepts_input = session.accepts_guest_input();
                let can_launch = session.can_launch_at(now, false);
                TopBottomPanel::top("controls")
                    .exact_height(44.0)
                    .frame(
                        egui::Frame::new()
                            .fill(theme::BG_CHROME)
                            .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                            .inner_margin(Margin::symmetric(12, 8)),
                    )
                    .show(ctx, |ui| {
                        ui.horizontal_centered(|u| {
                            if session_busy {
                                let dot = session.status_dot_color(false, false);
                                egui::Frame::new()
                                    .fill(theme::BG_CARD)
                                    .stroke(theme::hairline())
                                    .corner_radius(theme::RADIUS_CONTROL)
                                    .inner_margin(Margin::symmetric(10, 4))
                                    .show(u, |u| {
                                        u.set_height(18.0);
                                        u.horizontal_centered(|u| {
                                            let (dr, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                            u.painter().circle_filled(dr.center(), 3.5, dot);
                                            u.label(RichText::new("iPhone 4s").size(12.5).color(theme::TEXT_PRIMARY).strong());
                                            u.label(RichText::new("·").size(12.5).color(theme::TEXT_MUTED));
                                            u.label(RichText::new("iOS 5.1.1").size(12.5).color(theme::TEXT_SECONDARY));
                                        });
                                    });
                            } else {
                                u.label(RichText::new("iPhone 4s · iOS 5.1.1").size(12.5).color(theme::TEXT_SECONDARY));
                                u.add_enabled_ui(can_launch, |u| {
                                    if toolbar_button(u, "run_cta", Some(Icon::Play), "Run", ButtonTone::Primary, None).clicked() {
                                        action = SessionUiAction::Run;
                                    }
                                });
                            }
                            toolbar_divider(u);
                            if accepts_input {
                                let _ = toolbar_button(u, "hw_home", Some(Icon::Home), "Home", ButtonTone::Secondary, None);
                                let _ = toolbar_button(u, "hw_lock", Some(Icon::Lock), "Lock", ButtonTone::Secondary, None);
                            }
                            u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                let pa = render_toolbar_power_zone(u, session, now);
                                if pa != SessionUiAction::None {
                                    action = pa;
                                }
                                let _ = toolbar_button(u, "toggle_device", Some(Icon::Device), "Device", ButtonTone::Toggle(false), None);
                                let _ = toolbar_button(u, "toggle_console", Some(Icon::Console), "Console", ButtonTone::Toggle(true), None);
                            });
                        });
                    });

                TopBottomPanel::bottom("status")
                    .exact_height(28.0)
                    .frame(
                        egui::Frame::new()
                            .fill(theme::BG_CHROME)
                            .stroke(Stroke::new(1.0_f32, theme::HAIRLINE_SOLID))
                            .inner_margin(Margin::symmetric(12, 4)),
                    )
                    .show(ctx, |u| {
                        u.horizontal_centered(|u| {
                            let dot_color = session.status_dot_color(false, false);
                            let (dr, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            u.painter().circle_filled(dr.center(), 3.2, dot_color);
                            let st = session.status_bar_text(now, "");
                            u.label(RichText::new(st).size(12.0).color(theme::TEXT_PRIMARY));
                            toolbar_divider(u);
                            u.label(RichText::new("Baseband on").size(11.5).color(theme::TEXT_SECONDARY));
                        });
                    });

                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(344.0)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::symmetric(12, 12)))
                    .show(ctx, |u| {
                        let (rect, _) = u.allocate_exact_size(Vec2::new(320.0, 480.0), Sense::hover());
                        screen_rect_out = rect;
                        let tex = if session.show_grayscale_frame() { &gray_tex } else { &color_tex };
                        u.painter().image(
                            tex.id(),
                            rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        let oa = render_viewport_overlay(
                            u,
                            rect,
                            session,
                            now,
                            false,
                            "iPhone 4s · iOS 5.1.1",
                            ScreenSize::RETINA_3_5,
                            true,
                        );
                        if oa != SessionUiAction::None {
                            action = oa;
                        }
                        u.painter().rect_stroke(
                            rect.expand(1.0),
                            CornerRadius::same(2),
                            Stroke::new(1.0_f32, theme::HAIRLINE_STRONG),
                            StrokeKind::Outside,
                        );
                    });

                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::symmetric(16, 12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(14.0).color(theme::TEXT_PRIMARY).strong());
                        u.add_space(6.0);
                        u.label(
                            RichText::new("Loading /sbin/launchd\nNative JIT at 0x00001000\nSpringBoard ready (synthetic test log)")
                                .font(FontId::new(12.0, FontFamily::Monospace))
                                .color(theme::TEXT_CONSOLE),
                        );
                    });
            });

            apply_textures_delta(sw_textures, &out.textures_delta);
            let placed: Vec<(String, Rect)> = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), Rect::from_min_size(t.pos, t.galley.size()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            let fb = rasterize_egui(920, 620, &prims, sw_textures);
            (action, placed, screen_rect_out, fb)
        };

        let assert_no_overlap = |name: &str, placed: &[(String, Rect)]| {
            for i in 0..placed.len() {
                for j in (i + 1)..placed.len() {
                    let inter = placed[i].1.intersect(placed[j].1);
                    assert!(
                        inter.width() <= 1.0 || inter.height() <= 1.0,
                        "[{name}] text overlap between {:?} and {:?}",
                        placed[i],
                        placed[j]
                    );
                }
            }
        };

        let avg_luma_and_chroma = |fb: &[u8], rect: Rect| -> (f64, u8) {
            // Sample top-right icon band of the device screen (outside centered overlay card).
            let x0 = (rect.min.x as usize) + 32;
            let x1 = (rect.max.x as usize) - 32;
            let y0 = (rect.min.y as usize) + 60;
            let y1 = (rect.min.y as usize) + 120;
            let mut sum = 0.0f64;
            let mut count = 0usize;
            let mut max_chroma = 0u8;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * 920 + x) * 4;
                    let (r, g, b) = (fb[i], fb[i + 1], fb[i + 2]);
                    sum += 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
                    max_chroma = max_chroma.max(r.max(g).max(b) - r.min(g).min(b));
                    count += 1;
                }
            }
            (sum / count as f64, max_chroma)
        };

        let t0 = Instant::now();
        let mut ctrl = SessionController::new(Duration::from_secs(10), Duration::from_millis(450));
        let mut log = ConsoleLog::default();
        let (tx, _stop, alive) = start_mock_session(&mut ctrl, t0);

        // 1. Running: Stop at far right, Home/Lock visible, vivid color screen, status Running.
        let (_, placed_run, srect, fb_run) = render_scene(&ctrl, t0, vec![], &mut sw_textures);
        assert_no_overlap("running", &placed_run);
        let stop_rect = placed_run.iter().find(|(t, _)| t == "Stop").expect("Stop button").1;
        assert!(stop_rect.right() > 830.0, "Stop must be at far right, got {stop_rect:?}");
        assert!(placed_run.iter().any(|(t, _)| t == "Home"));
        assert!(placed_run.iter().any(|(t, _)| t == "Running"));
        let (luma_run, chroma_run) = avg_luma_and_chroma(&fb_run, srect);
        assert!(chroma_run > 120, "Running screen must show vivid color, chroma={chroma_run}");
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("01_running.png"), 920, 620, &fb_run).unwrap();
        }

        // Click Stop directly in egui -> returns SessionUiAction::Stop.
        let mut clicked_stop = false;
        for pressed in [true, false] {
            let (act, _, _, _) = render_scene(
                &ctrl,
                t0 + Duration::from_millis(50),
                vec![
                    egui::Event::PointerMoved(stop_rect.center()),
                    egui::Event::PointerButton {
                        pos: stop_rect.center(),
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut sw_textures,
            );
            if act == SessionUiAction::Stop {
                clicked_stop = true;
            }
        }
        assert!(clicked_stop, "single click on far-right Stop must emit SessionUiAction::Stop");

        // 2. Stopping (Saving data volume 128/200): dimmed screen, real progress, Stop removed, second click ignored.
        let t_stop = t0 + Duration::from_millis(100);
        assert!(ctrl.request_stop(t_stop, false, false));
        tx.send(Event::Stage(ShutdownStage::SavingVolume { written: 128, total: 200 }))
            .unwrap();
        let t_stopping = t_stop + Duration::from_millis(1400);
        ctrl.poll(t_stopping, false, &mut log, false);
        let (act_dup, placed_stopping, srect_stop, fb_stopping) = render_scene(
            &ctrl,
            t_stopping,
            vec![
                egui::Event::PointerMoved(stop_rect.center()),
                egui::Event::PointerButton {
                    pos: stop_rect.center(),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: stop_rect.center(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut sw_textures,
        );
        assert_eq!(act_dup, SessionUiAction::None, "clicking at Stop coordinates while Stopping must do nothing");
        assert_no_overlap("stopping", &placed_stopping);
        assert!(!placed_stopping.iter().any(|(t, _)| t == "Stop"));
        assert!(!placed_stopping.iter().any(|(t, _)| t == "Home"));
        assert!(placed_stopping.iter().any(|(t, _)| t.contains("Saving volume 64%")));
        assert!(placed_stopping.iter().any(|(t, _)| t.contains("Stopping · Saving data volume (128/200)")));
        let (luma_stopping, _) = avg_luma_and_chroma(&fb_stopping, srect_stop);
        assert!(
            luma_stopping < luma_run * 0.60,
            "Stopping screen must be visibly dimmed: run={luma_run:.1}, stopping={luma_stopping:.1}"
        );
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("02_stopping_saving_volume.png"), 920, 620, &fb_stopping).unwrap();
        }

        // 3. Stopped (confirmed clean exit): true grayscale frame, centered Stopped + Run entry, toolbar Run.
        tx.send(Event::Finished(Ok(RunOutcome::Stopped))).unwrap();
        drop(tx);
        alive.store(false, Ordering::Release);
        let t_stopped = t_stop + Duration::from_secs(3);
        ctrl.poll(t_stopped, false, &mut log, false);
        let (_, placed_stopped, srect_stopped, fb_stopped) = render_scene(&ctrl, t_stopped, vec![], &mut sw_textures);
        assert_no_overlap("stopped", &placed_stopped);
        assert!(!placed_stopped.iter().any(|(t, _)| t == "Stop"));
        assert!(placed_stopped.iter().filter(|(t, _)| t == "Run").count() == 2, "Run must appear in toolbar and viewport overlay");
        assert!(placed_stopped.iter().filter(|(t, _)| t == "Stopped").count() >= 2, "Stopped must appear in status bar and viewport overlay");
        let (_, chroma_stopped) = avg_luma_and_chroma(&fb_stopped, srect_stopped);
        assert!(chroma_stopped <= 2, "Stopped screen must be strictly grayscale, chroma={chroma_stopped}");
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("03_stopped_grayscale.png"), 920, 620, &fb_stopped).unwrap();
        }
        // Verify centered overlay Run button is clickable and emits SessionUiAction::Run.
        let overlay_run_rect = placed_stopped
            .iter()
            .filter(|(t, _)| t == "Run")
            .max_by(|a, b| a.1.center().y.total_cmp(&b.1.center().y))
            .unwrap()
            .1;
        let mut clicked_overlay_run = false;
        for pressed in [true, false] {
            let (act, _, _, _) = render_scene(
                &ctrl,
                t_stopped,
                vec![
                    egui::Event::PointerMoved(overlay_run_rect.center()),
                    egui::Event::PointerButton {
                        pos: overlay_run_rect.center(),
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut sw_textures,
            );
            if act == SessionUiAction::Run {
                clicked_overlay_run = true;
            }
        }
        assert!(clicked_overlay_run, "overlay Run button must trigger SessionUiAction::Run");

        // 4. Error: Abnormal Exit (exited worker -> Run Again available).
        let t_abn = t_stopped + Duration::from_secs(1);
        let (tx_abn, _, alive_abn) = start_mock_session(&mut ctrl, t_abn);
        tx_abn
            .send(Event::Finished(Err("save iPhone data volume: Permission denied".into())))
            .unwrap();
        drop(tx_abn);
        alive_abn.store(false, Ordering::Release);
        ctrl.poll(t_abn + Duration::from_secs(1), false, &mut log, false);
        let (_, placed_abn, _, fb_abn) = render_scene(&ctrl, t_abn + Duration::from_secs(1), vec![], &mut sw_textures);
        assert_no_overlap("abnormal_exit", &placed_abn);
        assert!(placed_abn.iter().any(|(t, _)| t == "Abnormal Exit"));
        assert!(placed_abn.iter().any(|(t, _)| t == "Run Again"));
        assert!(placed_abn.iter().any(|(t, _)| t.contains("Error · Abnormal exit")));
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("04_error_abnormal_exit.png"), 920, 620, &fb_abn).unwrap();
        }

        // 5. Error: Stop Timeout while worker alive -> NO Run button, Keep Waiting available.
        let t_to0 = t_abn + Duration::from_secs(2);
        let (tx_to, _, _alive_to) = start_mock_session(&mut ctrl, t_to0);
        assert!(ctrl.request_stop(t_to0 + Duration::from_millis(100), false, false));
        tx_to
            .send(Event::Stage(ShutdownStage::SavingVolume { written: 92, total: 200 }))
            .unwrap();
        let t_to = t_to0 + Duration::from_secs(12);
        ctrl.poll(t_to, false, &mut log, false);
        let (_, placed_to, _, fb_to) = render_scene(&ctrl, t_to, vec![], &mut sw_textures);
        assert_no_overlap("stop_timeout", &placed_to);
        assert!(placed_to.iter().any(|(t, _)| t == "Stop Timed Out"));
        assert!(placed_to.iter().any(|(t, _)| t == "Keep Waiting"));
        assert!(placed_to.iter().any(|(t, _)| t.contains("Stop timed out (instance still running)")));
        assert!(!placed_to.iter().any(|(t, _)| t == "Run" || t == "Run Again"), "Run must be hidden while worker is alive");
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("05_error_stop_timeout_alive.png"), 920, 620, &fb_to).unwrap();
        }

        // 6. Error: Unknown Status while worker alive -> NO Run button, explicit unknown + alive warning.
        let t_unk = t_to + Duration::from_secs(1);
        drop(tx_to); // channel disconnects without Finished while _alive_to is still true!
        ctrl.poll(t_unk, false, &mut log, false);
        let (_, placed_unk, _, fb_unk) = render_scene(&ctrl, t_unk, vec![], &mut sw_textures);
        assert_no_overlap("unknown_status", &placed_unk);
        assert!(placed_unk.iter().any(|(t, _)| t == "Status Unknown"));
        assert!(placed_unk.iter().any(|(t, _)| t.contains("Status unknown (instance still running)")));
        assert!(!placed_unk.iter().any(|(t, _)| t == "Run" || t == "Run Again"), "Run must be hidden while worker is alive");
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join("06_error_unknown_state.png"), 920, 620, &fb_unk).unwrap();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item04_unslop_device_inspector_matrix_and_host_timing() {
    use item03_stop_feedback_tests::{SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba};
    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM04_AFTER").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    let root = std::env::temp_dir().join(format!("alumina-item04-after-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // Seed synthetic Donor profile with long CJK+English name, valid IODeviceTree identity JSON, and 46007 SIM record.
    let donor_dir = root.join("donor_src");
    let ld_dir = donor_dir.join("records");
    std::fs::create_dir_all(ld_dir.join("activation_records")).unwrap();
    let serial = "C39IT04AFT01";
    let ecid: u64 = 4003045371199;
    let wifi = "44:d8:84:11:22:33";
    let bt = "44:d8:84:11:22:34";
    let id_json = serde_json::json!({
        "IODeviceTree:/": {"serial-number": serial, "model-number": "MD235", "region-info": "CH/A"},
        "IODeviceTree:/chosen": {"unique-chip-id": ecid},
        "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": wifi},
        "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": bt}
    });
    let id_path = donor_dir.join("identity.json");
    std::fs::write(&id_path, serde_json::to_vec(&id_json).unwrap()).unwrap();
    let udid = crate::donor::udid(serial, ecid, wifi, bt);
    let rec = [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
    std::fs::write(ld_dir.join("activation_records/activation_record.plist"), &rec).unwrap();
    std::fs::write(
        ld_dir.join("com.apple.commcenter.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>LastKnownICCID</key><string>89860071234567890001</string><key>Identity</key><dict><key>IMSI</key><string>460070123456789</string></dict></dict></plist>"#,
    )
    .unwrap();
    let imported = crate::profiles::import_donor(
        &root,
        crate::pack::Device::IPhone4_1,
        Some("主测试机-北京联通双卡超长名称验证 Alpha-01"),
        &id_path,
        Some(&ld_dir),
    )
    .unwrap();
    let _ = crate::profiles::clone_identity_environment(&root, &imported.id, Some("环境B-漫游与运营商回归测试"));

    let make_paths = |release: &'static crate::firmware::Release| -> Paths {
        let mut settings = crate::settings::Settings::default();
        if release.device == crate::pack::Device::IPhone4_1 {
            settings.set_active_profile(crate::pack::Device::IPhone4_1, Some(imported.id.clone()));
            settings.set_activation_mode(crate::pack::Device::IPhone4_1, crate::settings::ActivationMode::RealDonor);
            settings.offline_baseband = Some(true);
            settings.set_sim_carrier(crate::pack::Device::IPhone4_1, Some("46001".into()));
        }
        Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: None,
            baseband_switch: false,
            hactivate_override: None,
            instance_name: None,
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        }
    };

    let assert_no_overlap = |name: &str, placed: &[(String, Rect)]| {
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "[{name}] text overlap between {:?} and {:?}",
                    placed[i],
                    placed[j]
                );
            }
        }
    };

    let render_workbench = |name: &str,
                            w: usize,
                            h: usize,
                            release: &'static crate::firmware::Release,
                            session: &InspectorSessionView,
                            show_console: bool,
                            expand_extra_sections: bool,
                            identity_open: bool|
     -> (Vec<(String, Rect)>, f32, f32, Vec<u8>) {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(("inspector_sec", "device_identity")), identity_open);
            if expand_extra_sections {
                for sec in ["wifi", "location_gps", "advanced"] {
                    d.insert_temp(egui::Id::new(("inspector_sec", sec)), true);
                }
            }
        });
        let screen = release.device.screen_size();
        let tex_h = if screen == ScreenSize::RETINA_4 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut paths = make_paths(release);
        let mut status = String::new();
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut panel = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut placed = Vec::new();
        let mut out_fb = Vec::new();
        let mut device_screen_w = 0.0f32;
        let mut insp_w = 0.0f32;

        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| {
                TopBottomPanel::top("controls")
                    .exact_height(44.0)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |ui| {
                        ui.horizontal_centered(|u| {
                            u.label(RichText::new(format!("{} · iOS {}", release.device.display_name(), release.version)).size(12.5));
                            u.with_layout(Layout::right_to_left(Align::Center), |u| {
                                let _ = toolbar_button(u, "toggle_device", Some(Icon::Device), "Device", ButtonTone::Toggle(true), None);
                                let _ = toolbar_button(u, "toggle_console", Some(Icon::Console), "Console", ButtonTone::Toggle(show_console), None);
                            });
                        });
                    });
                TopBottomPanel::bottom("status")
                    .exact_height(28.0)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 4)))
                    .show(ctx, |u| {
                        u.horizontal_centered(|u| {
                            let (dr, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            u.painter().circle_filled(dr.center(), 3.2, session.state_color);
                            u.label(RichText::new(format!("{} {}", session.state_glyph, session.state_label)).size(12.0));
                        });
                    });
                let target_insp_w = inspector_panel_width(ctx.available_rect().width(), show_console);
                insp_w = target_insp_w;
                let stage_margin = Margin::same(12);
                let reserve = target_insp_w + if show_console { 100.0 } else { 0.0 };
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, reserve);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        device_screen_w = fitted_w;
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        u.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(2), Stroke::new(1.0_f32, theme::HAIRLINE_STRONG), StrokeKind::Outside);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(target_insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session, None,
                                &mut cache_status, &mut panel, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        if show_console {
                            u.label(RichText::new("Console").size(13.5).strong());
                            u.add_space(4.0);
                            u.label(
                                RichText::new("Loading /sbin/launchd\nSpringBoard ready")
                                    .font(FontId::new(12.0, FontFamily::Monospace))
                                    .color(theme::TEXT_CONSOLE),
                            );
                        }
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        assert_no_overlap(name, &placed);
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        (placed, device_screen_w, insp_w, out_fb)
    };

    let rel_4s_511 = crate::firmware::Release::find_by_device_and_version(crate::pack::Device::IPhone4_1, "5.1.1").unwrap();
    let rel_ipod5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPod5_1).unwrap();

    // Case 1: iPhone 4s Stopped, dual sidebars, long CJK+English names (1160x820).
    let (p1, dev_w1, insp_w1, _) = render_workbench(
        "r2_01_iphone4s_expanded_single_serial",
        1160,
        820,
        rel_4s_511,
        &InspectorSessionView::stopped(),
        true,
        false,
        true,
    );
    assert!(dev_w1 >= insp_w1, "device screen ({dev_w1}) must remain visually dominant over inspector ({insp_w1})");
    assert!(p1.iter().any(|(t, _)| t == "Device Identity"));
    assert!(p1.iter().any(|(t, _)| t == "Profiles"));
    assert!(p1.iter().any(|(t, _)| t == "○ Stopped"));
    let p1_profiles_y = p1.iter().find(|(t, _)| t == "Profiles").unwrap().1.top();
    let p1_active_serial: Vec<_> = p1.iter().filter(|(t, _)| t.contains("C39IT04AFT01")).collect();
    assert_eq!(
        p1_active_serial.len(),
        1,
        "expanded panel must render active serial strictly once, got {p1_active_serial:?}"
    );
    assert!(
        p1_active_serial[0].1.top() < p1_profiles_y,
        "active serial must render inside Device Identity above Profiles"
    );

    // Case 2: iPhone 4s Running, NARROW window (860x2680) with BOTH Console & Inspector open
    // and Location & GPS expanded — proves Running NEVER infers "locationd active" AND active serial appears once.
    let (p2, dev_w2, insp_w2, _) = render_workbench(
        "r2_02_iphone4s_running_narrow_location_unverified",
        860,
        3960,
        rel_4s_511,
        &InspectorSessionView::running(),
        true,
        true,
        true,
    );
    assert!(insp_w2 <= 280.0, "narrow dual-sidebar inspector must stay compact, got {insp_w2}");
    assert!(dev_w2 >= insp_w2, "even on narrow window, device screen ({dev_w2}) must outweigh inspector ({insp_w2})");
    assert!(p2.iter().any(|(t, _)| t == "● Running"));
    assert!(p2.iter().any(|(t, _)| t.contains("Read-only while guest is running")));
    assert!(
        !p2.iter().any(|(t, _)| t.to_ascii_lowercase().contains("locationd active")),
        "Running state must NEVER claim locationd active without live observation"
    );
    assert!(p2.iter().any(|(t, _)| t == "Not started"));
    let p2_active_serial: Vec<_> = p2.iter().filter(|(t, _)| t.contains("C39IT04AFT01")).collect();
    assert_eq!(p2_active_serial.len(), 1, "narrow Running panel must render active serial once: {p2_active_serial:?}");

    // Case 2b: Narrow window with Device Identity COLLAPSED — proves active serial falls back to Profiles group header.
    let (p2b, _, insp_w2b, _) = render_workbench(
        "r2_03_iphone4s_identity_collapsed_narrow",
        860,
        820,
        rel_4s_511,
        &InspectorSessionView::stopped(),
        true,
        false,
        false,
    );
    assert!(insp_w2b <= 280.0, "narrow dual-sidebar width expected <= 280, got {insp_w2b}");
    let p2b_profiles_y = p2b.iter().find(|(t, _)| t == "Profiles").unwrap().1.top();
    let p2b_active_serial: Vec<_> = p2b.iter().filter(|(t, _)| t.contains("C39IT04AFT01")).collect();
    assert_eq!(
        p2b_active_serial.len(),
        1,
        "collapsed Device Identity must show active serial once in Profiles header, got {p2b_active_serial:?}"
    );
    assert!(
        p2b_active_serial[0].1.top() > p2b_profiles_y,
        "collapsed active serial must render inside Profiles header below Profiles title"
    );

    // Case 3: iPod touch 5 Stopped (1160x1360) — Baseband Emulation 100% hidden, zero blank space, active virtual serial appears ONCE.
    let (p3, _, _, _) = render_workbench(
        "r2_04_ipod5_stopped_single_serial",
        1160,
        1360,
        rel_ipod5,
        &InspectorSessionView::stopped(),
        true,
        false,
        true,
    );
    assert!(!p3.iter().any(|(t, _)| t == "Baseband Emulation"));
    assert!(p3.iter().any(|(t, _)| t == "Wi-Fi"));
    assert!(p3.iter().any(|(t, _)| t == "Location & GPS"));
    assert!(p3.iter().any(|(t, _)| t == "Developer Options"));
    let ipod_virtual_serial = crate::profiles::list(&root, crate::pack::Device::IPod5_1)
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .serial;
    let p3_serial_hits: Vec<_> = p3.iter().filter(|(t, _)| t.contains(&ipod_virtual_serial)).collect();
    assert_eq!(
        p3_serial_hits.len(),
        1,
        "iPod expanded panel must render active virtual serial ({ipod_virtual_serial}) strictly once, got {p3_serial_hits:?}"
    );
    // Verify no blank space between Profiles and Wi-Fi when Baseband Emulation is omitted.
    let y_wifi = p3.iter().find(|(t, _)| t == "Wi-Fi").unwrap().1.top();
    let y_loc = p3.iter().find(|(t, _)| t == "Location & GPS").unwrap().1.top();
    let y_dfu = p3.iter().find(|(t, _)| t == "Manual DFU mode guide").unwrap().1.bottom();
    assert!(y_wifi > y_dfu && y_wifi - y_dfu < 72.0, "unexpected blank space between Profiles and Wi-Fi on iPod: {}", y_wifi - y_dfu);
    assert!(y_loc > y_wifi && y_loc - y_wifi < 76.0, "expected compact gap between collapsed Wi-Fi and Location & GPS: {}", y_loc - y_wifi);

    // Case 4: Stopping state + all collapsed sections expanded (tall viewport so all 7 sections render unclipped).
    let mut ctrl = SessionController::default();
    let t0 = Instant::now();
    let (tx, rx) = mpsc::channel();
    ctrl.begin_session(t0, rx, Arc::new(AtomicBool::new(false)), WorkerTracker::mock(Arc::new(AtomicBool::new(true))));
    ctrl.request_stop(t0 + Duration::from_millis(50), false, false);
    tx.send(Event::Stage(ShutdownStage::SavingVolume { written: 128, total: 200 })).unwrap();
    let mut dummy_log = ConsoleLog::default();
    ctrl.poll(t0 + Duration::from_millis(200), false, &mut dummy_log, false);
    let stopping_view = InspectorSessionView::from_session(&ctrl, false);
    let (p4, _, _, _) = render_workbench(
        "r2_05_stopping_all_sections_expanded",
        1160,
        4200,
        rel_4s_511,
        &stopping_view,
        true,
        true,
        true,
    );
    for expected in [
        "Device Identity",
        "Profiles",
        "Baseband Emulation",
        "Wi-Fi",
        "Location & GPS",
        "Developer Options",
        "Advanced",
    ] {
        assert!(p4.iter().any(|(t, _)| t == expected), "missing section {expected}");
    }
    assert!(p4.iter().any(|(t, _)| t == "◐ Stopping"));
    assert!(p4.iter().any(|(t, _)| t.contains("Saving volume 64%")));
    assert!(p4.iter().any(|(t, _)| t.contains("GPS · Wi-Fi · Cellular")));
    assert!(p4.iter().any(|(t, _)| t == "Not started"));
    assert!(!p4.iter().any(|(t, _)| t.to_ascii_lowercase().contains("locationd active")));
    assert!(p4.iter().any(|(t, _)| t.contains("Enable Cydia developer overlay")));
    let p4_active_serial: Vec<_> = p4.iter().filter(|(t, _)| t.contains("C39IT04AFT01")).collect();
    assert_eq!(p4_active_serial.len(), 1, "all-expanded panel must render active serial once: {p4_active_serial:?}");
    // Verify exact vertical order of all 7 sections.
    let y_of = |label: &str| p4.iter().find(|(t, _)| t == label).unwrap().1.top();
    let order = [
        y_of("Device Identity"),
        y_of("Profiles"),
        y_of("Baseband Emulation"),
        y_of("Wi-Fi"),
        y_of("Location & GPS"),
        y_of("Developer Options"),
        y_of("Advanced"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "sections out of order: {order:?}");

    // Case 5: Measure off-screen Host egui CPU layout + tessellation time (100 frames each; explicitly NOT visible-window FPS).
    if let Some(dir) = &dump_dir {
        let bench_host = |release: &'static crate::firmware::Release, open_inspector: bool| -> serde_json::Value {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            apply_theme(&ctx);
            let mut paths = make_paths(release);
            let mut status = String::new();
            let mut confirm_erase = false;
            let mut cache_status = None;
            let mut panel = ProfilePanelState::default();
            let mut inspector_cache = DeviceInspectorCache::default();
            let mut guest = "/sbin/launchd".to_owned();
            let mut jit = true;
            let session = InspectorSessionView::running();
            // Warmup 5 frames
            let mut samples_ms = Vec::with_capacity(100);
            for i in 0..105 {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1160.0, 820.0))),
                    ..Default::default()
                };
                let t = Instant::now();
                let out = ctx.run(raw, |ctx| {
                    if open_inspector {
                        SidePanel::right("device")
                            .resizable(false)
                            .exact_width(inspector_panel_width(1160.0, true))
                            .show(ctx, |u| {
                                ScrollArea::vertical().show(u, |u| {
                                    let _ = device_panel(
                                        u, &mut paths, &mut status, &mut confirm_erase, &session, None,
                                        &mut cache_status, &mut panel, &mut inspector_cache, &mut guest, &mut jit,
                                    );
                                });
                            });
                    }
                    CentralPanel::default().show(ctx, |u| {
                        u.label("Console");
                    });
                });
                let _prims = ctx.tessellate(out.shapes, 1.0);
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                if i >= 5 {
                    samples_ms.push(ms);
                }
            }
            samples_ms.sort_by(|a, b| a.total_cmp(b));
            let p50 = samples_ms[50];
            let p95 = samples_ms[95];
            let max = samples_ms[99];
            let mean = samples_ms.iter().sum::<f64>() / samples_ms.len() as f64;
            serde_json::json!({
                "device": release.device.product_type(),
                "inspector_open": open_inspector,
                "frames": samples_ms.len(),
                "mean_ms": (mean * 1000.0).round() / 1000.0,
                "p50_ms": (p50 * 1000.0).round() / 1000.0,
                "p95_ms": (p95 * 1000.0).round() / 1000.0,
                "max_ms": (max * 1000.0).round() / 1000.0,
            })
        };
        let metrics = serde_json::json!({
            "scope": "offscreen_host_egui_cpu_layout_and_tessellation_only_not_visible_window_fps",
            "note": "Measures host CPU time for egui layout+tessellation off-screen without GPU swap or AppKit compositor. Does NOT prove 60 FPS visible window rate.",
            "cases": [
                bench_host(rel_4s_511, false),
                bench_host(rel_4s_511, true),
                bench_host(rel_ipod5, true),
            ]
        });
        std::fs::write(
            dir.join("host-ui-metrics.json"),
            serde_json::to_string_pretty(&metrics).unwrap() + "\n",
        )
        .unwrap();
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item05_baseband_emulation_ui_matrix() {
    use crate::baseband::{BasebandConfig, RadioAccessTech, RegistrationState, SimCardSource, SimCardState};
    use item03_stop_feedback_tests::{SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba};

    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM05_UI").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    let root = std::env::temp_dir().join(format!("alumina-item05-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let render_case = |name: &str,
                       w: usize,
                       h: usize,
                       release: &'static crate::firmware::Release,
                       bb_cfg: BasebandConfig,
                       session: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        // Collapse Device Identity & Profiles so Baseband Emulation fills the off-screen capture cleanly.
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(("inspector_sec", "device_identity")), false);
            d.insert_temp(egui::Id::new(("inspector_sec", "profiles")), false);
            d.insert_temp(egui::Id::new(("inspector_sec", "baseband_emulation")), true);
        });
        let mut settings = crate::settings::Settings::default();
        settings.offline_baseband = Some(true);
        settings.set_baseband_config(release.device, bb_cfg);
        let mut paths = Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: None,
            baseband_switch: false,
            hactivate_override: None,
            instance_name: None,
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        };
        let screen = release.device.screen_size();
        let tex_h = if screen == ScreenSize::RETINA_4 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut status = String::new();
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut panel = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut placed = Vec::new();
        let mut out_fb = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session, None,
                                &mut cache_status, &mut panel, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "[{name}] text overlap between {:?} and {:?}",
                    placed[i],
                    placed[j]
                );
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: iPhone 4s with all 5 groups expanded -> NO "LTE", unified "Enable Baseband Emulation" label.
    let mut cfg4s = BasebandConfig::default();
    cfg4s.sim_source = SimCardSource::Custom;
    cfg4s.carrier.mcc = "460".into();
    cfg4s.carrier.mnc = "00".into();
    cfg4s.carrier.long_name = "China Mobile".into();
    cfg4s.carrier.short_name = "CMCC".into();
    cfg4s.carrier.spn = "China Mobile".into();
    cfg4s.signal.set_bars(4);
    cfg4s.data.apn = "cmnet".into();
    let p1 = render_case(
        "01_iphone4s_baseband_no_lte",
        1160,
        1680,
        &crate::firmware::IOS_613,
        cfg4s,
        &InspectorSessionView::stopped(),
    );
    assert!(p1.iter().any(|(t, _)| t == "Enable Baseband Emulation"));
    assert!(!p1.iter().any(|(t, _)| t == "Offline baseband"));
    for label in [
        "Donor (Auto)", "Virtual", "Custom", "Inserted", "Not inserted", "PIN locked",
        "GSM", "GPRS", "EDGE", "UMTS", "HSPA", "CDMA",
        "Registered", "Searching", "No Service", "Roaming",
        "Signal & Cell", "Cellular Data", "Data roaming",
    ] {
        assert!(p1.iter().any(|(t, _)| t == label), "iPhone 4s missing control {label}");
    }
    assert!(!p1.iter().any(|(t, _)| t == "LTE"), "iPhone 4s must NOT offer LTE");
    assert!(p1.iter().any(|(t, _)| t == "RSCP (not in QMI WCDMA)"), "iPhone 4s QMI UMTS must mark RSCP non-applicable");
    assert!(p1.iter().any(|(t, _)| t == "Region (host meta)"), "Region must be labeled host metadata");
    assert!(p1.iter().any(|(t, _)| t.contains("QMI WDS 0x27/0x28/0x2D")));
    assert!(p1.iter().any(|(t, _)| t.contains("pdp_ip0")));

    // Case 2: iPhone 5 with AT&T 310410 (3-digit MNC), LTE, Roaming, 3 bars, data roaming ON.
    let rel_5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPhone5_1).unwrap();
    let mut cfg5 = BasebandConfig::default();
    cfg5.apply_preset(crate::baseband::find_preset("310410").unwrap());
    cfg5.rat = Some(RadioAccessTech::Lte);
    cfg5.registration = RegistrationState::Roaming;
    cfg5.signal.set_bars(3);
    cfg5.data.data_roaming = true;
    let p2 = render_case(
        "02_iphone5_baseband_lte_roaming",
        1160,
        1960,
        rel_5,
        cfg5,
        &InspectorSessionView::stopped(),
    );
    assert!(p2.iter().any(|(t, _)| t == "LTE"), "iPhone 5 must offer LTE");
    assert!(p2.iter().any(|(t, _)| t == "RSRP"), "LTE must label secondary RF metric RSRP");
    assert!(p2.iter().any(|(t, _)| t == "RSRQ"), "LTE must label tertiary RF metric RSRQ");
    assert!(p2.iter().any(|(t, _)| t == "TAC"), "LTE must label area code TAC");
    assert!(p2.iter().any(|(t, _)| t.contains("310410 · AT&T")));
    assert!(p2.iter().any(|(t, _)| t.contains("LTE · Roaming · 3 bars")));

    // Case 3: Narrow window (860px) iPhone 4s with PIN locked + leading-zero 3-digit MNC "310004" + illegal LTE warning.
    let mut cfg_pin = BasebandConfig::default();
    cfg_pin.sim_source = SimCardSource::Custom;
    cfg_pin.sim_state = SimCardState::PinLocked;
    cfg_pin.carrier.mcc = "310".into();
    cfg_pin.carrier.mnc = "004".into();
    cfg_pin.invalid_rat_raw = Some("lte".into());
    let p3 = render_case(
        "03_iphone4s_narrow_pin_locked_illegal_rat",
        860,
        1960,
        &crate::firmware::IOS_613,
        cfg_pin,
        &InspectorSessionView::running(),
    );
    assert!(p3.iter().any(|(t, _)| t.contains("Unsupported radio tech")));
    assert!(p3.iter().any(|(t, _)| t.contains("PIN locked · 310004")));
    assert!(p3.iter().any(|(t, _)| t == "Locked SIM"));

    // Case 4: iPod touch 5 -> Baseband Emulation completely hidden!
    let rel_ipod5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPod5_1).unwrap();
    let p4 = render_case(
        "04_ipod5_baseband_hidden",
        1160,
        920,
        rel_ipod5,
        BasebandConfig::default(),
        &InspectorSessionView::stopped(),
    );
    assert!(!p4.iter().any(|(t, _)| t == "Baseband Emulation"));
    assert!(!p4.iter().any(|(t, _)| t == "Enable Baseband Emulation"));

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item06_wifi_inspector_offscreen_render_and_validation_cases() {
    use crate::wifi_config::{WifiConfig, WifiConnectionState, WifiSecurity, WifiSourceMode};
    use item03_stop_feedback_tests::{
        SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba,
    };

    let prev_wifi = crate::wireless::config();
    let root = std::env::temp_dir().join(format!(
        "alumina-item06-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM06_UI").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let render_case = |name: &str,
                       w: usize,
                       h: usize,
                       release: &'static crate::firmware::Release,
                       saved_cfg: WifiConfig,
                       invalid_draft_override: Option<WifiConfig>,
                       session_view: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let profile = crate::profiles::ensure_default_virtual(&root, release.device).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.set_active_profile(release.device, Some(profile.id.clone()));
        let mut paths = Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: None,
            baseband_switch: false,
            hactivate_override: None,
            instance_name: None,
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        };
        paths.save_wifi_config(&saved_cfg).unwrap();
        crate::wireless::set_config(saved_cfg.clone());

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        // Open Wi-Fi section, collapse Device Identity / Profiles / Baseband so the entire Wi-Fi section fits cleanly.
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(("inspector_sec", "device_identity")), false);
            d.insert_temp(egui::Id::new(("inspector_sec", "profiles")), false);
            d.insert_temp(egui::Id::new(("inspector_sec", "baseband_emulation")), false);
            d.insert_temp(egui::Id::new(("inspector_sec", "wifi")), true);
        });

        let screen = release.device.screen_size();
        let tex_h = if screen == ScreenSize::RETINA_4 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut profile_state = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        let scope = format!("{}:{}", release.device.product_type(), profile.id);
        if let Some(bad_cfg) = invalid_draft_override {
            inspector_cache.wifi_draft.load_from(scope, &bad_cfg);
            inspector_cache.wifi_draft.errors = bad_cfg.validate().unwrap_err();
        }
        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut status = String::new();
        let mut out_fb = Vec::new();
        let mut placed = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(w as f32, h as f32),
                )),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session_view, None,
                                &mut cache_status, &mut profile_state, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "[{name}] text overlap between {:?} and {:?}",
                    placed[i],
                    placed[j]
                );
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: Chinese SSID + WPA2 + independent BSSID vs Device MAC + custom IPv4/GW/DNS (Connected)
    let cfg_cn = WifiConfig {
        source: WifiSourceMode::Simulated,
        ssid: "测试热点WiFi".into(),
        bssid: "02:11:22:33:44:55".into(),
        device_mac: Some("02:aa:bb:cc:dd:ee".into()),
        rssi_dbm: -52,
        channel: 36,
        security: WifiSecurity::Wpa2,
        state: WifiConnectionState::Connected,
        ipv4: Some("10.20.30.40".into()),
        gateway: Some("10.20.30.1".into()),
        dns: Some("1.1.1.1, 8.8.8.8".into()),
    };
    let p1 = render_case(
        "01_wifi_chinese_ssid_wpa2_custom_nic",
        1120,
        1320,
        &crate::firmware::IOS_613,
        cfg_cn.clone(),
        None,
        &InspectorSessionView::stopped(),
    );
    for needle in [
        "● Connected",
        "16/32 B",
        "02:11:22:33:44:55",
        "02:aa:bb:cc:dd:ee",
        "10.20.30.40 / 10.20.30.1",
        "1.1.1.1, 8.8.8.8",
        "Allowed (en0 UP)",
        "Open", "WEP", "WPA", "WPA2",
        "Connected", "Disconnected", "Searching",
    ] {
        assert!(p1.iter().any(|(t, _)| t == needle), "case1 missing {needle:?}");
    }
    assert!(p1.iter().any(|(t, _)| t.contains("Traffic impact:")));
    assert!(p1.iter().any(|(t, _)| t.contains("Simulated only:")));
    assert!(p1.iter().any(|(t, _)| t.contains("never alters Device MAC")));

    // Case 2: Illegal addresses inline errors (BSSID, Device MAC multicast, IPv4, Gateway loopback, DNS multicast)
    let bad_cfg = WifiConfig {
        source: WifiSourceMode::Simulated,
        ssid: "一二三四五六七八九十甲".into(), // 33 bytes > 32
        bssid: "zz:11:22".into(),
        device_mac: Some("01:00:5e:00:00:01".into()),
        rssi_dbm: -48,
        channel: 6,
        security: WifiSecurity::Wpa,
        state: WifiConnectionState::Connected,
        ipv4: Some("999.1.2.3".into()),
        gateway: Some("127.0.0.1".into()),
        dns: Some("224.0.0.1".into()),
    };
    let p2 = render_case(
        "02_wifi_illegal_addresses_inline_errors",
        1120,
        1420,
        &crate::firmware::IOS_613,
        cfg_cn.clone(),
        Some(bad_cfg),
        &InspectorSessionView::stopped(),
    );
    assert!(p2.iter().any(|(t, _)| t.contains("33 UTF-8 bytes")));
    assert!(p2.iter().any(|(t, _)| t.contains("BSSID must use")));
    assert!(p2.iter().any(|(t, _)| t.contains("unicast address")));
    assert!(p2.iter().any(|(t, _)| t.contains("Invalid IPv4")));
    assert!(p2.iter().any(|(t, _)| t.contains("Invalid gateway")));
    assert!(p2.iter().any(|(t, _)| t.contains("Invalid DNS")));

    // Case 3: Narrow window (860px), Disconnected while Running -> non-color-only badge + Blocked outbound
    let mut cfg_disc = cfg_cn.clone();
    cfg_disc.state = WifiConnectionState::Disconnected;
    let p3 = render_case(
        "03_wifi_narrow_running_disconnected",
        860,
        1540,
        &crate::firmware::IOS_613,
        cfg_disc,
        None,
        &InspectorSessionView::running(),
    );
    assert!(p3.iter().any(|(t, _)| t == "○ Disconnected"));
    assert!(p3.iter().any(|(t, _)| t == "Blocked (ENETUNREACH)"));
    assert!(p3.iter().any(|(t, _)| t == "Apply Wi-Fi"));

    // Case 4: iPod touch 5 (no baseband) in Searching state
    let rel_ipod5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPod5_1).unwrap();
    let mut cfg_search = WifiConfig::default();
    cfg_search.ssid = "iPod实验室".into();
    cfg_search.state = WifiConnectionState::Searching;
    let p4 = render_case(
        "04_wifi_ipod5_searching",
        1120,
        1280,
        rel_ipod5,
        cfg_search,
        None,
        &InspectorSessionView::stopped(),
    );
    assert!(p4.iter().any(|(t, _)| t == "◐ Searching"));
    assert!(p4.iter().any(|(t, _)| t == "Blocked (ENETUNREACH)"));

    crate::wireless::set_config(prev_wifi);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item07_location_gps_inspector_offscreen_render_and_validation_cases() {
    use crate::location_config::{
        LocationConfig, LocationMode, LocationSource, SAMPLE_GPX_CUPERTINO, parse_gpx_xml,
    };
    use crate::wifi_config::{WifiConfig, WifiConnectionState};
    use item03_stop_feedback_tests::{
        SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba,
    };
    use std::path::PathBuf;

    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM07_UI").map(PathBuf::from);
    if let Some(dir) = &dump_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let root = std::env::temp_dir().join(format!(
        "alumina-item07-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let prev_wifi = crate::wireless::config();
    let prev_loc = crate::location_sim::runtime_config();

    let render_case = |name: &str,
                       w: usize,
                       h: usize,
                       release: &'static crate::firmware::Release,
                       wifi_cfg: WifiConfig,
                       saved_loc: LocationConfig,
                       draft_override: Option<(&str, &str)>,
                       session_view: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let prof = crate::profiles::create_virtual(&root, release.device, Some(name)).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.set_active_profile(release.device, Some(prof.id.clone()));
        let mut paths = Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: None,
            baseband_switch: false,
            hactivate_override: None,
            instance_name: None,
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        };
        paths.save_wifi_config(&wifi_cfg).unwrap();
        paths.save_location_config(&saved_loc).unwrap();
        crate::wireless::set_config(wifi_cfg);
        crate::location_sim::reset_runtime_snapshot(release.device);
        crate::location_sim::set_runtime_config(saved_loc.clone());

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        ctx.data_mut(|d| {
            for sec in ["device_identity", "profiles", "baseband_emulation", "wifi", "instances", "developer_options", "advanced"] {
                d.insert_temp(egui::Id::new(("inspector_sec", sec)), false);
            }
            d.insert_temp(egui::Id::new(("inspector_sec", "location_gps")), true);
        });

        let screen = release.device.screen_size();
        let tex_h = if screen == ScreenSize::RETINA_4 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut profile_state = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        let scope = format!("{}:{}", release.device.product_type(), prof.id);
        inspector_cache.location_draft.load_from(scope, &saved_loc);
        if let Some((bad_lat, bad_lon)) = draft_override {
            inspector_cache.location_draft.mode = LocationMode::Fixed;
            inspector_cache.location_draft.latitude = bad_lat.into();
            inspector_cache.location_draft.longitude = bad_lon.into();
            inspector_cache.location_draft.error = inspector_cache
                .location_draft
                .build_config(release.device)
                .err();
        }
        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut status = String::new();
        let mut placed = Vec::new();
        let mut out_fb = vec![0u8; w * h * 4];

        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(w as f32, h as f32),
                )),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session_view, None,
                                &mut cache_status, &mut profile_state, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "[{name}] text overlap between {:?} and {:?}",
                    placed[i],
                    placed[j]
                );
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: iPhone 4s Fixed Beijing coords + Map Picker + all 4 source options
    let mut cfg_bj = LocationConfig::default();
    cfg_bj.mode = LocationMode::Fixed;
    cfg_bj.source = LocationSource::Gps;
    cfg_bj.latitude = 39.90420;
    cfg_bj.longitude = 116.40740;
    cfg_bj.altitude = 43.0;
    cfg_bj.horizontal_accuracy = 5.0;
    cfg_bj.vertical_accuracy = 3.0;
    cfg_bj.speed = 12.5;
    cfg_bj.course = 90.0;
    let p1 = render_case(
        "01_loc_iphone4s_fixed_map_picker",
        1120,
        1320,
        &crate::firmware::IOS_613,
        WifiConfig::default(),
        cfg_bj.clone(),
        None,
        &InspectorSessionView::running(),
    );
    for needle in ["Location & GPS", "GPS · Wi-Fi · Cellular", "Not started", "Active · GPS", "Auto", "GPS", "Wi-Fi", "Cellular", "Apply Location"] {
        assert!(p1.iter().any(|(t, _)| t == needle), "case1 missing {needle:?}");
    }

    // Case 2: iPhone 4s GPX Route playback
    let parsed = parse_gpx_xml(SAMPLE_GPX_CUPERTINO).unwrap();
    let mut cfg_gpx = LocationConfig::default();
    cfg_gpx.mode = LocationMode::GpxRoute;
    cfg_gpx.gpx_name = parsed.name;
    cfg_gpx.gpx_points = parsed.points;
    cfg_gpx.gpx_playing = true;
    cfg_gpx.gpx_loop = true;
    cfg_gpx.gpx_speed_multiplier = 2.0;
    let p2 = render_case(
        "02_loc_iphone4s_gpx_route_playback",
        1120,
        1280,
        &crate::firmware::IOS_613,
        WifiConfig::default(),
        cfg_gpx,
        None,
        &InspectorSessionView::stopped(),
    );
    assert!(p2.iter().any(|(t, _)| t.contains("Cupertino Loop (1/5)")));
    assert!(p2.iter().any(|(t, _)| t == "Pause"));
    assert!(p2.iter().any(|(t, _)| t == "Sample Route"));

    // Case 3: iPod touch 5 narrow window (860px) with Wi-Fi Disconnected -> only Auto/Wi-Fi + No signal
    let rel_ipod5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPod5_1).unwrap();
    let mut wifi_disc = WifiConfig::default();
    wifi_disc.state = WifiConnectionState::Disconnected;
    let mut cfg_ipod = LocationConfig::default();
    cfg_ipod.mode = LocationMode::Fixed;
    cfg_ipod.source = LocationSource::Wifi;
    cfg_ipod.latitude = 35.68124;
    cfg_ipod.longitude = 139.76712;
    let p3 = render_case(
        "03_loc_ipod5_narrow_wifi_disconnected",
        860,
        1360,
        rel_ipod5,
        wifi_disc,
        cfg_ipod,
        None,
        &InspectorSessionView::stopped(),
    );
    assert!(p3.iter().any(|(t, _)| t.contains("Wi-Fi / Network")));
    assert!(p3.iter().any(|(t, _)| t.contains("No signal")));
    assert!(!p3.iter().any(|(t, _)| t == "GPS"), "iPod must NOT expose GPS source button");
    assert!(!p3.iter().any(|(t, _)| t == "Cellular"), "iPod must NOT expose Cellular source button");

    // Case 4: Illegal coordinates inline error (lat 95.0)
    let p4 = render_case(
        "04_loc_illegal_coords_inline_error",
        1120,
        1340,
        &crate::firmware::IOS_613,
        WifiConfig::default(),
        cfg_bj,
        Some(("95.0", "200.0")),
        &InspectorSessionView::stopped(),
    );
    assert!(p4.iter().any(|(t, _)| t.contains("Latitude must be between -90.0 and 90.0")));

    crate::wireless::set_config(prev_wifi);
    crate::location_sim::set_runtime_config(prev_loc);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item08_multi_instance_ui_and_conflict_recovery_offscreen() {
    use crate::instances::{DiscoveredInstance, InstanceRecord};
    use item03_stop_feedback_tests::{
        SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba,
    };

    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM08_UI").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    let root = std::env::temp_dir().join(format!(
        "alumina-item08-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mk_rec = |id: &str, name: &str, dev: &str, ios: &str, prof: &str, mode: &str, state: &str, pid: u32, ssh: Option<u16>, gdb: Option<&str>, bg: usize| {
        InstanceRecord {
            instance_id: id.into(),
            instance_name: name.into(),
            pid,
            device: dev.into(),
            ios: ios.into(),
            build: "10B329".into(),
            profile_id: Some(format!("virtual-{id}")),
            profile_name: Some(prof.into()),
            mode: mode.into(),
            state: state.into(),
            foreground: mode == "gui",
            bg_workers: bg,
            control_socket: Some(format!("/tmp/{id}.sock")),
            ssh_port: ssh,
            gdb_addr: gdb.map(str::to_owned),
            usbmuxd_socket: Some(format!("/tmp/{id}.usbmuxd")),
            log_path: Some(format!("/tmp/{id}.log")),
            volume_dir: Some(format!("/tmp/vol/{id}")),
            started_unix_ms: 1_700_000_000_000,
            updated_unix_ms: 1_700_000_005_000,
            exit_code: None,
            last_error: None,
        }
    };

    let render_case = |case_name: &str,
                       w: usize,
                       h: usize,
                       release: &'static crate::firmware::Release,
                       inst_name: Option<&str>,
                       discovered: Vec<DiscoveredInstance>,
                       lock_owner: Option<String>,
                       clone_notice: Option<String>,
                       session_view: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let prof = crate::profiles::create_virtual(&root, release.device, Some(case_name)).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.set_active_profile(release.device, Some(prof.id.clone()));
        let mut paths = Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: Some(prof.id.clone()),
            baseband_switch: false,
            hactivate_override: None,
            instance_name: inst_name.map(str::to_owned),
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        };

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        ctx.data_mut(|d| {
            for sec in ["device_identity", "profiles", "baseband_emulation", "wifi", "location_gps", "developer_options", "advanced"] {
                d.insert_temp(egui::Id::new(("inspector_sec", sec)), false);
            }
            d.insert_temp(egui::Id::new(("inspector_sec", "instances")), true);
        });

        let screen = release.device.screen_size();
        let tex_h = if screen == ScreenSize::RETINA_4 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "Guest display",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut profile_state = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        inspector_cache.refresh_if_needed(&paths, Some(&prof));
        inspector_cache.discovered_instances = discovered;
        inspector_cache.active_volume_lock_owner = lock_owner;
        inspector_cache.last_clone_notice = clone_notice;

        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut status = String::new();
        let mut placed = Vec::new();
        let mut out_fb = vec![0u8; w * h * 4];

        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session_view, None,
                                &mut cache_status, &mut profile_state, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "[{case_name}] text overlap between {:?} and {:?}",
                    placed[i],
                    placed[j]
                );
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{case_name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: Multiple live + crashed + stopped instances
    let multi_list = vec![
        DiscoveredInstance {
            record: mk_rec("alpha", "Alpha 4s Dev", "iPhone4,1", "6.1.3", "Main Env", "gui", "running", 41001, Some(2222), Some("127.0.0.1:1234"), 4),
            alive: true,
        },
        DiscoveredInstance {
            record: mk_rec("beta", "Beta iPod QA", "iPod5,1", "6.0", "QA Sandbox", "headless", "running", 41002, Some(2223), None, 2),
            alive: true,
        },
        DiscoveredInstance {
            record: mk_rec("gamma", "Gamma Crash", "iPhone4,1", "5.1.1", "Legacy Env", "headless", "crashed", 40990, None, None, 1),
            alive: false,
        },
        DiscoveredInstance {
            record: mk_rec("delta", "Delta Stopped", "iPhone5,1", "6.1.3", "Clean Env", "headless", "stopped", 40880, None, None, 1),
            alive: false,
        },
    ];
    let p1 = render_case(
        "01_instances_multi_live_and_crashed",
        1120,
        1280,
        &crate::firmware::IOS_613,
        Some("Alpha 4s Dev"),
        multi_list.clone(),
        None,
        None,
        &InspectorSessionView::running(),
    );
    for needle in ["Instances", "2 live", "Alpha 4s Dev", "Beta iPod QA", "Crashed", "Clone Volume Copy", "New Window", "Launch Headless"] {
        assert!(p1.iter().any(|(t, _)| t == needle), "case1 missing {needle:?}");
    }

    // Case 2: Active volume locked conflict banner with Create Volume Copy button
    let p2 = render_case(
        "02_instances_volume_lock_conflict_banner",
        1120,
        1180,
        &crate::firmware::IOS_613,
        Some("Second Window"),
        vec![multi_list[0].clone()],
        Some("pid=41001 instance=Alpha 4s Dev profile=virtual-iPhone4,1".into()),
        None,
        &InspectorSessionView::stopped(),
    );
    assert!(p2.iter().any(|(t, _)| t == "Volume locked"));
    assert!(p2.iter().any(|(t, _)| t == "Create Volume Copy"));
    assert!(p2.iter().any(|(t, _)| t.contains("Volume in use by another instance")));

    // Case 3: Narrow 860px window with long instance/profile names
    let long_list = vec![
        DiscoveredInstance {
            record: mk_rec("long-a", "Production Regression Runner iPhone 4s Primary", "iPhone4,1", "6.1.3", "Enterprise QA Environment Alpha", "gui", "running", 51001, Some(22001), Some("127.0.0.1:51234"), 4),
            alive: true,
        },
        DiscoveredInstance {
            record: mk_rec("long-b", "Parallel Background Headless iPod Touch 5G", "iPod5,1", "6.1.3", "Isolated Automated Test Profile", "headless", "running", 51002, Some(22002), None, 2),
            alive: true,
        },
    ];
    let p3 = render_case(
        "03_instances_narrow_860px",
        860,
        1320,
        &crate::firmware::IOS_613,
        Some("Production Regression Runner iPhone 4s Primary"),
        long_list,
        None,
        None,
        &InspectorSessionView::running(),
    );
    assert!(p3.iter().any(|(t, _)| t.contains("Production Regression Runner")));

    // Case 4: Post-clone confirmation notice
    let p4 = render_case(
        "04_instances_after_clone_copy_notice",
        1120,
        1160,
        &crate::firmware::IOS_613,
        Some("Main Env Copy"),
        vec![multi_list[0].clone()],
        None,
        Some("Created copy 'Virtual iPhone 4s Env 2' (18.4 MB snapshot, from last saved snapshot)".into()),
        &InspectorSessionView::stopped(),
    );
    assert!(p4.iter().any(|(t, _)| t.contains("Created copy 'Virtual iPhone 4s Env 2'")));

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item09_cellular_data_ui_offscreen_render_and_validation() {
    use crate::baseband::{BasebandConfig, BasebandRuntime, RadioAccessTech, RegistrationState, SimCardState};
    use crate::wifi_config::{WifiConfig, WifiConnectionState};
    use item03_stop_feedback_tests::{
        SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba,
    };

    let prev_wifi = crate::wireless::config();
    let prev_bb_on = crate::modem_usb::enabled();
    let prev_prof = crate::modem_usb::active_profile();
    let prev_sim = crate::modem_usb::active_sim();

    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM09_UI").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    let root = std::env::temp_dir().join(format!(
        "alumina-item09-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let render_case = |case_name: &str,
                       w: usize,
                       h: usize,
                       release: &'static crate::firmware::Release,
                       bb_cfg: BasebandConfig,
                       wifi_state: WifiConnectionState,
                       sim_tx: usize,
                       sim_rx: usize,
                       session_view: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let prof = crate::profiles::create_virtual(&root, release.device, Some(case_name)).unwrap();
        crate::profiles::save_baseband_config(&root, &prof.id, &bb_cfg).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.set_active_profile(release.device, Some(prof.id.clone()));
        let mut paths = Paths {
            pack: release.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release,
            firmware_progress: Default::default(),
            settings,
            profile_override: Some(prof.id.clone()),
            baseband_switch: true,
            hactivate_override: None,
            instance_name: Some(case_name.to_owned()),
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: None,
        };

        crate::wireless::set_config(WifiConfig {
            state: wifi_state,
            ..WifiConfig::default()
        });
        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic(&bb_cfg.carrier.plmn())));
        let rt = BasebandRuntime::from_config(release.device, &bb_cfg);
        crate::modem_usb::set_profile(rt.clone());
        crate::cellular_net::reset_telemetry();
        crate::cellular_net::configure_runtime(release.device.has_baseband(), &bb_cfg.carrier.plmn(), &rt.data);
        if sim_tx > 0 || sim_rx > 0 {
            crate::cellular_net::record_connect(crate::cellular_net::ActiveTransport::Cellular);
            crate::cellular_net::record_tx(crate::cellular_net::ActiveTransport::Cellular, sim_tx);
            crate::cellular_net::record_rx(crate::cellular_net::ActiveTransport::Cellular, sim_rx);
        }

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        ctx.data_mut(|d| {
            for sec in ["device_identity", "profiles", "instances", "wifi", "location_gps", "developer_options", "advanced"] {
                d.insert_temp(egui::Id::new(("inspector_sec", sec)), false);
            }
            d.insert_temp(egui::Id::new(("inspector_sec", "baseband_emulation")), true);
        });
        let screen = release.device.screen_size();
        let tex_h = if screen.height > 1000 { 568 } else { 480 };
        let px = synthetic_ios_frame(320, tex_h);
        let tex = ctx.load_texture(
            "screen_item09",
            egui::ColorImage::from_rgba_premultiplied([320, tex_h], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut profile_state = ProfilePanelState::default();
        let mut inspector_cache = DeviceInspectorCache::default();
        inspector_cache.refresh_if_needed(&paths, Some(&prof));

        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut status = String::new();
        let mut placed = Vec::new();
        let mut out_fb = vec![0u8; w * h * 4];

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session_view, None,
                                &mut cache_status, &mut profile_state, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let inter = placed[i].1.intersect(placed[j].1);
                assert!(
                    inter.width() <= 1.0 || inter.height() <= 1.0,
                    "Item 09 UI text overlap in {case_name}: {:?} ({:?}) vs {:?} ({:?})",
                    placed[i].0, placed[i].1, placed[j].0, placed[j].1
                );
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{case_name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: iPhone 4s 6.1.3, Wi-Fi OFF, Cellular ON -> Active transport = Cellular (pdp_ip0) with real TX/RX bytes.
    let mut cfg1 = BasebandConfig::default();
    cfg1.apply_preset(crate::baseband::find_preset("46001").unwrap());
    cfg1.rat = Some(RadioAccessTech::Umts);
    cfg1.data.enabled = true;
    let p1 = render_case(
        "01_cellular_active_pdp_ip0",
        1120,
        1760,
        &crate::firmware::IOS_613,
        cfg1.clone(),
        WifiConnectionState::Disconnected,
        4096,
        131072,
        &InspectorSessionView::running(),
    );
    assert!(p1.iter().any(|(t, _)| t == "● Cellular (pdp_ip0)"), "Case 1 must show active Cellular (pdp_ip0)");
    assert!(p1.iter().any(|(t, _)| t == "Attached (QMI/AT)"), "Case 1 must show Simulated PS attach");
    assert!(p1.iter().any(|(t, _)| t.contains("UP · 10.64.0.2")), "Case 1 must show real pdp_ip0 UP");
    assert!(p1.iter().any(|(t, _)| t.contains("4096 B / 131072 B")), "Case 1 must display real TX/RX counters");
    assert!(p1.iter().any(|(t, _)| t.contains("1500 / 384 kbps · 110 ms RTT")), "Case 1 must display UMTS link profile");

    // Case 2: iPhone 5 6.1.3 LTE, Wi-Fi ON + Cellular standby.
    let rel_5 = crate::firmware::Release::default_for_device(crate::pack::Device::IPhone5_1).unwrap();
    let mut cfg2 = BasebandConfig::default();
    cfg2.apply_preset(crate::baseband::find_preset("310410").unwrap());
    cfg2.rat = Some(RadioAccessTech::Lte);
    cfg2.data.enabled = true;
    let p2 = render_case(
        "02_wifi_preferred_lte_standby",
        1120,
        1760,
        rel_5,
        cfg2,
        WifiConnectionState::Connected,
        0,
        0,
        &InspectorSessionView::running(),
    );
    assert!(p2.iter().any(|(t, _)| t == "● Wi-Fi (en0)"), "Case 2 must show Wi-Fi preferred when connected");
    assert!(p2.iter().any(|(t, _)| t.contains("UP · 10.64.0.2")), "Case 2 must show Cellular standby UP");
    assert!(p2.iter().any(|(t, _)| t.contains("30000 / 10000 kbps · 30 ms RTT")), "Case 2 must show 4G LTE profile");

    // Case 3: Roaming blocked (data_roaming=false) + invalid APN inline error.
    let mut cfg3 = BasebandConfig::default();
    cfg3.apply_preset(crate::baseband::find_preset("46000").unwrap());
    cfg3.registration = RegistrationState::Roaming;
    cfg3.sim_state = SimCardState::Inserted;
    cfg3.data.enabled = true;
    cfg3.data.data_roaming = false;
    cfg3.data.apn = "bad apn!".into();
    let p3 = render_case(
        "03_roaming_blocked_and_invalid_apn",
        1120,
        1760,
        &crate::firmware::IOS_613,
        cfg3,
        WifiConnectionState::Disconnected,
        0,
        0,
        &InspectorSessionView::running(),
    );
    assert!(p3.iter().any(|(t, _)| t == "○ Offline"), "Case 3 must show Offline when roaming blocked");
    assert!(p3.iter().any(|(t, _)| t == "Detached"), "Case 3 must show Simulated PS Detached");
    assert!(p3.iter().any(|(t, _)| t.contains("DOWN (blocked)")), "Case 3 must show real data plane DOWN");
    assert!(p3.iter().any(|(t, _)| t.contains("Invalid APN:")), "Case 3 must show inline invalid APN error");

    // Case 4: Narrow 860px window verifying clean layout without overlap.
    let p4 = render_case(
        "04_narrow_860px_cellular",
        860,
        1760,
        &crate::firmware::IOS_613,
        cfg1,
        WifiConnectionState::Disconnected,
        512,
        8192,
        &InspectorSessionView::running(),
    );
    assert!(p4.iter().any(|(t, _)| t == "● Cellular (pdp_ip0)"));
    assert!(p4.iter().any(|(t, _)| t == "2G/3G/4G speed & latency shaping"));

    crate::wireless::set_config(prev_wifi);
    crate::modem_usb::set_enabled(prev_bb_on);
    crate::modem_usb::set_profile(prev_prof);
    crate::modem_usb::set_sim(prev_sim);
    crate::cellular_net::configure_runtime(false, "46001", &crate::baseband::CellularDataConfig::default());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn item10_voice_sms_ui_offscreen_render_and_validation() {
    use crate::baseband::{BasebandConfig, BasebandRuntime, RegistrationState, SimCardState};
    use crate::telephony_bus::{
        ActiveCallSnapshot, AudioTelemetry, CallDirection, CallEndReason, CallHistoryEntry, CallState, SmsRecord,
    };
    use item03_stop_feedback_tests::{
        SoftwareTexture, apply_textures_delta, rasterize_egui, synthetic_ios_frame, write_png_rgba,
    };

    let prev_bb_on = crate::modem_usb::enabled();
    let prev_prof = crate::modem_usb::active_profile();
    let prev_sim = crate::modem_usb::active_sim();
    crate::telephony_bus::stop();

    let dump_dir = std::env::var_os("ALUMINA_DUMP_ITEM10_UI").map(std::path::PathBuf::from);
    if let Some(dir) = &dump_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    let root = std::env::temp_dir().join(format!(
        "alumina-item10-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let render_case = |case_name: &str,
                       w: usize,
                       h: usize,
                       bb_cfg: BasebandConfig,
                       vnum: &str,
                       active_call: Option<ActiveCallSnapshot>,
                       call_hist: Vec<CallHistoryEntry>,
                       sms_hist: Vec<SmsRecord>,
                       session_view: &InspectorSessionView|
     -> Vec<(String, Rect)> {
        let rel = &crate::firmware::IOS_613;
        let prof = crate::profiles::create_virtual(&root, rel.device, Some(case_name)).unwrap();
        crate::profiles::save_baseband_config(&root, &prof.id, &bb_cfg).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.set_active_profile(rel.device, Some(prof.id.clone()));
        let mut paths = Paths {
            pack: rel.system_dir(&root),
            spec: root.clone(),
            config_dir: Some(root.clone()),
            release: rel,
            firmware_progress: Default::default(),
            settings,
            profile_override: Some(prof.id.clone()),
            baseband_switch: true,
            hactivate_override: None,
            instance_name: Some(case_name.to_owned()),
            log_file: None,
            background_priority: false,
            dev_overlay: Default::default(),
            port_forwards: Vec::new(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            telephony_bus_dir: None,
            virtual_number: Some(vnum.to_owned()),
        };

        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic(&bb_cfg.carrier.plmn())));
        let rt = BasebandRuntime::from_config(rel.device, &bb_cfg);
        crate::modem_usb::set_profile(rt.clone());
        crate::cellular_net::configure_runtime(true, &bb_cfg.carrier.plmn(), &rt.data);
        crate::telephony_bus::set_test_preview(vnum, active_call, Vec::new(), call_hist, sms_hist);

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        apply_theme(&ctx);
        ctx.data_mut(|d| {
            for sec in ["device_identity", "profiles", "instances", "wifi", "location_gps", "developer_options", "advanced"] {
                d.insert_temp(egui::Id::new(("inspector_sec", sec)), false);
            }
            d.insert_temp(egui::Id::new(("inspector_sec", "baseband_emulation")), true);
            d.insert_temp(egui::Id::new("bb_data_group"), false);
            d.insert_temp(egui::Id::new("bb_voice_sms_group"), true);
        });
        let screen = rel.device.screen_size();
        let px = synthetic_ios_frame(320, 480);
        let tex = ctx.load_texture(
            "screen_item10",
            egui::ColorImage::from_rgba_premultiplied([320, 480], &px),
            egui::TextureOptions::LINEAR,
        );
        let mut sw: std::collections::HashMap<egui::TextureId, SoftwareTexture> = Default::default();
        let mut profile_state = ProfilePanelState::default();
        profile_state.telephony_target = "5550102".into();
        let mut inspector_cache = DeviceInspectorCache::default();
        inspector_cache.refresh_if_needed(&paths, Some(&prof));

        let mut guest = "/sbin/launchd".to_owned();
        let mut jit = true;
        let mut confirm_erase = false;
        let mut cache_status = None;
        let mut status = String::new();
        let mut placed = Vec::new();
        let mut out_fb = vec![0u8; w * h * 4];

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let insp_w = inspector_panel_width(ctx.available_rect().width(), true);
                let stage_margin = Margin::same(12);
                let fit_pct = fit_display_percent(screen, ctx.available_rect().size(), stage_margin, insp_w + 100.0);
                let req_w = (screen.width as f32 * fit_pct / 100.0).max(160.0);
                SidePanel::left("display")
                    .resizable(false)
                    .exact_width(req_w + stage_margin.sum().x)
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(stage_margin))
                    .show(ctx, |u| {
                        let fitted_w = u
                            .available_width()
                            .min((u.available_height() - 2.0).max(160.0) * screen.width as f32 / screen.height as f32)
                            .max(1.0);
                        let (rect, _) = u.allocate_exact_size(Vec2::new(fitted_w, screen.height_for_width(fitted_w)), Sense::hover());
                        u.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    });
                SidePanel::right("device")
                    .resizable(false)
                    .exact_width(insp_w)
                    .frame(egui::Frame::new().fill(theme::BG_CHROME).stroke(theme::hairline()).inner_margin(Margin::symmetric(12, 8)))
                    .show(ctx, |u| {
                        ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                            let _ = device_panel(
                                u, &mut paths, &mut status, &mut confirm_erase, session_view, None,
                                &mut cache_status, &mut profile_state, &mut inspector_cache, &mut guest, &mut jit,
                            );
                        });
                    });
                CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::BG_STAGE).inner_margin(Margin::same(12)))
                    .show(ctx, |u| {
                        u.label(RichText::new("Console").size(13.5).strong());
                    });
            });
            apply_textures_delta(&mut sw, &out.textures_delta);
            placed = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect();
            let prims = ctx.tessellate(out.shapes, 1.0);
            out_fb = rasterize_egui(w, h, &prims, &sw);
        }
        // Assert zero overlapping text labels inside the inspector panel.
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                let (ref a_txt, a) = placed[i];
                let (ref b_txt, b) = placed[j];
                let inter = a.intersect(b);
                if inter.width() > 2.0 && inter.height() > 2.0 {
                    panic!(
                        "Item 10 UI text overlap in {case_name}: {a_txt:?} ({a:?}) vs {b_txt:?} ({b:?})"
                    );
                }
            }
        }
        if let Some(dir) = &dump_dir {
            write_png_rgba(&dir.join(format!("{case_name}.png")), w as u32, h as u32, &out_fb).unwrap();
        }
        placed
    };

    // Case 1: Active bidirectional call with 440Hz/880Hz synthetic PCM + Cellular Data OFF (decoupled Voice/SMS ON)
    let mut cfg1 = BasebandConfig::default();
    cfg1.apply_preset(crate::baseband::find_preset("46001").unwrap());
    cfg1.data.enabled = false;
    cfg1.virtual_number = Some("5550101".into());
    let active1 = ActiveCallSnapshot {
        call_id: 1,
        peer_number: "5550102".into(),
        direction: CallDirection::Outgoing,
        state: CallState::Active,
        started_unix_ms: 1_700_000_000_000,
        answered_unix_ms: Some(1_700_000_001_000),
        duration_ms: 4_200,
        audio: AudioTelemetry {
            tx_frames: 210,
            tx_bytes: 67_200,
            tx_freq_hz: 440.0,
            muted: false,
            rx_frames: 205,
            rx_bytes: 65_600,
            rx_rms: 0.47,
            rx_recent_rms: 0.47,
            rx_dominant_freq_hz: 880.0,
            rx_sha256: "deadbeef".into(),
        },
    };
    let p1 = render_case(
        "01_active_call_data_off_decoupled",
        1120,
        2080,
        cfg1.clone(),
        "5550101",
        Some(active1),
        Vec::new(),
        vec![SmsRecord {
            seq: 1,
            direction: CallDirection::Outgoing,
            peer_number: "5550102".into(),
            text: "Hello 中文".into(),
            timestamp_unix_ms: 1_700_000_000_500,
            delivered: true,
            error: None,
        }],
        &InspectorSessionView::running(),
    );
    assert!(p1.iter().any(|(t, _)| t == "Local simulated only"));
    assert!(p1.iter().any(|(t, _)| t == "Ready (Data OFF)"));
    assert!(p1.iter().any(|(t, _)| t.contains("5550102") && t.contains("active")));
    assert!(p1.iter().any(|(t, _)| t.contains("440 Hz")));
    assert!(p1.iter().any(|(t, _)| t.contains("880 Hz")));

    // Case 2: Incoming ringing call with Answer / Reject buttons
    let mut cfg2 = BasebandConfig::default();
    cfg2.apply_preset(crate::baseband::find_preset("46000").unwrap());
    cfg2.virtual_number = Some("5550102".into());
    let active2 = ActiveCallSnapshot {
        call_id: 2,
        peer_number: "5550101".into(),
        direction: CallDirection::Incoming,
        state: CallState::Incoming,
        started_unix_ms: 1_700_000_010_000,
        answered_unix_ms: None,
        duration_ms: 0,
        audio: AudioTelemetry::default(),
    };
    let p2 = render_case(
        "02_incoming_ringing_call",
        1120,
        2080,
        cfg2,
        "5550102",
        Some(active2),
        Vec::new(),
        Vec::new(),
        &InspectorSessionView::running(),
    );
    assert!(p2.iter().any(|(t, _)| t == "Answer"));
    assert!(p2.iter().any(|(t, _)| t == "Reject"));

    // Case 3: No Service (Voice/SMS unavailable) + Call & SMS records summary
    let mut cfg3 = BasebandConfig::default();
    cfg3.registration = RegistrationState::NoService;
    cfg3.sim_state = SimCardState::Inserted;
    cfg3.virtual_number = Some("5550103".into());
    let p3 = render_case(
        "03_no_service_with_records",
        1120,
        2080,
        cfg3,
        "5550103",
        None,
        vec![CallHistoryEntry {
            seq: 1,
            call_id: 1,
            peer_number: "5550102".into(),
            direction: CallDirection::Outgoing,
            answered: false,
            duration_ms: 0,
            end_reason: CallEndReason::NetworkOutOfOrder,
            started_unix_ms: 1_700_000_000_000,
            ended_unix_ms: 1_700_000_001_000,
            audio_rx_frames: 0,
            audio_rx_dominant_freq_hz: 0.0,
            audio_tx_frames: 0,
            audio_tx_freq_hz: 660.0,
        }],
        vec![SmsRecord {
            seq: 1,
            direction: CallDirection::Incoming,
            peer_number: "5550101".into(),
            text: "Test #1".into(),
            timestamp_unix_ms: 1_700_000_000_500,
            delivered: true,
            error: None,
        }],
        &InspectorSessionView::running(),
    );
    assert!(p3.iter().any(|(t, _)| t == "No Service / No SIM"));
    assert!(p3.iter().any(|(t, _)| t == "1 calls · 1 SMS"));

    // Case 4: Narrow 860px window with active muted call
    let active4 = ActiveCallSnapshot {
        call_id: 3,
        peer_number: "5550102".into(),
        direction: CallDirection::Outgoing,
        state: CallState::Active,
        started_unix_ms: 1_700_000_020_000,
        answered_unix_ms: Some(1_700_000_021_000),
        duration_ms: 2_500,
        audio: AudioTelemetry {
            tx_frames: 125,
            tx_bytes: 40_000,
            tx_freq_hz: 440.0,
            muted: true,
            rx_frames: 120,
            rx_bytes: 38_400,
            rx_rms: 0.45,
            rx_recent_rms: 0.45,
            rx_dominant_freq_hz: 880.0,
            rx_sha256: "cafebabe".into(),
        },
    };
    let p4 = render_case(
        "04_narrow_860px_muted_call",
        860,
        2080,
        cfg1,
        "5550101",
        Some(active4),
        Vec::new(),
        Vec::new(),
        &InspectorSessionView::running(),
    );
    assert!(p4.iter().any(|(t, _)| t.contains("[MUTE]")));
    assert!(p4.iter().any(|(t, _)| t == "Unmute"));

    crate::telephony_bus::stop();
    crate::modem_usb::set_enabled(prev_bb_on);
    crate::modem_usb::set_profile(prev_prof);
    crate::modem_usb::set_sim(prev_sim);
    let _ = std::fs::remove_dir_all(&root);
}
