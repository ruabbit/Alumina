use crate::{Paths, display::ScreenSize, run};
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
        mpsc::{self, Receiver},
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
fn section_card(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(theme::hairline())
        .corner_radius(theme::RADIUS_CARD)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(13.5).color(theme::TEXT_PRIMARY).strong());
            ui.add_space(6.0);
            body(ui);
        });
}

#[cfg(target_os = "macos")]
fn quiet_tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(theme::RADIUS_TAG)
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(FontId::new(10.5, FontFamily::Monospace)).color(fg));
        });
}

#[cfg(target_os = "macos")]
fn kv_row(ui: &mut egui::Ui, key: &str, value: &str, value_color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(12.0).color(theme::TEXT_MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).font(FontId::new(12.0, FontFamily::Monospace)).color(value_color));
        });
    });
}

// ---------------------------------------------------------------------------
// Cached disk inspection for Device panel (eliminates per-frame filesystem I/O)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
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
        let key = format!("{}:{}:{}", paths.release.fingerprint(), storage_str, profile_id);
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
        } else {
            self.has_system = false;
            self.has_ipsw = false;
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
    }
}

struct Desktop {
    texture: Option<egui::TextureHandle>,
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
    messages: Option<Receiver<Event>>,
    input: crate::input::Input,
    screen: crate::display::Monitor,
    stop: Arc<AtomicBool>,
    log: ConsoleLog,
    status: String,
    started: Instant,
    smoke: bool,
    quit_after_stop: bool,
    restart_after_stop: bool,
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
#[derive(Default)]
struct ProfilePanelState {
    cached_device: Option<crate::pack::Device>,
    profiles: Vec<crate::profiles::Profile>,
    virtual_identity: Option<(String, Result<crate::donor::VirtualIdentity, String>)>,
    editing_name: Option<(String, String)>,
    confirm_delete: Option<String>,
    import_open: bool,
    import_name: String,
    import_identity: Option<std::path::PathBuf>,
    import_records: Option<std::path::PathBuf>,
    export_devices: Vec<crate::device_export::UsbDevice>,
    export_selected: Option<String>,
    export_password: String,
    export_status: String,
    export_job: Option<Receiver<ExportEvent>>,
    dfu_guide: Option<DfuGuide>,
}

#[cfg(target_os = "macos")]
impl ProfilePanelState {
    fn invalidate(&mut self) {
        self.cached_device = None;
        self.virtual_identity = None;
    }
    fn ensure_loaded(&mut self, config_dir: &std::path::Path, device: crate::pack::Device) {
        if self.cached_device == Some(device) {
            return;
        }
        self.profiles = crate::profiles::list(config_dir, device).unwrap_or_default();
        if self.export_password.is_empty() {
            self.export_password = "alpine".into();
        }
        self.cached_device = Some(device);
        self.virtual_identity = None;
        self.confirm_delete = None;
        self.editing_name = None;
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
    Done(Result<String, String>),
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

enum Event {
    Text(String),
    Finished(Result<u32, String>),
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
            messages: None,
            input: Default::default(),
            screen: Default::default(),
            stop: Arc::new(AtomicBool::new(false)),
            log: Default::default(),
            status: "Ready".into(),
            started: Instant::now(),
            smoke,
            quit_after_stop: false,
            restart_after_stop: false,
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
        if self.messages.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.precompile.is_some() {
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
        self.messages = Some(rx);
        self.stop = Arc::new(AtomicBool::new(false));
        self.log = ConsoleLog::default();
        self.started = Instant::now();
        self.status = "Running".into();
        let (paths, guest, jit, limit, stop) = (
            self.paths.clone(),
            self.guest.clone(),
            self.jit,
            self.limit,
            self.stop.clone(),
        );
        self.input = Default::default();
        let input = self.input.clone();
        self.last_frame = 0;
        self.texture = None;
        self.uploaded_pixels = None;
        self.touch = None;
        self.screen = Default::default();
        let screen = self.screen.clone();
        thread::spawn(move || {
            let notify = |ev| {
                let _ = tx.send(ev);
                request_redraw();
            };
            let res = run(&paths, &guest, jit, limit, &stop, input, screen, |s| {
                notify(Event::Text(s))
            })
            .map_err(|e| format!("{e:#}"));
            notify(Event::Finished(res));
        });
    }

    fn collect(&mut self) {
        if let Some(rx) = &self.messages {
            let mut done = false;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    Event::Text(s) => self.log.append(&s),
                    Event::Finished(result) => {
                        done = true;
                        self.status = match &result {
                            Ok(n) => format!("Exited · {n}"),
                            Err(_) if self.stop.load(Ordering::Relaxed) => "Stopped".into(),
                            Err(_) => "Stopped on guest error".into(),
                        };
                        if let Err(e) = &result {
                            self.log.append(e)
                        }
                        if self.smoke {
                            if matches!(result, Ok(42))
                                && self
                                    .log
                                    .rows
                                    .iter()
                                    .any(|row| row.text == "hello from armv7 (static, arm)")
                            {
                                mq::window::schedule_update()
                            } else {
                                eprintln!("Native window smoke failed: {:?}", self.log.rows);
                                std::process::exit(1)
                            }
                        }
                    }
                }
            }
            if done {
                self.messages = None;
                #[cfg(target_os = "macos")]
                {
                    self.cache_status = None;
                    self.inspector_cache.invalidate();
                }
                #[cfg(unix)]
                match self.paths.external_action.swap(crate::control_socket::ACTION_NONE, Ordering::AcqRel) {
                    crate::control_socket::ACTION_STOP_QUIT => self.quit_after_stop = true,
                    crate::control_socket::ACTION_REBOOT => self.restart_after_stop = true,
                    _ => {}
                }
                if self.quit_after_stop {
                    mq::window::quit();
                } else if self.restart_after_stop {
                    self.restart_after_stop = false;
                    self.launch();
                    mq::window::schedule_update();
                }
            }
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
        if self.messages.is_some() || self.precompile.is_some() {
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
    active: bool,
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

    let busy = active || precompile.is_some();
    let mut cache_action = CacheAction::None;
    let device = paths.release.device;
    let config_dir = paths.config_dir.clone();
    let storage_dir = paths.storage_dir();

    if let Some(dir) = config_dir.as_deref() {
        profile_state.ensure_loaded(dir, device);
    }
    let active_profile = paths.active_profile();
    inspector_cache.refresh_if_needed(paths, active_profile.as_ref());

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Device inspector").size(15.0).color(theme::TEXT_PRIMARY).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            quiet_tag(
                ui,
                device.product_type(),
                theme::TEXT_SECONDARY,
                theme::BG_CONTROL,
            );
        });
    });

    if busy {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(theme::WARN_BG)
            .stroke(Stroke::new(1.0_f32, theme::WARN_STROKE))
            .corner_radius(theme::RADIUS_CONTROL)
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let msg = if precompile.is_some() {
                    "Precompiling cache — controls unlock when finished"
                } else {
                    "Guest is running — stop to edit device settings"
                };
                ui.label(RichText::new(msg).size(12.0).color(theme::WARN));
            });
    }

    // 1. Baseband & SIM Card (shown only on cellular devices; hidden completely on iPod touch)
    if device.has_baseband() {
        ui.add_space(12.0);
        section_card(ui, "Baseband & SIM", |ui| {
            let mut baseband = paths.baseband_enabled();
            ui.add_enabled_ui(!busy, |ui| {
                if ui.checkbox(&mut baseband, "Offline baseband").changed() {
                    paths.settings.offline_baseband = Some(baseband);
                    saved(paths, status, inspector_cache);
                }
            });
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Virtual offline modem for {}. Donor profiles keep their exported SIM, or fall back to the test carrier below",
                        device.display_name()
                    ))
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
                )
                .wrap(),
            );
            if paths.release.offline_baseband_default() && !baseband {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("iOS 6 cannot report its baseband version or SIM status while off")
                        .size(12.0)
                        .color(theme::DANGER),
                );
            }
            ui.add_space(8.0);
            let current = paths.settings.sim_carrier(device).to_owned();
            let mut carrier = current.clone();
            let response = ui
                .horizontal(|ui| {
                    ui.label(RichText::new("Test SIM MCC/MNC").size(12.5).color(theme::TEXT_SECONDARY));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut carrier)
                                .desired_width(76.0)
                                .font(TextStyle::Monospace),
                        )
                    })
                    .inner
                })
                .inner;
            if !crate::settings::valid_sim_carrier(&carrier) {
                ui.label(
                    RichText::new("Use 3-digit MCC + 2- or 3-digit MNC (e.g. 46001)")
                        .size(11.5)
                        .color(theme::DANGER),
                );
            } else if response.changed() && carrier != current {
                paths.settings.set_sim_carrier(device, Some(carrier));
                saved(paths, status, inspector_cache);
            }
        });
    }

    ui.add_space(12.0);

    // 2. Profiles Card
    section_card(ui, "Profiles", |ui| {
        ui.add(
            egui::Label::new(
                RichText::new("Isolated data volumes for apps, settings and activation identity")
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            )
            .wrap(),
        );
        ui.add_space(8.0);

        if let Some(dir) = config_dir.as_deref() {
            // Drain async USB export events
            let mut finished: Option<Result<String, String>> = None;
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
                    Ok(summary) => {
                        profile_state.export_status = summary;
                        profile_state.invalidate();
                        inspector_cache.invalidate();
                    }
                    Err(error) => profile_state.export_status = format!("Export failed: {error}"),
                }
            }

            let active_id = active_profile
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_else(|| crate::profiles::default_virtual_id(device));

            // Profile selector rows
            let mut switch_to: Option<(String, crate::profiles::ProfileKind)> = None;
            for profile in &profile_state.profiles {
                let selected = profile.id == active_id;
                let (badge_text, badge_fg, badge_bg) = match profile.kind {
                    crate::profiles::ProfileKind::Virtual => ("Virtual", theme::TEXT_SECONDARY, theme::BG_CONTROL),
                    crate::profiles::ProfileKind::Donor => ("Donor", theme::ACCENT, theme::ACCENT_FILL),
                };
                let fill = if selected { theme::ACCENT_FILL } else { Color32::TRANSPARENT };
                let stroke = if selected {
                    Stroke::new(1.0_f32, theme::ACCENT_STROKE)
                } else {
                    Stroke::new(1.0_f32, Color32::TRANSPARENT)
                };
                let row = egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(theme::RADIUS_CONTROL)
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            quiet_tag(ui, badge_text, badge_fg, badge_bg);
                            ui.label(
                                RichText::new(&profile.name)
                                    .size(12.5)
                                    .color(if selected { theme::TEXT_PRIMARY } else { theme::TEXT_SECONDARY }),
                            );
                            if !profile.serial.is_empty() {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(&profile.serial)
                                            .font(FontId::new(11.0, FontFamily::Monospace))
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                            }
                        });
                    });
                let click = ui.interact(row.response.rect, ui.make_persistent_id(("prof_row", &profile.id)), Sense::click());
                if !busy && click.hovered() && !selected {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if !busy && click.clicked() && !selected {
                    switch_to = Some((profile.id.clone(), profile.kind));
                }
                ui.add_space(4.0);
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
                        }
                    }
                });
            });

            // Inline donor import form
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
                            }
                            match profile_state.import_identity.as_ref() {
                                Some(path) => {
                                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("identity.json");
                                    ui.label(RichText::new(name).size(12.0).color(theme::TEXT_PRIMARY));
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
                            }
                            match profile_state.import_records.as_ref() {
                                Some(path) => {
                                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("records");
                                    ui.label(RichText::new(name).size(12.0).color(theme::TEXT_PRIMARY));
                                    if ui.small_button("×").clicked() {
                                        profile_state.import_records = None;
                                    }
                                }
                                None => {
                                    ui.label(RichText::new("Optional").size(11.5).color(theme::TEXT_MUTED));
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let can_import = profile_state.import_identity.is_some();
                            if ui.add_enabled(can_import, egui::Button::new("Import")).clicked()
                                && let Some(id_src) = profile_state.import_identity.as_deref()
                            {
                                match crate::profiles::import_donor(
                                    dir,
                                    device,
                                    Some(&profile_state.import_name),
                                    id_src,
                                    profile_state.import_records.as_deref(),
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
                                        *status = format!("Imported profile {}", imported.name);
                                    }
                                    Err(error) => {
                                        *status = format!("{error:#}");
                                    }
                                }
                            }
                            if ui.button("Cancel").clicked() {
                                profile_state.import_open = false;
                            }
                        });
                    });
            }

            // Active profile details box (always legible even when guest is running!)
            if let Some(profile) = active_profile.as_ref() {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(theme::BG_CHROME)
                    .stroke(theme::hairline())
                    .corner_radius(theme::RADIUS_CONTROL)
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let editing_this = !busy
                            && profile_state
                                .editing_name
                                .as_ref()
                                .is_some_and(|(id, _)| id == &profile.id);
                        if editing_this {
                            let mut draft = profile_state.editing_name.as_ref().unwrap().1.clone();
                            ui.text_edit_singleline(&mut draft);
                            let mut done_edit = false;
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
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&profile.name).size(13.0).color(theme::TEXT_PRIMARY).strong());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.add_enabled(!busy, egui::Button::new("Rename").small()).clicked() {
                                        profile_state.editing_name = Some((profile.id.clone(), profile.name.clone()));
                                    }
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
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("Serial").size(11.5).color(theme::TEXT_MUTED));
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if toolbar_button(ui, "copy_serial", Some(Icon::Copy), "", ButtonTone::Ghost, None)
                                                    .on_hover_text("Copy serial")
                                                    .clicked()
                                                {
                                                    ui.ctx().copy_text(identity.serial.clone());
                                                    *status = "Copied serial".into();
                                                }
                                                ui.label(
                                                    RichText::new(&identity.serial)
                                                        .font(FontId::new(11.5, FontFamily::Monospace))
                                                        .color(theme::TEXT_PRIMARY),
                                                );
                                            });
                                        });
                                        let udid_short = if udid.len() > 16 {
                                            format!("{}…{}", &udid[..8], &udid[udid.len() - 6..])
                                        } else {
                                            udid.clone()
                                        };
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("UDID").size(11.5).color(theme::TEXT_MUTED));
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if toolbar_button(ui, "copy_udid", Some(Icon::Copy), "", ButtonTone::Ghost, None)
                                                    .on_hover_text("Copy full UDID")
                                                    .clicked()
                                                {
                                                    ui.ctx().copy_text(udid.clone());
                                                    *status = "Copied UDID".into();
                                                }
                                                ui.label(
                                                    RichText::new(udid_short)
                                                        .font(FontId::new(11.5, FontFamily::Monospace))
                                                        .color(theme::TEXT_SECONDARY),
                                                )
                                                .on_hover_text(&udid);
                                            });
                                        });
                                        kv_row(
                                            ui,
                                            "Wi-Fi / BT",
                                            &format!(
                                                "{} · {}",
                                                crate::donor::VirtualIdentity::format_mac(identity.wifi_mac),
                                                crate::donor::VirtualIdentity::format_mac(identity.bt_mac),
                                            ),
                                            theme::TEXT_MUTED,
                                        );
                                    }
                                    Err(error) => {
                                        ui.label(RichText::new(error).size(12.0).color(theme::DANGER));
                                    }
                                }
                            }
                            ui.add_space(6.0);
                            if ui
                                .add_enabled(!busy, egui::Button::new("Regenerate identity"))
                                .on_hover_text("Generate a new random synthetic serial, UDID and MAC pair")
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
                                        kv_row(ui, "Serial", serial, theme::TEXT_PRIMARY);
                                        let udid_short = if udid.len() > 16 {
                                            format!("{}…{}", &udid[..8], &udid[udid.len() - 6..])
                                        } else {
                                            udid.clone()
                                        };
                                        kv_row(ui, "UDID", &udid_short, theme::TEXT_SECONDARY);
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
                            ui.add_space(4.0);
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
                            ui.add_space(6.0);
                            ui.add_enabled_ui(!busy, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("Replace identity…").clicked()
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
                                    if ui.button(btn).clicked()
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
                                });
                            });
                        }

                        ui.add_space(6.0);
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal(|ui| {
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
                                if !profile.is_default_virtual() {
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
                                    } else if toolbar_button(ui, "del_prof", None, "Delete…", ButtonTone::Danger, None).clicked() {
                                        profile_state.confirm_delete = Some(profile.id.clone());
                                    }
                                }
                            });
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
                            let (tx, rx) = mpsc::channel();
                            profile_state.export_job = Some(rx);
                            profile_state.export_status = "Starting export…".into();
                            std::thread::spawn(move || {
                                let progress_tx = tx.clone();
                                let request = crate::device_export::ExportRequest {
                                    udid,
                                    password,
                                    config_dir: config_dir_owned,
                                    name: None,
                                };
                                let result = crate::device_export::export_from_device(&request, &move |message| {
                                    let _ = progress_tx.send(ExportEvent::Progress(message));
                                });
                                let summary = result
                                    .map(|outcome| {
                                        format!(
                                            "Imported {} ({}, {}) · {} · {}",
                                            outcome.profile_id, outcome.serial, outcome.udid, outcome.records, outcome.mode
                                        )
                                    })
                                    .map_err(|error| format!("{error:#}"));
                                let _ = tx.send(ExportEvent::Done(summary));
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

    ui.add_space(12.0);

    // 3. Data & Storage Card
    section_card(ui, "Data & Storage", |ui| {
        let vol_text = match (inspector_cache.volume_exists, active) {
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
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Erase apps, settings and activation state for this profile?")
                        .size(12.0)
                        .color(theme::WARN),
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
    });

    ui.add_space(12.0);

    // 4. Compiled Cache Card
    section_card(ui, "Compiled cache", |ui| {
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
                        .font(FontId::new(11.5, FontFamily::Monospace))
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
                ui.label(
                    RichText::new("Not built · precompile for faster first boot and smoother swiping")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            }
            ui.add_space(6.0);
            let label = if info.valid && info.precompiled {
                "Rebuild cache"
            } else {
                "Precompile cache"
            };
            if ui.add_enabled(!active, egui::Button::new(label)).clicked() {
                cache_action = CacheAction::Start;
            }
        }
    });

    ui.add_space(12.0);

    // 5. Developer Overlay Card (Cydia, default OFF)
    section_card(ui, "Developer overlay", |ui| {
        let cli_forced = paths.dev_overlay.cydia;
        let mut cydia = paths.cydia_enabled();
        ui.add_enabled_ui(!busy && !cli_forced, |ui| {
            if ui.checkbox(&mut cydia, "Enable Cydia developer overlay").changed() {
                paths.settings.cydia_overlay = cydia;
                saved(paths, status, inspector_cache);
            }
        });
        if cli_forced {
            ui.add_space(2.0);
            ui.label(
                RichText::new("Enabled for this launch by --cydia")
                    .size(11.5)
                    .color(theme::WARN),
            );
        }
        ui.add_space(4.0);
        match inspector_cache.cydia_source.as_ref() {
            Some(Ok(_)) => kv_row(ui, "Archive", "freeze.tar.gz ready", theme::LIVE),
            Some(Err(_)) => kv_row(ui, "Archive", "freeze.tar.gz not found", theme::WARN),
            None => {}
        }
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "In-memory developer overlay (Cydia.app, dpkg, apt). Does not modify system.raw; stop and restart the guest to apply. Turning it off removes Cydia on the next boot and clears its SpringBoard icon cache without erasing your data volume.",
                )
                .size(11.5)
                .color(theme::TEXT_MUTED),
            )
            .wrap(),
        );
    });

    ui.add_space(12.0);

    // 6. Advanced Card (collapsed by default)
    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(theme::hairline())
        .corner_radius(theme::RADIUS_CARD)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::CollapsingHeader::new(RichText::new("Advanced").size(13.0).color(theme::TEXT_SECONDARY))
                .id_salt("advanced_section")
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.label(RichText::new("Guest program").size(12.0).color(theme::TEXT_MUTED));
                        egui::ComboBox::from_id_salt("program")
                            .selected_text(RichText::new(guest.as_str()).font(FontId::new(12.0, FontFamily::Monospace)))
                            .width(ui.available_width().max(180.0))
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
                });
        });

    ui.add_space(8.0);
    cache_action
}

