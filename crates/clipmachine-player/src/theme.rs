//! Aspecto del hub: negro casi puro, paneles grises muy oscuros, un solo acento verde lima
//! para la acción principal y los estados activos, e iconos de la fuente Segoe Fluent Icons.

use std::sync::Arc;

use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Stroke};

pub const BG: Color32 = Color32::from_rgb(8, 8, 9);
pub const PANEL: Color32 = Color32::from_rgb(20, 20, 22);
pub const RAIL: Color32 = Color32::from_rgb(12, 12, 13);
pub const CARD: Color32 = Color32::from_rgb(24, 24, 26);
pub const CARD_HOVER: Color32 = Color32::from_rgb(34, 34, 37);
pub const FIELD: Color32 = Color32::from_rgb(38, 38, 42);
pub const SELECTED: Color32 = Color32::from_rgb(44, 44, 49);
pub const MUTED: Color32 = Color32::from_rgb(142, 142, 150);
pub const TEXT: Color32 = Color32::from_rgb(236, 236, 240);
pub const ACCENT: Color32 = Color32::from_rgb(190, 242, 52);
pub const ON_ACCENT: Color32 = Color32::from_rgb(14, 18, 4);
pub const DANGER: Color32 = Color32::from_rgb(244, 98, 98);
pub const STAR: Color32 = Color32::from_rgb(255, 200, 40);
pub const GOOD: Color32 = Color32::from_rgb(120, 220, 110);

/// Glifos de Segoe Fluent Icons.
pub mod ic {
    pub const LIBRARY: &str = "\u{E714}";
    pub const GRID: &str = "\u{F0E2}";
    pub const STAR_OUT: &str = "\u{E734}";
    pub const STAR_FILL: &str = "\u{E735}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const GAME: &str = "\u{E7FC}";
    pub const SEARCH: &str = "\u{E721}";
    pub const FOLDER: &str = "\u{E838}";
    pub const DELETE: &str = "\u{E74D}";
    pub const BACK: &str = "\u{E72B}";
    pub const MIC: &str = "\u{E720}";
    pub const KEYBOARD: &str = "\u{E765}";
    pub const SAVE: &str = "\u{E74E}";
    pub const EXPORT: &str = "\u{E898}";
    pub const OPEN: &str = "\u{E8E5}";
    pub const DESKTOP: &str = "\u{E7F4}";
}

pub fn icon_family() -> FontFamily {
    FontFamily::Name("icons".into())
}

pub fn icon(glyph: &str, size: f32, color: Color32) -> RichText {
    RichText::new(glyph)
        .font(FontId::new(size, icon_family()))
        .color(color)
}

/// Pinta un icono centrado en `center`.
pub fn paint_icon(p: &egui::Painter, center: egui::Pos2, glyph: &str, size: f32, color: Color32) {
    p.text(
        center,
        egui::Align2::CENTER_CENTER,
        glyph,
        FontId::new(size, icon_family()),
        color,
    );
}

pub fn setup(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
        fonts.font_data.insert(
            "symbols".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("symbols".into());
        }
    }
    // Sin la fuente de iconos (Windows antiguo) los glifos salen como cuadrados, pero no falla.
    let mut icons = vec![];
    for (name, path) in [
        ("icons", r"C:\Windows\Fonts\SegoeIcons.ttf"),
        ("icons2", r"C:\Windows\Fonts\segmdl2.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
            icons.push(name.to_string());
        }
    }
    if icons.is_empty() {
        icons = fonts.families[&FontFamily::Proportional].clone();
    }
    fonts.families.insert(icon_family(), icons);
    ctx.set_fonts(fonts);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = FIELD;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.55);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(50, 50, 56));
    let r = egui::CornerRadius::same(8);
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.noninteractive,
        &mut v.widgets.open,
    ] {
        w.corner_radius = r;
    }
    v.widgets.inactive.bg_fill = FIELD;
    v.widgets.inactive.weak_bg_fill = FIELD;
    v.widgets.hovered.bg_fill = Color32::from_rgb(54, 54, 60);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(54, 54, 60);
    // Los widgets pulsados se ven grises: `strong()` usa este color de texto y el verde lima
    // se reserva para la acción principal y los estados activos que pintamos nosotros.
    v.widgets.active.bg_fill = SELECTED;
    v.widgets.active.weak_bg_fill = SELECTED;
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.slider_trailing_fill = true;
    ctx.set_visuals(v);
    ctx.style_mut(|st| {
        st.spacing.item_spacing = egui::vec2(8.0, 6.0);
        st.spacing.button_padding = egui::vec2(12.0, 5.0);
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Normal,
    Primary,
    Danger,
}

/// Botón con icono opcional a la izquierda y texto centrado en el resto.
pub fn action_button(
    ui: &mut egui::Ui,
    glyph: &str,
    text: &str,
    width: f32,
    kind: Kind,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let hovered = resp.hovered();
    let (fill, fg) = match kind {
        Kind::Primary => (
            if hovered {
                Color32::from_rgb(208, 255, 80)
            } else {
                ACCENT
            },
            ON_ACCENT,
        ),
        Kind::Danger => (
            if hovered {
                Color32::from_rgb(62, 34, 36)
            } else {
                Color32::from_rgb(40, 28, 30)
            },
            DANGER,
        ),
        Kind::Normal => (
            if hovered {
                Color32::from_rgb(54, 54, 60)
            } else {
                FIELD
            },
            TEXT,
        ),
    };
    let p = ui.painter();
    p.rect_filled(rect, 8.0, fill);
    let font = FontId::proportional(14.0);
    let galley = p.layout_no_wrap(text.to_string(), font.clone(), fg);
    let icon_w = if glyph.is_empty() { 0.0 } else { 26.0 };
    let total = icon_w + galley.size().x;
    let x0 = rect.center().x - total / 2.0;
    if !glyph.is_empty() {
        paint_icon(p, egui::pos2(x0 + 9.0, rect.center().y), glyph, 16.0, fg);
    }
    p.galley(
        egui::pos2(x0 + icon_w, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    resp
}
