//! The app's own look: colors, fonts, icons and the few controls every page uses.
//! Everything is painted on demand; nothing here repaints by itself except short
//! animations that end.
#[path = "look_icons.rs"]
mod look_icons;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontFamily, FontId, Pos2, Rect, Response, Sense,
    Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use std::sync::Arc;

pub(crate) const BG: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0b);
pub(crate) const PANEL: Color32 = Color32::from_rgb(0x13, 0x13, 0x14);
pub(crate) const RAISED: Color32 = Color32::from_rgb(0x1d, 0x1d, 0x1f);
pub(crate) const HOVER: Color32 = Color32::from_rgb(0x29, 0x29, 0x2c);
pub(crate) const LINE: Color32 = Color32::from_rgb(0x22, 0x22, 0x24);
pub(crate) const TEXT: Color32 = Color32::from_rgb(0xf4, 0xf4, 0xf2);
pub(crate) const MUTED: Color32 = Color32::from_rgb(0xa2, 0xa2, 0xa5);
pub(crate) const DIM: Color32 = Color32::from_rgb(0x7f, 0x7f, 0x84);
pub(crate) const ACCENT: Color32 = Color32::from_rgb(0xff, 0x5a, 0x26);
pub(crate) const GOLD: Color32 = Color32::from_rgb(0xff, 0xc5, 0x3d);
pub(crate) const DANGER: Color32 = Color32::from_rgb(0xff, 0x7b, 0x6b);
const POP: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1c);
const POP_LINE: Color32 = Color32::from_rgb(0x31, 0x31, 0x34);

/// Regular text.
pub(crate) fn body(size: f32) -> FontId {
    FontId::proportional(size)
}
pub(crate) fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
/// Narrow, with digits of one width so timers never jitter.
pub(crate) fn num(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("num".into()))
}
pub(crate) fn num_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("numbold".into()))
}

pub(crate) fn install(ctx: &egui::Context, animations: bool) {
    let mut f = egui::FontDefinitions::empty();
    // Names in other alphabets use the fonts Windows has. None of them is in the app.
    // They are mapped, not read: only the letters that are shown take memory.
    let fonts = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
    )
    .join("Fonts");
    let mut spare = vec![];
    // Japanese and Chinese share many letters but draw them differently.
    let (first, second) = if replay_clip_core::tools::chinese_windows() {
        ("msyh.ttc", "YuGothM.ttc")
    } else {
        ("YuGothM.ttc", "msyh.ttc")
    };
    for name in [
        "segoeui.ttf",
        "seguisym.ttf",
        first,
        second,
        "malgun.ttf",   // Korean
        "LeelawUI.ttf", // Thai
    ] {
        if let Some(bytes) = replay_clip_core::tools::map_font(&fonts.join(name)) {
            let mut font = FontData::from_static(bytes);
            if name == "YuGothM.ttc" {
                font.tweak.y_offset_factor = 0.27; // it sits higher than the others
            }
            f.font_data.insert(name.into(), Arc::new(font));
            spare.push(name.to_owned());
        }
    }
    for (name, bytes) in [
        (
            "barlow",
            &include_bytes!("../../assets/fonts/Barlow500.ttf")[..],
        ),
        ("bold", include_bytes!("../../assets/fonts/Barlow600.ttf")),
        (
            "num",
            include_bytes!("../../assets/fonts/BarlowSemiCondensed500.ttf"),
        ),
        (
            "numbold",
            include_bytes!("../../assets/fonts/BarlowSemiCondensed600.ttf"),
        ),
    ] {
        f.font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        let list: Vec<String> = std::iter::once(name.to_owned())
            .chain(spare.iter().cloned())
            .collect();
        let family = match name {
            "barlow" => FontFamily::Proportional,
            _ => FontFamily::Name(name.into()),
        };
        f.families.insert(family, list);
    }
    let same = f.families[&FontFamily::Proportional].clone();
    f.families.insert(FontFamily::Monospace, same);
    ctx.set_fonts(f);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.menu_margin = egui::Margin::same(5);
        s.spacing.window_margin = egui::Margin::symmetric(14, 12);
        s.spacing.scroll = egui::style::ScrollStyle::thin();
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.5;
        use egui::TextStyle as T;
        for (style, font) in [
            (T::Body, body(14.0)),
            (T::Button, body(14.0)),
            (T::Small, body(13.0)),
            (T::Heading, bold(22.0)),
            (T::Monospace, num(14.0)),
        ] {
            s.text_styles.insert(style, font);
        }
        let v = &mut s.visuals;
        v.override_text_color = None;
        v.weak_text_color = Some(MUTED);
        v.panel_fill = BG;
        v.window_fill = POP;
        v.faint_bg_color = PANEL;
        v.extreme_bg_color = BG;
        v.text_edit_bg_color = Some(BG);
        v.window_stroke = pen(1.0, POP_LINE);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        let shadow = |y: i8, blur: u8, a: u8| egui::Shadow {
            offset: [0, y],
            blur,
            spread: 0,
            color: Color32::from_black_alpha(a),
        };
        v.popup_shadow = shadow(10, 24, 150);
        v.window_shadow = shadow(12, 30, 170);
        v.selection.bg_fill = Color32::from_rgb(0x4a, 0x4a, 0x50);
        v.selection.stroke = pen(1.0, TEXT);
        v.warn_fg_color = GOLD;
        v.error_fg_color = DANGER;
        v.interact_cursor = None;
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = TEXT;
        w.noninteractive.bg_stroke = pen(1.0, LINE);
        for (state, fill, line) in [
            (&mut w.inactive, RAISED, Color32::TRANSPARENT),
            (&mut w.hovered, HOVER, Color32::TRANSPARENT),
            (&mut w.active, HOVER, TEXT),
            (&mut w.open, HOVER, Color32::TRANSPARENT),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = pen(1.0, line);
            state.fg_stroke = pen(1.0, TEXT);
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
        }
    });
    animate(ctx, animations);
}
pub(crate) fn animate(ctx: &egui::Context, on: bool) {
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.animation_time = if on { 0.13 } else { 0.0 }
    });
}
pub(crate) fn moving(ui: &Ui) -> bool {
    ui.style().animation_time > 0.0
}
/// Fast start, soft landing.
pub(crate) fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}
/// Follows `to`, repainting only until it arrives.
pub(crate) fn slide(ui: &Ui, id: egui::Id, to: f32, secs: f32) -> f32 {
    let secs = if moving(ui) { secs } else { 0.0 };
    ui.ctx().animate_value_with_time(id, to, secs)
}

