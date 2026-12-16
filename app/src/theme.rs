// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! macOS-like look: system colors, Inter font, rounded cards and grouped lists.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, Theme, Vec2,
};

/// Semantic colors (Apple system colors, light and dark variants).
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub window: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub control: Color32,
    pub separator: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub accent: Color32,
    pub green: Color32,
    pub orange: Color32,
    pub red: Color32,
    pub indigo: Color32,
    pub purple: Color32,
    pub teal: Color32,
}

pub const LIGHT: Palette = Palette {
    dark: false,
    window: Color32::from_rgb(242, 242, 247),
    card: Color32::from_rgb(255, 255, 255),
    card_hover: Color32::from_rgb(248, 248, 250),
    control: Color32::from_rgb(229, 229, 234),
    separator: Color32::from_rgb(216, 216, 220),
    text: Color32::from_rgb(28, 28, 30),
    secondary: Color32::from_rgb(142, 142, 147),
    accent: Color32::from_rgb(0, 122, 255),
    green: Color32::from_rgb(52, 199, 89),
    orange: Color32::from_rgb(255, 149, 0),
    red: Color32::from_rgb(255, 59, 48),
    indigo: Color32::from_rgb(88, 86, 214),
    purple: Color32::from_rgb(175, 82, 222),
    teal: Color32::from_rgb(48, 176, 199),
};

pub const DARK: Palette = Palette {
    dark: true,
    window: Color32::from_rgb(28, 28, 30),
    card: Color32::from_rgb(44, 44, 46),
    card_hover: Color32::from_rgb(52, 52, 55),
    control: Color32::from_rgb(58, 58, 60),
    separator: Color32::from_rgb(64, 64, 67),
    text: Color32::from_rgb(242, 242, 247),
    secondary: Color32::from_rgb(152, 152, 157),
    accent: Color32::from_rgb(10, 132, 255),
    green: Color32::from_rgb(48, 209, 88),
    orange: Color32::from_rgb(255, 159, 10),
    red: Color32::from_rgb(255, 69, 58),
    indigo: Color32::from_rgb(94, 92, 230),
    purple: Color32::from_rgb(191, 90, 242),
    teal: Color32::from_rgb(64, 200, 224),
};

/// Palette of the current theme.
pub fn pal(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode { DARK } else { LIGHT }
}

/// Font family for semibold text (headings, emphasised values).
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-SemiBold.ttf"
        ))),
    );
    // Inter first, egui's default fonts stay as fallback (symbols, emoji).
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".into());
    let mut semi = vec!["inter-semibold".to_string()];
    semi.extend(
        fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default(),
    );
    fonts.families.insert(semibold(), semi);
    ctx.set_fonts(fonts);
}

#[allow(clippy::field_reassign_with_default)]
fn style_for(p: &Palette) -> egui::Style {
    let mut style = egui::Style::default();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(20.0, semibold())),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
    ]
    .into();

    // Labels are not selectable: clicks go through to the slot rows / cards below.
    style.interaction.selectable_labels = false;

    let s = &mut style.spacing;
    s.item_spacing = Vec2::new(8.0, 5.0);
    s.button_padding = Vec2::new(12.0, 4.0);
    s.interact_size = Vec2::new(40.0, 24.0);
    s.window_margin = Margin::same(16);

    let v = &mut style.visuals;
    *v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.window;
    v.window_fill = p.card;
    v.faint_bg_color = p.card_hover;
    v.extreme_bg_color = if p.dark {
        Color32::from_rgb(30, 30, 32)
    } else {
        Color32::WHITE
    };
    v.text_edit_bg_color = Some(if p.dark {
        Color32::from_rgb(36, 36, 38)
    } else {
        Color32::from_rgb(242, 242, 247)
    });
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.secondary);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.orange;
    v.error_fg_color = p.red;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.5, p.accent);
    v.window_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0, p.separator);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 110 } else { 40 }),
    };
    v.popup_shadow = v.window_shadow;

    let radius = CornerRadius::same(8);
    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    for (wv, fill) in [
        (&mut w.inactive, p.control),
        (
            &mut w.hovered,
            p.control.gamma_multiply(if p.dark { 1.25 } else { 0.94 }),
        ),
        (
            &mut w.active,
            p.control.gamma_multiply(if p.dark { 1.45 } else { 0.88 }),
        ),
        (&mut w.open, p.control),
    ] {
        wv.bg_fill = fill;
        wv.weak_bg_fill = fill;
        wv.corner_radius = radius;
        wv.bg_stroke = Stroke::NONE;
        wv.fg_stroke = Stroke::new(1.0, p.text);
        wv.expansion = 0.0;
    }
    w.hovered.bg_stroke = Stroke::new(1.0, p.separator);
    w.noninteractive.corner_radius = radius;
    style
}

/// Apply theme, fonts and UI scale.
pub fn apply(ctx: &egui::Context, dark: bool, scale: f32, fonts_installed: &mut bool) {
    if !*fonts_installed {
        install_fonts(ctx);
        *fonts_installed = true;
    }
    ctx.set_style_of(Theme::Light, style_for(&LIGHT));
    ctx.set_style_of(Theme::Dark, style_for(&DARK));
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
    ctx.set_zoom_factor(scale);
}

// ------------------------------------------------------------------ building blocks

/// Grouped-list section title, e.g. "BOARDS".
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .size(11.5)
            .color(pal(ui).secondary),
    );
}

/// Rounded card with a hairline border and soft shadow.
pub fn card(selected: bool, p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 8))
        .stroke(if selected {
            Stroke::new(2.0, p.accent)
        } else {
            Stroke::new(1.0, p.separator)
        })
        .shadow(Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: Color32::from_black_alpha(if p.dark { 60 } else { 14 }),
        })
}

/// Filled accent button (default action).
pub fn primary(text: &str, p: &Palette) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.to_string())
            .color(Color32::WHITE)
            .family(semibold()),
    )
    .fill(p.accent)
    .corner_radius(CornerRadius::same(8))
    .min_size(Vec2::new(124.0, 28.0))
}

/// Gray button.
pub fn secondary(text: &str) -> egui::Button<'static> {
    egui::Button::new(text.to_string())
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(104.0, 28.0))
}

/// Gray button with red text (destructive action).
pub fn destructive(text: &str, p: &Palette) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_string()).color(p.red))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(84.0, 28.0))
}

/// Small rounded label ("pill"), e.g. a status badge.
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.5).color(color));
        });
}

/// Rounded progress bar ("thermometer") with a custom fill color.
pub fn progress_bar(ui: &mut egui::Ui, fraction: f32, color: Color32, height: f32) {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    let radius = CornerRadius::same((height / 2.0) as u8);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, p.control);
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * f).max(height));
        painter.rect_filled(fill, radius, color);
    }
}
