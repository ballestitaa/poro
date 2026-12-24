//! Dibujos de los sombreros, la ropa y las pinturas. Las coordenadas son las de
//! `assets/poro_asomado.png` (386x366; por encima de la cabeza, `y` negativa) y los trazados
//! usan la notación de SVG con las órdenes M, L, Q, C y Z en absoluto.

use tiny_skia::{FillRule, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

use crate::{Face, FacePaint, Hat, Look, Outfit, Pattern, Rgb};

const WHITE: Rgb = [245, 249, 252];
const GOLD: Rgb = [250, 196, 62];
const INK: Rgb = [38, 42, 54];
const RED: Rgb = [214, 48, 56];

/// Cuerpo por debajo del bigote: lo que cubre la ropa.
const BODY: &str = "M0,302 C20,294 40,284 57,279 Q82,288 107,276 L95,295 Q130,302 155,281 L150,296 Q178,294 192,266 \
    Q207,294 235,296 L230,281 Q255,302 290,295 L278,276 Q303,288 328,279 C345,284 365,294 386,302 L386,366 L0,366 Z";

pub struct Pen<'a> {
    canvas: &'a mut Pixmap,
    t: Transform,
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t) as u8)
}

fn dark(c: Rgb, t: f32) -> Rgb {
    mix(c, [18, 20, 38], t)
}

fn light(c: Rgb, t: f32) -> Rgb {
    mix(c, [255, 255, 255], t)
}

/// Lee un trazado con las órdenes M, L, Q, C y Z.
fn path(d: &str) -> Path {
    let mut b = PathBuilder::new();
    let spaced: String = d.chars().flat_map(|c| if c.is_ascii_alphabetic() { vec![' ', c, ' '] } else if c == ',' { vec![' '] } else { vec![c] }).collect();
    let mut op = "";
    let mut n: Vec<f32> = vec![];
    for token in spaced.split_whitespace() {
        match token.parse::<f32>() {
            Ok(v) => n.push(v),
            Err(_) => op = token,
        }
        match (op, n.as_slice()) {
            ("M", &[x, y]) => b.move_to(x, y),
            ("L", &[x, y]) => b.line_to(x, y),
            ("Q", &[a, c, x, y]) => b.quad_to(a, c, x, y),
            ("C", &[a, c, d, e, x, y]) => b.cubic_to(a, c, d, e, x, y),
            ("Z", _) => b.close(),
            _ => continue,
        }
        n.clear();
    }
    b.finish().expect("trazado válido")
}

fn circle(x: f32, y: f32, r: f32) -> Path {
    PathBuilder::from_circle(x, y, r).expect("círculo")
}

fn oval(x: f32, y: f32, rx: f32, ry: f32) -> Path {
    PathBuilder::from_oval(tiny_skia::Rect::from_xywh(x - rx, y - ry, rx * 2.0, ry * 2.0).expect("óvalo")).expect("óvalo")
}

fn star(x: f32, y: f32, r: f32) -> Path {
    let mut b = PathBuilder::new();
    for i in 0..10 {
        let a = i as f32 * std::f32::consts::PI / 5.0 - std::f32::consts::FRAC_PI_2;
        let r = if i % 2 == 0 { r } else { r * 0.48 };
        let (px, py) = (x + r * a.cos(), y + r * a.sin());
        if i == 0 { b.move_to(px, py) } else { b.line_to(px, py) }
    }
    b.close();
    b.finish().expect("estrella")
}

/// Corazón centrado en (x, y) de unos `2 * r` de ancho.
fn heart(x: f32, y: f32, r: f32) -> Path {
    path("M0,0.95 C-0.6,0.5 -1.05,0.1 -1,-0.4 C-0.95,-0.95 -0.25,-1 0,-0.45 C0.25,-1 0.95,-0.95 1,-0.4 C1.05,0.1 0.6,0.5 0,0.95 Z")
        .transform(Transform::from_scale(r, r).post_translate(x, y))
        .expect("corazón")
}

impl<'a> Pen<'a> {
    pub fn new(canvas: &'a mut Pixmap, t: Transform) -> Self {
        Self { canvas, t }
    }

