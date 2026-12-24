//! Aspecto del poro de cada usuario: color de pelo, sombrero, ropa, pinturas... Se guarda en
//! `aspecto.toml`, junto al ejecutable, y de aquí salen todas las imágenes que lo usan: el
//! aviso de clip guardado, el icono de la bandeja, el de las ventanas y el poro del hub.
//!
//! El dibujo base es `assets/poro_asomado.png`. El pelo, las pinturas y la tela se colorean
//! conservando su sombreado; los sombreros y complementos se dibujan encima (`art.rs`).

mod art;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tiny_skia::{FillRule, FilterQuality, Mask, Paint, Pixmap, PixmapPaint, Transform};

pub type Rgb = [u8; 3];

const PORO: &[u8] = include_bytes!("../../../assets/poro_asomado.png");
const LOGO: &[u8] = include_bytes!("../../../assets/poro.png");
const CARD: &[u8] = include_bytes!("../../../assets/popup.png");

/// Tamaño del dibujo base.
const W: u32 = 386;
const H: u32 = 366;
/// Sitio por encima de la cabeza para los sombreros más altos.
const HEADROOM: u32 = 120;

/// Pelo sin teñir y cuernos de siempre: con estos colores no se toca el dibujo.
pub const FUR: Rgb = [240, 248, 251];
pub const HORNS: Rgb = [176, 132, 88];

/// Enumeración con el nombre que se enseña de cada opción.
macro_rules! options {
    ($(#[$doc:meta])* $name:ident { $first:ident = $first_label:literal, $($item:ident = $label:literal,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { #[default] $first, $($item,)* }

        impl $name {
            pub const ALL: &'static [Self] = &[Self::$first, $(Self::$item,)*];

            pub fn label(self) -> &'static str {
                match self { Self::$first => $first_label, $(Self::$item => $label,)* }
            }
        }
    };
}

options!(
    /// Dibujo del pelo, con el segundo color.
    Pattern { Plain = "Liso", Fade = "Degradado", Spots = "Manchas", Stripes = "Rayas", Rainbow = "Arcoíris", }
);
options!(Hat {
    None = "Ninguno", Santa = "Navidad", Beanie = "Gorro de lana", Cap = "Gorra", TopHat = "Chistera", Crown = "Corona",
    Cowboy = "Vaquero", Wizard = "Mago", Party = "Fiesta", Pirate = "Pirata", Chef = "Cocinero", Headphones = "Cascos",
    Flowers = "Flores", Bow = "Lazo", Halo = "Aureola",
});
options!(
    /// Lo que lleva en la cara.
    Face {
        None = "Nada", Glasses = "Gafas", Sunglasses = "Gafas de sol", Pixel = "Pixeladas", Hearts = "Corazones",
        Monocle = "Monóculo", Patch = "Parche", Mask = "Antifaz",
    }
);
options!(Outfit {
    None = "Nada", Shirt = "Camiseta", Striped = "De rayas", Hoodie = "Sudadera", Suit = "Traje", Sweater = "Jersey navideño",
    Hero = "Superporo", Scarf = "Bufanda", BowTie = "Pajarita", Bell = "Cascabel",
});
options!(
    /// Pinturas de la cara.
    FacePaint {
        None = "Nada", War = "Guerra", Blush = "Coloretes", Hearts = "Corazones", Star = "Estrella", Bolt = "Rayo",
        Cat = "Gato", Freckles = "Pecas", Band = "Franja",
    }
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub fur: Rgb,
    pub pattern: Pattern,
    pub fur2: Rgb,
    pub horns: Rgb,
    pub hat: Hat,
    pub hat_color: Rgb,
    pub face: Face,
    pub face_color: Rgb,
    pub outfit: Outfit,
    pub outfit_color: Rgb,
    pub paint: FacePaint,
    pub paint_color: Rgb,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            fur: FUR,
            pattern: Pattern::Plain,
            fur2: [120, 190, 240],
            horns: HORNS,
            hat: Hat::None,
            hat_color: [214, 48, 56],
            face: Face::None,
            face_color: [38, 42, 54],
            outfit: Outfit::None,
            outfit_color: [62, 110, 200],
            paint: FacePaint::None,
            paint_color: [214, 48, 56],
        }
    }
}

