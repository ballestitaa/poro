//! Lo que el usuario ajustó en un clip en el editor (recorte, volúmenes, silencios y solos).
//! Se recuerda por clip y lo usan tanto el reproductor como «Para Discord».

use crate::audio::db_to_gain;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackEdit {
    pub db: f32,
    pub mute: bool,
    pub solo: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    /// Recorte en segundos (inicio, fin); `None` es el clip entero.
    pub trim: Option<(f32, f32)>,
    pub tracks: Vec<TrackEdit>,
}

impl Edit {
    /// Ganancia lineal de cada pista, ya con silencios y solos.
    pub fn gains(&self) -> Vec<f32> {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        self.tracks.iter().map(|t| if t.mute || (any_solo && !t.solo) { 0.0 } else { db_to_gain(t.db) }).collect()
    }

    /// ¿Suena o dura distinto que el clip original?
    pub fn changes_clip(&self) -> bool {
        self.trim.is_some() || self.gains().iter().any(|&g| g != 1.0)
    }

    /// ¿Hay algo que recordar? Un solo sobre la única pista no cambia el sonido, pero sí se guarda.
    pub fn is_default(&self) -> bool {
        self.trim.is_none() && self.tracks.iter().all(|t| *t == TrackEdit::default())
    }

    /// `inicio,fin|-` y, tras un tabulador, `db:silencio:solo` de cada pista separados por `;`.
    pub fn to_text(&self) -> String {
        let trim = self.trim.map_or_else(|| "-".to_string(), |(a, b)| format!("{a},{b}"));
        let tracks: Vec<String> = self.tracks.iter().map(|t| format!("{}:{}:{}", t.db, u8::from(t.mute), u8::from(t.solo))).collect();
        format!("{trim}\t{}", tracks.join(";"))
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (trim, tracks) = text.split_once('\t')?;
        let trim = if trim == "-" {
            None
        } else {
            let (a, b) = trim.split_once(',')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        };
        let tracks = tracks
            .split(';')
            .filter(|t| !t.is_empty())
            .map(|t| {
                let mut p = t.split(':');
                Some(TrackEdit { db: p.next()?.parse().ok()?, mute: p.next()? == "1", solo: p.next()? == "1" })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { trim, tracks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_survives_a_round_trip() {
        let e = Edit { trim: Some((1.5, 8.25)), tracks: vec![TrackEdit { db: -6.0, mute: false, solo: true }, TrackEdit::default()] };
        assert_eq!(Edit::parse(&e.to_text()), Some(e.clone()));
        assert_eq!(e.gains()[1], 0.0);
        assert!(e.changes_clip() && !e.is_default());
        let plain = Edit { trim: None, tracks: vec![TrackEdit::default()] };
        assert_eq!(Edit::parse(&plain.to_text()), Some(plain.clone()));
        assert!(!plain.changes_clip() && plain.is_default());
        assert_eq!(Edit::parse("basura"), None);
    }
}