/// A line of this width and color.
pub(crate) fn pen(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}
pub(crate) fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}
pub(crate) fn vline(p: &egui::Painter, x: f32, r: Rect) {
    p.vline(x, r.y_range(), pen(1.0, LINE));
}
pub(crate) fn hline(p: &egui::Painter, r: Rect, y: f32) {
    p.hline(r.x_range(), y, pen(1.0, LINE));
}

// --------------------------------------------------------------------- icons
pub(crate) fn icon(p: &egui::Painter, center: Pos2, size: f32, name: &str, color: Color32) {
    let Some((_, filled, lines)) = look_icons::ICONS.iter().find(|i| i.0 == name) else {
        debug_assert!(false, "no icon named {name}");
        return;
    };
    let k = size / 2400.0;
    let at = |q: &[i16]| {
        pos2(
            center.x + (f32::from(q[0]) - 1200.0) * k,
            center.y + (f32::from(q[1]) - 1200.0) * k,
        )
    };
    let width = (1.9 * size / 24.0).max(1.15);
    for l in *lines {
        let pts: Vec<Pos2> = l.chunks_exact(2).map(at).collect();
        if *filled {
            fill(p, pts, color);
            continue;
        }
        let (first, last) = (pts[0], pts[pts.len() - 1]);
        if first.distance(last) < 0.1 {
            // A dot is drawn as a very short line in the source.
            if pts.iter().all(|q| q.distance(first) < 0.2) {
                p.circle_filled(first, width * 0.62, color);
            } else {
                p.add(egui::Shape::closed_line(
                    pts[..pts.len() - 1].to_vec(),
                    pen(width, color),
                ));
            }
        } else {
            p.circle_filled(first, width * 0.5, color);
            p.circle_filled(last, width * 0.5, color);
            p.add(egui::Shape::line(pts, pen(width, color)));
        }
    }
}
/// egui fills convex shapes only, so a star is drawn as a fan around its middle.
fn fill(p: &egui::Painter, mut pts: Vec<Pos2>, color: Color32) {
    if pts.first() == pts.last() {
        pts.pop();
    }
    if pts.len() <= 5 {
        p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        return;
    }
    let mid = pts.iter().fold(Vec2::ZERO, |a, q| a + q.to_vec2()) / pts.len() as f32;
    let mut m = egui::Mesh::default();
    m.colored_vertex(mid.to_pos2(), color);
    let n = pts.len() as u32;
    for (i, q) in pts.iter().enumerate() {
        m.colored_vertex(*q, color);
        m.add_triangle(0, 1 + i as u32, 1 + (i as u32 + 1) % n);
    }
    p.add(m);
    p.add(egui::Shape::closed_line(pts, pen(0.8, color)));
}

// ---------------------------------------------------------------------- text
/// One line, cut with an ellipsis when it does not fit. Returns its size.
pub(crate) fn line(
    p: &egui::Painter,
    pos: Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    max: f32,
) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max.max(1.0));
    let g = p.layout_job(job);
    let r = align.anchor_size(pos, g.size());
    p.galley(r.min, g, color);
    r
}
pub(crate) fn width(p: &egui::Painter, text: &str, font: FontId) -> f32 {
    p.layout_no_wrap(text.to_owned(), font, TEXT).size().x
}
pub(crate) fn label(ui: &mut Ui, text: &str, font: FontId, color: Color32) -> Response {
    ui.add(
        egui::Label::new(egui::RichText::new(text).font(font).color(color))
            .truncate()
            .selectable(false),
    )
}
/// Longer explanatory text that may wrap.
pub(crate) fn note(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(13.5).color(MUTED));
}
pub(crate) fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
pub(crate) fn clock_tenths(ms: u64) -> String {
    format!("{}.{}", clock(ms), ms % 1000 / 100)
}

// ------------------------------------------------------------------ controls
pub(crate) fn describe(r: &Response, kind: egui::WidgetType, text: &str) {
    r.widget_info(|| egui::WidgetInfo::labeled(kind, r.enabled(), text));
}
pub(crate) fn focus_ring(ui: &Ui, r: &Response, radius: f32) {
    if r.has_focus() {
        ui.painter()
            .rect_stroke(r.rect, radius, pen(2.0, TEXT), StrokeKind::Outside);
    }
}
/// 0 to 1 while the pointer rests on it.
pub(crate) fn warm(ui: &Ui, r: &Response) -> f32 {
    ui.ctx()
        .animate_bool_responsive(r.id.with("warm"), r.hovered() && r.enabled())
}

