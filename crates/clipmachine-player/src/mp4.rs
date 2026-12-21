//! Lector mínimo de los MP4 que escribe `clipmachine-muxer`: una pista H.264 y N pistas
//! AAC-LC crudas. No sirve para MP4 arbitrarios (un solo `stsd`, sin fragmentos).

pub struct VideoSample {
    pub pts_us: u64,
    pub duration_us: u32,
    pub key: bool,
    /// Annex B; los fotogramas clave llevan delante SPS y PPS.
    pub data: Vec<u8>,
}

pub struct AudioTrack {
    pub name: String,
    /// Unidades de acceso AAC-LC crudas (1024 muestras a 48 kHz cada una).
    pub packets: Vec<Vec<u8>>,
}

pub struct Mp4Clip {
    pub width: u32,
    pub height: u32,
    pub video: Vec<VideoSample>,
    pub audio: Vec<AudioTrack>,
}

impl Mp4Clip {
    pub fn duration_us(&self) -> u64 {
        self.video.last().map_or(0, |s| s.pts_us + u64::from(s.duration_us))
    }
}

fn be32(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "MP4 truncado".to_string())
}

fn be16(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 2).map(|s| u32::from(u16::from_be_bytes([s[0], s[1]]))).ok_or_else(|| "MP4 truncado".to_string())
}

/// Hijos directos de un box: (tipo, cuerpo).
fn children(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut o = 0;
    while o + 8 <= data.len() {
        let size = u32::from_be_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as usize;
        let kind = [data[o + 4], data[o + 5], data[o + 6], data[o + 7]];
        let (head, size) = if size == 1 && o + 16 <= data.len() {
            let big = u64::from_be_bytes(data[o + 8..o + 16].try_into().expect("8 bytes")) as usize;
            (16, big)
        } else if size == 0 {
            (8, data.len() - o)
        } else {
            (8, size)
        };
        if size < head || o + size > data.len() {
            break;
        }
        out.push((kind, &data[o + head..o + size]));
        o += size;
    }
    out
}

fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(data).into_iter().find(|(k, _)| k == kind).map(|(_, b)| b)
}

struct Table {
    sizes: Vec<u32>,
    /// Duración de cada muestra en unidades de la pista.
    deltas: Vec<u32>,
    offsets: Vec<u64>,
    keys: Option<Vec<u32>>,
}

