//! El texto que el usuario lee en voz alta al crear su frase. Lo grabado son negativos con su
//! propia voz y su micro: sin ellos el modelo puede aprender «es esta persona hablando» en vez
//! de «ha dicho la frase».

/// Grabación de la lectura, dentro de la carpeta de la frase.
pub const FILE: &str = "reading.wav";
/// La frase escrita por el usuario, dentro de la carpeta de la frase.
pub const PHRASE_FILE: &str = "phrase.txt";

/// Charla de partida: lo que de verdad se dice mientras se juega.
const TALK: &[&str] = &[
    "Vale, voy por la izquierda, cubridme un momento.",
    "No me lo puedo creer, me ha matado desde la otra punta.",
    "¿Alguien tiene munición? Me he quedado sin nada.",
    "Espera, espera, que vienen dos por detrás.",
    "Qué partida más rara, de verdad te lo digo.",
    "Luego pedimos una pizza y echamos otra.",
    "Mira eso, está subido encima del tejado.",
    "Yo me quedo aquí guardando la puerta, tú entra.",
    "Buenísima, esa no me la esperaba para nada.",
    "Se me ha congelado la pantalla, dame un segundo.",
    "Mañana tengo que madrugar, así que la última.",
    "Corre hacia el coche antes de que se cierre la zona.",
    "¿Has visto el vídeo que te mandé ayer por la tarde?",
    "Cuidado con la escalera, que siempre hay alguien.",
];

/// Minúsculas, sin tildes ni signos: para comparar una línea con la frase.
fn plain(text: &str) -> String {
    let words: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' => 'a',
            'é' => 'e',
            'í' => 'i',
            'ó' => 'o',
            'ú' | 'ü' => 'u',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    format!(" {} ", words.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Las líneas a leer. Primero los trozos de la frase (lo que más se le parece sin serlo) y
/// después charla normal. Ninguna línea contiene la frase entera. `phrase` puede estar vacía.
pub fn script(phrase: &str) -> Vec<String> {
    let words: Vec<String> = plain(phrase).split_whitespace().map(str::to_string).collect();
    let mut parts: Vec<String> = words.iter().filter(|w| w.len() > 2).cloned().collect();
    if words.len() > 2 {
        parts.push(words[..words.len() - 1].join(" "));
        parts.push(words[1..].join(" "));
    }
    let carriers = ["Dije «{}» y me quedé tan ancho.", "Lo de «{}» no iba por ti."];
    let mut lines: Vec<String> = parts.iter().enumerate().map(|(i, p)| carriers[i % carriers.len()].replace("{}", p)).collect();
    lines.extend(TALK.iter().map(|l| l.to_string()));
    let whole = plain(phrase);
    if !words.is_empty() {
        lines.retain(|l| !plain(l).contains(&whole));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_has_pieces_of_the_phrase_but_never_the_whole_phrase() {
        let lines = script("¡Poro, clipéa eso!");
        let all: Vec<String> = lines.iter().map(|l| plain(l)).collect();
        for piece in [" poro ", " clipea ", " eso ", " poro clipea ", " clipea eso "] {
            assert!(all.iter().any(|l| l.contains(piece)), "{piece}");
        }
        assert!(all.iter().all(|l| !l.contains(" poro clipea eso ")));
    }

    #[test]
    fn a_line_that_happens_to_be_the_phrase_is_removed() {
        assert!(script("mira eso").iter().all(|l| !plain(l).contains(" mira eso ")));
        assert_eq!(script("").len(), TALK.len());
    }
}