impl Look {
    /// Archivo del aspecto: junto al ejecutable, como `config.toml`.
    pub fn path() -> PathBuf {
        let exe = std::env::current_exe().unwrap_or_default();
        exe.parent().unwrap_or(Path::new("")).join("aspecto.toml")
    }

    /// El aspecto guardado; si no hay o no se entiende, el poro de siempre.
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    /// Escritura atómica: la bandeja vigila el archivo y puede leerlo en cualquier momento.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    /// ¿Se ve igual que el poro de siempre? (Los colores de lo que no lleva puesto no cuentan.)
    pub fn is_plain(&self) -> bool {
        let d = Self::default();
        (self.fur, self.pattern, self.horns, self.hat, self.face, self.outfit, self.paint) == (d.fur, d.pattern, d.horns, d.hat, d.face, d.outfit, d.paint)
    }
}

/// Imagen RGBA sin premultiplicar.
#[derive(Clone)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

impl Image {
    fn decode(bytes: &'static [u8]) -> Self {
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().expect("PNG incrustado");
        let mut rgba = vec![0; reader.output_buffer_size().expect("tamaño del PNG")];
        let info = reader.next_frame(&mut rgba).expect("PNG incrustado");
        rgba.truncate(info.buffer_size());
        Self { w: info.width as usize, h: info.height as usize, rgba }
    }

    fn from_pixmap(p: &Pixmap) -> Self {
        let rgba = p.pixels().iter().flat_map(|c| { let c = c.demultiply(); [c.red(), c.green(), c.blue(), c.alpha()] }).collect();
        Self { w: p.width() as usize, h: p.height() as usize, rgba }
    }

    fn to_pixmap(&self) -> Pixmap {
        let mut p = Pixmap::new(self.w as u32, self.h as u32).expect("tamaño de imagen");
        for (out, c) in p.pixels_mut().iter_mut().zip(self.rgba.as_chunks::<4>().0) {
            *out = tiny_skia::ColorU8::from_rgba(c[0], c[1], c[2], c[3]).premultiply();
        }
        p
    }

    /// Reduce a `w` píxeles de ancho promediando áreas (no sirve para ampliar).
    pub fn reduced(&self, w: usize) -> Self {
        let (sw, sh) = (self.w, self.h);
        let h = ((w * sh + sw / 2) / sw).max(1);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let (y0, y1) = (y * sh / h, ((y + 1) * sh / h).max(y * sh / h + 1));
            for x in 0..w {
                let (x0, x1) = (x * sw / w, ((x + 1) * sw / w).max(x * sw / w + 1));
                let mut sum = [0u32; 4];
                for sy in y0..y1 {
                    for px in self.rgba[(sy * sw + x0) * 4..(sy * sw + x1) * 4].as_chunks::<4>().0 {
                        let a = u32::from(px[3]);
                        for c in 0..3 {
                            sum[c] += u32::from(px[c]) * a;
                        }
                        sum[3] += a;
                    }
                }
                let a = sum[3].max(1);
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                rgba.extend_from_slice(&[(sum[0] / a) as u8, (sum[1] / a) as u8, (sum[2] / a) as u8, (sum[3] / n) as u8]);
            }
        }
        Self { w, h, rgba }
    }

    /// BGRA con alfa premultiplicado, como lo pide Windows.
    pub fn bgra_premultiplied(&self) -> Vec<u8> {
        let mul = |c: u8, a: u8| (u32::from(c) * u32::from(a) / 255) as u8;
        self.rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [mul(b, a), mul(g, a), mul(r, a), a]).collect()
    }
}