/// A small square icon button placed exactly.
pub(crate) fn icon_at(
    ui: &mut Ui,
    rect: Rect,
    name: &str,
    label: &str,
    color: Color32,
) -> Response {
    let r = ui.interact(rect, ui.id().with(("icon", label)), Sense::click());
    paint_icon_button(ui, &r, name, color, 16.0);
    describe(&r, egui::WidgetType::Button, label);
    r.on_hover_text(label)
}
fn paint_icon_button(ui: &Ui, r: &Response, name: &str, color: Color32, size: f32) {
    let t = warm(ui, r);
    if t > 0.0 {
        ui.painter()
            .rect_filled(r.rect, 5.0, HOVER.gamma_multiply(t));
    }
    let base = if r.enabled() {
        color
    } else {
        mix(BG, color, 0.35)
    };
    let c = if color == MUTED {
        mix(base, TEXT, t)
    } else {
        base
    };
    icon(ui.painter(), r.rect.center(), size, name, c);
    focus_ring(ui, r, 5.0);
}
pub(crate) fn icon_button(ui: &mut Ui, name: &str, label: &str) -> Response {
    icon_button_sized(ui, name, label, 28.0, MUTED, false)
}
pub(crate) fn icon_button_sized(
    ui: &mut Ui,
    name: &str,
    label: &str,
    size: f32,
    color: Color32,
    solid: bool,
) -> Response {
    let (_, r) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if solid {
        ui.painter().rect_filled(r.rect, 5.0, RAISED);
    }
    paint_icon_button(ui, &r, name, color, 16.0);
    describe(&r, egui::WidgetType::Button, label);
    r.on_hover_text(label)
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Look<'a> {
    pub(crate) icon: &'a str,
    /// Shown in place of the icon.
    pub(crate) logo: Option<egui::TextureId>,
    pub(crate) key: &'a str,
    /// White, for the one main action.
    pub(crate) main: bool,
    pub(crate) on: bool,
    pub(crate) height: f32,
    /// 0 hugs the text.
    pub(crate) width: f32,
    pub(crate) after: &'a str,
    pub(crate) dark: bool,
}
pub(crate) fn button(ui: &mut Ui, text: &str, l: Look) -> Response {
    let h = if l.height > 0.0 { l.height } else { 36.0 };
    let font = bold(if h >= 42.0 { 16.0 } else { 14.0 });
    let tw = if text.is_empty() {
        0.0
    } else {
        width(ui.painter(), text, font.clone())
    };
    let kw = if l.key.is_empty() {
        0.0
    } else {
        width(ui.painter(), l.key, num_bold(12.0)) + 12.0
    };
    let iw = if l.icon.is_empty() { 0.0 } else { 16.0 };
    let aw = if l.after.is_empty() { 0.0 } else { 14.0 };
    let parts = [iw, tw, kw, aw].iter().filter(|w| **w > 0.0).count() as f32;
    let inner = iw + tw + kw + aw + 8.0 * (parts - 1.0).max(0.0);
    let pad = if h < 34.0 { 10.0 } else { 14.0 };
    let w = if l.width > 0.0 {
        l.width
    } else {
        inner + 2.0 * pad
    };
    let (rect, r) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    describe(&r, egui::WidgetType::Button, text);
    if !ui.is_rect_visible(rect) {
        return r;
    }
    let t = warm(ui, &r);
    let light = l.main || l.on;
    let press = if r.is_pointer_button_down_on() && moving(ui) {
        1.0
    } else {
        0.0
    };
    let press = slide(ui, r.id.with("press"), press, 0.12);
    let shown = rect.shrink2(vec2(rect.width() * 0.012, 1.0) * press);
    let mut fill = if light {
        mix(TEXT, Color32::WHITE, t)
    } else if l.dark {
        mix(Color32::from_rgba_unmultiplied(10, 10, 11, 230), HOVER, t)
    } else {
        mix(RAISED, HOVER, t)
    };
    let mut ink = if light { BG } else { TEXT };
    if !r.enabled() {
        fill = mix(BG, fill, 0.4);
        ink = mix(BG, ink, if light { 0.0 } else { 0.45 });
    }
    let p = ui.painter().clone();
    p.rect_filled(shown, 6.0, fill);
    focus_ring(ui, &r, 6.0);
    let p = p.with_clip_rect(shown.intersect(p.clip_rect()));
    let mut x = (rect.center().x - inner / 2.0).max(rect.left() + 6.0);
    let y = rect.center().y;
    if iw > 0.0 {
        match l.logo {
            Some(t) => logo_at(&p, pos2(x + 8.0, y), 18.0, t),
            None => icon(&p, pos2(x + 8.0, y), 16.0, l.icon, ink),
        }
        x += iw + 8.0;
    }
    if tw > 0.0 {
        let max = rect.right() - x - 4.0;
        line(&p, pos2(x, y), Align2::LEFT_CENTER, text, font, ink, max);
        x += tw + 8.0;
    }
    if kw > 0.0 {
        let k = Rect::from_min_size(pos2(x, y - 9.0), vec2(kw, 18.0));
        let under = if light {
            Color32::from_black_alpha(23)
        } else {
            HOVER
        };
        p.rect_filled(k, 3.0, under);
        p.text(
            k.center(),
            Align2::CENTER_CENTER,
            l.key,
            num_bold(12.0),
            ink,
        );
        x += kw + 8.0;
    }
    if aw > 0.0 {
        icon(&p, pos2(x + 7.0, y), 14.0, l.after, ink);
    }
    r
}

