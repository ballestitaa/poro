//! Página «Tu poro»: elige pelo, sombrero, ropa, pinturas... con el resultado a la vista. Se
//! guarda solo (`aspecto.toml`) y la bandeja lo recoge al momento.

use std::collections::HashMap;

use eframe::egui::{self, Color32, RichText, Stroke};
use poro_look::{Face, FacePaint, Hat, Look, Outfit, Pattern, Rgb, FUR, HORNS};

use crate::theme::{
    action_button, anim, bold, bold_font, ic, look_texture, mix, paint_texture, panel_card, segmented, Kind, ACCENT, BG, BORDER, CARD, CARD_HOVER, DANGER, FULL_UV,
    MUTED, SELECTED, TEXT,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    Fur,
    Hat,
    Face,
    Outfit,
    Paint,
}

const TABS: [(Tab, &str); 5] = [(Tab::Fur, "Pelo"), (Tab::Hat, "Sombrero"), (Tab::Face, "Cara"), (Tab::Outfit, "Ropa"), (Tab::Paint, "Pinturas")];

const COLORS: [Rgb; 14] = [
    [240, 248, 251],
    [150, 160, 176],
    [58, 62, 78],
    [214, 48, 56],
    [240, 130, 50],
    [250, 196, 62],
    [120, 200, 90],
    [40, 150, 110],
    [80, 200, 220],
    [62, 110, 200],
    [130, 90, 210],
    [240, 120, 180],
    [250, 180, 205],
    [140, 92, 60],
];

impl Tab {
    fn count(self) -> usize {
        match self {
            Tab::Fur => Pattern::ALL.len(),
            Tab::Hat => Hat::ALL.len(),
            Tab::Face => Face::ALL.len(),
            Tab::Outfit => Outfit::ALL.len(),
            Tab::Paint => FacePaint::ALL.len(),
        }
    }

    /// El aspecto con la opción `i` de esta pestaña puesta, y el nombre de la opción.
    fn with(self, look: Look, i: usize) -> (Look, &'static str) {
        match self {
            Tab::Fur => (Look { pattern: Pattern::ALL[i], ..look }, Pattern::ALL[i].label()),
            Tab::Hat => (Look { hat: Hat::ALL[i], ..look }, Hat::ALL[i].label()),
            Tab::Face => (Look { face: Face::ALL[i], ..look }, Face::ALL[i].label()),
            Tab::Outfit => (Look { outfit: Outfit::ALL[i], ..look }, Outfit::ALL[i].label()),
            Tab::Paint => (Look { paint: FacePaint::ALL[i], ..look }, FacePaint::ALL[i].label()),
        }
    }
}

pub struct LookPage {
    look: Look,
    /// Lo último escrito en el disco.
    saved: Look,
    /// Aspectos anteriores, para «Deshacer».
    history: Vec<Look>,
    /// El próximo guardado es de «Deshacer»: no cuenta como un cambio más.
    undoing: bool,
    tab: Tab,
    error: Option<String>,
    /// Imágenes grandes y el aspecto con el que se hicieron.
    shown: Look,
    poro: egui::TextureHandle,
    logo: egui::TextureHandle,
    card: egui::TextureHandle,
    /// Miniaturas de las opciones, con el aspecto que enseña cada una.
    thumbs: HashMap<(Tab, usize), (Look, egui::TextureHandle)>,
}

impl LookPage {
    pub fn new(ctx: &egui::Context) -> Self {
        let look = Look::load();
        let (poro, logo, card) = pictures(ctx, &look);
        Self { look, saved: look, history: vec![], undoing: false, tab: Tab::Hat, error: None, shown: look, poro, logo, card, thumbs: HashMap::new() }
    }

