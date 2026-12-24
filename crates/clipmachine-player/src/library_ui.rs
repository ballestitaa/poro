//! Barra lateral y página de la biblioteca: cabecera con el poro, orden y agrupación, tarjetas
//! de clips con menú contextual y selección múltiple.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use eframe::egui::{self, Color32, RichText, Stroke};

use crate::covers::{self, display_name};
use crate::library::{self, Clip};
use crate::theme::{
    action_button, anim, bold, bold_font, ic, icon, icon_button, mix, paint_icon, paint_logo, paint_texture, pill, segmented, Kind, ACCENT, BG, BORDER,
    CARD, CARD_HOVER, DANGER, FIELD, FULL_UV, GOOD, MUTED, ON_ACCENT, RAIL, SELECTED, STAR, TEXT,
};
use crate::{App, Page, Status};

#[derive(Clone, Copy, PartialEq)]
pub enum Group {
    Date,
    Game,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sort {
    Recent,
    Oldest,
    Largest,
    Longest,
    Name,
}

impl Sort {
    const ALL: [(Sort, &'static str); 5] = [
        (Sort::Recent, "Más recientes"),
        (Sort::Oldest, "Más antiguos"),
        (Sort::Largest, "Más pesados"),
        (Sort::Longest, "Más largos"),
        (Sort::Name, "Por nombre"),
    ];

    fn label(self) -> &'static str {
        Self::ALL.iter().find(|(s, _)| *s == self).map_or("", |(_, t)| t)
    }
}

/// Cómo se ven los clips; se recuerda entre sesiones en `hub_vista.txt`.
#[derive(Clone, Copy, PartialEq)]
pub struct View {
    pub group: Group,
    pub sort: Sort,
}

impl View {
    pub fn load(dir: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(dir.join("hub_vista.txt")).unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        let mut parts = text.split_whitespace();
        let group = if parts.next() == Some("juego") { Group::Game } else { Group::Date };
        let sort = parts.next().and_then(|n| n.parse::<usize>().ok()).and_then(|n| Sort::ALL.get(n)).map_or(Sort::Recent, |(s, _)| *s);
        Self { group, sort }
    }

    fn text(self) -> String {
        let n = Sort::ALL.iter().position(|(s, _)| *s == self.sort).unwrap_or(0);
        format!("{} {n}", if self.group == Group::Game { "juego" } else { "fecha" })
    }

    fn save(self, dir: &Path) {
        let _ = std::fs::write(dir.join("hub_vista.txt"), self.text());
    }
}

/// Última medianoche local.
fn midnight() -> SystemTime {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = u64::from(t.wHour) * 3600 + u64::from(t.wMinute) * 60 + u64::from(t.wSecond);
    SystemTime::now() - Duration::from_secs(today)
}

fn date_group(t: SystemTime, midnight: SystemTime) -> &'static str {
    let days = |n: u64| midnight - Duration::from_secs(n * 86_400);
    if t >= midnight {
        "Hoy"
    } else if t >= days(1) {
        "Ayer"
    } else if t >= days(6) {
        "Últimos 7 días"
    } else if t >= days(29) {
        "Últimos 30 días"
    } else {
        "Más antiguos"
    }
}

fn game_glyph(game: &str) -> &'static str {
    match game {
        "Escritorio" => ic::DESKTOP,
        library::NO_GAME => ic::FOLDER,
        _ => ic::GAME,
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn reveal(path: &Path) {
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
}

/// Pide a la bandeja que guarde un clip, igual que la opción de su menú.
fn save_clip_now() -> bool {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_COMMAND};
    /// `ID_SAVE` de la bandeja.
    const SAVE: usize = 1;
    unsafe { FindWindowW(w!("PoroTray"), PCWSTR::null()).is_ok_and(|h| PostMessageW(Some(h), WM_COMMAND, WPARAM(SAVE), LPARAM(0)).is_ok()) }
}

enum CardAction {
    Open,
    Favorite,
    Select,
    Reveal,
    Delete,
    Discord,
    Move(String),
    /// Pedir el nombre de un juego que aún no existe.
    MoveNew,
    Hover,
}

struct CardState<'a> {
    favorite: bool,
    new: bool,
    /// Juegos a los que se puede mover.
    games: &'a [String],
    selected: bool,
    /// Hay algo seleccionado: el clic marca en vez de abrir.
    selecting: bool,
}

