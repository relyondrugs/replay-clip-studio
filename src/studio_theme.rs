//! Native Replay Clip Studio visual primitives. Include only under desktop-ui.
//! All dimensions are egui logical points; no timers, textures, or per-frame assets.
use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Stroke, Vec2};

pub const CANVAS: Color32 = Color32::from_rgb(0, 0, 0);
pub const SURFACE: Color32 = Color32::from_rgb(10, 10, 14);
pub const BORDER: Color32 = Color32::from_rgb(32, 32, 42);
pub const TEXT: Color32 = Color32::from_rgb(245, 245, 247);
pub const MUTED: Color32 = Color32::from_rgb(142, 142, 158);
pub const ACCENT: Color32 = Color32::from_rgb(245, 245, 247);
const INK: Color32 = Color32::from_rgb(0, 0, 0);

/// Install once at app startup; leaves user-controlled zoom / DPI untouched.
pub fn install(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.animation_time = 0.0;
        s.spacing.item_spacing = egui::vec2(10.0, 7.0);
        s.spacing.button_padding = egui::vec2(11.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        s.text_styles.insert(
            egui::TextStyle::Heading,
            FontId::new(23.0, FontFamily::Proportional),
        );
        let v = &mut s.visuals;
        v.override_text_color = None; // preserve widget state/focus/disabled contrast
        v.weak_text_color = Some(MUTED);
        v.panel_fill = CANVAS;
        v.window_fill = SURFACE;
        v.faint_bg_color = SURFACE;
        v.extreme_bg_color = Color32::from_rgb(5, 5, 7);
        v.window_stroke = Stroke::new(1.0_f32, BORDER);
        v.selection.bg_fill = Color32::from_rgb(42, 42, 46);
        v.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(245, 245, 247));
        v.hyperlink_color = Color32::from_rgb(218, 218, 224);
        v.warn_fg_color = Tone::Warning.color();
        v.error_fg_color = Tone::Error.color();
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = TEXT;
        w.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        for (widget, fill, outline) in [
            (
                &mut w.inactive,
                Color32::from_rgb(16, 16, 22),
                Color32::from_rgb(40, 40, 52),
            ),
            (
                &mut w.hovered,
                Color32::from_rgb(26, 26, 36),
                Color32::from_rgb(245, 245, 247),
            ),
            (
                &mut w.active,
                Color32::from_rgb(26, 36, 51),
                Color32::from_rgb(245, 245, 247),
            ),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0_f32, outline);
            widget.fg_stroke = Stroke::new(1.25_f32, TEXT);
            widget.corner_radius = egui::CornerRadius::same(6);
        }
    });
}

pub fn primary(label: &str) -> egui::Button<'_> {
    // Keep the interaction-state stroke provided by the theme for keyboard focus.
    egui::Button::new(RichText::new(label).strong().color(INK))
        .fill(ACCENT)
        .min_size(egui::vec2(0.0, 32.0))
        .corner_radius(6)
}
pub fn secondary(label: &str) -> egui::Button<'_> {
    egui::Button::new(label)
        .min_size(egui::vec2(0.0, 32.0))
        .corner_radius(6)
}
pub fn section(ui: &mut egui::Ui, heading: &str, subtitle: &str) {
    ui.heading(heading);
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).color(MUTED));
    }
    ui.add_space(4.0);
}
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(14, 12))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Error,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Self::Info => ACCENT,
            Self::Success => Color32::from_rgb(34, 197, 94),
            Self::Warning => Color32::from_rgb(251, 191, 36),
            Self::Error => Color32::from_rgb(252, 165, 165),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Success => "Success",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }
}

/// Text as well as color conveys status. Wrap gracefully in narrow panes.
pub fn notice(ui: &mut egui::Ui, tone: Tone, message: &str) {
    if message.trim().is_empty() {
        return;
    }
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(tone.label()).strong().color(tone.color()));
                ui.label(message);
            });
        });
}

/// Non-rounding elapsed media time for precise, stable in/out labels.
pub fn timecode(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}.{:03}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60,
            ms % 1000
        )
    } else {
        format!("{:02}:{:02}.{:03}", seconds / 60, seconds % 60, ms % 1000)
    }
}

/// Largest contained 16:9 rectangle, after reserving vertical space for controls.
/// Supports egui's unbounded scroll-axis extent without returning infinite geometry.
pub fn fit16x9(available: Vec2, reserved_height: f32) -> Vec2 {
    if available.x.is_nan() || available.y.is_nan() || !reserved_height.is_finite() {
        return Vec2::ZERO;
    }
    let remaining = (available.y - reserved_height.max(0.0)).max(0.0);
    let mut width = available.x.max(0.0).min(remaining * (16.0 / 9.0));
    if !width.is_finite() {
        width = 640.0;
    }
    egui::vec2(width, width * (9.0 / 16.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_trim_labels() {
        assert_eq!(timecode(9), "00:00.009");
        assert_eq!(timecode(61007), "01:01.007");
        assert_eq!(timecode(3600000), "1:00:00.000");
    }
    #[test]
    fn reserves_buttons_and_bounds_sizes() {
        assert_eq!(fit16x9(egui::vec2(800., 250.), 70.), egui::vec2(320., 180.));
        assert_eq!(
            fit16x9(egui::vec2(640., f32::INFINITY), 0.),
            egui::vec2(640., 360.)
        );
        assert_eq!(fit16x9(egui::vec2(350., 10.), 20.), Vec2::ZERO);
        assert_eq!(fit16x9(egui::vec2(f32::NAN, 100.), 0.), Vec2::ZERO);
        assert!(fit16x9(Vec2::splat(f32::INFINITY), 0.).is_finite());
    }
}
