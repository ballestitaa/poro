//! Aspecto del hub: azul noche, paneles pizarra, un solo acento azul hielo (el del poro)
//! para la acción principal y los estados activos, e iconos de la fuente Segoe Fluent Icons.
//! También lleva el logo (el poro) y los ayudantes de animación que usan el hub y los ajustes.

use std::sync::Arc;

use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Stroke};

pub const BG: Color32 = Color32::from_rgb(11, 15, 22);
pub const PANEL: Color32 = Color32::from_rgb(18, 25, 35);
pub const RAIL: Color32 = Color32::from_rgb(14, 20, 29);
pub const CARD: Color32 = Color32::from_rgb(23, 32, 44);
pub const CARD_HOVER: Color32 = Color32::from_rgb(31, 43, 59);
pub const FIELD: Color32 = Color32::from_rgb(34, 47, 64);
pub const SELECTED: Color32 = Color32::from_rgb(46, 66, 90);
pub const MUTED: Color32 = Color32::from_rgb(136, 155, 177);
pub const TEXT: Color32 = Color32::from_rgb(231, 240, 248);
pub const ACCENT: Color32 = Color32::from_rgb(170, 209, 240);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(204, 230, 250);
/// Borde fino de tarjetas y paneles.
pub const BORDER: Color32 = Color32::from_rgb(40, 55, 74);
pub const ON_ACCENT: Color32 = Color32::from_rgb(14, 28, 45);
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

const LOGO: &[u8] = include_bytes!("../../../assets/poro.png");

/// Logo del poro (PNG RGBA de 256x256, ya recortado en círculo) decodificado.
pub fn logo_rgba() -> (Vec<u8>, u32, u32) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(LOGO)).read_info().expect("logo válido");
    let mut buf = vec![0; reader.output_buffer_size().expect("tamaño del logo")];
    let info = reader.next_frame(&mut buf).expect("logo válido");
    buf.truncate(info.buffer_size());
    (buf, info.width, info.height)
}

pub fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let (rgba, w, h) = logo_rgba();
    ctx.load_texture(
        "poro-logo",
        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba),
        egui::TextureOptions::LINEAR,
    )
}

pub fn window_icon() -> egui::IconData {
    let (rgba, width, height) = logo_rgba();
    egui::IconData { rgba, width, height }
}

/// Pinta el logo redondo en `rect`.
pub fn paint_logo(p: &egui::Painter, tex: &egui::TextureHandle, rect: egui::Rect) {
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    p.image(tex.id(), rect, uv, Color32::WHITE);
}

/// Valor 0..1 que sigue a `target` con una curva suave (para hover, selección, aperturas).
pub fn anim(ctx: &egui::Context, id: impl std::hash::Hash, target: bool, secs: f32) -> f32 {
    ctx.animate_bool_with_time_and_easing(
        egui::Id::new(id),
        target,
        secs,
        egui::emath::easing::cubic_out,
    )
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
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
    v.selection.bg_fill = Color32::from_rgb(62, 96, 130);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(52, 72, 96));
    let r = egui::CornerRadius::same(10);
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
    v.widgets.hovered.bg_fill = Color32::from_rgb(50, 68, 92);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(50, 68, 92);
    // Los widgets pulsados se ven apagados: `strong()` usa este color de texto y el acento
    // se reserva para la acción principal y los estados activos que pintamos nosotros.
    v.widgets.active.bg_fill = SELECTED;
    v.widgets.active.weak_bg_fill = SELECTED;
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.slider_trailing_fill = true;
    v.window_corner_radius = egui::CornerRadius::same(14);
    ctx.set_visuals(v);
    ctx.style_mut(|st| {
        st.spacing.item_spacing = egui::vec2(8.0, 6.0);
        st.spacing.button_padding = egui::vec2(12.0, 6.0);
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Normal,
    Primary,
    Danger,
}

/// Botón con icono opcional a la izquierda y texto centrado en el resto. Al pasar el ratón
/// cambia de color con una transición corta y al pulsarlo se hunde un par de píxeles.
pub fn action_button(
    ui: &mut egui::Ui,
    glyph: &str,
    text: &str,
    width: f32,
    kind: Kind,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let t = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let pressed = anim(ui.ctx(), (resp.id, "press"), resp.is_pointer_button_down_on(), 0.08);
    let (base, hover, fg) = match kind {
        Kind::Primary => (ACCENT, ACCENT_HOVER, ON_ACCENT),
        Kind::Danger => (
            Color32::from_rgb(40, 28, 30),
            Color32::from_rgb(66, 34, 36),
            DANGER,
        ),
        Kind::Normal => (FIELD, Color32::from_rgb(50, 68, 92), TEXT),
    };
    let fill = mix(base, hover, t);
    let rect = rect.shrink(pressed * 1.5);
    let p = ui.painter();
    p.rect_filled(rect, 10.0, fill);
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
    if t > 0.0 || pressed > 0.0 {
        ui.ctx().request_repaint();
    }
    resp
}