/// One choice out of a few, with a marker that glides to it.
pub(crate) fn choice<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    now: &mut T,
    all: &[(T, &str)],
    w: f32,
) -> bool {
    choice_in(ui, id, now, all, w, false)
}
/// The same on a raised box, with a white marker.
pub(crate) fn segments<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    now: &mut T,
    all: &[(T, &str)],
    w: f32,
) -> bool {
    choice_in(ui, id, now, all, w, true)
}
fn choice_in<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    now: &mut T,
    all: &[(T, &str)],
    w: f32,
    light: bool,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
    let p = ui.painter().clone();
    let back = match light {
        true => RAISED,
        false if w > 250.0 => PANEL,
        false => BG,
    };
    p.rect_filled(rect, 6.0, back);
    let inner = rect.shrink(3.0);
    let each = inner.width() / all.len() as f32;
    let id = ui.id().with(id);
    let mut changed = false;
    let mut hits = vec![];
    for (i, (v, name)) in all.iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(inner.left() + each * i as f32, inner.top()),
            vec2(each, inner.height()),
        );
        let hit = ui.interact(r, id.with(i), Sense::click());
        if hit.clicked() && *now != *v {
            *now = *v;
            changed = true;
        }
        hits.push((r, hit, *name, *v));
    }
    if let Some(i) = all.iter().position(|a| a.0 == *now) {
        let x = slide(ui, id.with("mark"), i as f32, 0.2);
        p.rect_filled(
            Rect::from_min_size(
                pos2(inner.left() + each * x, inner.top()),
                vec2(each, inner.height()),
            ),
            4.0,
            match (light, ui.is_enabled()) {
                (true, true) => TEXT,
                (true, false) => DIM,
                (_, true) => HOVER,
                _ => RAISED,
            },
        );
    }
    for (r, hit, name, v) in hits {
        let on = v == *now;
        hit.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::RadioButton, hit.enabled(), on, name)
        });
        let c = if on && light {
            BG
        } else if on && hit.enabled() {
            TEXT
        } else if hit.enabled() {
            mix(MUTED, TEXT, warm(ui, &hit))
        } else {
            DIM
        };
        line(
            &p,
            r.center(),
            Align2::CENTER_CENTER,
            name,
            if light { bold(13.5) } else { body(14.0) },
            c,
            r.width(),
        );
        focus_ring(ui, &hit, 4.0);
    }
    changed
}

/// Choices as separate boxes, a few in each row. Returns the one that was clicked.
pub(crate) fn chips<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    now: Option<T>,
    all: &[(T, &str)],
    in_row: usize,
) -> Option<T> {
    const SPACE: f32 = 6.0;
    let w = ui.available_width();
    let rows = all.len().div_ceil(in_row) as f32;
    let (rect, _) = ui.allocate_exact_size(vec2(w, rows * (36.0 + SPACE) - SPACE), Sense::hover());
    let each = (w + SPACE) / in_row as f32;
    let id = ui.id().with(id);
    let mut hit = None;
    for (i, (v, name)) in all.iter().enumerate() {
        let at = vec2((i % in_row) as f32 * each, (i / in_row) as f32 * (36.0 + SPACE));
        let r = Rect::from_min_size(rect.min + at, vec2(each - SPACE, 36.0));
        let s = ui.interact(r, id.with(i), Sense::click());
        let on = now == Some(*v);
        s.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::RadioButton, s.enabled(), on, *name)
        });
        let t = warm(ui, &s);
        let (fill, ink) = match on {
            true => (mix(TEXT, Color32::WHITE, t), BG),
            false => (mix(RAISED, HOVER, t), TEXT),
        };
        let p = ui.painter();
        p.rect_filled(r, 6.0, if s.enabled() { fill } else { mix(BG, fill, 0.4) });
        line(p, r.center(), Align2::CENTER_CENTER, name, bold(14.0), ink, r.width() - 6.0);
        focus_ring(ui, &s, 6.0);
        if s.clicked() {
            hit = Some(*v);
        }
    }
    hit
}
pub(crate) fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    switch_in(ui, on, label, TEXT, BG)
}
/// A switch that is orange while it is on.
pub(crate) fn switch_hot(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    switch_in(ui, on, label, ACCENT, Color32::WHITE)
}
fn switch_in(ui: &mut Ui, on: &mut bool, label: &str, fill: Color32, knob: Color32) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(40.0, 24.0), Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    paint_switch(ui, &r, rect, *on, fill, knob);
    let now = *on;
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, r.enabled(), now, label)
    });
    r
}
fn paint_switch(ui: &Ui, r: &Response, rect: Rect, on: bool, fill: Color32, knob: Color32) {
    let t = slide(ui, r.id.with("on"), if on { 1.0 } else { 0.0 }, 0.16);
    let dull = if r.enabled() { 1.0 } else { 0.4 };
    let p = ui.painter();
    p.rect_filled(rect, 12.0, mix(BG, mix(HOVER, fill, t), dull));
    let c = pos2(rect.left() + 12.0 + 16.0 * ease(t), rect.center().y);
    p.circle_filled(c, 9.0, mix(BG, mix(MUTED, knob, t), dull));
    focus_ring(ui, r, 12.0);
}

