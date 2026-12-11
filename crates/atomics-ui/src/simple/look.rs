//! Simple mode's type and ink: one scale of sizes and weights for every surface, and text colours lifted from the
//! theme until they read on its surfaces, so a custom theme stays legible too.

use egui::text::{LayoutJob, TextFormat};
use egui::{Align2, Color32, Pos2, Rect, RichText};

use crate::flow::font;
use crate::theme::Palette;

/// Shared surface for the composer, agent rows and board cards. The edge stays visible above the shadow in dark themes.
pub fn card(p: &Palette) -> egui::Frame {
    let light = p.mode == atomics_core::theme::ThemeMode::Light;
    egui::Frame::new()
        .fill(crate::theme::lerp(p.raised, crate::theme::LIGHT, if light { 0.60 } else { 0.012 }))
        .stroke(egui::Stroke::new(1.0, crate::theme::lerp(p.border, p.foreground, if light { 0.06 } else { 0.08 })))
        .corner_radius(8)
        .shadow(egui::Shadow {
            offset: [0, 5],
            blur: 15,
            spread: 0,
            color: crate::theme::shade(if light { 32 } else { 92 }),
        })
}

/// A low shadow and a quiet outline for the message field and user prompts.
pub fn chat_surface(p: &Palette) -> egui::Frame {
    let light = p.mode == atomics_core::theme::ThemeMode::Light;
    egui::Frame::new()
        .corner_radius(8)
        .fill(p.raised)
        .stroke(egui::Stroke::new(1.0, crate::theme::lerp(p.raised, p.border, 0.65)))
        .shadow(egui::Shadow {
            offset: [0, 1],
            blur: 3,
            spread: 0,
            color: crate::theme::shade(if light { 6 } else { 24 }),
        })
}

/// Directional edge light and a contact shadow give the surface a visible lip at native scale.
pub fn surface_edges(painter: &egui::Painter, rect: Rect, p: &Palette) {
    if rect.width() <= 18.0 {
        return;
    }
    // The short controls get a reflection. Keep the larger typing surfaces free of gradients.
    let inset = (rect.height() * 0.25).clamp(4.0, 14.0).min(rect.width() * 0.3);
    let edge = rect.left() + inset..=rect.right() - inset;
    if rect.height() <= 44.0 {
        let mut mesh = egui::Mesh::default();
        let top = rect.top() + 1.5;
        let fade = top + (rect.height() * 0.42).min(28.0);
        for (x, alpha) in [(*edge.start(), 0), (rect.left() + rect.width() * 0.34, 19), (*edge.end(), 0)] {
            mesh.colored_vertex(egui::pos2(x, top), crate::theme::shine(alpha));
            mesh.colored_vertex(egui::pos2(x, fade), Color32::TRANSPARENT);
        }
        mesh.indices.extend([0, 1, 2, 1, 2, 3, 2, 3, 4, 3, 4, 5]);
        painter.add(mesh);
    }
    let light = p.mode == atomics_core::theme::ThemeMode::Light;
    painter.hline(
        edge.clone(),
        rect.top() + 1.0,
        egui::Stroke::new(1.0, crate::theme::shine(if light { 175 } else { 39 })),
    );
    painter.hline(edge, rect.bottom() - 0.5, egui::Stroke::new(1.0, crate::theme::shade(if light { 22 } else { 105 })));
}

/// Dialogs inherit the theme's stronger window shadow above the board.
pub fn dialog(ui: &egui::Ui, p: &Palette) -> egui::Frame {
    card(p).fill(p.overlay.to_opaque()).corner_radius(12).shadow(ui.visuals().window_shadow)
}

/// The welcome's question.
pub const DISPLAY: f32 = 24.0;
/// A plan's or a saved chat's title.
pub const TITLE: f32 = 19.0;
/// Running text: the conversation, the user's messages and the composer.
pub const BODY: f32 = 16.0;
/// Controls and list rows: buttons, the sidebar's rows, a card's rows.
pub const LABEL: f32 = 14.0;
/// Metadata beside a title: states, counts, notes, quotas, and section headings.
pub const META: f32 = 13.0;
/// The smallest marks: a model's letter, a count of steps.
pub const SMALL: f32 = 12.0;
/// Code inside running text: a monospace face reads larger, so a step under [`BODY`].
pub const CODE: f32 = 13.5;
/// A code block's lines.
pub const CODE_BLOCK: f32 = 13.0;