/// Tarjeta de un clip: miniatura a sangre, duración, estrella, casilla, nombre y datos.
fn clip_card(ui: &mut egui::Ui, clip: &Clip, state: &CardState<'_>, w: f32, index: usize) -> Option<CardAction> {
    let thumb_h = w * 9.0 / 16.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, thumb_h + 62.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let mut action = None;
    // Aparición escalonada la primera vez que se ve cada tarjeta.
    let now = ui.input(|i| i.time);
    let born = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(egui::Id::new(("nacida", &clip.path)), || now));
    let appear = egui::emath::easing::cubic_out(((now - born - (index.min(10) as f64) * 0.03) / 0.3).clamp(0.0, 1.0) as f32);
    let hovered = resp.contains_pointer();
    let t = anim(ui.ctx(), (resp.id, "hover"), hovered, 0.16);
    if appear < 1.0 {
        ui.ctx().request_repaint();
    }
    let rect = rect.translate(egui::vec2(0.0, (1.0 - appear) * 14.0 - 3.0 * t));
    let mut painter = ui.painter().clone();
    painter.set_opacity(appear * ui.opacity());
    if t > 0.0 {
        let shadow = egui::Shadow { offset: [0, 8], blur: 22, spread: 0, color: Color32::from_black_alpha((110.0 * t) as u8) };
        painter.add(shadow.as_shape(rect, 14.0));
    }
    painter.rect_filled(rect, 14.0, mix(CARD, CARD_HOVER, t));

    let thumb = egui::Rect::from_min_size(rect.min, egui::vec2(w, thumb_h));
    let top = egui::CornerRadius { nw: 14, ne: 14, sw: 0, se: 0 };
    match &clip.thumb {
        Some(tex) => {
            // La miniatura se acerca un poco al pasar el ratón.
            let z = 0.035 * t;
            paint_texture(&painter, tex, thumb, top, egui::Rect::from_min_max(egui::pos2(z, z), egui::pos2(1.0 - z, 1.0 - z)));
        }
        None => {
            painter.rect_filled(thumb, top, FIELD);
            paint_icon(&painter, thumb.center(), ic::LIBRARY, 30.0, MUTED.gamma_multiply(0.6));
        }
    }
    if t > 0.0 && !state.selecting {
        painter.rect_filled(thumb, top, Color32::from_black_alpha((70.0 * t) as u8));
        painter.circle_filled(thumb.center(), 20.0 + 4.0 * t, ACCENT.gamma_multiply(t));
        paint_icon(&painter, thumb.center() + egui::vec2(1.5, 0.0), ic::PLAY, 18.0, ON_ACCENT.gamma_multiply(t));
    }
    if let Some(d) = clip.duration_us {
        let galley = painter.layout_no_wrap(library::duration_text(d), bold_font(12.0), Color32::WHITE);
        let size = galley.size() + egui::vec2(14.0, 6.0);
        let badge = egui::Rect::from_min_size(thumb.max - size - egui::vec2(10.0, 10.0), size);
        painter.rect_filled(badge, 7.0, Color32::from_black_alpha(185));
        painter.galley(badge.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }

    if state.new {
        let galley = painter.layout_no_wrap("Nuevo".to_string(), bold_font(11.5), ON_ACCENT);
        let size = galley.size() + egui::vec2(14.0, 6.0);
        let badge = egui::Rect::from_min_size(egui::pos2(thumb.min.x + 10.0, thumb.max.y - size.y - 10.0), size);
        painter.rect_filled(badge, 7.0, ACCENT);
        painter.galley(badge.center() - galley.size() / 2.0, galley, ON_ACCENT);
    }

    // Estrella y casilla: fijas si están puestas; si no, solo al pasar el ratón.
    let round = |center: egui::Pos2, name: &str| {
        let r = ui.interact(egui::Rect::from_center_size(center, egui::vec2(32.0, 32.0)), ui.id().with((name, &clip.path)), egui::Sense::click());
        let h = anim(ui.ctx(), (r.id, "h"), r.hovered(), 0.12);
        (r, h)
    };
    let star_at = egui::pos2(thumb.max.x - 24.0, thumb.min.y + 24.0);
    let (star, sh) = round(star_at, "estrella");
    if state.favorite || hovered {
        painter.circle_filled(star_at, 15.0 + 2.0 * sh, Color32::from_black_alpha((150.0 + 70.0 * sh) as u8));
        paint_icon(&painter, star_at, if state.favorite { ic::STAR_FILL } else { ic::STAR_OUT }, 15.0, if state.favorite { STAR } else { Color32::WHITE });
    }
    let check_at = egui::pos2(thumb.min.x + 24.0, thumb.min.y + 24.0);
    let (check, ch) = round(check_at, "casilla");
    if state.selected || state.selecting || hovered {
        let b = egui::Rect::from_center_size(check_at, egui::Vec2::splat(22.0 + 2.0 * ch));
        painter.rect_filled(b, 7.0, if state.selected { ACCENT } else { Color32::from_black_alpha(150) });
        painter.rect_stroke(b, 7.0, Stroke::new(1.5_f32, if state.selected { ACCENT } else { Color32::from_white_alpha(170) }), egui::StrokeKind::Inside);
        if state.selected {
            paint_icon(&painter, check_at, ic::CHECK, 13.0, ON_ACCENT);
        }
    }

    let text = painter.with_clip_rect(egui::Rect::from_min_max(egui::pos2(rect.min.x, thumb.max.y), rect.max - egui::vec2(12.0, 0.0)));
    text.text(egui::pos2(rect.min.x + 14.0, thumb.max.y + 10.0), egui::Align2::LEFT_TOP, stem(&clip.path), bold_font(14.5), TEXT);
    paint_icon(&text, egui::pos2(rect.min.x + 21.0, thumb.max.y + 42.5), game_glyph(&clip.game), 13.0, MUTED);
    text.text(
        egui::pos2(rect.min.x + 34.0, thumb.max.y + 34.0),
        egui::Align2::LEFT_TOP,
        format!("{}  ·  {}  ·  {}", display_name(&clip.game), library::ago_text(clip.modified), library::size_text(clip.size)),
        egui::FontId::proportional(12.5),
        MUTED,
    );
    let edge = if state.selected { ACCENT } else { mix(BORDER, ACCENT, t * 0.7) };
    painter.rect_stroke(rect, 14.0, Stroke::new(if state.selected { 2.0_f32 } else { 1.0 }, edge), egui::StrokeKind::Inside);

    if star.clicked() {
        action = Some(CardAction::Favorite);
    } else if check.clicked() {
        action = Some(CardAction::Select);
    } else if resp.clicked() {
        let ctrl = ui.input(|i| i.modifiers.command);
        action = Some(if state.selecting || ctrl { CardAction::Select } else { CardAction::Open });
    } else if hovered {
        action = Some(CardAction::Hover);
    }
    resp.context_menu(|ui| {
        ui.set_min_width(190.0);
        let mut item = |ui: &mut egui::Ui, text: &str, a: CardAction| {
            if ui.button(text).clicked() {
                action = Some(a);
                ui.close();
            }
        };
        item(ui, "Abrir en el editor", CardAction::Open);
        item(ui, if state.favorite { "Quitar de favoritos" } else { "Añadir a favoritos" }, CardAction::Favorite);
        item(ui, if state.selected { "Quitar de la selección" } else { "Seleccionar" }, CardAction::Select);
        item(ui, "Copiar para Discord  (Ctrl+C)", CardAction::Discord);
        item(ui, "Mostrar en la carpeta", CardAction::Reveal);
        let mut move_to = None;
        ui.menu_button("Mover a otro juego", |ui| move_to = move_menu(ui, state.games, Some(&clip.game)));
        ui.separator();
        item(ui, "Eliminar…", CardAction::Delete);
        if let Some(to) = move_to {
            action = Some(to.map_or(CardAction::MoveNew, CardAction::Move));
        }
    });
    action
}