/// Horizontal slider. Double-click puts it back to `home`.
pub(crate) fn slider(
    ui: &mut Ui,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    home: f32,
    w: f32,
    label: &str,
) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(w, 18.0), Sense::click_and_drag());
    track(ui, r, rect, v, range, home, false, label)
}
/// The slider itself, along or up `rect`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn track(
    ui: &Ui,
    mut r: Response,
    rect: Rect,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    home: f32,
    up: bool,
    label: &str,
) -> Response {
    let (lo, hi) = (*range.start(), *range.end());
    let len = (if up { rect.height() } else { rect.width() } - 14.0).max(1.0);
    let old = *v;
    if r.double_clicked() {
        *v = home;
    } else if let Some(q) = r
        .interact_pointer_pos()
        .filter(|_| r.is_pointer_button_down_on())
    {
        // Grabbing the knob off-center must not make it jump.
        let to = |v: f32| (v - lo) / (hi - lo) * len;
        let at = if up {
            rect.bottom() - 7.0 - q.y
        } else {
            q.x - rect.left() - 7.0
        };
        let id = r.id.with("grab");
        let pressed = ui.input(|i| i.pointer.any_pressed());
        if pressed {
            let off = if (at - to(old)).abs() <= 8.0 {
                at - to(old)
            } else {
                0.0
            };
            ui.data_mut(|d| d.insert_temp(id, off));
        }
        let off: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
        let near = to(home);
        let mut to_at = at - off;
        if (to_at - near).abs() < 3.0 && near > 0.5 && near < len - 0.5 {
            to_at = near;
        }
        *v = lo + (to_at / len).clamp(0.0, 1.0) * (hi - lo);
    }
    if r.has_focus() {
        let step = (hi - lo) / 50.0;
        let n = ui.input(|i| {
            use egui::Key::*;
            let c = |k| i.num_presses(k) as f32;
            c(ArrowRight) + c(ArrowUp) - c(ArrowLeft) - c(ArrowDown)
        });
        *v = (*v + n * step).clamp(lo, hi);
    }
    if *v != old {
        r.mark_changed();
    }
    let f = ((*v - lo) / (hi - lo)).clamp(0.0, 1.0);
    let p = ui.painter();
    let c = rect.center();
    let (rail, fill, knob) = if up {
        let rail = Rect::from_center_size(c, vec2(4.0, rect.height()));
        let y = rect.bottom() - 7.0 - f * len;
        (
            rail,
            Rect::from_min_max(pos2(rail.left(), y), rail.max),
            pos2(c.x, y),
        )
    } else {
        let rail = Rect::from_center_size(c, vec2(rect.width(), 4.0));
        let x = rect.left() + 7.0 + f * len;
        (
            rail,
            Rect::from_min_max(rail.min, pos2(x, rail.bottom())),
            pos2(x, c.y),
        )
    };
    let on = r.enabled();
    p.rect_filled(rail, 2.0, HOVER);
    p.rect_filled(fill, 2.0, if on { MUTED } else { DIM });
    let grow = warm(ui, &r);
    p.circle_filled(knob, 7.0 + grow * 0.8, if on { TEXT } else { DIM });
    if r.has_focus() {
        p.circle_stroke(knob, 10.0, pen(1.5, TEXT));
    }
    let now = f64::from(*v);
    r.widget_info(|| egui::WidgetInfo::slider(r.enabled(), now, label));
    r
}