    /// Dibuja la página. Devuelve el aspecto si se acaba de guardar uno nuevo.
    pub fn show(&mut self, ctx: &egui::Context, fade: f32) -> Option<Look> {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 26, right: 12, top: 0, bottom: 0 })).show(ctx, |ui| {
            ui.set_opacity(fade);
            egui::ScrollArea::vertical().id_salt("tu-poro").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width((ui.available_width() - 14.0).min(1180.0));
                ui.add_space(20.0 + (1.0 - fade) * 10.0);
                ui.label(bold("Tu poro", 24.0).color(Color32::WHITE));
                ui.label(RichText::new("Vístelo a tu gusto: saldrá así en el aviso de clip guardado, en los iconos y aquí dentro.").color(MUTED));
                if let Some(e) = &self.error {
                    ui.label(RichText::new(e).color(DANGER));
                }
                ui.add_space(12.0);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(300.0);
                        self.preview(ui);
                    });
                    ui.add_space(10.0);
                    ui.vertical(|ui| self.options(ui));
                });
                ui.add_space(24.0);
            });
        });
        if self.look != self.shown {
            self.shown = self.look;
            (self.poro, self.logo, self.card) = pictures(ctx, &self.look);
            ctx.request_repaint();
        }
        // Al arrastrar en el selector de color se guarda al soltar, no en cada paso.
        if self.look == self.saved || ctx.input(|i| i.pointer.any_down()) {
            return None;
        }
        self.error = self.look.save().err().map(|e| format!("No se pudo guardar el aspecto: {e}"));
        if !std::mem::take(&mut self.undoing) {
            self.history.push(self.saved);
        }
        self.saved = self.look;
        Some(self.look)
    }

    fn undo(&mut self) {
        if let Some(look) = self.history.pop() {
            self.look = look;
            self.undoing = true;
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(300.0, 330.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 18.0, Color32::from_rgb(38, 74, 112));
        p.circle_filled(rect.center() + egui::vec2(0.0, 30.0), 128.0, Color32::from_rgb(56, 104, 152));
        // Ocupa el ancho de la tarjeta, salvo que el sombrero no quepa.
        let size = self.poro.size_vec2();
        let size = size * (262.0 / size.x).min(312.0 / size.y);
        let at = egui::Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, rect.max.y - size.y), size);
        p.with_clip_rect(rect.intersect(p.clip_rect())).image(self.poro.id(), at, FULL_UV, Color32::WHITE);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if action_button(ui, ic::DICE, "Sorpréndeme", 146.0, Kind::Primary).clicked() {
                self.look = random();
            }
            ui.add_enabled_ui(!self.history.is_empty(), |ui| {
                if action_button(ui, ic::UNDO, "Deshacer", 146.0, Kind::Normal).clicked() {
                    self.undo();
                }
            });
        });
        if action_button(ui, "", "Volver al poro de siempre", 300.0, Kind::Normal).clicked() {
            self.look = Look::default();
        }
        ui.add_space(10.0);
        ui.label(bold("ASÍ SE VERÁ", 11.5).color(MUTED));
        let size = self.card.size_vec2() * (300.0 / self.card.size_vec2().x);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let p = ui.painter();
        p.image(self.card.id(), rect, FULL_UV, Color32::WHITE);
        let text = egui::pos2(rect.min.x + 116.0, rect.max.y - 48.0);
        p.text(text, egui::Align2::LEFT_CENTER, "Clip guardado", bold_font(17.0), Color32::from_rgb(30, 55, 82));
        p.text(text + egui::vec2(0.0, 20.0), egui::Align2::LEFT_CENTER, "Últimos 30 s", egui::FontId::proportional(11.5), Color32::from_rgb(70, 99, 128));
        ui.horizontal(|ui| {
            for side in [56.0, 32.0, 20.0] {
                let (r, _) = ui.allocate_exact_size(egui::vec2(side, 60.0), egui::Sense::hover());
                ui.painter().image(self.logo.id(), egui::Rect::from_center_size(r.center(), egui::Vec2::splat(side)), FULL_UV, Color32::WHITE);
            }
            ui.label(RichText::new("Iconos de la bandeja\ny de las ventanas").size(12.0).color(MUTED));
        });
    }

    fn options(&mut self, ui: &mut egui::Ui) {
        segmented(ui, &mut self.tab, &TABS);
        ui.add_space(6.0);
        panel_card(ui, |ui| {
            let tab = self.tab;
            if tab == Tab::Fur {
                colors(ui, "Color del pelo", &mut self.look.fur, FUR);
                colors(ui, "Color de los cuernos", &mut self.look.horns, HORNS);
                ui.label(bold("Dibujo", 13.5));
            }
            self.grid(ui, tab);
            let look = &mut self.look;
            let default = Look::default();
            // Solo se ofrece el color si lo elegido lo usa.
            match tab {
                Tab::Fur if !matches!(look.pattern, Pattern::Plain | Pattern::Rainbow) => colors(ui, "Segundo color", &mut look.fur2, default.fur2),
                Tab::Hat if !matches!(look.hat, Hat::None | Hat::Halo) => colors(ui, "Color", &mut look.hat_color, default.hat_color),
                Tab::Face if !matches!(look.face, Face::None | Face::Monocle) => colors(ui, "Color", &mut look.face_color, default.face_color),
                Tab::Outfit if look.outfit != Outfit::None => colors(ui, "Color", &mut look.outfit_color, default.outfit_color),
                Tab::Paint if look.paint != FacePaint::None => colors(ui, "Color", &mut look.paint_color, default.paint_color),
                _ => {}
            }
        });
    }

    /// Cuadrícula de opciones, cada una con el poro del usuario llevándola puesta.
    fn grid(&mut self, ui: &mut egui::Ui, tab: Tab) {
        const GAP: f32 = 10.0;
        let columns = ((ui.available_width() + GAP) / (118.0 + GAP)).floor().max(1.0);
        let side = (ui.available_width() + GAP) / columns - GAP;
        // Las miniaturas se rehacen de dos en dos por fotograma, para que la página no se pare.
        let mut budget = if ui.input(|i| i.pointer.any_down()) { 0 } else { 2 };
        let current = self.look;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
            for row in (0..tab.count()).step_by(columns as usize) {
                ui.horizontal(|ui| {
                    for i in row..(row + columns as usize).min(tab.count()) {
                        let (look, label) = tab.with(current, i);
                        let stale = self.thumbs.get(&(tab, i)).is_none_or(|(l, _)| *l != look);
                        if stale && budget > 0 {
                            budget -= 1;
                            let img = poro_look::poro(&look, 1.0).reduced(200);
                            self.thumbs.insert((tab, i), (look, look_texture(ui.ctx(), "opción", &img)));
                        }
                        if stale {
                            ui.ctx().request_repaint();
                        }
                        let tex = self.thumbs.get(&(tab, i)).map(|(_, t)| t);
                        if option(ui, side, label, tex, look == current).clicked() {
                            self.look = look;
                        }
                    }
                });
            }
        });
        ui.add_space(8.0);
    }
}