    fn clip(&self, p: &Path) -> Mask {
        let mut m = Mask::new(self.canvas.width(), self.canvas.height()).expect("tamaño del lienzo");
        m.fill_path(p, FillRule::EvenOdd, true, self.t);
        m
    }

    fn fill_in(&mut self, p: &Path, c: Rgb, alpha: u8, mask: Option<&Mask>) {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color_rgba8(c[0], c[1], c[2], alpha);
        self.canvas.fill_path(p, &paint, FillRule::EvenOdd, self.t, mask);
    }

    fn line_in(&mut self, p: &Path, c: Rgb, width: f32, mask: Option<&Mask>) {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color_rgba8(c[0], c[1], c[2], 255);
        let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        self.canvas.stroke_path(p, &paint, &stroke, self.t, mask);
    }

    fn fill(&mut self, p: &Path, c: Rgb) {
        self.fill_in(p, c, 255, None);
    }

    fn line(&mut self, p: &Path, c: Rgb, width: f32) {
        self.line_in(p, c, width, None);
    }

    /// Pieza con volumen: relleno, sombra (lo de `p` que cae dentro de `shade`) y contorno.
    fn piece(&mut self, p: &Path, c: Rgb, shade: &str) {
        self.fill(p, c);
        if !shade.is_empty() {
            let mask = self.clip(p);
            self.fill_in(&path(shade), dark(c, 0.55), 90, Some(&mask));
        }
        self.line(p, dark(c, 0.62), 4.5);
    }

    /// Dibuja lo mismo a los dos lados de la cara.
    fn both(&mut self, mut f: impl FnMut(&mut Pen)) {
        f(self);
        let t = self.t.pre_concat(Transform::from_row(-1.0, 0.0, 0.0, 1.0, 385.0, 0.0));
        f(&mut Pen { canvas: self.canvas, t });
    }
}

/// Lo que tiñe el pelo: dibujo, pinturas y tela. El sombreado lo pone después el dibujo base.
pub fn under(look: &Look, pen: &mut Pen) {
    pattern(look, pen);
    face_paint(look, pen);
    cloth(look, pen);
}

/// Lo que va por encima del poro.
pub fn over(look: &Look, pen: &mut Pen) {
    outfit_details(look, pen);
    face(look, pen);
    hat(look, pen);
}

fn pattern(look: &Look, pen: &mut Pen) {
    let c = look.fur2;
    match look.pattern {
        Pattern::Plain => {}
        Pattern::Fade => {
            for i in 0..92 {
                let band = path(&format!("M0,{0} L386,{0} L386,{1} L0,{1} Z", i * 4, i * 4 + 4));
                let t = ((i as f32 / 91.0 - 0.2) / 0.7).clamp(0.0, 1.0);
                pen.fill(&band, mix(look.fur, c, t));
            }
        }
        Pattern::Rainbow => {
            const BANDS: [Rgb; 6] = [[255, 128, 128], [255, 186, 110], [255, 236, 130], [150, 226, 150], [130, 190, 255], [200, 160, 250]];
            for (i, c) in BANDS.into_iter().enumerate() {
                pen.fill(&circle(192.5, 420.0, 420.0 - i as f32 * 62.0), c);
            }
        }
        Pattern::Spots => {
            for d in [
                "M215,30 C260,30 330,70 340,130 C345,175 320,215 285,222 C250,226 232,200 236,165 C240,130 205,110 200,80 C196,50 200,30 215,30 Z",
                "M0,190 C30,180 62,196 68,222 C72,252 40,262 0,262 Z",
                "M90,60 C120,50 146,62 142,84 C138,104 104,108 92,94 C82,82 80,64 90,60 Z",
                "M250,300 C300,290 340,310 345,340 C346,366 250,366 240,340 C234,322 234,304 250,300 Z",
            ] {
                pen.fill(&path(d), c);
            }
        }
        Pattern::Stripes => {
            pen.fill(&path("M180,30 L205,30 L196,122 Q192,130 189,122 Z"), c);
            pen.both(|p| {
                for d in ["M130,36 L156,34 L160,104 Q157,112 152,104 Z", "M0,190 L74,214 Q84,222 72,224 L0,218 Z", "M0,236 L66,240 Q76,246 66,250 L0,262 Z", "M30,120 L82,142 Q92,152 78,152 L26,146 Z"] {
                    p.fill(&path(d), c);
                }
            });
        }
    }
}

