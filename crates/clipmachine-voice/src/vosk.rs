//! Reconocedor Vosk (offline, español). `libvosk.dll` se carga en tiempo de ejecución
//! desde la carpeta del ejecutable y el modelo se busca en `model\` junto a él.
//! La gramática es cerrada: solo la frase y `[unk]` para todo lo demás.

use std::ffi::{c_char, c_float, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use libloading::Library;

type ModelNew = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type ModelFree = unsafe extern "C" fn(*mut c_void);
type RecNewGrm = unsafe extern "C" fn(*mut c_void, c_float, *const c_char) -> *mut c_void;
type RecNew = unsafe extern "C" fn(*mut c_void, c_float) -> *mut c_void;
type SetAlternatives = unsafe extern "C" fn(*mut c_void, c_int);
type RecFree = unsafe extern "C" fn(*mut c_void);
type RecAccept = unsafe extern "C" fn(*mut c_void, *const i16, c_int) -> c_int;
type RecText = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type RecReset = unsafe extern "C" fn(*mut c_void);
type SetLog = unsafe extern "C" fn(c_int);

pub struct Recognizer {
    phrase: String,
    /// Frases que la gramática acepta como «casi la frase» (sin la primera o sin la última
    /// palabra, en frases de 4 o más): al hablar deprisa esas palabras se las come.
    variants: Vec<String>,
    model: *mut c_void,
    /// Reconocedor de gramática cerrada (solo la frase y `[unk]`): barato y sensible.
    rec: *mut c_void,
    /// Solo para frases largas: reconocedor de vocabulario abierto que confirma lo que oyó
    /// la gramática. Con gramática cerrada «vaya mierda de canal» se acaba leyendo como la
    /// frase «vaya mierda de juego», porque la gramática solo conoce esas palabras.
    verifier: *mut c_void,
    /// La gramática oyó la frase y falta el texto libre del mismo enunciado.
    candidate: Option<Instant>,
    /// Último texto libre terminado y cuándo (el orden de llegada puede variar).
    last_free: Option<(Instant, String)>,
    lib: Library,
}

/// Con tantas palabras o más se confirma con el reconocedor abierto.
const VERIFY_FROM_WORDS: usize = 3;
/// Cuánto vale un candidato o un texto libre para emparejarse con el otro.
const PAIR_WINDOW: Duration = Duration::from_secs(3);

// El reconocedor solo se usa desde el hilo de voz que lo crea.
unsafe impl Send for Recognizer {}

/// Carpeta donde se busca `libvosk.dll` y `model\`; `CLIPMACHINE_VOSK_DIR` la sustituye (pruebas).
fn base_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CLIPMACHINE_VOSK_DIR") {
        return PathBuf::from(d);
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

/// Quita tildes y signos para comparar lo oído con la frase.
fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' => 'a',
            'é' => 'e',
            'í' => 'i',
            'ó' => 'o',
            'ú' | 'ü' => 'u',
            c => c,
        })
        .filter(|c| c.is_alphabetic() || *c == ' ')
        .collect::<Vec<_>>()
        .into_iter()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `heard` contiene `phrase` como palabras completas y seguidas (ambos ya normalizados).
fn contains_phrase(heard: &str, phrase: &str) -> bool {
    !phrase.is_empty() && format!(" {heard} ").contains(&format!(" {phrase} "))
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Parecido entre dos palabras (1 = iguales). «juego» y «fuego» (0,8) no cuentan como la misma.
fn similarity(a: &str, b: &str) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let longest = a.len().max(b.len()).max(1);
    1.0 - levenshtein(&a, &b) as f32 / longest as f32
}

/// Cuántas palabras de `phrase` aparecen en `heard`, en orden y parecidas (más de 0,6), y
/// cuántas de las que faltan se parecen aunque sea un poco (0,3 o más: «dejo» por «juego»).
fn match_score(heard: &str, phrase: &str) -> (usize, usize) {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    let tokens: Vec<&str> = heard.split_whitespace().collect();
    let (mut at, mut matched, mut weak) = (0, 0, 0);
    for w in &words {
        let rest = &tokens[at.min(tokens.len())..];
        if let Some(k) = rest.iter().position(|t| similarity(w, t) > 0.6) {
            at += k + 1;
            matched += 1;
        } else if rest.iter().any(|t| similarity(w, t) >= 0.3) {
            weak += 1;
        }
    }
    (matched, weak)
}

/// Todos los `"text"` de la respuesta (uno, o uno por hipótesis si hay alternativas).
fn json_texts(json: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(i) = rest.find("\"text\"") {
        out.push(json_field(&rest[i..], "text"));
        rest = &rest[i + 6..];
    }
    out
}