fn pictures(ctx: &egui::Context, look: &Look) -> (egui::TextureHandle, egui::TextureHandle, egui::TextureHandle) {
    (
        look_texture(ctx, "poro-grande", &poro_look::poro(look, 2.0)),
        look_texture(ctx, "poro-icono", &poro_look::logo(look, 256)),
        look_texture(ctx, "poro-tarjeta", &poro_look::card(look).0.reduced(800)),
    )
}

/// Una opción: su miniatura y su nombre.
fn option(ui: &mut egui::Ui, side: f32, label: &str, tex: Option<&egui::TextureHandle>, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side + 14.0), egui::Sense::click());
    let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let p = ui.painter();
    p.rect_filled(rect, 12.0, if selected { SELECTED } else { mix(BG, CARD_HOVER, 0.4 + 0.6 * hover) });
    let edge = if selected { ACCENT } else { mix(BORDER, ACCENT, hover * 0.7) };
    p.rect_stroke(rect, 12.0, Stroke::new(if selected { 2.0_f32 } else { 1.0 }, edge), egui::StrokeKind::Inside);
    if let Some(tex) = tex {
        let area = egui::vec2(side - 22.0, side - 18.0);
        let size = tex.size_vec2();
        let size = size * (area.x / size.x).min(area.y / size.y);
        let bottom = rect.max.y - 26.0;
        paint_texture(p, tex, egui::Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, bottom - size.y), size), 4.0, FULL_UV);
    }
    p.text(egui::pos2(rect.center().x, rect.max.y - 13.0), egui::Align2::CENTER_CENTER, label, bold_font(12.0), if selected { Color32::WHITE } else { mix(MUTED, TEXT, 0.5) });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Fila de colores: el de siempre, la paleta y uno a medida.