/// El poro asomado con su aspecto, a `scale` veces el dibujo base (con menos de 1 es mejor
/// pedirlo a 1 y usar `Image::reduced`). La imagen crece por arriba lo que ocupe el sombrero.
pub fn poro(look: &Look, scale: f32) -> Image {
    Image::from_pixmap(&draw(look, scale).0)
}

/// Dibuja el poro recortado por arriba. Devuelve también cuánto sobresale de la cabeza el
/// sombrero, en unidades del dibujo base.
fn draw(look: &Look, scale: f32) -> (Pixmap, f32) {
    let body = tinted(look);
    let size = |v: u32| (v as f32 * scale).round() as u32;
    let mut full = Pixmap::new(size(W), size(H + HEADROOM)).expect("tamaño del poro");
    let t = Transform::from_translate(0.0, HEADROOM as f32).post_scale(scale, scale);
    let quality = if scale == 1.0 { FilterQuality::Nearest } else { FilterQuality::Bicubic };
    full.draw_pixmap(0, 0, body.as_ref(), &PixmapPaint { quality, ..Default::default() }, t, None);
    art::over(look, &mut art::Pen::new(&mut full, t));

    let width = full.width() as usize;
    let head = size(HEADROOM) as usize;
    let first = full.pixels().iter().position(|p| p.alpha() > 0).map_or(head, |i| i / width).min(head);
    let mut out = Pixmap::new(full.width(), full.height() - first as u32).expect("tamaño del poro");
    out.data_mut().copy_from_slice(&full.data()[first * width * 4..]);
    (out, (head - first) as f32 / scale)
}

/// El dibujo base con el pelo, las pinturas, la tela y los cuernos coloreados.
fn tinted(look: &Look) -> Pixmap {
    let mut img = Image::decode(PORO);
    if !look.is_plain() {
        // Color que tendría cada punto del pelo a plena luz; el sombreado lo pone el dibujo.
        let mut flat = Pixmap::new(W, H).expect("tamaño del poro");
        flat.fill(tiny_skia::Color::from_rgba8(look.fur[0], look.fur[1], look.fur[2], 255));
        art::under(look, &mut art::Pen::new(&mut flat, Transform::identity()));
        for (i, (px, tint)) in img.rgba.as_chunks_mut::<4>().0.iter_mut().zip(flat.pixels()).enumerate() {
            recolor(px, [tint.red(), tint.green(), tint.blue()], look.horns, (i % W as usize) as f32, (i / W as usize) as f32);
        }
    }
    img.to_pixmap()
}

fn luma(c: [f32; 3]) -> f32 {
    c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11
}

/// Tiñe un punto según lo que sea: pelo (tonos azulados), cuerno o pezuña (marrones), lengua u ojo.
fn recolor(px: &mut [u8; 4], tint: Rgb, horns: Rgb, x: f32, y: f32) {
    let c = [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])];
    let light = luma(c);
    let warm = ((c[0] - c[2]) / 32.0).clamp(0.0, 1.0);
    // Los ojos son oscuros y con brillos: por dentro no se tocan y en el borde solo lo claro.
    let eye = [117.0, 268.0].iter().map(|cx| ((x - cx) / 24.5).powi(2) + ((y - 177.5) / 31.0).powi(2)).fold(f32::MAX, f32::min);
    let fur = (1.0 - warm)
        * match eye {
            d if d < 0.6 => 0.0,
            d if d < 1.3 => ((light - 90.0) / 90.0).clamp(0.0, 1.0),
            _ => 1.0,
        };
    let tongue = (158.0..228.0).contains(&x) && (262.0..330.0).contains(&y);
    let horn = if tongue || horns == HORNS { 0.0 } else { warm };
    for i in 0..3 {
        let dyed = f32::from(tint[i]) * (c[i] / f32::from(FUR[i])).min(1.0);
        let painted = f32::from(horns[i]) * light / luma(HORNS.map(f32::from));
        px[i] = (c[i] + (dyed - c[i]) * fur + (painted - c[i]) * horn).clamp(0.0, 255.0) as u8;
    }
}