/// Lista de juegos a los que mover. `Some(None)` es «uno nuevo».
fn move_menu(ui: &mut egui::Ui, games: &[String], current: Option<&str>) -> Option<Option<String>> {
    let mut out = None;
    ui.set_min_width(190.0);
    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
        for g in games.iter().filter(|g| Some(g.as_str()) != current) {
            if ui.button(display_name(g)).clicked() {
                out = Some(Some(g.clone()));
                ui.close();
            }
        }
    });
    ui.separator();
    if ui.button("Otro juego…").clicked() {
        out = Some(None);
        ui.close();
    }
    out
}

/// Fila de la barra lateral: icono, texto y, si hace falta, un número a la derecha.
fn nav_row(ui: &mut egui::Ui, glyph: &str, text: &str, count: Option<usize>, highlight: bool, selected: bool) -> bool {
    nav_item(ui, glyph, None, text, count, highlight, selected).clicked()
}

fn nav_item(ui: &mut egui::Ui, glyph: &str, cover: Option<&egui::TextureHandle>, text: &str, count: Option<usize>, highlight: bool, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.0), egui::Sense::click());
    let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let sel = anim(ui.ctx(), (resp.id, "sel"), selected, 0.2);
    let p = ui.painter();
    p.rect_filled(rect, 10.0, mix(mix(RAIL, CARD, hover), SELECTED, sel));
    if sel > 0.0 {
        let bar = egui::Rect::from_center_size(rect.left_center() + egui::vec2(3.0, 0.0), egui::vec2(3.0, 18.0 * sel));
        p.rect_filled(bar, 2.0, ACCENT);
    }
    let at = rect.left_center() + egui::vec2(22.0, 0.0);
    match cover {
        Some(tex) => paint_cover(p, tex, egui::Rect::from_center_size(at, egui::Vec2::splat(26.0)), 7.0),
        None => paint_icon(p, at, glyph, 16.0, mix(MUTED, ACCENT, sel.max(hover * 0.6))),
    }
    p.with_clip_rect(rect.with_max_x(rect.max.x - 42.0)).text(
        rect.left_center() + egui::vec2(42.0, 0.0),
        egui::Align2::LEFT_CENTER,
        text,
        if selected { bold_font(14.0) } else { egui::FontId::proportional(14.0) },
        mix(mix(MUTED, TEXT, 0.7), Color32::WHITE, sel),
    );
    if let Some(n) = count {
        let at = rect.right_center() - egui::vec2(20.0, 0.0);
        if highlight {
            p.circle_filled(at, 10.0, ACCENT);
        }
        p.text(at, egui::Align2::CENTER_CENTER, n.to_string(), bold_font(11.5), if highlight { ON_ACCENT } else { MUTED });
    }
    resp
}

fn paint_cover(p: &egui::Painter, tex: &egui::TextureHandle, rect: egui::Rect, radius: f32) {
    p.rect_filled(rect, radius, FIELD);
    paint_texture(p, tex, rect, radius, covers::fill_uv(tex, rect));
}

/// Lo que se puede hacer con la carátula de un juego.
enum CoverAction {
    Choose,
    Again,
}

fn cover_menu(resp: &egui::Response, game: &str, out: &mut Option<(String, CoverAction)>) {
    resp.context_menu(|ui| {
        ui.set_min_width(190.0);
        if ui.button("Elegir carátula…").clicked() {
            *out = Some((game.to_string(), CoverAction::Choose));
            ui.close();
        }
        if ui.button("Buscarla otra vez").clicked() {
            *out = Some((game.to_string(), CoverAction::Again));
            ui.close();
        }
    });
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(12.0);
    ui.label(bold(text, 11.5).color(MUTED));
    ui.add_space(2.0);
}

/// Dibuja un dato grande con su descripción debajo.
fn stat(p: &egui::Painter, at: egui::Pos2, value: &str, label: &str) {
    p.text(at, egui::Align2::LEFT_TOP, value, bold_font(22.0), Color32::WHITE);
    p.text(at + egui::vec2(0.0, 30.0), egui::Align2::LEFT_TOP, label, egui::FontId::proportional(12.5), mix(MUTED, TEXT, 0.4));
}