/// Extrae el valor de `"clave" : "valor"` de la respuesta JSON de Vosk.
fn json_field(json: &str, key: &str) -> String {
    let pat = format!("\"{key}\"");
    let Some(i) = json.find(&pat) else { return String::new() };
    let rest = &json[i + pat.len()..];
    let Some(a) = rest.find('"') else { return String::new() };
    let rest = &rest[a + 1..];
    rest.find('"').map(|b| rest[..b].to_string()).unwrap_or_default()
}

impl Recognizer {
    pub fn new(phrase: &str) -> Result<Self, String> {
        let dir = base_dir();
        let dll = dir.join("libvosk.dll");
        let model_dir = dir.join("model");
        if !model_dir.join("am").exists() {
            return Err(format!("falta el modelo de voz en {}", model_dir.display()));
        }
        unsafe {
            let lib = Library::new(&dll).map_err(|e| format!("no se pudo cargar {}: {e}", dll.display()))?;
            let sym = |name: &[u8]| format!("falta {} en libvosk.dll", String::from_utf8_lossy(&name[..name.len() - 1]));
            let set_log: libloading::Symbol<SetLog> = lib.get(b"vosk_set_log_level\0").map_err(|_| sym(b"vosk_set_log_level\0"))?;
            set_log(-1);
            let model_new: libloading::Symbol<ModelNew> = lib.get(b"vosk_model_new\0").map_err(|_| sym(b"vosk_model_new\0"))?;
            let rec_new: libloading::Symbol<RecNewGrm> = lib.get(b"vosk_recognizer_new_grm\0").map_err(|_| sym(b"vosk_recognizer_new_grm\0"))?;
            let path = CString::new(model_dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
            let model = model_new(path.as_ptr());
            if model.is_null() {
                return Err("no se pudo cargar el modelo de voz".into());
            }
            let words = normalize(phrase);
            let tokens: Vec<&str> = words.split_whitespace().collect();
            let mut variants = vec![words.clone()];
            if tokens.len() >= 4 {
                variants.push(tokens[1..].join(" "));
                variants.push(tokens[..tokens.len() - 1].join(" "));
            }
            let listed: Vec<String> = variants.iter().map(|v| format!("\"{v}\"")).collect();
            let grammar = CString::new(format!("[{}, \"[unk]\"]", listed.join(", "))).map_err(|e| e.to_string())?;
            let rec = rec_new(model, 16_000.0, grammar.as_ptr());
            if rec.is_null() {
                let free: libloading::Symbol<ModelFree> = lib.get(b"vosk_model_free\0").map_err(|_| sym(b"vosk_model_free\0"))?;
                free(model);
                return Err("no se pudo crear el reconocedor".into());
            }
            let mut verifier = std::ptr::null_mut();
            if words.split_whitespace().count() >= VERIFY_FROM_WORDS {
                let new_free: libloading::Symbol<RecNew> = lib.get(b"vosk_recognizer_new\0").map_err(|_| sym(b"vosk_recognizer_new\0"))?;
                verifier = new_free(model, 16_000.0);
                // Varias hipótesis: al hablar deprisa la buena suele ir de segunda o tercera.
                if let (false, Ok(alt)) = (verifier.is_null(), lib.get::<SetAlternatives>(b"vosk_recognizer_set_max_alternatives\0")) {
                    alt(verifier, 5);
                }
            }
            Ok(Self { phrase: words, variants, model, rec, verifier, candidate: None, last_free: None, lib })
        }
    }

    /// Procesa audio mono de 16 kHz. `true` si se oyó la frase.
    pub fn feed(&mut self, pcm: &[i16]) -> bool {
        unsafe {
            let (Ok(accept), Ok(result), Ok(partial), Ok(reset)) = (
                self.lib.get::<RecAccept>(b"vosk_recognizer_accept_waveform_s\0"),
                self.lib.get::<RecText>(b"vosk_recognizer_result\0"),
                self.lib.get::<RecText>(b"vosk_recognizer_partial_result\0"),
                self.lib.get::<RecReset>(b"vosk_recognizer_reset\0"),
            ) else {
                return false;
            };
            let done = accept(self.rec, pcm.as_ptr(), pcm.len() as c_int) == 1;
            let json = CStr::from_ptr(if done { result(self.rec) } else { partial(self.rec) }).to_string_lossy().into_owned();
            // Con `[unk]` en la gramática, «oye graba eso» llega como «[unk] graba eso»: se
            // quitan esas marcas y basta con que la frase aparezca como palabras seguidas.
            let raw = json_field(&json, if done { "text" } else { "partial" }).replace("[unk]", " ");
            let heard = normalize(&raw);
            let grammar_hit = self.variants.iter().any(|v| contains_phrase(&heard, v));
            if done && !heard.is_empty() {
                tracing::info!("voz: oí '{heard}'{}", if grammar_hit { " -> coincide" } else { "" });
            }
            if grammar_hit && !done {
                reset(self.rec);
            }
            if self.verifier.is_null() {
                return grammar_hit;
            }

            // Frase larga: lo decide el texto libre del mismo enunciado. Vale si trae todas
            // las palabras (aunque la gramática no lo oyera) o, si la gramática sí oyó la
            // frase, si falta solo una palabra que al menos se parece.
            let now = Instant::now();
            if grammar_hit {
                self.candidate = Some(now);
            }
            if self.candidate.is_some_and(|t| t.elapsed() > PAIR_WINDOW) {
                self.candidate = None;
            }
            let free_done = accept(self.verifier, pcm.as_ptr(), pcm.len() as c_int) == 1;
            let mut text = None;
            if free_done {
                let json = CStr::from_ptr(result(self.verifier)).to_string_lossy().into_owned();
                let mut options: Vec<String> = json_texts(&json).iter().map(|t| normalize(t)).filter(|t| !t.is_empty()).collect();
                // La hipótesis que mejor encaja con la frase (la primera si ninguna encaja).
                let n = self.phrase.split_whitespace().count();
                options.sort_by_key(|t| std::cmp::Reverse(match_score(t, &self.phrase).0.min(n)));
                if let Some(t) = options.into_iter().next() {
                    tracing::info!("voz: texto libre '{t}'");
                    self.last_free = Some((now, t.clone()));
                    text = Some(t);
                }
            } else if grammar_hit {
                // La gramática llegó después de que terminara el texto libre.
                text = self.last_free.as_ref().filter(|(when, _)| *when + Duration::from_millis(500) >= now).map(|(_, t)| t.clone());
            }
            let Some(text) = text else { return false };
            let ok = self.decide(&text, self.candidate.is_some());
            if !ok && self.candidate.is_some() {
                tracing::info!("voz: descartado, el texto libre '{text}' no es '{}'", self.phrase);
            }
            if ok || free_done {
                self.candidate = None;
            }
            if ok {
                self.last_free = None;
                if let Ok(r) = self.lib.get::<RecReset>(b"vosk_recognizer_reset\0") {
                    r(self.verifier);
                }
            }
            ok
        }
    }

    fn decide(&self, text: &str, candidate: bool) -> bool {
        let n = self.phrase.split_whitespace().count();
        let (matched, weak) = match_score(text, &self.phrase);
        matched == n || (candidate && n >= 4 && matched + 1 == n && weak == 1)
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        unsafe {
            if let (Ok(rf), Ok(mf)) = (self.lib.get::<RecFree>(b"vosk_recognizer_free\0"), self.lib.get::<ModelFree>(b"vosk_model_free\0")) {
                rf(self.rec);
                if !self.verifier.is_null() {
                    rf(self.verifier);
                }
                mf(self.model);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{contains_phrase, match_score};

    #[test]
    fn phrase_match_is_by_whole_words() {
        assert!(contains_phrase("graba eso", "graba eso"));
        assert!(contains_phrase("oye graba eso ya", "graba eso"));
        assert!(!contains_phrase("graba esos", "graba eso"));
        assert!(!contains_phrase("graba", "graba eso"));
        assert!(!contains_phrase("", "graba eso"));
    }

    #[test]
    fn alternatives_are_all_read() {
        let json = r#"{"alternatives":[{"confidence":240.1,"text":"vaya miedo de juego"},{"confidence":230.0,"text":"vaya mierda de juego"}]}"#;
        assert_eq!(super::json_texts(json), vec!["vaya miedo de juego", "vaya mierda de juego"]);
        assert_eq!(super::json_texts(r#"{ "text" : "hola" }"#), vec!["hola"]);
    }

    #[test]
    fn long_phrases_are_scored_word_by_word() {
        let p = "vaya mierda de juego";
        assert_eq!(match_score("vaya mierda de juego", p), (4, 0));
        assert_eq!(match_score("eh vaya mierda de juego tio", p), (4, 0));
        assert_eq!(match_score("vaya miedo de juego", p), (4, 0), "mierda/miedo se parecen");
        // Cambiar una palabra por otra que no se parece no vale.
        assert_eq!(match_score("vaya mierda de canal", p), (3, 0));
        // Una palabra mal oída pero parecida sí cuenta como casi.
        assert_eq!(match_score("vaya mierda de dejo", p), (3, 1));
        assert!(match_score("mierda de juego vaya", p).0 < 4, "el orden importa");
    }
}