/// Running text's line height, in points: 1.55 of [`BODY`], on whole points so rows stay crisp.
pub fn leading(size: f32) -> f32 {
    (size * 1.55).round()
}

/// Weights on the variable faces: Geist Sans on desktop and web.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Regular,
    /// Section labels and the names of things.
    Medium,
    /// Titles and bold text.
    Semibold,
}

impl Weight {
    /// The face's `wght` axis for this weight; none for the regular face.
    pub fn axis(self) -> Option<f32> {
        match self {
            Weight::Regular => None,
            Weight::Medium => Some(550.0),
            Weight::Semibold => Some(645.0),
        }
    }
}

/// Text in simple mode's face at `size` and `weight`.
pub fn text(words: impl Into<String>, size: f32, weight: Weight, color: Color32) -> RichText {
    let text = RichText::new(words).font(font(size)).color(color);
    match weight.axis() {
        Some(wght) => text.variation("wght", wght),
        None => text,
    }
}

/// Text painted at `pos`, placed by `align`, in simple mode's face at `size` and `weight`; returns where it went.
pub fn paint(
    painter: &egui::Painter,
    pos: Pos2,
    align: Align2,
    words: &str,
    size: f32,
    weight: Weight,
    color: Color32,
) -> Rect {
    let mut format = TextFormat { font_id: font(size), color, ..TextFormat::default() };
    if let Some(wght) = weight.axis() {
        format.coords.push("wght", wght);
    }
    let galley = painter.layout_job(LayoutJob::single_section(words.to_owned(), format));
    let rect = align.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// How far each text colour stands from the theme's surfaces, as a WCAG contrast ratio.
pub const SECONDARY_CONTRAST: f32 = 7.0;
pub const TERTIARY_CONTRAST: f32 = 4.6;

/// Text colours for simple mode: what the user reads, what explains it, and what only labels it. The secondary and
/// tertiary inks are the theme's muted and quiet colours, lifted until they reach their contrast on the theme's
/// lightest surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    pub primary: Color32,
    pub secondary: Color32,
    pub tertiary: Color32,
}

impl Ink {
    pub fn of(p: &Palette) -> Ink {
        Ink {
            primary: p.foreground,
            secondary: p.simple_text(p.muted, SECONDARY_CONTRAST),
            tertiary: p.simple_text(p.quiet, TERTIARY_CONTRAST),
        }
    }
}

/// A section's heading in the rail, after an accent bar: at [`META`], so it reads beside the rows under it.
pub fn section(ui: &mut egui::Ui, p: &Palette, title: &str) {
    ui.horizontal(|ui| {
        let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 13.0), egui::Sense::hover());
        ui.painter().rect_filled(bar, 0.0, p.accent);
        ui.label(text(title, META, Weight::Semibold, Ink::of(p).secondary));
    });
    ui.add_space(1.0);
}

/// A short filter strip shared by the notebook and run log.
pub fn filter(ui: &mut egui::Ui, p: &Palette, label: &str, count: usize, active: bool) -> bool {
    let ink = Ink::of(p);
    let color = if active { ink.primary } else { ink.secondary };
    let label = text(format!("{label}  {count}"), META, Weight::Medium, color);
    let mut button = egui::Button::new(label).corner_radius(8).min_size(egui::vec2(0.0, 29.0));
    if active {
        button = button
            .fill(crate::theme::lerp(p.raised, p.accent, 0.16))
            .stroke(egui::Stroke::new(1.0, crate::theme::lerp(p.border, p.accent, 0.55)));
    }
    ui.add(button).clicked()
}

/// An elliptical falloff, drawn as a single mesh so the edges stay smooth at any zoom.
fn glow(painter: &egui::Painter, center: Pos2, radii: egui::Vec2, color: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, color);
    for n in 0..=48 {
        let angle = std::f32::consts::TAU * n as f32 / 48.0;
        mesh.colored_vertex(center + egui::Vec2::angled(angle) * radii, Color32::TRANSPARENT);
        if n > 0 {
            mesh.add_triangle(0, n, n + 1);
        }
    }
    painter.add(mesh);
}