/// A list row: icon, name and whatever `after` draws at the right.
pub(crate) fn row(ui: &mut Ui, ico: &str, text: &str, on: bool, h: f32) -> Response {
    row_with(ui, ico, text, on, h, 6.0)
}
/// `keep` is the room at the right for something else, such as a count.
pub(crate) fn row_with(
    ui: &mut Ui,
    ico: &str,
    text: &str,
    on: bool,
    h: f32,
    keep: f32,
) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, text));
    row_back(ui, &r, on);
    let mut x = rect.left() + 9.0;
    if !ico.is_empty() {
        icon(
            ui.painter(),
            pos2(x + 8.0, rect.center().y),
            16.0,
            ico,
            MUTED,
        );
        x += 25.0;
    }
    line(
        ui.painter(),
        pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        body(14.0),
        TEXT,
        rect.right() - x - keep,
    );
    r
}
/// What stands before the name in a side list.
pub(crate) enum Lead<'a> {
    Icon(&'a str),
    Game(Mark<'a>),
}
/// A row of the side list in the Library and Settings. The chosen one has an
/// orange edge; `end` is a small text at the right.
pub(crate) fn nav_row(ui: &mut Ui, lead: Lead, text: &str, on: bool, end: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, text));
    let t = warm(ui, &r);
    let p = ui.painter();
    p.rect_filled(rect, 6.0, if on { HOVER } else { RAISED.gamma_multiply(t) });
    if on {
        let edge = Rect::from_min_size(rect.min, vec2(3.0, rect.height()));
        p.rect_filled(edge, 1.5, ACCENT);
    }
    let y = rect.center().y;
    let ink = if on { TEXT } else { mix(MUTED, TEXT, t) };
    match lead {
        Lead::Icon(n) => icon(p, pos2(rect.left() + 21.0, y), 17.0, n, ink),
        Lead::Game(m) => mark_at(p, pos2(rect.left() + 21.0, y), 22.0, m),
    }
    let right = rect.right() - 11.0;
    let mut keep = 0.0;
    if !end.is_empty() {
        keep = width(p, end, num(13.5)) + 8.0;
        p.text(pos2(right, y), Align2::RIGHT_CENTER, end, num(13.5), MUTED);
    }
    let x = rect.left() + 41.0;
    line(p, pos2(x, y), Align2::LEFT_CENTER, text, bold(14.5), ink, right - x - keep);
    focus_ring(ui, &r, 6.0);
    r
}
/// A dark button on top of a picture.
pub(crate) fn over_button(ui: &Ui, rect: Rect, id: egui::Id, name: &str, label: &str, color: Color32) -> Response {
    let r = ui.interact(rect, id, Sense::click());
    describe(&r, egui::WidgetType::Button, label);
    let p = ui.painter();
    let t = warm(ui, &r);
    let round = if name == "play" { rect.width() / 2.0 } else { 6.0 };
    p.rect_filled(rect, round, mix(Color32::from_black_alpha(190), Color32::from_black_alpha(240), t));
    let c = rect.center();
    if name == "more" {
        for x in [-5.5, 0.0, 5.5] {
            p.circle_filled(c + vec2(x, 0.0), 1.7, color);
        }
    } else {
        icon(p, c, if name == "play" { 20.0 } else { 17.0 }, name, color);
    }
    focus_ring(ui, &r, round);
    r.on_hover_text(label)
}
pub(crate) fn row_back(ui: &Ui, r: &Response, on: bool) {
    let t = warm(ui, r);
    let c = if on { HOVER } else { RAISED.gamma_multiply(t) };
    ui.painter().rect_filled(r.rect, 6.0, c);
    if on {
        let edge = Rect::from_min_size(r.rect.min, vec2(3.0, r.rect.height()));
        ui.painter().rect_filled(edge, 1.5, ACCENT);
    }
    focus_ring(ui, r, 6.0);
}
pub(crate) fn field(ui: &mut Ui, v: &mut String, hint: &str, w: f32, max: usize) -> Response {
    let r = ui.add(
        egui::TextEdit::singleline(v)
            .hint_text(egui::RichText::new(hint).color(DIM))
            .char_limit(max)
            .margin(egui::Margin::symmetric(10, 8))
            .desired_width(w - 20.0),
    );
    let c = if r.has_focus() { MUTED } else { POP_LINE };
    ui.painter()
        .rect_stroke(r.rect, 6.0, pen(1.0, c), StrokeKind::Inside);
    r
}
pub(crate) fn search(ui: &mut Ui, v: &mut String, hint: &str, w: f32) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(w, 36.0), Sense::hover());
    ui.painter().rect_filled(rect, 6.0, PANEL);
    icon(
        ui.painter(),
        pos2(rect.left() + 18.0, rect.center().y),
        16.0,
        "srch",
        DIM,
    );
    let inner = Rect::from_min_max(rect.min + vec2(32.0, 4.0), rect.max - vec2(8.0, 4.0));
    let r = ui.put(
        inner,
        egui::TextEdit::singleline(v)
            .hint_text(egui::RichText::new(hint).color(DIM))
            .char_limit(256)
            .frame(false)
            .vertical_align(egui::Align::Center),
    );
    let c = if r.has_focus() { MUTED } else { LINE };
    ui.painter()
        .rect_stroke(rect, 6.0, pen(1.0, c), StrokeKind::Inside);
    r
}

