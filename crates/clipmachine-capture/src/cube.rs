//! Parser de LUTs 3D en formato Adobe/Resolve `.cube`.

use crate::GraphicsError;

#[derive(Debug)]
pub struct CubeLut {
    pub size: u32,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    /// RGBA, el rojo es el índice que varía más rápido (igual que Texture3D).
    pub data: Vec<[f32; 4]>,
}

impl CubeLut {
    pub fn parse(text: &str) -> Result<Self, GraphicsError> {
        let err = |line: usize, msg: &str| GraphicsError::Lut(format!("línea {line}: {msg}"));
        let mut size = 0u32;
        let mut domain_min = [0.0; 3];
        let mut domain_max = [1.0; 3];
        let mut data = Vec::new();

        for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let n = n + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("TITLE") {
                continue;
            }
            let mut words = line.split_whitespace();
            let head = words.next().expect("línea no vacía");
            let triple = |words: std::str::SplitWhitespace| -> Result<[f32; 3], GraphicsError> {
                let v: Vec<f32> = words
                    .map(|w| w.parse::<f32>().map_err(|_| err(n, "número inválido")))
                    .collect::<Result<_, _>>()?;
                match v[..] {
                    [a, b, c] if v.iter().all(|x| x.is_finite()) => Ok([a, b, c]),
                    _ => Err(err(n, "se esperaban 3 valores finitos")),
                }
            };
            match head {
                "LUT_3D_SIZE" => {
                    size = words.next().and_then(|w| w.parse().ok()).ok_or_else(|| err(n, "tamaño inválido"))?;
                    if !(2..=129).contains(&size) {
                        return Err(err(n, "LUT_3D_SIZE fuera de 2..=129"));
                    }
                }
                "DOMAIN_MIN" => domain_min = triple(words)?,
                "DOMAIN_MAX" => domain_max = triple(words)?,
                "LUT_1D_SIZE" => return Err(err(n, "solo se admiten LUTs 3D")),
                _ => {
                    let [r, g, b] = triple(line.split_whitespace())?;
                    data.push([r, g, b, 1.0]);
                }
            }
        }

        let expected = (size as usize).pow(3);
        if size == 0 || data.len() != expected {
            return Err(GraphicsError::Lut(format!("se esperaban {expected} entradas, hay {}", data.len())));
        }
        if (0..3).any(|i| domain_max[i] <= domain_min[i]) {
            return Err(GraphicsError::Lut("DOMAIN_MAX debe ser mayor que DOMAIN_MIN".into()));
        }
        Ok(Self { size, domain_min, domain_max, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_identity() {
        let mut s = String::from("TITLE \"id\"\n# c\nLUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    s += &format!("{r} {g} {b}\n");
                }
            }
        }
        let lut = CubeLut::parse(&s).unwrap();
        assert_eq!((lut.size, lut.data.len()), (2, 8));
        assert_eq!(lut.data[1], [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(CubeLut::parse("LUT_3D_SIZE 2\n0 0 0\n").is_err());
        assert!(CubeLut::parse("LUT_1D_SIZE 4\n").is_err());
        assert!(CubeLut::parse("LUT_3D_SIZE 2\n0 0 nan\n").is_err());
    }
}