impl App {
    pub fn sidebar(&mut self, ctx: &egui::Context) {
        let games = self.lib.games();
        let used = self.lib.total_size();
        let mut go: Option<(Page, Option<String>)> = None;
        let (mut start, mut folder, mut settings) = (false, false, false);
        let mut cover_action = None;
        let here = if self.page == Page::Detail { self.back_to } else { self.page };
        egui::SidePanel::left("lateral")
            .exact_width(236.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(RAIL).inner_margin(egui::Margin::same(14)))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    let (logo, r) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                    let size = 36.0 + 4.0 * anim(ctx, "logo-hover", r.hovered(), 0.18);
                    paint_logo(ui.painter(), &self.logo, egui::Rect::from_center_size(logo.center(), egui::Vec2::splat(size)));
                    if r.on_hover_text("Personaliza tu poro").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        go = Some((Page::Look, None));
                    }
                    ui.label(bold("Poro", 21.0).color(Color32::WHITE));
                    ui.label(RichText::new(env!("CARGO_PKG_VERSION")).size(12.0).color(MUTED));
                });
                ui.add_space(8.0);
                egui::Frame::new().fill(CARD).corner_radius(12.0).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let on = self.status.tray_running;
                        let (dot, _) = ui.allocate_exact_size(egui::vec2(12.0, 26.0), egui::Sense::hover());
                        let color = if on { GOOD } else { DANGER };
                        ui.painter().circle_filled(dot.center(), 7.0, color.gamma_multiply(0.22));
                        ui.painter().circle_filled(dot.center(), 4.0, color);
                        ui.label(bold(if on { "Grabando" } else { "Sin grabar" }, 13.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if on {
                                pill(ui, &self.status.hotkey, ACCENT, FIELD).on_hover_text("Atajo para guardar un clip");
                            } else if ui.button("Iniciar").on_hover_text("Arranca Poro en la bandeja").clicked() {
                                start = true;
                            }
                        });
                    });
                });
                ui.add_space(8.0);
                let all = here == Page::Library && self.game_filter.is_none();
                if nav_row(ui, ic::GRID, "Biblioteca", Some(self.lib.clips.len()), false, all) {
                    go = Some((Page::Library, None));
                }
                if nav_row(ui, ic::STAR_OUT, "Favoritos", Some(self.lib.favorite_count()), false, here == Page::Favorites) {
                    go = Some((Page::Favorites, None));
                }
                let doubts = self.status.doubts;
                if nav_row(ui, ic::MIC, "Tu voz", (doubts > 0).then_some(doubts), true, here == Page::Voice) {
                    go = Some((Page::Voice, None));
                }
                if nav_row(ui, ic::PALETTE, "Tu poro", None, false, here == Page::Look) {
                    go = Some((Page::Look, None));
                }
                section_label(ui, "JUEGOS");
                egui::ScrollArea::vertical().max_height((ui.available_height() - 158.0).max(60.0)).auto_shrink([false, false]).show(ui, |ui| {
                    for (g, n) in &games {
                        let selected = here == Page::Library && self.game_filter.as_deref() == Some(g.as_str());
                        let cover = self.covers.get(g);
                        let row = nav_item(ui, game_glyph(g), cover.as_ref(), display_name(g), Some(*n), false, selected);
                        if row.clicked() {
                            go = Some((Page::Library, Some(g.clone())));
                        }
                        cover_menu(&row, g, &mut cover_action);
                    }
                    if games.is_empty() {
                        ui.label(RichText::new("Aún no hay clips").size(12.5).color(MUTED));
                    }
                });
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if nav_row(ui, ic::SETTINGS, "Ajustes", None, false, false) {
                        settings = true;
                    }
                    if nav_row(ui, ic::FOLDER, "Carpeta de clips", None, false, false) {
                        folder = true;
                    }
                    ui.add_space(6.0);
                    let free = self.status.disk_free;
                    let text = free.map_or_else(
                        || format!("{} usados", library::size_text(used)),
                        |f| format!("{} usados · {} libres", library::size_text(used), library::size_text(f)),
                    );
                    ui.label(RichText::new(text).size(12.0).color(MUTED));
                    let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.0), egui::Sense::hover());
                    ui.painter().rect_filled(bar, 2.5, FIELD);
                    let frac = free.map_or(0.0, |f| used as f32 / (used + f).max(1) as f32);
                    ui.painter().rect_filled(bar.with_max_x(bar.min.x + (bar.width() * frac).max(5.0)), 2.5, ACCENT);
                    ui.add_space(2.0);
                });
            });
        self.apply_cover(cover_action);
        if let Some((page, game)) = go {
            if self.page == Page::Detail {
                self.back();
            }
            self.go_to(page);
            self.game_filter = game;
        }
        if start {
            self.start_tray();
            self.status.tray_running = true;
        }
        if folder {
            let _ = std::fs::create_dir_all(self.lib.root());
            let _ = std::process::Command::new("explorer").arg(self.lib.root()).spawn();
        }
        if settings {
            self.open_settings();
        }
    }

    fn apply_cover(&mut self, action: Option<(String, CoverAction)>) {
        match action {
            Some((game, CoverAction::Again)) => self.covers.search_again(&game),
            Some((game, CoverAction::Choose)) => {
                let picked = rfd::FileDialog::new().set_title("Elegir carátula").add_filter("Imágenes", &["jpg", "jpeg", "png", "webp", "bmp"]).pick_file();
                if let Some(image) = picked {
                    self.covers.use_image(&game, image);
                }
            }
            None => {}
        }
    }

    /// Índices de los clips que pasan el filtro de la página, ya ordenados.
    fn visible_clips(&self) -> Vec<usize> {
        let needle = self.search.trim().to_lowercase();
        let clips = &self.lib.clips;
        let mut out: Vec<usize> = (0..clips.len())
            .filter(|&i| {
                let c = &clips[i];
                (self.back_or_page() != Page::Favorites || self.lib.is_favorite(&c.path))
                    && self.game_filter.as_ref().is_none_or(|g| *g == c.game)
                    && (needle.is_empty() || stem(&c.path).to_lowercase().contains(&needle) || display_name(&c.game).to_lowercase().contains(&needle))
            })
            .collect();
        // La biblioteca ya viene de más reciente a más antiguo.
        match self.layout.sort {
            Sort::Recent => {}
            Sort::Oldest => out.reverse(),
            Sort::Largest => out.sort_by_key(|&i| std::cmp::Reverse(clips[i].size)),
            Sort::Longest => out.sort_by_key(|&i| std::cmp::Reverse(clips[i].duration_us)),
            Sort::Name => out.sort_by_cached_key(|&i| stem(&clips[i].path).to_lowercase()),
        }
        out
    }

    fn back_or_page(&self) -> Page {
        if self.page == Page::Detail {
            self.back_to
        } else {
            self.page
        }
    }

    /// Clips anterior y siguiente al dado, en el mismo orden en que se ven en la biblioteca.
    pub fn neighbours(&self, path: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
        let list: Vec<usize> = self.grouped(&self.visible_clips()).into_iter().flat_map(|(_, _, v)| v).collect();
        let Some(at) = list.iter().position(|&i| self.lib.clips[i].path == path) else { return (None, None) };
        let get = |i: usize| list.get(i).map(|&i| self.lib.clips[i].path.clone());
        (at.checked_sub(1).and_then(get), get(at + 1))
    }

    /// Reparte los clips en grupos con título. Ordenar por peso, duración o nombre deshace las fechas.
    fn grouped(&self, visible: &[usize]) -> Vec<(String, &'static str, Vec<usize>)> {
        let by_date = self.layout.group == Group::Date;
        if by_date && !matches!(self.layout.sort, Sort::Recent | Sort::Oldest) {
            return vec![(self.layout.sort.label().to_string(), ic::GRID, visible.to_vec())];
        }
        let midnight = midnight();
        let mut groups: Vec<(String, &'static str, Vec<usize>)> = Vec::new();
        for &i in visible {
            let c = &self.lib.clips[i];
            let (name, glyph) = if by_date { (date_group(c.modified, midnight), ic::CLOCK) } else { (c.game.as_str(), game_glyph(&c.game)) };
            match groups.iter_mut().find(|(n, _, _)| n == name) {
                Some((_, _, v)) => v.push(i),
                None => groups.push((name.to_string(), glyph, vec![i])),
            }
        }
        groups
    }

    /// Cabecera con el poro: qué hace Poro ahora mismo y las dos acciones más útiles.
    fn hero(&mut self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width() - 14.0, 164.0), egui::Sense::hover());
        let p = ui.painter().clone();
        paint_texture(&p, &self.hero, rect, 18.0, FULL_UV);
        // El poro se asoma por el borde de abajo y sube un poco al acercar el ratón.
        let up = anim(ui.ctx(), "poro-asomado", ui.rect_contains_pointer(rect), 0.35);
        // Con un sombrero alto se encoge lo justo para que quepa entero.
        let size = self.peek.size_vec2() * (0.4_f32).min(160.0 / self.peek.size_vec2().y);
        let sink = 18.0 * (1.0 - up) * ((rect.height() - size.y) / 18.0).clamp(0.3, 1.0);
        let poro = egui::Rect::from_min_size(egui::pos2(rect.max.x - size.x - 34.0, rect.max.y - size.y + sink), size);
        p.with_clip_rect(rect.intersect(p.clip_rect())).image(self.peek.id(), poro, FULL_UV, Color32::WHITE);

        if ui.interact(poro.intersect(rect), ui.id().with("vestir-poro"), egui::Sense::click()).on_hover_text("Personaliza tu poro").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.go_to(Page::Look);
        }

        let on = self.status.tray_running;
        let x = rect.min.x + 28.0;
        p.text(egui::pos2(x, rect.min.y + 22.0), egui::Align2::LEFT_TOP, if on { "Listo para clipear" } else { "Poro no está grabando" }, bold_font(26.0), Color32::WHITE);
        let text = if on {
            let voice = self.status.voice.as_ref().map_or_else(String::new, |_| " o di tu frase".to_string());
            format!("Pulsa {}{voice} y se guardan los últimos {} s.", self.status.hotkey, self.status.clip_seconds)
        } else {
            "Inícialo para que recuerde lo que pasa en pantalla.".to_string()
        };
        p.text(egui::pos2(x, rect.min.y + 60.0), egui::Align2::LEFT_TOP, text, egui::FontId::proportional(14.5), mix(TEXT, ACCENT, 0.3));
        let buttons = egui::Rect::from_min_size(egui::pos2(x, rect.max.y - 58.0), egui::vec2(380.0, 36.0));
        // Hija suelta: no mueve el cursor, que ya está debajo de la cabecera.
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::left_to_right(egui::Align::Center)));
        {
            let ui = &mut row;
            if on {
                if action_button(ui, ic::SAVE, "Guardar clip ahora", 186.0, Kind::Primary).clicked() && !save_clip_now() {
                    self.toast("No se pudo avisar a Poro para guardar el clip", true);
                }
            } else if action_button(ui, ic::PLAY, "Iniciar Poro", 150.0, Kind::Primary).clicked() {
                self.start_tray();
                self.status.tray_running = true;
            }
            if action_button(ui, ic::MIC, "Practicar mi frase", 180.0, Kind::Normal).clicked() {
                self.go_to(Page::Voice);
                self.voice_page().start_practice();
            }
        }
        // Los datos solo si caben entre los botones y el poro.
        if poro.min.x - x > 720.0 {
            let week = midnight() - Duration::from_secs(6 * 86_400);
            let recent = self.lib.clips.iter().filter(|c| c.modified >= week).count();
            let minutes = self.lib.clips.iter().filter_map(|c| c.duration_us).sum::<u64>() / 60_000_000;
            let y = rect.center().y - 24.0;
            stat(&p, egui::pos2(poro.min.x - 290.0, y), &recent.to_string(), "clips en 7 días");
            stat(&p, egui::pos2(poro.min.x - 150.0, y), &format!("{minutes} min"), "guardados en total");
        }
    }

    pub fn library_page(&mut self, ctx: &egui::Context) {
        let mut action: Option<(PathBuf, CardAction)> = None;
        let mut import = false;
        let mut cover_action = None;
        let title = match (&self.page, &self.game_filter) {
            (Page::Favorites, _) => "Favoritos".to_string(),
            (_, Some(g)) => display_name(g).to_string(),
            _ => "Tus clips".to_string(),
        };
        let fade = self.fade;
        let visible = self.visible_clips();
        let games = self.move_targets();
        let mut hovered = None;
        let show_hero = self.page == Page::Library && self.game_filter.is_none() && self.search.trim().is_empty();

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 26, right: 12, top: 0, bottom: 0 })).show(ctx, |ui| {
            ui.set_opacity(fade);
            egui::ScrollArea::vertical().id_salt((&title, "clips")).auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(20.0 + (1.0 - fade) * 10.0);
                if show_hero {
                    self.hero(ui);
                    ui.add_space(18.0);
                }
                if self.lib.clips.is_empty() {
                    onboarding(ui, &self.status);
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label(bold(&title, 24.0).color(Color32::WHITE));
                    ui.label(RichText::new(visible.len().to_string()).size(15.0).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        if icon_button(ui, ic::OPEN, TEXT, "Abrir un archivo MP4").clicked() {
                            import = true;
                        }
                        let before = self.layout;
                        egui::ComboBox::from_id_salt("orden").selected_text(self.layout.sort.label()).width(130.0).show_ui(ui, |ui| {
                            for (s, text) in Sort::ALL {
                                ui.selectable_value(&mut self.layout.sort, s, text);
                            }
                        });
                        segmented(ui, &mut self.layout.group, &[(Group::Date, "Fecha"), (Group::Game, "Juego")]);
                        if self.layout != before {
                            self.layout.save(&self.exe_dir);
                        }
                        let field = egui::TextEdit::singleline(&mut self.search).hint_text("Buscar (Ctrl+F)").desired_width(200.0).margin(egui::vec2(12.0, 9.0));
                        let r = ui.add(field);
                        if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
                            r.request_focus();
                        }
                    });
                });
                ui.add_space(8.0);
                if visible.is_empty() {
                    empty_state(ui, self.page == Page::Favorites);
                    return;
                }
                let gap = 16.0;
                let avail = ui.available_width() - 14.0;
                let cols = (((avail + gap) / (280.0 + gap)).floor() as usize).max(1);
                let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).min(460.0);
                let mut n = 0;
                for (name, glyph, idxs) in self.grouped(&visible) {
                    // Por juego, cada grupo lleva su carátula; dentro de un juego ya se sabe cuál es.
                    if self.layout.group == Group::Game {
                        let cover = self.covers.get(&name);
                        let bytes = idxs.iter().map(|&i| self.lib.clips[i].size).sum();
                        let head = game_header(ui, &name, cover.as_ref(), idxs.len(), bytes);
                        cover_menu(&head, &name, &mut cover_action);
                        if head.clicked() {
                            self.game_filter = Some(name.clone());
                        }
                        ui.add_space(6.0);
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(icon(glyph, 15.0, ACCENT));
                            ui.label(bold(name, 15.5));
                            ui.label(RichText::new(idxs.len().to_string()).size(13.0).color(MUTED));
                        });
                        ui.add_space(4.0);
                    }
                    for row in idxs.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &i in row {
                                let c = &self.lib.clips[i];
                                n += 1;
                                let state = CardState { new: self.lib.is_new(&c.path), games: &games, favorite: self.lib.is_favorite(&c.path), selected: self.selection.contains(&c.path), selecting: !self.selection.is_empty() };
                                match clip_card(ui, c, &state, w, n) {
                                    Some(CardAction::Hover) => hovered = Some(c.path.clone()),
                                    Some(a) => action = Some((c.path.clone(), a)),
                                    None => {}
                                }
                            }
                        });
                        ui.add_space(gap - 6.0);
                    }
                    ui.add_space(14.0);
                }
                // Hueco para que la barra de selección no tape la última fila.
                ui.add_space(if self.selection.is_empty() { 10.0 } else { 80.0 });
            });
        });

        self.hovered_clip = hovered;
        if ctx.memory(|m| m.focused().is_none()) && self.pending_delete.is_empty() && self.pending_move.is_none() {
            // Ctrl+C copia el clip marcado o, sin selección, el que está bajo el ratón.
            if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                let target = match self.selection.len() {
                    0 => self.hovered_clip.clone(),
                    1 => self.selection.iter().next().cloned(),
                    _ => {
                        self.toast("Para Discord, marca un solo clip", true);
                        None
                    }
                };
                if let Some(p) = target {
                    self.share_to_discord(&p, ctx);
                }
            }
            if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) {
                self.selection = visible.iter().map(|&i| self.lib.clips[i].path.clone()).collect();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.selection.clear();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Delete)) {
                self.pending_delete = self.selection.iter().cloned().collect();
            }
        }
        match action {
            Some((p, CardAction::Open)) => self.open(&p, ctx),
            Some((p, CardAction::Favorite)) => self.lib.toggle_favorite(&p),
            Some((p, CardAction::Reveal)) => reveal(&p),
            Some((p, CardAction::Delete)) => self.pending_delete = vec![p],
            Some((p, CardAction::Discord)) => self.share_to_discord(&p, ctx),
            Some((p, CardAction::Move(game))) => self.move_clips(&[p], &game),
            Some((p, CardAction::MoveNew)) => self.pending_move = Some((vec![p], String::new())),
            // Un segundo clic quita la marca.
            Some((p, CardAction::Select)) if self.selection.remove(&p) => {}
            Some((p, CardAction::Select)) => {
                self.selection.insert(p);
            }
            Some((_, CardAction::Hover)) | None => {}
        }
        self.apply_cover(cover_action);
        self.selection_bar(ctx);
        if import {
            self.open_dialog(ctx);
        }
    }

    /// Barra flotante con lo que se puede hacer con los clips seleccionados.
    fn selection_bar(&mut self, ctx: &egui::Context) {
        // Si un clip desaparece (se borró fuera), deja de estar seleccionado.
        let existing: HashSet<&PathBuf> = self.lib.clips.iter().map(|c| &c.path).collect();
        self.selection.retain(|p| existing.contains(p));
        if self.selection.is_empty() {
            return;
        }
        let bytes: u64 = self.lib.clips.iter().filter(|c| self.selection.contains(&c.path)).map(|c| c.size).sum();
        let n = self.selection.len();
        let games = self.move_targets();
        let mut move_to = None;
        egui::Area::new("seleccion".into()).anchor(egui::Align2::CENTER_BOTTOM, [118.0, -20.0]).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::new()
                .fill(SELECTED)
                .stroke(Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.4)))
                .corner_radius(16.0)
                .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(140) })
                .inner_margin(egui::Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(bold(if n == 1 { "1 clip".to_string() } else { format!("{n} clips") }, 14.5).color(Color32::WHITE));
                        ui.label(RichText::new(library::size_text(bytes)).size(13.0).color(MUTED));
                        ui.add_space(10.0);
                        if action_button(ui, ic::STAR_OUT, "A favoritos", 130.0, Kind::Normal).clicked() {
                            for p in std::mem::take(&mut self.selection) {
                                if !self.lib.is_favorite(&p) {
                                    self.lib.toggle_favorite(&p);
                                }
                            }
                        }
                        ui.menu_button("Mover a…", |ui| move_to = move_menu(ui, &games, None));
                        if action_button(ui, ic::DELETE, "Eliminar", 116.0, Kind::Danger).clicked() {
                            self.pending_delete = self.selection.iter().cloned().collect();
                        }
                        if icon_button(ui, ic::CLOSE, TEXT, "Cancelar (Esc)").clicked() {
                            self.selection.clear();
                        }
                    });
                });
        });
        if let Some(to) = move_to {
            let paths: Vec<PathBuf> = self.selection.iter().cloned().collect();
            match to {
                Some(game) => self.move_clips(&paths, &game),
                None => self.pending_move = Some((paths, String::new())),
            }
        }
    }

    /// Juegos a los que se puede mover un clip: los que ya tienen clips y siempre el escritorio.
    fn move_targets(&self) -> Vec<String> {
        let mut games: Vec<String> = self.lib.games().into_iter().map(|(g, _)| g).filter(|g| g != library::NO_GAME).collect();
        if !games.iter().any(|g| g == "Escritorio") {
            games.push("Escritorio".into());
        }
        games
    }

    fn move_clips(&mut self, paths: &[PathBuf], game: &str) {
        let (mut moved, mut error) = (0, None);
        for p in paths {
            match self.lib.move_to_game(p, game) {
                Ok(_) => {
                    moved += 1;
                    self.selection.remove(p);
                }
                Err(e) => error = Some(e),
            }
        }
        self.lib.rescan();
        // Si el juego que se estaba viendo se queda vacío, se vuelve a la biblioteca.
        if self.game_filter.as_ref().is_some_and(|f| !self.lib.clips.iter().any(|c| c.game == *f)) {
            self.game_filter = None;
        }
        match error {
            Some(e) => self.toast(&format!("No se pudo mover: {e}"), true),
            None => {
                let what = if moved == 1 { "Clip movido".to_string() } else { format!("{moved} clips movidos") };
                self.toast(&format!("{what} a {}", display_name(game)), false);
            }
        }
    }

    /// Pide el nombre de un juego que todavía no tiene clips.
    pub fn move_dialog(&mut self, ctx: &egui::Context) {
        let Some((_, name)) = &mut self.pending_move else { return };
        let (mut accept, mut close) = (false, false);
        let modal = egui::Modal::new("mover".into()).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(bold("Mover a otro juego", 19.0).color(Color32::WHITE));
            ui.add_space(4.0);
            let field = ui.add(egui::TextEdit::singleline(name).hint_text("Nombre del juego").desired_width(f32::INFINITY).margin(egui::vec2(10.0, 8.0)));
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if !field.has_focus() && !enter {
                field.request_focus();
            }
            ui.add_space(14.0);
            let valid = library::game_folder(name).is_some();
            ui.horizontal(|ui| {
                if action_button(ui, ic::FOLDER, "Mover", 186.0, Kind::Primary).clicked() || enter {
                    accept = valid;
                }
                if action_button(ui, "", "Cancelar", 186.0, Kind::Normal).clicked() {
                    close = true;
                }
            });
        });
        if accept {
            if let Some((paths, name)) = self.pending_move.take() {
                self.move_clips(&paths, name.trim());
            }
        } else if close || modal.should_close() {
            self.pending_move = None;
        }
    }

    /// Pregunta antes de mandar clips a la papelera. Los favoritos se quedan siempre.
    pub fn delete_dialog(&mut self, ctx: &egui::Context) {
        if self.pending_delete.is_empty() {
            return;
        }
        let (kept, going): (Vec<PathBuf>, Vec<PathBuf>) = self.pending_delete.iter().cloned().partition(|p| self.lib.is_favorite(p));
        let mut close = false;
        let modal = egui::Modal::new("borrar".into()).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(380.0);
            let title = match going.len() {
                0 => "No se puede eliminar".to_string(),
                1 => "¿Eliminar este clip?".to_string(),
                n => format!("¿Eliminar {n} clips?"),
            };
            ui.label(bold(title, 19.0).color(Color32::WHITE));
            ui.add_space(4.0);
            if !going.is_empty() {
                ui.label(RichText::new("Van a la papelera de reciclaje: los puedes recuperar desde ahí.").color(MUTED));
            }
            if !kept.is_empty() {
                let text = if kept.len() == 1 { "1 es favorito y se queda; quítale antes la estrella.".to_string() } else { format!("{} son favoritos y se quedan; quítales antes la estrella.", kept.len()) };
                ui.label(RichText::new(text).color(STAR));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if !going.is_empty() && action_button(ui, ic::DELETE, "Eliminar", 186.0, Kind::Danger).clicked() {
                    // El reproductor tiene el archivo abierto: hay que soltarlo antes.
                    let editing = self.page == Page::Detail && self.loaded.as_ref().is_some_and(|l| going.contains(&l.path));
                    if editing {
                        self.back();
                    }
                    let mut failed = 0;
                    for p in &going {
                        if library::recycle(p) {
                            let _ = std::fs::remove_file(clipmachine_voice::custom::trigger_sidecar(p));
                            self.selection.remove(p);
                        } else {
                            failed += 1;
                        }
                    }
                    self.lib.rescan();
                    if failed > 0 {
                        self.toast(&format!("{failed} clips no se pudieron mandar a la papelera"), true);
                    } else {
                        self.toast(&if going.len() == 1 { "Clip en la papelera".to_string() } else { format!("{} clips en la papelera", going.len()) }, false);
                    }
                    close = true;
                }
                if action_button(ui, "", if going.is_empty() { "Entendido" } else { "Cancelar" }, 186.0, Kind::Normal).clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.pending_delete.clear();
        }
    }

    pub fn toast(&mut self, text: &str, error: bool) {
        self.toast = Some((text.to_string(), error, std::time::Instant::now()));
    }

    /// Aviso breve abajo a la derecha que se va solo.
    pub fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((text, error, since)) = &self.toast else { return };
        let age = since.elapsed().as_secs_f32();
        if age > 4.0 {
            self.toast = None;
            return;
        }
        let alpha = (age / 0.18).min(1.0) * ((4.0 - age) / 0.4).min(1.0);
        egui::Area::new("aviso".into()).anchor(egui::Align2::RIGHT_BOTTOM, [-22.0, -22.0 + 12.0 * (1.0 - alpha)]).order(egui::Order::Tooltip).interactable(false).show(ctx, |ui| {
            ui.set_opacity(alpha);
            let color = if *error { DANGER } else { GOOD };
            egui::Frame::new().fill(CARD_HOVER).stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.5))).corner_radius(12.0).inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(icon(if *error { ic::INFO } else { ic::CHECK }, 15.0, color));
                    ui.add(egui::Label::new(RichText::new(text).color(TEXT)).wrap_mode(egui::TextWrapMode::Extend));
                });
            });
        });
        ctx.request_repaint_after(Duration::from_millis(if alpha < 1.0 { 16 } else { 100 }));
    }
}