// --------------------------------------------------------------------- menus
/// A game's own logo, or its letters while there is none.
#[derive(Clone, Copy)]
pub(crate) struct Mark<'a>(pub(crate) Option<egui::TextureId>, pub(crate) &'a str);
fn logo_at(p: &egui::Painter, at: Pos2, size: f32, t: egui::TextureId) {
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    p.image(t, Rect::from_center_size(at, Vec2::splat(size)), whole, Color32::WHITE);
}
pub(crate) fn mark_at(p: &egui::Painter, at: Pos2, size: f32, m: Mark) {
    if let Some(t) = m.0 {
        return logo_at(p, at, size, t);
    }
    p.rect_filled(Rect::from_center_size(at, Vec2::splat(size)), 5.0, HOVER);
    let words = m.1.split([' ', '-']).filter_map(|w| w.chars().next());
    let two: String = words.filter(|c| c.is_alphanumeric()).take(2).flat_map(char::to_uppercase).collect();
    p.text(at, Align2::CENTER_CENTER, two, bold(size / 2.0), MUTED);
}
#[derive(Default, Clone, Copy)]
pub(crate) struct Item<'a> {
    pub(crate) mark: Option<Mark<'a>>,
    pub(crate) icon: &'a str,
    pub(crate) on: bool,
    pub(crate) key: &'a str,
    pub(crate) red: bool,
    pub(crate) off: bool,
    pub(crate) sub: bool,
}
fn item_row(ui: &mut Ui, text: &str, o: Item) -> Response {
    let font = body(14.0);
    const WIDEST: f32 = 280.0; // long device names must not cover the page
    let full = width(ui.painter(), text, font.clone());
    let mut w = 16.0 + 16.0 + 9.0 + full.min(WIDEST);
    if !o.key.is_empty() {
        w += 27.0 + width(ui.painter(), o.key, num(13.0));
    }
    if o.sub {
        w += 24.0;
    }
    let sense = if o.off {
        Sense::hover()
    } else {
        Sense::click()
    };
    let (rect, r) = ui.allocate_at_least(vec2(w.max(206.0), 30.0), sense);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, !o.off, text));
    let p = ui.painter();
    if !o.off && (r.hovered() || r.has_focus()) {
        p.rect_filled(rect, 5.0, HOVER);
    }
    let c = match (o.off, o.red) {
        (true, _) => Color32::from_rgb(0x5b, 0x5b, 0x5f),
        (_, true) => DANGER,
        _ => TEXT,
    };
    let y = rect.center().y;
    if let Some(m) = o.mark {
        mark_at(p, pos2(rect.left() + 17.0, y), 20.0, m);
    }
    let ico = match o.mark {
        Some(_) => "",
        None if o.on => "ok",
        None => o.icon,
    };
    if !ico.is_empty() {
        let shade = if o.off { c } else { MUTED };
        icon(p, pos2(rect.left() + 16.0, y), 15.0, ico, shade);
    }
    line(
        p,
        pos2(rect.left() + 33.0, y),
        Align2::LEFT_CENTER,
        text,
        font,
        c,
        full.min(WIDEST) + 1.0,
    );
    let right = rect.right() - 8.0;
    if o.sub {
        icon(p, pos2(right - 6.0, y), 14.0, "right", MUTED);
    } else if o.mark.is_some() && o.on {
        icon(p, pos2(right - 8.0, y), 15.0, "ok", TEXT);
    } else if !o.key.is_empty() {
        p.text(pos2(right, y), Align2::RIGHT_CENTER, o.key, num(13.0), DIM);
    }
    if full > WIDEST {
        return r.on_hover_text(text);
    }
    r
}
/// One menu entry; true when chosen, and the menu closes.
pub(crate) fn item(ui: &mut Ui, text: &str, o: Item) -> bool {
    let hit = item_row(ui, text, o).clicked() && !o.off;
    if hit {
        ui.close();
    }
    hit
}
pub(crate) fn pick(ui: &mut Ui, text: &str) -> bool {
    item(ui, text, Item::default())
}
pub(crate) fn tick(ui: &mut Ui, text: &str, on: bool) -> bool {
    item(
        ui,
        text,
        Item {
            on,
            ..Default::default()
        },
    )
}
pub(crate) fn submenu(ui: &mut Ui, text: &str, mut o: Item, add: impl FnOnce(&mut Ui)) {
    o.sub = true;
    let r = item_row(ui, text, o);
    if !o.off {
        egui::containers::menu::SubMenu::new().show(ui, &r, |ui| menu_body(ui, f32::INFINITY, add));
    }
}
pub(crate) fn menu_title(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_at_least(vec2(206.0, 25.0), Sense::hover());
    line(
        ui.painter(),
        pos2(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        body(13.0),
        DIM,
        rect.width() - 20.0,
    );
}
pub(crate) fn menu_line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_at_least(vec2(206.0, 11.0), Sense::hover());
    ui.painter().hline(
        rect.x_range().shrink(4.0),
        rect.center().y,
        pen(1.0, POP_LINE),
    );
}
fn menu_body(ui: &mut Ui, most: f32, add: impl FnOnce(&mut Ui)) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let tall = ui.ctx().content_rect().height().min(most + 40.0) - 40.0;
    egui::ScrollArea::vertical()
        .max_height(tall)
        // Full height first; the menu then moves up instead of being cut.
        .min_scrolled_height(tall)
        .auto_shrink([true, true])
        .show(ui, add);
}
fn menu_style() -> egui::containers::menu::MenuConfig {
    egui::containers::menu::MenuConfig::new()
}
/// Opens under a button when it is clicked.
pub(crate) fn drop_menu(button: &Response, add: impl FnOnce(&mut Ui)) {
    // It opens where there is most room and scrolls there, never over its button.
    let page = button.ctx.content_rect();
    let most = (page.bottom() - button.rect.bottom()).max(button.rect.top() - page.top()) - 30.0;
    egui::Popup::menu(button)
        .gap(4.0)
        .info(egui::UiStackInfo::new(egui::UiKind::Menu).with_tag_value(
            egui::containers::menu::MenuConfig::MENU_CONFIG_TAG,
            menu_style(),
        ))
        .show(|ui| menu_body(ui, most.max(120.0), add));
}
pub(crate) fn right_menu(on: &Response, add: impl FnOnce(&mut Ui)) {
    egui::Popup::context_menu(on).show(|ui| menu_body(ui, f32::INFINITY, add));
}

// The mark is a letter R with a rewind arrow in it, 138 wide and 160 high.
// packaging/icon.py draws the same shapes.
const LOGO: Vec2 = vec2(138.0, 160.0);
const LOGO_LEG: [Pos2; 4] = [
    pos2(58.0, 110.0),
    pos2(104.0, 106.0),
    pos2(138.0, 160.0),
    pos2(90.0, 160.0),
];
const LOGO_ARROW: [Pos2; 3] = [pos2(36.0, 57.0), pos2(87.0, 28.0), pos2(87.0, 86.0)];
const LOGO_WHITE: Color32 = Color32::from_rgb(0xf4, 0xf2, 0xee);