fn parse_table(stbl: &[u8]) -> Result<Table, String> {
    let miss = |n: &str| format!("falta {n} en el MP4");
    let stsz = find(stbl, b"stsz").ok_or_else(|| miss("stsz"))?;
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let sizes: Vec<u32> = if fixed != 0 {
        vec![fixed; count]
    } else {
        (0..count).map(|i| be32(stsz, 12 + i * 4)).collect::<Result<_, _>>()?
    };
    let stts = find(stbl, b"stts").ok_or_else(|| miss("stts"))?;
    let mut deltas = Vec::with_capacity(count);
    for i in 0..be32(stts, 4)? as usize {
        let n = be32(stts, 8 + i * 8)?;
        let d = be32(stts, 12 + i * 8)?;
        deltas.extend(std::iter::repeat_n(d, n as usize));
    }
    deltas.resize(count, deltas.last().copied().unwrap_or(0));
    let stco = find(stbl, b"stco").ok_or_else(|| miss("stco"))?;
    let chunk_offsets: Vec<u64> =
        (0..be32(stco, 4)? as usize).map(|i| be32(stco, 8 + i * 4).map(u64::from)).collect::<Result<_, _>>()?;
    let stsc = find(stbl, b"stsc").ok_or_else(|| miss("stsc"))?;
    let runs: Vec<(u32, u32)> = (0..be32(stsc, 4)? as usize)
        .map(|i| Ok((be32(stsc, 8 + i * 12)?, be32(stsc, 12 + i * 12)?)))
        .collect::<Result<_, String>>()?;
    let mut offsets = Vec::with_capacity(count);
    let mut sample = 0usize;
    for (c, &chunk) in chunk_offsets.iter().enumerate() {
        let per = runs.iter().rev().find(|(first, _)| *first as usize <= c + 1).map_or(1, |r| r.1) as usize;
        let mut o = chunk;
        for _ in 0..per {
            if sample >= count {
                break;
            }
            offsets.push(o);
            o += u64::from(sizes[sample]);
            sample += 1;
        }
    }
    if offsets.len() != count {
        return Err("tablas de muestras incoherentes".into());
    }
    let keys = find(stbl, b"stss")
        .map(|b| (0..be32(b, 4)? as usize).map(|i| be32(b, 8 + i * 4)).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    Ok(Table { sizes, deltas, offsets, keys })
}

fn handler_name(mdia: &[u8]) -> String {
    find(mdia, b"hdlr")
        .and_then(|h| h.get(24..))
        .map(|n| String::from_utf8_lossy(n.split(|&b| b == 0).next().unwrap_or_default()).into_owned())
        .unwrap_or_default()
}

/// Lee y separa las pistas del MP4 en memoria.
pub fn parse(file: &[u8]) -> Result<Mp4Clip, String> {
    let moov = find(file, b"moov").ok_or("no es un MP4 de Poro (sin moov)")?;
    let mut clip = Mp4Clip { width: 0, height: 0, video: Vec::new(), audio: Vec::new() };
    for (kind, trak) in children(moov) {
        if &kind != b"trak" {
            continue;
        }
        let mdia = find(trak, b"mdia").ok_or("trak sin mdia")?;
        let mdhd = find(mdia, b"mdhd").ok_or("trak sin mdhd")?;
        let timescale = u64::from(be32(mdhd, 12)?.max(1));
        let hdlr_type = find(mdia, b"hdlr").and_then(|h| h.get(8..12)).unwrap_or_default();
        let stbl = find(find(mdia, b"minf").ok_or("sin minf")?, b"stbl").ok_or("sin stbl")?;
        let table = parse_table(stbl)?;
        let slice = |i: usize| -> Result<&[u8], String> {
            let o = table.offsets[i] as usize;
            file.get(o..o + table.sizes[i] as usize).ok_or_else(|| "muestra fuera del archivo".to_string())
        };
        match hdlr_type {
            b"vide" => {
                let stsd = find(stbl, b"stsd").ok_or("sin stsd")?;
                let avc1 = children(&stsd[8..]).into_iter().find(|(k, _)| k == b"avc1").ok_or("sin avc1")?.1;
                clip.width = be16(avc1, 24)?;
                clip.height = be16(avc1, 26)?;
                let avcc = find(avc1.get(78..).unwrap_or_default(), b"avcC").ok_or("sin avcC")?;
                let mut header = Vec::new();
                let mut o = 6;
                let sps_n = (avcc.get(5).copied().unwrap_or(0) & 0x1f) as usize;
                for _ in 0..sps_n {
                    let len = be16(avcc, o)? as usize;
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(avcc.get(o + 2..o + 2 + len).ok_or("SPS truncado")?);
                    o += 2 + len;
                }
                let pps_n = avcc.get(o).copied().unwrap_or(0) as usize;
                o += 1;
                for _ in 0..pps_n {
                    let len = be16(avcc, o)? as usize;
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(avcc.get(o + 2..o + 2 + len).ok_or("PPS truncado")?);
                    o += 2 + len;
                }
                let mut t = 0u64;
                for i in 0..table.sizes.len() {
                    let raw = slice(i)?;
                    let key = table.keys.as_ref().is_none_or(|k| k.contains(&(i as u32 + 1)));
                    let mut data = Vec::with_capacity(raw.len() + header.len() + 16);
                    if key {
                        data.extend_from_slice(&header);
                    }
                    let mut p = 0;
                    while p + 4 <= raw.len() {
                        let len = be32(raw, p)? as usize;
                        data.extend_from_slice(&[0, 0, 0, 1]);
                        data.extend_from_slice(raw.get(p + 4..p + 4 + len).ok_or("NAL truncado")?);
                        p += 4 + len;
                    }
                    clip.video.push(VideoSample {
                        pts_us: t * 1_000_000 / timescale,
                        duration_us: (u64::from(table.deltas[i]) * 1_000_000 / timescale) as u32,
                        key,
                        data,
                    });
                    t += u64::from(table.deltas[i]);
                }
            }
            b"soun" => {
                let packets = (0..table.sizes.len()).map(|i| slice(i).map(<[u8]>::to_vec)).collect::<Result<_, _>>()?;
                clip.audio.push(AudioTrack { name: handler_name(mdia), packets });
            }
            _ => {}
        }
    }
    if clip.video.is_empty() {
        return Err("el clip no tiene vídeo".into());
    }
    Ok(clip)
}

#[cfg(test)]
mod tests {
    /// Con un clip real (variable CLIPMACHINE_TEST_CLIP): demuxa, decodifica y comprueba que suena.
    #[test]
    #[ignore]
    fn real_clip_decodes() {
        let path = std::env::var("CLIPMACHINE_TEST_CLIP").unwrap();
        let clip = super::parse(&std::fs::read(path).unwrap()).unwrap();
        println!("{}x{} {} fotogramas, {:.1}s", clip.width, clip.height, clip.video.len(), clip.duration_us() as f64 / 1e6);
        for t in &clip.audio {
            let pcm = crate::audio::decode(&t.packets).unwrap();
            let peak = pcm.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            println!("{}: {} paquetes, {} muestras, pico {peak:.3}", t.name, t.packets.len(), pcm.len());
        }
    }

    use super::*;
    use clipmachine_core::{AudioClipTrack, ClipSnapshot, EncodedAudioPacket, EncodedVideoPacket};
    use clipmachine_muxer::{ClipMuxer, Mp4Muxer};
    use std::sync::Arc;

    #[test]
    fn muxer_output_roundtrips() {
        let idr: Vec<u8> = [&[0, 0, 0, 1, 0x67, 1, 2, 3, 0xaa][..], &[0, 0, 0, 1, 0x68, 4, 5], &[0, 0, 0, 1, 0x65, 9, 9, 9, 9]].concat();
        let p: Vec<u8> = [&[0, 0, 0, 1, 0x41, 7, 7, 7][..]].concat();
        let video = (0..10u64)
            .map(|i| EncodedVideoPacket {
                pts_us: 1_000_000 + i * 16_667,
                duration_us: 16_667,
                sequence: i,
                is_idr: i == 0,
                payload: Arc::from(if i == 0 { idr.clone() } else { p.clone() }),
            })
            .collect();
        let packets = (0..20u64)
            .map(|i| EncodedAudioPacket {
                pts_us: 1_000_000 + i * 21_333,
                sample_count: 1024,
                sample_rate: 48_000,
                silent: false,
                payload: Arc::from(vec![i as u8; 30]),
            })
            .collect();
        let snap = ClipSnapshot {
            base_qpc: 1_000_000,
            end_qpc: 1_200_000,
            width: 1280,
            height: 720,
            video,
            audio: vec![AudioClipTrack { name: "Sistema".into(), packets }],
        };
        let path = std::env::temp_dir().join("clipmachine_player_rt.mp4");
        Mp4Muxer.write_clip(snap, &path).unwrap();
        let clip = parse(&std::fs::read(&path).unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!((clip.width, clip.height), (1280, 720));
        assert_eq!(clip.video.len(), 10);
        assert!(clip.video[0].key && !clip.video[1].key);
        assert!(clip.video[0].data.starts_with(&[0, 0, 0, 1, 0x67]));
        assert_eq!(clip.audio.len(), 1);
        assert_eq!(clip.audio[0].name, "Sistema");
        assert_eq!(clip.audio[0].packets.len(), 20);
        assert_eq!(clip.audio[0].packets[3], vec![3u8; 30]);
    }
}