fn face_paint(look: &Look, pen: &mut Pen) {
    let c = look.paint_color;
    match look.paint {
        FacePaint::None => {}
        FacePaint::War => pen.both(|p| {
            p.line(&path("M52,222 Q88,214 128,226"), c, 11.0);
            p.line(&path("M58,243 Q90,236 122,246"), c, 11.0);
        }),
        FacePaint::Blush => pen.both(|p| {
            for i in 0..6 {
                p.fill_in(&oval(78.0, 230.0, 34.0 - i as f32 * 4.0, 21.0 - i as f32 * 2.6), c, 42, None);
            }
        }),
        FacePaint::Hearts => pen.both(|p| p.fill(&heart(76.0, 232.0, 20.0), c)),
        FacePaint::Star => pen.fill(&star(268.0, 176.0, 66.0), c),
        FacePaint::Bolt => {
            pen.fill(&path("M286,92 L226,152 L260,160 L222,250 L318,152 L282,144 L322,104 Z"), c);
            pen.line(&path("M286,92 L226,152 L260,160 L222,250"), mix(c, [60, 120, 220], 0.8), 6.0);
        }
        FacePaint::Cat => {
            pen.fill(&heart(192.5, 236.0, 13.0), c);
            pen.both(|p| {
                for d in ["M118,226 Q84,216 46,220", "M116,238 Q80,236 44,244"] {
                    p.line(&path(d), c, 5.5);
                }
            });
        }
        FacePaint::Freckles => pen.both(|p| {
            for (x, y) in [(66.0, 220.0), (86.0, 230.0), (106.0, 220.0), (74.0, 242.0), (98.0, 244.0)] {
                p.fill(&circle(x, y, 5.0), c);
            }
        }),
        FacePaint::Band => pen.fill(&path("M0,146 Q192,122 386,146 L386,212 Q192,190 0,212 Z"), c),
    }
}

fn cloth(look: &Look, pen: &mut Pen) {
    let c = look.outfit_color;
    let body = path(BODY);
    let mask = pen.clip(&body);
    let inside = Some(&mask);
    match look.outfit {
        Outfit::None | Outfit::BowTie => {}
        Outfit::Shirt | Outfit::Hoodie | Outfit::Hero => pen.fill(&body, c),
        Outfit::Striped => {
            pen.fill(&body, WHITE);
            for y in [292, 318, 344] {
                pen.fill_in(&path(&format!("M0,{y} Q192,{0} 386,{y} L386,{1} Q192,{2} 0,{1} Z", y + 16, y + 13, y + 29)), c, 255, inside);
            }
        }
        Outfit::Suit => {
            pen.fill(&body, c);
            pen.fill_in(&path("M132,270 L192,392 L253,270 Z"), WHITE, 255, inside);
        }
        Outfit::Sweater => {
            pen.fill(&body, c);
            for (y, color) in [(312, WHITE), (326, light(c, 0.45))] {
                let zigzag: String = (0..25).map(|i| format!("{}{},{} ", if i == 0 { 'M' } else { 'L' }, i * 16, y + if i % 2 == 0 { 0 } else { 11 })).collect();
                pen.line_in(&path(&zigzag), color, 5.0, inside);
            }
            for i in 0..13 {
                pen.fill_in(&circle(i as f32 * 32.0, 352.0, 5.0), WHITE, 255, inside);
            }
        }
        Outfit::Scarf => {
            let scarf = path("M0,268 L386,268 L386,308 Q300,350 192,350 Q85,350 0,308 Z");
            pen.fill_in(&scarf, c, 255, inside);
            for x in [28, 82, 136, 236, 290, 344] {
                let lean = (x - 192) / 10;
                pen.fill_in(&path(&format!("M{x},260 L{},260 L{},352 L{},352 Z", x + 16, x + 16 - lean, x - lean)), light(c, 0.55), 255, inside);
            }
            pen.line_in(&path("M0,308 Q85,350 192,350 Q300,350 386,308"), dark(c, 0.6), 5.0, inside);
        }
        Outfit::Bell => {
            pen.fill_in(&path("M0,290 Q192,356 386,290 L386,308 Q192,374 0,308 Z"), c, 255, inside);
            pen.line_in(&path("M0,290 Q192,356 386,290"), dark(c, 0.6), 4.0, inside);
            pen.line_in(&path("M0,308 Q192,374 386,308"), dark(c, 0.6), 4.0, inside);
        }
    }
}

