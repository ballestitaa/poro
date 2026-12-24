//! Muxer MP4 mínimo con escritura atómica `.tmp` -> rename.
//! Una pista de vídeo H.264 (90 kHz) y N pistas AAC-LC de 48 kHz. Las pistas
//! que solo contienen silencio digital se omiten.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use clipmachine_core::{ClipSnapshot, EncodedAudioPacket};

const TIMESCALE: u32 = 90_000;
const AUDIO_RATE: u32 = 48_000;
const AAC_FRAME: u32 = 1024;
/// Muestras de retardo neto del codificador AAC de Media Foundation. Medido con
/// un impulso (test `dump_impulse_as_adts`): 0, el MFT ya descarta su priming.
/// Si cambia de valor, el edit list lo salta para no retrasar el audio.
pub const AAC_PRIMING: u32 = 0;

#[derive(Debug, thiserror::Error)]
pub enum MuxError {
    #[error("E/S: {0}")]
    Io(#[from] io::Error),
    #[error("el snapshot no contiene vídeo")]
    Empty,
    #[error("el primer IDR no contiene SPS/PPS")]
    MissingParameterSets,
    #[error("clip demasiado grande para MP4 de 32 bits")]
    TooLarge,
}

#[derive(Clone, Debug)]
pub struct ClipMetadata {
    pub path: PathBuf,
    pub frames: usize,
    pub duration_us: u64,
    pub bytes: u64,
    /// Pistas de audio que sí entraron en el archivo, en orden.
    pub audio_tracks: Vec<String>,
}

/// Muxer de clips a disco.
pub trait ClipMuxer: Send {
    fn write_clip(&self, snapshot: ClipSnapshot, out_path: &Path) -> Result<ClipMetadata, MuxError>;
}

#[derive(Default)]
pub struct Mp4Muxer;

struct Video<'a> {
    snap: &'a ClipSnapshot,
    /// Bytes de cada frame ya en formato MP4 (longitud + NAL).
    sizes: &'a [u32],
    deltas: &'a [u32],
    sps: &'a [u8],
    pps: &'a [u8],
}

struct Audio<'a> {
    name: &'a str,
    packets: &'a [EncodedAudioPacket],
    /// Retardo del primer paquete respecto al inicio del clip, en ticks de 90 kHz.
    start: u64,
}