impl mq::EventHandler for Desktop {
    fn update(&mut self) {
        WAKE_PENDING.store(false, Ordering::Release);
        self.collect()
    }

    fn draw(&mut self) {
        let previous_frame = self.last_frame;
        self.graphics
            .begin_default_pass(mq::PassAction::clear_color(0.059, 0.059, 0.063, 1.));
        self.graphics.end_render_pass();
        let mut start = false;
        let active = self.messages.is_some();
        #[cfg(target_os = "macos")]
        let precompiling = self.precompile.is_some();
        #[cfg(not(target_os = "macos"))]
        let precompiling = false;
        let busy = active || precompiling;
        #[cfg(target_os = "macos")]
        let mut cache_action = CacheAction::None;
        let screen = self.screen_size();

        self.ui.run(&mut *self.graphics, |_, ctx| {
            if self.smoke && !active {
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
                            if active {
                                egui::Frame::new()
                                    .fill(theme::BG_CARD)
                                    .stroke(theme::hairline())
                                    .corner_radius(theme::RADIUS_CONTROL)
                                    .inner_margin(Margin::symmetric(10, 4))
                                    .show(u, |u| {
                                        u.set_height(18.0);
                                        u.horizontal_centered(|u| {
                                            let (dot_rect, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                            u.painter().circle_filled(dot_rect.center(), 3.5, theme::LIVE);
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
                                        "{} · {} ({})\nStop the guest to switch device or iOS version",
                                        self.paths.release.device.product_type(),
                                        self.paths.release.version,
                                        self.paths.release.build,
                                    ));
                            } else {
                                u.add_enabled_ui(!busy, |u| {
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

                        if !active {
                            u.add_enabled_ui(!busy, |u| {
                                if toolbar_button(u, "run_cta", Some(Icon::Play), "Run", ButtonTone::Primary, None).clicked() {
                                    start = true;
                                }
                            });
                        }

                        // --- ZONE 2 (Center-Left): Frequent safe hardware keys & display scale ---
                        toolbar_divider(u);
                        if active && self.guest == "/sbin/launchd" {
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
                            if active {
                                // Stop isolated at the far right edge with crimson danger semantics
                                if toolbar_button(u, "sess_stop", Some(Icon::Stop), "Stop", ButtonTone::Danger, None)
                                    .on_hover_text("Stop running guest")
                                    .clicked()
                                {
                                    self.restart_after_stop = false;
                                    self.stop.store(true, Ordering::Relaxed);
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
                                    self.restart_after_stop = true;
                                    self.stop.store(true, Ordering::Relaxed);
                                }
                                toolbar_divider(u);
                            }

                            #[cfg(target_os = "macos")]
                            u.menu_button(
                                RichText::new("Wi-Fi").size(12.5).color(theme::TEXT_SECONDARY),
                                |u| {
                                    let wifi = crate::wireless::snapshot();
                                    u.label(
                                        RichText::new(if wifi.simulated { "Simulated Wi-Fi" } else { "Mac Wi-Fi" })
                                            .size(12.5)
                                            .color(theme::TEXT_PRIMARY)
                                            .strong(),
                                    );
                                    if wifi.simulated && u.button("Use Mac Wi-Fi names…").clicked() {
                                        crate::wireless::request_access();
                                    }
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
                                                        format!("{} dBm · connected", ap.rssi)
                                                    } else {
                                                        format!("{} dBm", ap.rssi)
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
                        let dot_color = if active {
                            theme::LIVE
                        } else if precompiling {
                            theme::WARN
                        } else if self.status.contains("error") || self.status.contains("failed") {
                            theme::DANGER
                        } else {
                            theme::TEXT_MUTED
                        };
                        let (dot_rect, _) = u.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        u.painter().circle_filled(dot_rect.center(), 3.2, dot_color);

                        u.label(RichText::new(&self.status).size(12.0).color(theme::TEXT_PRIMARY))
                            .on_hover_text(self.paths.pack.display().to_string());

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
                        if active || frame.perf.active {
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
                                let perf_color = if active {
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
                let texture = self.texture.clone();
                let stage_margin = Margin::symmetric(12, 12);
                let panel_frame = egui::Frame::new()
                    .fill(theme::BG_STAGE)
                    .inner_margin(stage_margin);
                #[cfg(target_os = "macos")]
                if self.display_fit {
                    let reserve_right = if self.device_panel { 360.0 } else { 0.0 }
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
                    let (rect, _) = u.allocate_exact_size(egui::vec2(w, screen.height_for_width(w)), Sense::drag());
                    #[cfg(target_os = "macos")]
                    crate::mac_input::update(
                        &self.input,
                        rect,
                        u.clip_rect(),
                        active && self.guest == "/sbin/launchd" && !ctx.memory(|m| m.any_popup_open()),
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
                    if let (false, Some(tex)) = (frame.asleep, texture.as_ref()) {
                        u.painter().image(
                            tex.id(),
                            rect,
                            Rect::from_min_max(Pos2::new(0., 0.), Pos2::new(1., 1.)),
                            Color32::WHITE,
                        );
                    } else {
                        u.painter().rect_filled(rect, 0., Color32::BLACK);
                        if !active {
                            #[cfg(target_os = "macos")]
                            let title = format!(
                                "{} · iOS {}",
                                self.paths.release.device.display_name(),
                                self.paths.release.version
                            );
                            #[cfg(not(target_os = "macos"))]
                            let title = "Alumina".to_owned();
                            let dims = format!("{} × {}", screen.width, screen.height);
                            let painter = u.painter();
                            let c = rect.center();
                            painter.text(
                                Pos2::new(c.x, c.y - 12.0),
                                egui::Align2::CENTER_CENTER,
                                title,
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
                    // Subtle 1px hardware bezel hairline around the guest screen (outside pixel rect)
                    u.painter().rect_stroke(
                        rect.expand(1.0),
                        CornerRadius::same(2),
                        Stroke::new(1.0_f32, theme::HAIRLINE_STRONG),
                        StrokeKind::Outside,
                    );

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
                    let animated_width = (360.0 * panel_t).max(1.0);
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
                                .inner_margin(Margin::symmetric(12, 10)),
                        )
                        .show(ctx, |u| {
                            if animated_width >= 160.0 {
                                ScrollArea::vertical().auto_shrink([false, false]).show(u, |u| {
                                    cache_action = device_panel(
                                        u,
                                        paths,
                                        status,
                                        confirm_erase,
                                        active,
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
        if self.smoke && self.messages.is_none() && self.status == "Exited · 42" {
            println!("Native window submitted guest stdout and exit status in the final frame");
            mq::window::quit();
        }
        if start {
            self.launch();
            mq::window::schedule_update();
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
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        if let Some(job) = &self.precompile {
            job.cancel.store(true, Ordering::Relaxed);
        }
        #[cfg(target_os = "macos")]
        if self.paths.config_dir.is_some() && self.messages.is_some() {
            // Let an in-progress installer stop its child and unmount the read-only volume.
            self.quit_after_stop = true;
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
    mq::start(
        mq::conf::Conf {
            window_title: "Alumina".into(),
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
            baseband_switch: false,
            hactivate_override: None,
            port_forwards: Vec::new(),
            dev_overlay: Default::default(),
            usbmuxd_socket: None,
            gdb: None,
            control_socket: None,
            control_mode: "gui",
            external_action: Arc::new(std::sync::atomic::AtomicU8::new(0)),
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
                    false,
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

    // 1. iPhone 4s: Baseband & SIM card present, Cydia overlay card present and default OFF.
    let mut iphone_paths = make_paths(&crate::firmware::IOS_613);
    assert!(!iphone_paths.cydia_enabled());
    let (iphone_texts, iphone_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(iphone_texts.iter().any(|t| t == "Baseband & SIM"), "iPhone must show Baseband & SIM card");
    assert!(iphone_texts.iter().any(|t| t == "Developer overlay"), "Device panel must show Developer overlay card");
    assert!(iphone_texts.iter().any(|t| t.contains("Enable Cydia developer overlay")));

    // 2. Dynamic switch to iPod touch 5: Baseband & SIM card + placeholder + spacing completely gone.
    iphone_paths.select(&crate::firmware::IPOD5_613);
    let (ipod5_texts, ipod5_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(!ipod5_texts.iter().any(|t| t == "Baseband & SIM"), "iPod touch 5 must hide Baseband & SIM card");
    assert!(!ipod5_texts.iter().any(|t| t.contains("No cellular baseband")), "iPod touch 5 must hide baseband placeholder");
    assert!(ipod5_h + 60.0 < iphone_h, "hiding Baseband & SIM must reclaim vertical space (iphone={iphone_h}, ipod5={ipod5_h})");

    // 3. Dynamic switch to iPod touch 4: Baseband & SIM card also hidden.
    iphone_paths.select(&crate::firmware::IPOD4_41);
    let (ipod4_texts, ipod4_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(!ipod4_texts.iter().any(|t| t == "Baseband & SIM"), "iPod touch 4 must hide Baseband & SIM card");
    assert!((ipod4_h - ipod5_h).abs() < 20.0, "iPod 4 and iPod 5 layout height should match without empty baseband gap");

    // 4. Dynamic switch back to iPhone 4s restores Baseband & SIM cleanly.
    iphone_paths.select(&crate::firmware::IOS_613);
    let (back_texts, back_h) = render_panel(&ctx, &mut iphone_paths);
    assert!(back_texts.iter().any(|t| t == "Baseband & SIM"));
    assert!((back_h - iphone_h).abs() < 2.0);

    // 5. Cydia setting propagates into effective_dev_overlay() and defaults OFF.
    assert!(!iphone_paths.effective_dev_overlay().cydia);
    iphone_paths.settings.cydia_overlay = true;
    assert!(iphone_paths.cydia_enabled());
    assert!(iphone_paths.effective_dev_overlay().cydia);
    assert!(iphone_paths.effective_dev_overlay().any_enabled());

    let _ = std::fs::remove_dir_all(&root);
}