fn bow_tie(pen: &mut Pen, c: Rgb) {
    pen.both(|p| p.piece(&path("M192,345 C176,330 158,326 148,330 Q142,346 148,362 C158,365 176,360 192,347 Z"), c, "M140,350 L192,346 L192,366 L140,366 Z"));
    pen.piece(&path("M184,337 Q192,333 201,337 L202,354 Q192,358 183,354 Z"), c, "");
}

fn outfit_details(look: &Look, pen: &mut Pen) {
    let c = look.outfit_color;
    match look.outfit {
        Outfit::None | Outfit::Striped | Outfit::Sweater => {}
        Outfit::Shirt => pen.fill(&star(192.5, 347.0, 15.0), light(c, 0.8)),
        Outfit::Hoodie => {
            pen.both(|p| {
                p.line(&path("M148,304 Q142,324 146,342"), dark(c, 0.5), 8.0);
                p.line(&path("M148,304 Q142,324 146,342"), WHITE, 4.5);
                p.line(&path("M146,343 L146,350"), GOLD, 7.0);
            });
            pen.line(&path("M112,366 Q122,350 136,358 L250,358 Q264,350 274,366"), dark(c, 0.45), 3.5);
        }
        Outfit::Suit => {
            pen.both(|p| p.line(&path("M138,302 L172,358"), dark(c, 0.6), 4.0));
            bow_tie(pen, if c == RED { INK } else { RED });
        }
        Outfit::Hero => {
            pen.piece(&path("M160,332 L225,332 L236,346 L214,372 L171,372 L149,346 Z"), GOLD, "");
            // La P de Poro.
            pen.line(&path("M184,366 L184,341 L196,341 Q208,342 207,350 Q205,358 184,357"), RED, 6.0);
        }
        Outfit::Scarf => {
            pen.piece(&path("M248,326 Q262,318 282,322 L292,364 L254,366 Z"), c, "M246,326 L262,320 L266,368 L246,368 Z");
            pen.line(&path("M258,346 L286,343"), light(c, 0.55), 7.0);
        }
        Outfit::BowTie => bow_tie(pen, c),
        Outfit::Bell => {
            pen.piece(&circle(192.5, 346.0, 17.0), GOLD, "M170,350 Q192,362 214,348 L214,370 L170,370 Z");
            pen.line(&path("M177,343 L208,343"), dark(GOLD, 0.6), 3.0);
            pen.line(&path("M192.5,351 L192.5,360"), dark(GOLD, 0.7), 5.0);
        }
    }
}