/// Cabecera de un juego: carátula vertical, nombre y cuánto hay guardado.
fn game_header(ui: &mut egui::Ui, game: &str, cover: Option<&egui::TextureHandle>, clips: usize, bytes: u64) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(420.0), 88.0), egui::Sense::click());
    let t = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.16);
    let p = ui.painter();
    let art = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 2.0), egui::vec2(60.0, 84.0));
    match cover {
        Some(tex) => paint_cover(p, tex, art, 10.0),
        None => {
            p.rect_filled(art, 10.0, CARD);
            paint_icon(p, art.center(), game_glyph(game), 24.0, MUTED);
        }
    }
    p.rect_stroke(art, 10.0, Stroke::new(1.0_f32, mix(BORDER, ACCENT, t)), egui::StrokeKind::Inside);
    p.text(rect.min + egui::vec2(76.0, 20.0), egui::Align2::LEFT_TOP, display_name(game), bold_font(20.0), mix(TEXT, ACCENT, t));
    let text = format!("{clips} {}  ·  {}", if clips == 1 { "clip" } else { "clips" }, library::size_text(bytes));
    p.text(rect.min + egui::vec2(76.0, 50.0), egui::Align2::LEFT_TOP, text, egui::FontId::proportional(13.0), MUTED);
    resp
}