/// Logo redondo de `size` píxeles de lado (como mucho 256). Con el poro de siempre es el
/// original; con otro aspecto, el poro entero y el sombrero asomando del círculo.
pub fn logo(look: &Look, size: usize) -> Image {
    const N: f32 = 256.0;
    if look.is_plain() {
        return Image::decode(LOGO).reduced(size);
    }
    let (sprite, hat) = draw(look, 1.0);
    let mut out = Pixmap::new(N as u32, N as u32).expect("tamaño del logo");
    let circle = tiny_skia::PathBuilder::from_circle(N / 2.0, N / 2.0 + 2.0, N / 2.0 - 3.0).expect("círculo");
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8(150, 192, 226, 255);
    out.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);

    let k = 0.62 - hat * 0.0006;
    let top = (hat * k + 2.0).max(22.0);
    let t = Transform::from_translate(0.0, -hat).post_scale(k, k).post_translate((N - W as f32 * k) / 2.0, top);
    // Por debajo de la mitad el poro no se sale del círculo; por arriba, sí.
    let mut mask = Mask::new(N as u32, N as u32).expect("tamaño del logo");
    mask.fill_path(&circle, FillRule::Winding, true, Transform::identity());
    let upper = tiny_skia::Rect::from_xywh(0.0, 0.0, N, N / 2.0).expect("mitad");
    mask.fill_path(&tiny_skia::PathBuilder::from_rect(upper), FillRule::Winding, true, Transform::identity());
    let quality = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, sprite.as_ref(), &quality, t, Some(&mask));
    Image::from_pixmap(&out).reduced(size)
}