fn face(look: &Look, pen: &mut Pen) {
    let c = look.face_color;
    match look.face {
        Face::None => {}
        Face::Glasses => {
            pen.both(|p| {
                p.fill_in(&circle(117.0, 178.0, 43.0), [190, 225, 255], 60, None);
                p.line(&circle(117.0, 178.0, 43.0), c, 8.0);
                p.line(&path("M74,170 L40,160"), c, 8.0);
                p.line(&path("M92,158 Q98,150 108,147"), WHITE, 5.0);
            });
            pen.line(&path("M160,176 Q192,158 225,176"), c, 8.0);
        }
        Face::Sunglasses => {
            pen.line(&path("M40,156 L74,154 M311,154 L345,156 M160,156 L225,156"), dark(c, 0.3), 10.0);
            pen.both(|p| {
                let lens = path("M66,146 L166,146 Q175,147 173,164 C168,206 148,220 116,220 C82,220 68,200 64,164 Q62,147 66,146 Z");
                p.fill(&lens, c);
                let mask = p.clip(&lens);
                p.fill_in(&path("M96,140 L122,140 L88,226 L62,226 Z M130,140 L140,140 L106,226 L96,226 Z"), WHITE, 70, Some(&mask));
                p.line(&lens, dark(c, 0.55), 6.0);
            });
        }
        Face::Pixel => {
            // Cuadros de 12: patillas, puente y dos cristales escalonados con su brillo.
            let mut block = |x: i32, y: i32, w: i32, h: i32, color: Rgb| {
                let (x, y) = (31 + x * 12, 146 + y * 12);
                let r = tiny_skia::Rect::from_xywh(x as f32, y as f32, (w * 12) as f32 + 0.4, (h * 12) as f32 + 0.4).expect("cuadro");
                pen.fill(&PathBuilder::from_rect(r), color);
            };
            block(0, 0, 27, 1, c);
            for x in [3, 15] {
                block(x, 1, 9, 2, c);
                block(x + 1, 3, 7, 1, c);
                block(x + 2, 4, 5, 1, c);
                for (dx, dy) in [(1, 1), (3, 1), (2, 2), (4, 2), (3, 3), (5, 3)] {
                    block(x + dx, dy, 1, 1, WHITE);
                }
            }
        }
        Face::Hearts => {
            pen.line(&path("M40,160 L72,166 M313,166 L345,160 M164,168 Q192,154 221,168"), dark(c, 0.4), 8.0);
            pen.both(|p| {
                p.fill_in(&heart(117.0, 182.0, 52.0), c, 205, None);
                p.line(&heart(117.0, 182.0, 52.0), dark(c, 0.45), 7.0);
                p.line(&path("M80,166 Q80,150 94,147"), WHITE, 6.0);
            });
        }
        Face::Monocle => {
            pen.line(&path("M312,186 Q338,240 318,290 Q310,312 296,322"), dark(GOLD, 0.35), 4.0);
            pen.fill_in(&circle(268.0, 178.0, 45.0), [190, 225, 255], 70, None);
            pen.line(&circle(268.0, 178.0, 45.0), dark(GOLD, 0.55), 12.0);
            pen.line(&circle(268.0, 178.0, 45.0), GOLD, 7.0);
            pen.line(&path("M242,158 Q248,148 260,145"), WHITE, 5.0);
        }
        Face::Patch => {
            pen.line(&path("M240,154 L128,50 M298,158 L335,128"), dark(c, 0.3), 9.0);
            pen.piece(&path("M224,150 Q268,130 312,150 Q318,200 270,224 Q220,204 224,150 Z"), c, "M218,186 Q268,206 318,176 L318,230 L218,230 Z");
        }
        Face::Mask => {
            let mask = path("M44,152 C84,122 156,126 192,152 C229,126 301,122 341,152 C346,200 312,236 268,232 C232,228 212,204 192,202 C173,204 153,228 117,232 C73,236 39,200 44,152 Z \
                M117,142 C88,142 86,214 117,214 C152,214 150,142 117,142 Z M268,142 C235,142 233,214 268,214 C299,214 297,142 268,142 Z");
            pen.piece(&mask, c, "M30,196 Q192,170 355,196 L355,240 L30,240 Z");
        }
    }
}

fn pompom(pen: &mut Pen, x: f32, y: f32, r: f32, c: Rgb) {
    pen.fill(&circle(x, y, r), c);
    let mask = pen.clip(&circle(x, y, r));
    pen.fill_in(&circle(x + r * 0.7, y + r * 0.9, r), dark(c, 0.4), 60, Some(&mask));
    pen.line(&circle(x, y, r), dark(c, 0.6), 4.5);
}

fn flower(pen: &mut Pen, x: f32, y: f32, r: f32, c: Rgb) {
    let petals = |grow: f32| {
        (0..5).map(move |i| {
            let a = i as f32 * std::f32::consts::TAU / 5.0 - std::f32::consts::FRAC_PI_2;
            circle(x + a.cos() * r * 0.62, y + a.sin() * r * 0.62, r * 0.5 + grow)
        })
    };
    petals(3.5).for_each(|p| pen.fill(&p, dark(c, 0.6)));
    petals(0.0).for_each(|p| pen.fill(&p, c));
    pen.fill(&circle(x, y, r * 0.36), GOLD);
    pen.line(&circle(x, y, r * 0.36), dark(GOLD, 0.45), 2.5);
}