/// The orbit crosses behind the core on its far side and in front on its near side.
pub(crate) fn welcome_mark(ui: &egui::Ui, bounds: Rect, center: Pos2, p: &Palette) {
    use crate::theme::{lerp, shine};
    use egui::{Stroke, vec2};
    let painter = &ui.painter().with_clip_rect(bounds);
    let near = ui.input(|i| i.pointer.hover_pos().is_some_and(|pos| pos.distance(center) < 110.0));
    let hover = crate::controls::hover_amount(ui, ui.scope_id().with("welcome-mark"), near);
    let warm = lerp(p.accent, crate::theme::LIGHT, 0.34);
    let span = (bounds.width() * 0.48).min(510.0);
    glow(painter, center, vec2(span, 188.0), p.accent.gamma_multiply(0.10));
    glow(painter, center, vec2(108.0, 68.0), p.accent.gamma_multiply(0.17 + 0.10 * hover));

    // Fine registration marks taper into the canvas on either side of the orbit.
    for side in [-1.0, 1.0] {
        for i in 0..26 {
            let x = 56.0 + i as f32 * 7.0;
            let alpha = (1.0 - x / span.min(240.0)).max(0.0);
            let half = if i % 5 == 0 { 3.0 } else { 1.0 };
            painter.vline(
                center.x + side * x,
                center.y - half..=center.y + half,
                Stroke::new(1.0, p.accent.gamma_multiply(0.5 * alpha)),
            );
        }
    }
    let tilt = egui::emath::Rot2::from_angle(-0.4);
    let point = |angle: f32| center + tilt * vec2(37.0 * angle.cos(), 10.0 * angle.sin());
    let arc = |start: f32, stroke| {
        let points = (0..=40).map(|i| point(start + std::f32::consts::PI * i as f32 / 40.0)).collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    arc(std::f32::consts::PI, Stroke::new(1.35, p.accent));
    let core = 16.0;
    painter.circle_filled(center, core, lerp(p.accent, crate::theme::shade(255), 0.65));
    // Offset concentric shading keeps the terminator round.
    for i in 0..24 {
        let t = i as f32 / 24.0;
        let color = if t < 0.5 {
            lerp(lerp(p.accent, crate::theme::shade(255), 0.52), p.accent, 2.0 * t)
        } else {
            lerp(p.accent, crate::theme::LIGHT, (t - 0.5) * 1.95)
        };
        painter.circle_filled(center - vec2(6.0, 8.0) * t, core * (1.0 - t), color);
    }
    painter.circle_stroke(center, core, Stroke::new(0.8, shine(95)));
    arc(0.0, Stroke::new(1.6, warm));
    let moon = point(0.46 - 0.28 * hover);
    glow(painter, moon, vec2(10.0, 10.0), p.accent.gamma_multiply(0.6));
    painter.circle_filled(moon, 3.1, warm);
    painter.circle_filled(moon - vec2(0.6, 0.9), 1.4, shine(215));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let [r, g, b, _] = egui::Rgba::from(c.to_opaque()).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_ink_reads_on_every_simple_surface_in_each_built_in_theme() {
        for name in atomics_core::theme::builtin_names() {
            let tokens = atomics_core::theme::builtin(name).unwrap();
            let p = Palette::new(&tokens, Default::default());
            let ink = Ink::of(&p);
            for surface in [p.background, p.panel, p.sidebar] {
                assert!(contrast(ink.primary, surface) >= 10.0, "{name}: primary on {surface:?}");
                assert!(contrast(ink.secondary, surface) >= SECONDARY_CONTRAST, "{name}: secondary on {surface:?}");
                assert!(contrast(ink.tertiary, surface) >= TERTIARY_CONTRAST, "{name}: tertiary on {surface:?}");
            }
        }
    }

    #[test]
    fn running_text_sits_on_whole_point_rows_and_titles_weigh_more_than_text() {
        assert_eq!(leading(BODY), 25.0);
        const { assert!(DISPLAY > TITLE && TITLE > BODY && BODY > LABEL && LABEL > SMALL) };
        assert!(Weight::Semibold.axis() > Weight::Medium.axis() && Weight::Regular.axis().is_none());
    }
}