pub fn dialog_frame() -> egui::Frame {
    egui::Frame::new().fill(CARD).stroke(Stroke::new(1.0_f32, BORDER)).corner_radius(18.0).inner_margin(egui::Margin::same(24))
}

fn empty_state(ui: &mut egui::Ui, favorites: bool) {
    ui.add_space(80.0);
    ui.vertical_centered(|ui| {
        ui.label(icon(if favorites { ic::STAR_OUT } else { ic::SEARCH }, 44.0, MUTED.gamma_multiply(0.6)));
        ui.add_space(6.0);
        ui.label(bold(if favorites { "Aún no tienes favoritos" } else { "Ningún clip coincide" }, 18.0));
        let hint = if favorites { "Pulsa la estrella de un clip para guardarlo aquí. Los favoritos nunca se borran solos." } else { "Prueba con otro nombre o con el juego." };
        ui.label(RichText::new(hint).color(MUTED));
    });
}

/// Sin clips todavía: tres pasos en vez de una pantalla en blanco.
fn onboarding(ui: &mut egui::Ui, status: &Status) {
    ui.add_space(10.0);
    ui.label(bold("Tu primer clip, en tres pasos", 22.0).color(Color32::WHITE));
    ui.add_space(10.0);
    let voice = status.voice.as_ref().map_or_else(String::new, |p| format!(" o di «{p}»"));
    let steps = [
        (ic::GAME, "1. Abre un juego", "Poro lo detecta solo y empieza a recordar los últimos segundos.".to_string()),
        (ic::KEYBOARD, "2. Guarda el clip", format!("Pulsa {}{voice} y se guardan los últimos {} s.", status.hotkey, status.clip_seconds)),
        (ic::LIBRARY, "3. Míralo aquí", "Aparece en la biblioteca, listo para recortar y compartir.".to_string()),
    ];
    let gap = 16.0;
    let w = ((ui.available_width() - 14.0 - 2.0 * gap) / 3.0).clamp(200.0, 440.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (glyph, title, text) in steps {
            egui::Frame::new().fill(CARD).stroke(Stroke::new(1.0_f32, BORDER)).corner_radius(14.0).inner_margin(egui::Margin::same(20)).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(w - 40.0);
                    ui.set_min_height(150.0);
                    ui.label(icon(glyph, 34.0, ACCENT));
                    ui.add_space(10.0);
                    ui.label(bold(title, 17.0).color(Color32::WHITE));
                    ui.label(RichText::new(text).size(13.5).color(MUTED));
                });
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_fall_in_their_group() {
        let midnight = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let hours = |h: u64| midnight - Duration::from_secs(h * 3600);
        assert_eq!(date_group(midnight + Duration::from_secs(60), midnight), "Hoy");
        assert_eq!(date_group(hours(1), midnight), "Ayer");
        assert_eq!(date_group(hours(30), midnight), "Últimos 7 días");
        assert_eq!(date_group(hours(24 * 10), midnight), "Últimos 30 días");
        assert_eq!(date_group(hours(24 * 90), midnight), "Más antiguos");
    }

    #[test]
    fn view_survives_a_round_trip() {
        for group in [Group::Date, Group::Game] {
            for (sort, _) in Sort::ALL {
                let v = View { group, sort };
                assert!(View::parse(&v.text()) == v);
            }
        }
        assert!(View::parse("basura 99") == View { group: Group::Date, sort: Sort::Recent });
    }
}