fn hat(look: &Look, pen: &mut Pen) {
    let c = look.hat_color;
    match look.hat {
        Hat::None => {}
        Hat::Santa => {
            pen.piece(
                &path("M104,72 C106,6 146,-62 214,-70 C268,-74 306,-36 322,18 L300,32 C286,6 266,-6 248,-4 C266,20 278,44 282,72 Z"),
                c,
                "M150,80 C170,20 215,-20 250,-6 L330,40 L290,90 Z",
            );
            pompom(pen, 312.0, 32.0, 21.0, WHITE);
            pen.piece(
                &path("M98,54 C76,58 76,86 96,92 C108,106 128,106 138,98 C152,112 174,112 182,104 C194,114 212,112 220,103 C236,110 252,106 260,97 C276,104 292,96 294,88 C310,76 302,54 284,54 C250,68 140,68 98,54 Z"),
                WHITE,
                "M80,84 Q192,104 306,80 L306,120 L80,120 Z",
            );
        }
        Hat::Beanie => {
            let dome = path("M100,76 C94,6 138,-34 192,-34 C247,-34 291,6 285,76 Z");
            pen.piece(&dome, c, "M210,-40 C262,-10 262,40 250,90 L300,90 L300,-40 Z");
            pen.line(&path("M192.5,-32 L192.5,60 M150,-22 Q130,10 132,60 M235,-22 Q255,10 253,60"), dark(c, 0.35), 3.5);
            pompom(pen, 192.5, -46.0, 25.0, light(c, 0.75));
            let cuff = path("M94,54 Q192,78 291,54 Q300,72 293,92 Q192,118 92,92 Q85,72 94,54 Z");
            pen.piece(&cuff, light(c, 0.25), "M80,84 Q192,108 305,84 L305,130 L80,130 Z");
            let mask = pen.clip(&cuff);
            for x in [112, 132, 152, 172, 192, 212, 232, 252, 272] {
                pen.line_in(&path(&format!("M{x},50 L{x},118")), dark(c, 0.3), 3.0, Some(&mask));
            }
            pen.line(&cuff, dark(c, 0.62), 4.5);
        }
        Hat::Cap => {
            pen.piece(&path("M104,78 C98,4 140,-28 192,-28 C245,-28 287,4 281,78 Z"), c, "M225,-30 C268,0 268,44 262,90 L300,90 L300,-30 Z");
            pen.line(&path("M160,-22 Q142,20 146,66 M225,-22 Q243,20 239,66"), dark(c, 0.35), 3.5);
            pen.piece(&oval(192.5, -29.0, 13.0, 7.0), c, "");
            pen.fill(&circle(192.5, 26.0, 25.0), WHITE);
            pen.fill(&star(192.5, 27.0, 18.0), c);
            pen.piece(&path("M106,68 Q192,44 279,68 C304,82 306,104 292,114 Q192,84 93,114 C79,104 81,82 106,68 Z"), dark(c, 0.15), "M80,98 Q192,68 305,98 L305,130 L80,130 Z");
        }
        Hat::TopHat => {
            pen.piece(&path("M74,58 C84,42 120,50 192,50 C265,50 301,42 311,58 C318,86 262,100 192,100 C123,100 67,86 74,58 Z"), c, "M66,80 Q192,106 319,80 L319,110 L66,110 Z");
            let crown = path("M124,68 L114,-68 Q192,-90 271,-68 L261,68 Q192,86 124,68 Z");
            pen.piece(&crown, c, "M222,-90 L280,-90 L280,90 L216,90 Z");
            let mask = pen.clip(&crown);
            let ribbon = if c == RED { INK } else { RED };
            pen.fill_in(&path("M110,30 Q192,50 275,30 L275,66 Q192,86 110,66 Z"), ribbon, 255, Some(&mask));
            pen.line_in(&path("M136,-50 L141,16"), light(c, 0.4), 6.0, Some(&mask));
            pen.line(&crown, dark(c, 0.62), 4.5);
        }
        Hat::Crown => {
            pen.piece(&path("M106,78 L94,-4 L144,34 L192.5,-26 L241,34 L291,-4 L279,78 Q192,102 106,78 Z"), GOLD, "M100,58 Q192,82 285,58 L285,110 L100,110 Z");
            for (x, y, r) in [(94.0, -8.0, 9.0), (192.5, -31.0, 11.0), (291.0, -8.0, 9.0)] {
                pen.piece(&circle(x, y, r), c, "");
            }
            pen.piece(&path("M192.5,38 L209,56 L192.5,74 L176,56 Z"), c, "");
            pen.both(|p| p.piece(&circle(142.0, 54.0, 8.0), c, ""));
        }
        Hat::Cowboy => {
            pen.piece(&path("M40,30 C62,62 100,58 192,62 C285,58 323,62 345,30 C358,62 318,104 192,104 C67,104 27,62 40,30 Z"), c, "M28,66 Q192,116 357,66 L357,120 L28,120 Z");
            let crown = path("M118,70 C114,10 124,-46 156,-52 C176,-54 184,-40 192.5,-36 C201,-40 209,-54 229,-52 C261,-46 271,10 267,70 Q192,88 118,70 Z");
            pen.piece(&crown, c, "M192,-36 Q210,10 196,40 L280,90 L280,-60 L230,-60 Z");
            let mask = pen.clip(&crown);
            pen.fill_in(&path("M110,40 Q192,60 275,40 L275,66 Q192,86 110,66 Z"), dark(c, 0.55), 255, Some(&mask));
            pen.fill(&star(192.5, 63.0, 13.0), GOLD);
            pen.line(&crown, dark(c, 0.62), 4.5);
        }
        Hat::Wizard => {
            pen.piece(&path("M58,62 C80,44 120,50 192,50 C265,50 305,44 327,62 C332,90 264,104 192,104 C121,104 53,90 58,62 Z"), c, "M50,84 Q192,110 335,84 L335,115 L50,115 Z");
            let cone = path("M116,70 C142,20 142,-40 172,-88 C188,-112 226,-108 252,-80 C236,-84 224,-82 220,-74 C224,-30 246,20 269,70 Q192,90 116,70 Z");
            pen.piece(&cone, c, "M196,-100 C190,-20 214,40 226,90 L290,90 L262,-100 Z");
            let mask = pen.clip(&cone);
            pen.fill_in(&path("M100,40 Q192,62 285,40 L285,64 Q192,86 100,64 Z"), GOLD, 255, Some(&mask));
            for (x, y, r) in [(176.0, 16.0, 13.0), (212.0, -18.0, 10.0), (182.0, -48.0, 9.0)] {
                pen.fill(&star(x, y, r), GOLD);
            }
            pen.line(&cone, dark(c, 0.62), 4.5);
        }
        Hat::Party => {
            let cone = path("M130,74 L192.5,-72 L255,74 Q192,94 130,74 Z");
            pen.piece(&cone, c, "");
            let mask = pen.clip(&cone);
            for (y, color) in [(-34, [90, 200, 250]), (10, GOLD), (52, [120, 220, 130])] {
                pen.line_in(&path(&format!("M100,{} L285,{}", y + 22, y - 14)), color, 15.0, Some(&mask));
            }
            pen.fill_in(&path("M206,-72 L260,-72 L280,90 L222,90 Z"), INK, 45, Some(&mask));
            pen.line(&cone, dark(c, 0.62), 4.5);
            pompom(pen, 192.5, -76.0, 20.0, GOLD);
        }
        Hat::Pirate => {
            pen.piece(&path("M52,66 C90,52 100,-40 192.5,-48 C285,-40 295,52 333,66 C336,92 300,100 274,84 Q192,48 111,84 C85,100 49,92 52,66 Z"), c, "M45,74 Q192,20 340,74 L340,110 L45,110 Z");
            pen.line(&path("M68,76 C104,62 114,-22 192.5,-32 C271,-22 281,62 317,76"), GOLD, 5.0);
            pen.line(&path("M166,28 L219,54 M219,28 L166,54"), WHITE, 8.0);
            pen.fill(&circle(192.5, 14.0, 20.0), WHITE);
            pen.fill(&path("M182,24 L203,24 L201,42 L184,42 Z"), WHITE);
            pen.both(|p| p.fill(&circle(185.0, 14.0, 5.5), INK));
            pen.line(&path("M189,34 L189,41 M196,34 L196,41"), INK, 2.0);
        }
        Hat::Chef => {
            pen.piece(&path("M122,36 C66,26 72,-46 128,-46 C142,-92 243,-92 257,-46 C313,-46 319,26 263,36 Z"), WHITE, "M80,14 Q192,44 305,6 L320,60 L70,60 Z");
            pen.line(&path("M160,20 Q152,0 156,-16 M225,20 Q233,0 229,-16"), dark(WHITE, 0.3), 4.0);
            let band = path("M118,24 Q192,44 267,24 L271,76 Q192,98 114,76 Z");
            pen.piece(&band, WHITE, "M110,62 Q192,84 275,62 L275,100 L110,100 Z");
            let mask = pen.clip(&band);
            pen.fill_in(&path("M100,48 Q192,70 285,48 L285,62 Q192,84 100,62 Z"), c, 255, Some(&mask));
            pen.line(&band, dark(WHITE, 0.62), 4.5);
        }
        Hat::Headphones => {
            let band = path("M44,140 C30,-64 355,-64 341,140");
            pen.line(&band, dark(c, 0.62), 25.0);
            pen.line(&band, c, 16.0);
            pen.line(&path("M112,14 Q192,-24 273,14"), light(c, 0.5), 5.0);
            // Micrófono de los cascos, por la izquierda del dibujo.
            pen.line(&path("M40,176 Q44,238 104,250"), INK, 6.0);
            pen.piece(&oval(110.0, 251.0, 13.0, 9.0), INK, "");
            pen.both(|p| {
                p.piece(&oval(52.0, 154.0, 18.0, 38.0), INK, "");
                p.piece(&oval(36.0, 154.0, 21.0, 34.0), c, "M10,160 Q36,176 62,160 L62,200 L10,200 Z");
                p.fill(&oval(34.0, 154.0, 8.0, 15.0), light(c, 0.55));
            });
        }
        Hat::Flowers => {
            pen.line(&path("M84,84 Q192,26 301,84"), [86, 150, 84], 9.0);
            pen.both(|p| {
                p.piece(&path("M88,82 Q62,78 58,102 Q82,108 92,86 Z"), [110, 180, 100], "");
                p.piece(&path("M170,50 Q166,22 142,22 Q144,46 166,54 Z"), [110, 180, 100], "");
            });
            for (x, y, r, tone) in [(104.0, 74.0, 24.0, 0.0), (281.0, 74.0, 24.0, 0.0), (146.0, 54.0, 26.0, 0.6), (239.0, 54.0, 26.0, 0.6), (192.5, 46.0, 30.0, 0.0)] {
                flower(pen, x, y, r, light(c, tone));
            }
        }
        Hat::Bow => {
            pen.both(|p| {
                p.piece(&path("M190,46 L164,98 L186,90 L200,56 Z"), dark(c, 0.12), "");
                p.piece(&path("M192,38 C160,-10 112,-14 108,20 C104,58 122,82 146,76 C166,70 180,56 192,42 Z"), c, "M100,46 Q150,50 192,38 L192,90 L100,90 Z");
                p.line(&path("M176,40 Q156,30 144,32"), dark(c, 0.45), 4.0);
            });
            pen.piece(&oval(192.5, 41.0, 17.0, 19.0), c, "M170,46 Q192,54 215,46 L215,66 L170,66 Z");
        }
        Hat::Halo => {
            let ring = oval(192.5, -34.0, 74.0, 19.0);
            pen.line(&ring, dark(GOLD, 0.5), 18.0);
            pen.line(&ring, GOLD, 10.0);
            pen.line(&path("M136,-42 Q160,-52 192,-53"), light(GOLD, 0.75), 4.0);
        }
    }
}