fn colors(ui: &mut egui::Ui, title: &str, value: &mut Rgb, default: Rgb) {
    ui.label(bold(title, 13.5));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for c in std::iter::once(default).chain(COLORS.into_iter().filter(|c| *c != default)) {
            let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::click());
            let grow = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.12);
            let p = ui.painter();
            p.circle_filled(rect.center(), 10.5 + grow, Color32::from_rgb(c[0], c[1], c[2]));
            p.circle_stroke(rect.center(), 10.5 + grow, Stroke::new(1.0_f32, BORDER));
            if *value == c {
                p.circle_stroke(rect.center(), 13.0, Stroke::new(2.0_f32, Color32::WHITE));
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *value = c;
            }
        }
        egui::Frame::new().fill(CARD).inner_margin(egui::Margin::symmetric(4, 1)).show(ui, |ui| {
            ui.color_edit_button_srgb(value).on_hover_text("Otro color");
        });
    });
    ui.add_space(8.0);
}

/// Un aspecto al azar. Las piezas salen casi siempre puestas para que se note el cambio.
fn random() -> Look {
    let mut state = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
    let mut pick = |n: usize| {
        // xorshift64: de sobra para elegir ropa.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 16) as usize % n
    };
    Look {
        fur: COLORS[pick(COLORS.len())],
        pattern: if pick(3) == 0 { Pattern::ALL[pick(Pattern::ALL.len())] } else { Pattern::Plain },
        fur2: COLORS[pick(COLORS.len())],
        horns: if pick(2) == 0 { HORNS } else { COLORS[pick(COLORS.len())] },
        hat: Hat::ALL[1 + pick(Hat::ALL.len() - 1)],
        hat_color: COLORS[pick(COLORS.len())],
        face: if pick(2) == 0 { Face::ALL[pick(Face::ALL.len())] } else { Face::None },
        outfit: Outfit::ALL[pick(Outfit::ALL.len())],
        outfit_color: COLORS[pick(COLORS.len())],
        paint: if pick(2) == 0 { FacePaint::ALL[pick(FacePaint::ALL.len())] } else { FacePaint::None },
        paint_color: COLORS[pick(COLORS.len())],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escribe `aspecto.toml` junto al ejecutable de la prueba.
    #[test]
    fn changes_are_saved_and_undone() {
        let _ = std::fs::remove_file(Look::path());
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut page = LookPage::new(&ctx);
        let frame = |page: &mut LookPage| {
            let mut saved = None;
            let _ = ctx.run(egui::RawInput::default(), |ctx| saved = page.show(ctx, 1.0));
            saved
        };
        assert_eq!(frame(&mut page), None, "sin cambios no se guarda");

        let santa = Look { hat: Hat::Santa, ..Default::default() };
        let suit = Look { outfit: Outfit::Suit, ..santa };
        for look in [santa, suit] {
            page.look = look;
            assert_eq!(frame(&mut page), Some(look));
            assert_eq!(Look::load(), look);
        }
        for look in [santa, Look::default()] {
            page.undo();
            assert_eq!(frame(&mut page), Some(look));
            assert_eq!(Look::load(), look);
        }
        assert!(page.history.is_empty());
        let _ = std::fs::remove_file(Look::path());
    }
}