/// The mark without its dark tile.
pub(crate) fn logo(p: &egui::Painter, center: Pos2, height: f32) {
    let k = height / LOGO.y;
    let at = |q: Pos2| center + (q.to_vec2() - LOGO / 2.0) * k;
    let shape = |pts: Vec<Pos2>, c| {
        let pts = pts.into_iter().map(at).collect();
        p.add(egui::Shape::convex_polygon(pts, c, egui::Stroke::NONE));
    };
    let mut bowl = vec![pos2(0.0, 112.0), pos2(0.0, 0.0)];
    bowl.extend((0..=24).map(|i| {
        let a = (i as f32 / 24.0 - 0.5) * std::f32::consts::PI;
        pos2(77.0 + 56.0 * a.cos(), 56.0 + 56.0 * a.sin())
    }));
    shape(bowl, LOGO_WHITE);
    shape(LOGO_LEG.to_vec(), LOGO_WHITE);
    let stem = Rect::from_min_max(at(pos2(0.0, 100.0)), at(pos2(42.0, 160.0)));
    p.rect_filled(stem, 0.0, LOGO_WHITE);
    shape(LOGO_ARROW.to_vec(), ACCENT);
}
/// The mark on its dark tile, for the taskbar.
pub(crate) fn app_icon() -> std::sync::Arc<egui::IconData> {
    const N: usize = 64;
    // Clockwise corners: a point is inside when it is right of every edge.
    fn within(q: Pos2, c: &[Pos2]) -> bool {
        (0..c.len()).all(|i| {
            let (e, d) = (c[(i + 1) % c.len()] - c[i], q - c[i]);
            e.x * d.y - e.y * d.x >= 0.0
        })
    }
    let color = |x: f32, y: f32| {
        // Rounded tile corners.
        let r = N as f32 * 0.2;
        let edge = |v: f32| (r - v).max(v - (N as f32 - r)).max(0.0);
        if edge(x).hypot(edge(y)) > r {
            return None;
        }
        let k = N as f32 * 0.66 / LOGO.y;
        let q = ((pos2(x, y) - pos2(32.0, 32.0)) / k + LOGO / 2.0).to_pos2();
        let bowl = (0.0..=77.0).contains(&q.x) && (0.0..=112.0).contains(&q.y)
            || q.distance(pos2(77.0, 56.0)) <= 56.0;
        let stem = (0.0..=42.0).contains(&q.x) && (0.0..=160.0).contains(&q.y);
        Some(if within(q, &LOGO_ARROW) {
            ACCENT
        } else if bowl || stem || within(q, &LOGO_LEG) {
            LOGO_WHITE
        } else {
            BG
        })
    };
    let mut rgba = Vec::with_capacity(N * N * 4);
    for i in 0..N * N {
        let (x, y) = ((i % N) as f32, (i / N) as f32);
        // The average of 4 by 4 samples keeps slanted edges clean.
        let mut sum = [0u32; 4];
        for s in 0..16 {
            let (sx, sy) = ((s % 4) as f32, (s / 4) as f32);
            if let Some(c) = color(x + sx / 4.0 + 0.125, y + sy / 4.0 + 0.125) {
                for (t, v) in sum.iter_mut().zip([c.r(), c.g(), c.b(), 1]) {
                    *t += u32::from(v);
                }
            }
        }
        let hits = sum[3].max(1);
        rgba.extend(sum[..3].iter().map(|v| (v / hits) as u8));
        rgba.push((sum[3] * 255 / 16) as u8);
    }
    let side = N as u32;
    std::sync::Arc::new(egui::IconData {
        rgba,
        width: side,
        height: side,
    })
}

// ------------------------------------------------------------- small windows
/// A titled window over the page. Returns true when it should close.
pub(crate) fn dialog(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    w: f32,
    add: impl FnOnce(&mut Ui) -> bool,
) -> bool {
    let r = egui::Modal::new(egui::Id::new(id))
        .backdrop_color(Color32::from_black_alpha(110))
        .frame(egui::Frame::popup(&ctx.style()).inner_margin(egui::Margin::symmetric(20, 18)))
        .show(ctx, |ui| {
            ui.set_width(w.min(ctx.content_rect().width() - 40.0));
            let mut close = false;
            ui.horizontal(|ui| {
                label(ui, title, bold(16.0), TEXT);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = icon_button(ui, "cls", "Close").clicked();
                });
            });
            ui.add_space(4.0);
            add(ui) || close
        });
    r.inner || r.should_close()
}
/// Buttons at the bottom right of a small window, in reading order.
pub(crate) fn dialog_buttons(ui: &mut Ui, all: &[(&str, bool)]) -> Option<usize> {
    let mut hit = None;
    ui.add_space(10.0);
    // A set height: the layout would otherwise fill a window that was taller before.
    let row = vec2(ui.available_width(), Look::default().height);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        for (i, (text, main)) in all.iter().enumerate().rev() {
            let l = Look {
                main: *main,
                ..Default::default()
            };
            if button(ui, text, l).clicked() {
                hit = Some(i);
            }
        }
    });
    hit
}
/// Picture covering `rect`, cut rather than stretched.
pub(crate) fn cover(p: &egui::Painter, t: &egui::TextureHandle, rect: Rect, radius: f32) {
    let s = t.size_vec2();
    let k = (rect.width() / s.x).max(rect.height() / s.y);
    let part = vec2(rect.width() / (s.x * k), rect.height() / (s.y * k));
    let uv = Rect::from_center_size(pos2(0.5, 0.5), part);
    p.add(egui::epaint::RectShape::filled(rect, radius, Color32::WHITE).with_texture(t.id(), uv));
}