impl ClipMuxer for Mp4Muxer {
    fn write_clip(&self, snap: ClipSnapshot, out_path: &Path) -> Result<ClipMetadata, MuxError> {
        if snap.video.is_empty() {
            return Err(MuxError::Empty);
        }
        let mut sps = None;
        let mut pps = None;
        // Los NAL se escriben directamente desde los paquetes del búfer: copiarlos antes duplicaría
        // el clip en memoria justo al guardarlo.
        let mut samples: Vec<Vec<&[u8]>> = Vec::with_capacity(snap.video.len());
        for packet in &snap.video {
            let mut sample = Vec::with_capacity(1);
            for nal in nal_units(&packet.payload) {
                match nal[0] & 0x1f {
                    7 => sps = sps.or(Some(nal.to_vec())),
                    8 => pps = pps.or(Some(nal.to_vec())),
                    9 => {} // AUD
                    _ => sample.push(nal),
                }
            }
            samples.push(sample);
        }
        let (Some(sps), Some(pps)) = (sps, pps) else { return Err(MuxError::MissingParameterSets) };
        if sps.len() < 4 {
            return Err(MuxError::MissingParameterSets);
        }

        // Ticks acumulados desde la base para que el redondeo no derive.
        let ticks = |us: u64| (u128::from(us) * u128::from(TIMESCALE) / 1_000_000) as u64;
        let pts: Vec<u64> = snap.video.iter().map(|p| ticks(p.pts_us - snap.base_qpc)).collect();
        let last = snap.video.last().expect("no vacío");
        let end = ticks(last.pts_us - snap.base_qpc + u64::from(last.duration_us));
        let deltas: Vec<u32> = (0..pts.len())
            .map(|i| (pts.get(i + 1).copied().unwrap_or(end).saturating_sub(pts[i])).max(1) as u32)
            .collect();

        let audio: Vec<Audio> = snap
            .audio
            .iter()
            .filter(|t| t.packets.iter().any(|p| !p.silent))
            .map(|t| Audio {
                name: &t.name,
                packets: &t.packets,
                start: ticks(t.packets[0].pts_us.saturating_sub(snap.base_qpc)),
            })
            .collect();

        let sizes: Vec<u32> = samples.iter().map(|s| s.iter().map(|nal| nal.len() as u32 + 4).sum()).collect();
        let video_len: u64 = sizes.iter().map(|&s| u64::from(s)).sum();
        let audio_lens: Vec<u64> =
            audio.iter().map(|t| t.packets.iter().map(|p| p.payload.len() as u64).sum()).collect();
        let data_len = video_len + audio_lens.iter().sum::<u64>();
        if data_len > u64::from(u32::MAX - (64 << 20)) {
            return Err(MuxError::TooLarge);
        }

        let video = Video { snap: &snap, sizes: &sizes, deltas: &deltas, sps: &sps, pps: &pps };
        let ftyp = boxed(b"ftyp", &[b"isom".as_slice(), &512u32.to_be_bytes(), b"isomiso2avc1mp41"].concat());
        // moov antes de mdat (faststart): su tamaño no depende de los offsets.
        let build = |first: u32| {
            let mut offsets = vec![first, first + video_len as u32];
            for len in &audio_lens[..audio.len().saturating_sub(1)] {
                offsets.push(offsets[offsets.len() - 1] + *len as u32);
            }
            moov(&video, &audio, &offsets)
        };
        let first = (ftyp.len() + build(0).len() + 8) as u32;
        let moov = build(first);

        let mut tmp = out_path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        if let Some(dir) = out_path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let write = || -> io::Result<()> {
            let mut w = BufWriter::new(fs::File::create(&tmp)?);
            w.write_all(&ftyp)?;
            w.write_all(&moov)?;
            w.write_all(&(data_len as u32 + 8).to_be_bytes())?;
            w.write_all(b"mdat")?;
            for nal in samples.iter().flatten() {
                w.write_all(&(nal.len() as u32).to_be_bytes())?;
                w.write_all(nal)?;
            }
            for t in &audio {
                for p in t.packets {
                    w.write_all(&p.payload)?;
                }
            }
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            fs::rename(&tmp, out_path)
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(ClipMetadata {
            path: out_path.to_path_buf(),
            frames: samples.len(),
            duration_us: end * 1_000_000 / u64::from(TIMESCALE),
            bytes: u64::from(first) + data_len,
            audio_tracks: audio.iter().map(|t| t.name.to_string()).collect(),
        })
    }
}

/// Separa un Access Unit Annex-B en NAL units (sin start codes).
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    // El tercer byte decide cuánto se puede avanzar: casi siempre, los tres de golpe.
    while i + 3 <= data.len() {
        match data[i + 2] {
            0 => i += 1,
            1 if data[i] == 0 && data[i + 1] == 0 => {
                starts.push(i + 3);
                i += 3;
            }
            _ => i += 3,
        }
    }
    (0..starts.len()).filter_map(move |k| {
        let mut end = starts.get(k + 1).map_or(data.len(), |s| s - 3);
        // Ceros finales: parte del start code de 4 bytes siguiente.
        while end > starts[k] && data[end - 1] == 0 {
            end -= 1;
        }
        (end > starts[k]).then(|| &data[starts[k]..end])
    })
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// Box con version=0 y flags.
fn full(kind: &[u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
    boxed(kind, &[flags.to_be_bytes().as_slice(), body].concat())
}

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

/// `offsets[0]` = vídeo; `offsets[1..]` = pistas de audio.
fn moov(video: &Video, audio: &[Audio], offsets: &[u32]) -> Vec<u8> {
    let video_trak = video_trak(video, offsets[0]);
    let audio_traks: Vec<(Vec<u8>, u32)> =
        audio.iter().enumerate().map(|(i, t)| audio_trak(t, i as u32 + 2, offsets[i + 1])).collect();
    let duration = audio_traks.iter().map(|(_, d)| *d).chain([video.deltas.iter().sum()]).max().unwrap_or(0);

    let mut mvhd = u32s(&[0, 0, TIMESCALE, duration, 0x10000]);
    mvhd.extend_from_slice(&[1, 0, 0, 0]); // volumen + reservado
    mvhd.extend(u32s(&[0, 0]));
    mvhd.extend(u32s(&MATRIX));
    mvhd.extend(u32s(&[0; 6]));
    mvhd.extend(u32s(&[audio.len() as u32 + 2])); // next_track_ID

    let mut body = full(b"mvhd", 0, &mvhd);
    body.extend(video_trak);
    for (trak, _) in audio_traks {
        body.extend(trak);
    }
    boxed(b"moov", &body)
}

fn tkhd(id: u32, duration: u32, volume: u32, w: u32, h: u32) -> Vec<u8> {
    let mut b = u32s(&[0, 0, id, 0, duration, 0, 0, 0, volume << 16]);
    b.extend(u32s(&MATRIX));
    b.extend(u32s(&[w << 16, h << 16]));
    full(b"tkhd", 7, &b)
}

fn mdhd(timescale: u32, duration: u32) -> Vec<u8> {
    let mut b = u32s(&[0, 0, timescale, duration]);
    b.extend_from_slice(&[0x55, 0xc4, 0, 0]); // idioma "und"
    full(b"mdhd", 0, &b)
}

fn hdlr(kind: &[u8; 4], name: &str) -> Vec<u8> {
    let mut b = u32s(&[0]);
    b.extend_from_slice(kind);
    b.extend(u32s(&[0, 0, 0]));
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    full(b"hdlr", 0, &b)
}

fn dinf() -> Vec<u8> {
    boxed(b"dinf", &full(b"dref", 0, &[u32s(&[1]), full(b"url ", 1, &[])].concat()))
}

fn video_trak(v: &Video, data_offset: u32) -> Vec<u8> {
    let duration: u32 = v.deltas.iter().sum();
    let (w, h) = (v.snap.width, v.snap.height);

    let mut avcc = vec![1, v.sps[1], v.sps[2], v.sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(v.sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(v.sps);
    avcc.push(1);
    avcc.extend_from_slice(&(v.pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(v.pps);
    if matches!(v.sps[1], 100 | 110 | 122 | 144) {
        avcc.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]); // 4:2:0, 8 bits
    }

    let mut avc1 = vec![0; 6];
    avc1.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1.extend_from_slice(&[0; 16]);
    avc1.extend_from_slice(&(w as u16).to_be_bytes());
    avc1.extend_from_slice(&(h as u16).to_be_bytes());
    avc1.extend(u32s(&[0x0048_0000, 0x0048_0000, 0]));
    avc1.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1.extend_from_slice(&[0; 32]);
    avc1.extend_from_slice(&[0, 0x18, 0xff, 0xff]);
    avc1.extend(boxed(b"avcC", &avcc));
    // BT.709, rango limitado.
    avc1.extend(boxed(b"colr", &[b"nclx".as_slice(), &[0, 1, 0, 1, 0, 1, 0]].concat()));

    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in v.deltas {
        match runs.last_mut() {
            Some((n, last)) if *last == d => *n += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut stts = u32s(&[runs.len() as u32]);
    stts.extend(runs.iter().flat_map(|&(n, d)| u32s(&[n, d])));

    let sync: Vec<u32> = (1u32..).zip(&v.snap.video).filter(|(_, p)| p.is_idr).map(|(i, _)| i).collect();
    let count = v.sizes.len() as u32;
    let mut stsz = u32s(&[0, count]);
    stsz.extend(u32s(v.sizes));

    let stbl = [
        full(b"stsd", 0, &[u32s(&[1]), boxed(b"avc1", &avc1)].concat()),
        full(b"stts", 0, &stts),
        full(b"stss", 0, &[u32s(&[sync.len() as u32]), u32s(&sync)].concat()),
        full(b"stsc", 0, &u32s(&[1, 1, count, 1])),
        full(b"stsz", 0, &stsz),
        full(b"stco", 0, &u32s(&[1, data_offset])),
    ]
    .concat();
    let minf = [full(b"vmhd", 1, &[0; 8]), dinf(), boxed(b"stbl", &stbl)].concat();
    let mdia = [mdhd(TIMESCALE, duration), hdlr(b"vide", "Video"), boxed(b"minf", &minf)].concat();
    boxed(b"trak", &[tkhd(1, duration, 0, w, h), boxed(b"mdia", &mdia)].concat())
}

/// Descriptor MPEG-4 con longitud de un byte (todos son < 128).
fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    [&[tag, body.len() as u8][..], body].concat()
}

/// Devuelve el `trak` y su duración en ticks de película.
fn audio_trak(t: &Audio, id: u32, data_offset: u32) -> (Vec<u8>, u32) {
    let count = t.packets.len() as u32;
    let media_dur = count * AAC_FRAME;
    // Audio útil = todo salvo el retardo del codificador.
    let play_ticks = (u64::from(media_dur.saturating_sub(AAC_PRIMING)) * u64::from(TIMESCALE) / u64::from(AUDIO_RATE)) as u32;
    let movie_dur = t.start as u32 + play_ticks;

    // AudioSpecificConfig: AAC-LC, 48 kHz (índice 3), estéreo.
    let asc = [0x11, 0x90];
    let decoder_config = descriptor(
        4,
        &[&[0x40, 0x15, 0, 0, 0][..], &u32s(&[24_000 * 8, 24_000 * 8]), &descriptor(5, &asc)].concat(),
    );
    let es = descriptor(3, &[&[0, id as u8, 0][..], &decoder_config, &descriptor(6, &[2])].concat());

    let mut mp4a = vec![0; 6];
    mp4a.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    mp4a.extend_from_slice(&[0; 8]);
    mp4a.extend_from_slice(&2u16.to_be_bytes()); // canales
    mp4a.extend_from_slice(&16u16.to_be_bytes());
    mp4a.extend_from_slice(&[0; 4]);
    mp4a.extend(u32s(&[AUDIO_RATE << 16]));
    mp4a.extend(full(b"esds", 0, &es));

    let mut stsz = u32s(&[0, count]);
    stsz.extend(t.packets.iter().flat_map(|p| (p.payload.len() as u32).to_be_bytes()));
    let stbl = [
        full(b"stsd", 0, &[u32s(&[1]), boxed(b"mp4a", &mp4a)].concat()),
        full(b"stts", 0, &u32s(&[1, count, AAC_FRAME])),
        full(b"stsc", 0, &u32s(&[1, 1, count, 1])),
        full(b"stsz", 0, &stsz),
        full(b"stco", 0, &u32s(&[1, data_offset])),
    ]
    .concat();
    let minf = [full(b"smhd", 0, &[0; 4]), dinf(), boxed(b"stbl", &stbl)].concat();
    let mdia = [mdhd(AUDIO_RATE, media_dur), hdlr(b"soun", t.name), boxed(b"minf", &minf)].concat();

    // Edit list: silencio inicial hasta el primer paquete, luego salta el priming.
    let mut entries: Vec<[u32; 3]> = Vec::new();
    if t.start > 0 {
        entries.push([t.start as u32, u32::MAX, 0x10000]); // edición vacía (media_time -1)
    }
    entries.push([play_ticks, AAC_PRIMING, 0x10000]);
    let elst = full(b"elst", 0, &[u32s(&[entries.len() as u32]), entries.iter().flat_map(|e| u32s(e)).collect()].concat());

    let trak = boxed(
        b"trak",
        &[tkhd(id, movie_dur, 0x100, 0, 0), boxed(b"edts", &elst), boxed(b"mdia", &mdia)].concat(),
    );
    (trak, movie_dur)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use clipmachine_core::{AudioClipTrack, EncodedVideoPacket};

    use super::*;

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let au = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3, 4];
        let nals: Vec<_> = nal_units(&au).collect();
        assert_eq!(nals, [&[0x67, 1][..], &[0x68, 2], &[0x65, 3, 4]]);
    }

    #[test]
    fn finds_start_codes_at_any_offset() {
        // Contra la búsqueda byte a byte, con datos llenos de ceros y unos.
        let mut seed = 7u32;
        for len in 0..400usize {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    [0, 0, 0, 1, 1, 9][(seed >> 16) as usize % 6]
                })
                .collect();
            let (mut starts, mut i) = (Vec::new(), 0);
            while i + 3 <= data.len() {
                if data[i..i + 3] == [0, 0, 1] {
                    starts.push(i + 3);
                    i += 3;
                } else {
                    i += 1;
                }
            }
            let expected: Vec<&[u8]> = (0..starts.len())
                .map(|k| &data[starts[k]..starts.get(k + 1).map_or(data.len(), |s| s - 3)])
                .map(|nal| &nal[..nal.iter().rposition(|&b| b != 0).map_or(0, |p| p + 1)])
                .filter(|nal| !nal.is_empty())
                .collect();
            assert_eq!(nal_units(&data).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn empty_snapshot_is_an_error() {
        let r = Mp4Muxer.write_clip(ClipSnapshot::default(), Path::new("unused.mp4"));
        assert!(matches!(r, Err(MuxError::Empty)));
    }

    fn snapshot() -> ClipSnapshot {
        let idr = [0, 0, 0, 1, 0x67, 100, 0, 40, 0xac, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0, 0, 0, 1, 0x65, 1, 2, 3];
        let video = (0..30u64)
            .map(|i| EncodedVideoPacket {
                pts_us: 5_000_000 + i * 33_333,
                duration_us: 33_333,
                sequence: i,
                is_idr: i == 0,
                payload: Arc::from(if i == 0 { idr.to_vec() } else { vec![0, 0, 0, 1, 0x41, 9, 9] }),
            })
            .collect();
        let pkts = |silent: bool| {
            (0..40u64)
                .map(|i| EncodedAudioPacket {
                    pts_us: 5_010_000 + i * 21_333,
                    sample_count: 1024,
                    sample_rate: 48_000,
                    silent,
                    payload: Arc::from(vec![0x21; 50]),
                })
                .collect::<Vec<_>>()
        };
        ClipSnapshot {
            base_qpc: 5_000_000,
            end_qpc: 6_000_000,
            width: 1920,
            height: 1080,
            video,
            audio: vec![
                AudioClipTrack { name: "Sistema".into(), packets: pkts(false) },
                AudioClipTrack { name: "Spotify".into(), packets: pkts(true) },
                AudioClipTrack { name: "Vacia".into(), packets: vec![] },
            ],
        }
    }

    #[test]
    fn silent_and_empty_tracks_are_omitted() {
        let path = std::env::temp_dir().join("clipmachine_mux_test.mp4");
        let meta = Mp4Muxer.write_clip(snapshot(), &path).unwrap();
        assert_eq!(meta.audio_tracks, ["Sistema"]);
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(bytes.len() as u64, meta.bytes);
        let count = |tag: &[u8]| bytes.windows(4).filter(|w| *w == tag).count();
        assert_eq!((count(b"trak"), count(b"mp4a"), count(b"avcC")), (2, 1, 1));
        assert!(!path.with_extension("mp4.tmp").exists());
    }
}