/// Tarjeta del aviso (sin textos), de 1200 píxeles de ancho, y cuántas filas de arriba son el
/// sombrero que sobresale de ella.
pub fn card(look: &Look) -> (Image, usize) {
    let mut card = Image::decode(CARD);
    if look.is_plain() {
        return (card, 0);
    }
    // La tarjeta es simétrica: la mitad derecha, reflejada, borra el poro pintado en ella.
    let w = card.w;
    for row in card.rgba.chunks_exact_mut(w * 4) {
        for x in 0..w / 2 {
            row.copy_within((w - 1 - x) * 4..(w - x) * 4, x * 4);
        }
    }
    // Mismo sitio y tamaño que el poro original, apoyado en el borde de abajo.
    const K: f32 = 0.912;
    let (sprite, hat) = draw(look, 1.0);
    let y = card.h as f32 - H as f32 * K - hat * K;
    let extra = (-y).ceil().max(0.0);
    let mut out = Pixmap::new(w as u32, card.h as u32 + extra as u32).expect("tamaño de la tarjeta");
    out.draw_pixmap(0, extra as i32, card.to_pixmap().as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    let quality = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, sprite.as_ref(), &quality, Transform::from_scale(K, K).post_translate(53.0, y + extra), None);
    (Image::from_pixmap(&out), extra as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_look_keeps_the_original_images() {
        let look = Look::default();
        assert_eq!(poro(&look, 1.0).h, H as usize);
        assert!(logo(&look, 256).bgra_premultiplied() == Image::decode(LOGO).bgra_premultiplied());
        assert_eq!(card(&look).1, 0);
        // Un color de algo que no lleva puesto no cuenta como personalizar.
        assert!(Look { hat_color: [1, 2, 3], ..look }.is_plain());
    }

    #[test]
    fn dyeing_changes_the_fur_but_not_the_eyes_nor_the_tongue() {
        let at = |img: &Image, x: usize, y: usize| { let i = (y * img.w + x) * 4; [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2]] };
        let (white, red) = (poro(&Look::default(), 1.0), poro(&Look { fur: [220, 40, 40], ..Default::default() }, 1.0));
        assert!(at(&red, 192, 120)[1] < 60, "el pelo sale teñido");
        for (x, y) in [(126, 166), (117, 180), (192, 310), (60, 30)] {
            assert_eq!(at(&white, x, y), at(&red, x, y), "punto ({x}, {y})");
        }
    }

    #[test]
    fn every_option_draws_something_and_survives_toml() {
        let base = Look::default();
        let plain = poro(&base, 1.0);
        let mut looks: Vec<Look> = vec![];
        looks.extend(Pattern::ALL[1..].iter().map(|&pattern| Look { pattern, ..base }));
        looks.extend(Hat::ALL[1..].iter().map(|&hat| Look { hat, ..base }));
        looks.extend(Face::ALL[1..].iter().map(|&face| Look { face, ..base }));
        looks.extend(Outfit::ALL[1..].iter().map(|&outfit| Look { outfit, ..base }));
        looks.extend(FacePaint::ALL[1..].iter().map(|&paint| Look { paint, ..base }));
        for look in looks {
            assert!(poro(&look, 1.0).rgba != plain.rgba, "{look:?} no dibuja nada");
            assert_eq!(toml::from_str::<Look>(&toml::to_string(&look).unwrap()).unwrap(), look);
        }
    }

    /// Lámina con todas las opciones, para mirarlas: `PORO_LAMINA=carpeta cargo test -p poro-look -- --ignored`.
    #[test]
    #[ignore]
    fn sheet() {
        let dir = PathBuf::from(std::env::var("PORO_LAMINA").expect("PORO_LAMINA"));
        let base = Look::default();
        let rows: Vec<(&str, Vec<Look>)> = vec![
            ("sombreros", Hat::ALL[1..].iter().map(|&hat| Look { hat, ..base }).collect()),
            ("cara", Face::ALL[1..].iter().map(|&face| Look { face, ..base }).collect()),
            ("ropa", Outfit::ALL[1..].iter().map(|&outfit| Look { outfit, ..base }).collect()),
            ("pinturas", FacePaint::ALL[1..].iter().map(|&paint| Look { paint, ..base }).collect()),
            ("pelo", Pattern::ALL[1..].iter().map(|&pattern| Look { pattern, ..base })
                .chain([[60, 64, 80], [240, 120, 170], [90, 180, 110], [250, 190, 70]].map(|fur| Look { fur, horns: [240, 190, 60], ..base })).collect()),
        ];
        for (name, looks) in rows {
            let (cw, ch, cols) = (300usize, 380usize, 5usize);
            let mut sheet = Pixmap::new((cw * cols) as u32, (ch * looks.len().div_ceil(cols)) as u32).unwrap();
            sheet.fill(tiny_skia::Color::from_rgba8(40, 60, 90, 255));
            for (i, look) in looks.iter().enumerate() {
                let img = poro(look, 1.0).reduced(290).to_pixmap();
                let (x, y) = ((i % cols * cw) as i32, ((i / cols + 1) * ch) as i32 - img.height() as i32);
                sheet.draw_pixmap(x, y, img.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            }
            write(&dir.join(format!("{name}.png")), &Image::from_pixmap(&sheet));
        }
        let look = Look { fur: [250, 170, 200], hat: Hat::Wizard, hat_color: [90, 70, 180], face: Face::Glasses, outfit: Outfit::Hoodie, paint: FacePaint::Blush, ..base };
        write(&dir.join("tarjeta.png"), &card(&look).0);
        write(&dir.join("logo.png"), &logo(&look, 256));
        write(&dir.join("logo32.png"), &logo(&Look { hat: Hat::Santa, ..base }, 32));
    }

    fn write(path: &Path, img: &Image) {
        let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), img.w as u32, img.h as u32);
        e.set_color(png::ColorType::Rgba);
        e.write_header().unwrap().write_image_data(&img.rgba).unwrap();
    }
}
