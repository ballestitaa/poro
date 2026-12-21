//! Decodificación de vídeo con Media Foundation (hilo propio). El reloj es el del audio:
//! el hilo espera a que la posición llegue al sello de cada fotograma y descarta los tardíos.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::audio::Shared;

const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
const ALL_STREAMS: u32 = 0xFFFF_FFFE;
/// Ancho máximo del fotograma que llega a la interfaz.
const MAX_WIDTH: usize = 1280;

pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub enum Cmd {
    Seek(u64),
    Play(bool),
    Quit,
}

pub struct Video {
    tx: Sender<Cmd>,
    pub latest: Arc<Mutex<Option<Frame>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl Video {
    pub fn spawn(path: &Path, clock: Arc<Shared>, repaint: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let out = latest.clone();
        let path = path.to_path_buf();
        let join = thread::Builder::new()
            .name("video-decode".into())
            .spawn(move || {
                if let Err(e) = run(&path, &clock, &rx, &out, &repaint) {
                    tracing::warn!("vídeo: {e}");
                }
            })
            .ok();
        Self { tx, latest, join }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct Reader {
    reader: IMFSourceReader,
    width: usize,
    height: usize,
    stride: i32,
}

fn open(path: &Path) -> Result<Reader, String> {
    let e = |what: &str, err: windows::core::Error| format!("{what}: {err}");
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).map_err(|x| e("atributos", x))?;
        let attrs = attrs.ok_or("sin atributos")?;
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .map_err(|x| e("procesado", x))?;
        attrs
            .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
            .map_err(|x| e("hardware", x))?;
        let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs)
            .map_err(|x| e("abrir", x))?;
        reader
            .SetStreamSelection(ALL_STREAMS, false)
            .map_err(|x| e("selección", x))?;
        reader
            .SetStreamSelection(FIRST_VIDEO, true)
            .map_err(|x| e("selección vídeo", x))?;
        let mt = MFCreateMediaType().map_err(|x| e("tipo", x))?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|x| e("tipo", x))?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|x| e("tipo", x))?;
        reader
            .SetCurrentMediaType(FIRST_VIDEO, None, &mt)
            .map_err(|x| e("formato NV12", x))?;
        let cur = reader
            .GetCurrentMediaType(FIRST_VIDEO)
            .map_err(|x| e("formato actual", x))?;
        let size = cur
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|x| e("tamaño", x))?;
        let (width, height) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
        let stride = cur
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(width as i32, |s| s as i32)
            .abs()
            .max(width as i32);
        Ok(Reader {
            reader,
            width,
            height,
            stride,
        })
    }
}

impl Reader {
    /// Duración del archivo en µs (0 si el contenedor no la indica).
    fn duration_us(&self) -> u64 {
        unsafe {
            self.reader
                .GetPresentationAttribute(0xFFFF_FFFF, &MF_PD_DURATION)
                .ok()
                .and_then(|pv| u64::try_from(&pv).ok())
                .map_or(0, |d| d / 10)
        }
    }

    fn seek(&self, us: u64) -> Result<(), String> {
        unsafe {
            let pos = PROPVARIANT::from((us * 10) as i64);
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &pos)
                .map_err(|e| e.to_string())
        }
    }

    /// Siguiente fotograma: (sello en µs, muestra) o `None` al final.
    fn next(&self) -> Result<Option<(u64, IMFSample)>, String> {
        unsafe {
            let (mut flags, mut ts) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            self.reader
                .ReadSample(
                    FIRST_VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| e.to_string())?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            Ok(sample.map(|s| (ts.max(0) as u64 / 10, s)))
        }
    }

    fn convert(&self, sample: &IMFSample, max_width: usize) -> Result<Frame, String> {
        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| e.to_string())?;
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            buf.Lock(&mut ptr, None, Some(&mut len))
                .map_err(|e| e.to_string())?;
            // Copia lineal antes de convertir: leer a saltos de memoria mapeada de la GPU es lento.
            let copy = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let data = copy.as_slice();
            let step = self.width.div_ceil(max_width).max(1);
            let (dw, dh) = (self.width / step, self.height / step);
            let stride = self.stride as usize;
            // NV12: plano Y seguido del plano UV intercalado (mitad de filas). El decodificador
            // alinea el alto del plano Y (1080 -> 1088), así que el alto real sale del tamaño
            // del búfer y no del alto del vídeo.
            let rows = (data.len() * 2 / (3 * stride)).max(self.height);
            let uv_base = stride * rows;
            let mut rgba = vec![255u8; dw * dh * 4];
            if data.len() >= uv_base + (self.height / 2) * stride {
                let rows_per = dh.div_ceil(4).max(1);
                let (w, base) = (self.width, uv_base);
                std::thread::scope(|scope| {
                    for (part, band) in rgba.chunks_mut(rows_per * dw * 4).enumerate() {
                        scope.spawn(move || {
                            for (r, out_row) in band.chunks_exact_mut(dw * 4).enumerate() {
                                let sy = (part * rows_per + r) * step;
                                let yrow = &data[sy * stride..sy * stride + w];
                                let uvrow =
                                    &data[base + (sy / 2) * stride..base + (sy / 2) * stride + w];
                                for (x, px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate()
                                {
                                    let sx = x * step;
                                    let c = 298 * (i32::from(yrow[sx]) - 16);
                                    let u = i32::from(uvrow[sx & !1]) - 128;
                                    let v = i32::from(uvrow[(sx & !1) + 1]) - 128;
                                    px[0] = ((c + 459 * v + 128) >> 8).clamp(0, 255) as u8;
                                    px[1] = ((c - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u8;
                                    px[2] = ((c + 541 * u + 128) >> 8).clamp(0, 255) as u8;
                                }
                            }
                        });
                    }
                });
            }
            let _ = buf.Unlock();
            Ok(Frame {
                width: dw,
                height: dh,
                rgba,
            })
        }
    }
}

/// Inicializa COM y Media Foundation en el hilo que vaya a llamar a `thumbnail`.
pub fn init_thread() -> Result<(), String> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| e.to_string())
    }
}

/// Miniatura de un clip (un fotograma a un tercio de la duración) y su duración en µs.
pub fn thumbnail(path: &Path, max_width: usize) -> Result<(Frame, u64), String> {
    let r = open(path)?;
    let duration = r.duration_us();
    let target = duration / 3;
    if target > 0 {
        r.seek(target)?;
    }
    for _ in 0..240 {
        let Some((ts, sample)) = r.next()? else { break };
        if ts + 25_000 < target {
            continue;
        }
        return Ok((r.convert(&sample, max_width)?, duration));
    }
    Err("sin fotogramas".into())
}

/// Fotograma a tamaño completo en el instante `us`.
pub fn still(path: &Path, us: u64) -> Result<Frame, String> {
    let r = open(path)?;
    // Con el clip acabado la posición cae después del último fotograma y no se leería ninguno.
    let us = us.min(r.duration_us().saturating_sub(100_000));
    r.seek(us)?;
    let mut last = None;
    // Desde el fotograma clave anterior hasta el pedido; al final del clip vale el último.
    for _ in 0..1200 {
        let Some((ts, sample)) = r.next()? else { break };
        let reached = ts + 25_000 >= us;
        last = Some(sample);
        if reached {
            break;
        }
    }
    r.convert(&last.ok_or("sin fotogramas")?, usize::MAX)
}

fn run(
    path: &Path,
    clock: &Shared,
    rx: &Receiver<Cmd>,
    out: &Mutex<Option<Frame>>,
    repaint: &dyn Fn(),
) -> Result<(), String> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| e.to_string())?;
    }
    let reader = open(path)?;
    let mut playing = false;
    let mut need_frame = true;
    let mut discard_until: Option<u64> = None;
    loop {
        let mut seek_to: Option<u64> = None;
        loop {
            let cmd = if playing || need_frame || seek_to.is_some() {
                rx.try_recv().ok()
            } else {
                rx.recv_timeout(Duration::from_millis(50)).ok()
            };
            match cmd {
                Some(Cmd::Quit) => return Ok(()),
                Some(Cmd::Seek(t)) => seek_to = Some(t),
                Some(Cmd::Play(p)) => playing = p,
                None => break,
            }
        }
        if let Some(t) = seek_to {
            reader.seek(t)?;
            discard_until = Some(t);
            need_frame = true;
        }
        if !(playing || need_frame) {
            continue;
        }
        let Some((ts, sample)) = reader.next()? else {
            playing = false;
            need_frame = false;
            continue;
        };
        if discard_until.is_some_and(|t| ts + 25_000 < t) {
            continue;
        }
        discard_until = None;
        if playing {
            // Esperar al reloj de audio; un comando nuevo interrumpe la espera.
            let mut interrupted = false;
            while clock.position_us() + 4_000 < ts {
                thread::sleep(Duration::from_millis(2));
                if let Ok(c) = rx.try_recv() {
                    match c {
                        Cmd::Quit => return Ok(()),
                        Cmd::Seek(t) => {
                            reader.seek(t)?;
                            discard_until = Some(t);
                            need_frame = true;
                        }
                        Cmd::Play(p) => playing = p,
                    }
                    interrupted = true;
                    break;
                }
            }
            if interrupted {
                continue;
            }
            if clock.position_us() > ts + 45_000 {
                continue; // muy tarde: se salta
            }
        }
        let frame = reader.convert(&sample, MAX_WIDTH)?;
        if let Ok(mut slot) = out.lock() {
            *slot = Some(frame);
        }
        need_frame = false;
        repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Con un clip real (CLIPMACHINE_TEST_CLIP): captura de un fotograma, también al final.
    #[test]
    #[ignore]
    fn real_clip_still() {
        let path = std::env::var("CLIPMACHINE_TEST_CLIP").unwrap();
        init_thread().unwrap();
        // A mitad del clip y más allá del final (vale el último fotograma).
        for us in [3_300_000, 3_600_000_000] {
            let f = still(Path::new(&path), us).unwrap();
            assert_eq!(f.rgba.len(), f.width * f.height * 4);
            if let Some(out) = std::env::var_os("CLIPMACHINE_PNG") {
                crate::library::write_png(Path::new(&out), f.width, f.height, &f.rgba).unwrap();
            }
        }
    }

    /// Con un clip real (CLIPMACHINE_TEST_CLIP): velocidad de decodificación y salto.
    #[test]
    #[ignore]
    fn real_clip_decode_speed() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        let path = std::env::var("CLIPMACHINE_TEST_CLIP").unwrap();
        let r = open(Path::new(&path)).unwrap();
        println!("{}x{} stride {}", r.width, r.height, r.stride);
        let t = std::time::Instant::now();
        let mut n = 0;
        let mut last = 0;
        while n < 180 {
            let Some((ts, s)) = r.next().unwrap() else {
                break;
            };
            let f = r.convert(&s, MAX_WIDTH).unwrap();
            assert!(f.rgba.iter().step_by(4).any(|&v| v > 0), "fotograma negro");
            last = ts;
            n += 1;
        }
        let t2 = std::time::Instant::now();
        r.seek(0).unwrap();
        for _ in 0..180 {
            let _ = r.next().unwrap();
        }
        r.seek(0).unwrap();
        let t3 = std::time::Instant::now();
        for _ in 0..120 {
            let (_, s) = r.next().unwrap().unwrap();
            unsafe {
                let b = s.ConvertToContiguousBuffer().unwrap();
                let (mut p, mut l) = (std::ptr::null_mut(), 0u32);
                b.Lock(&mut p, None, Some(&mut l)).unwrap();
                let _ = b.Unlock();
            }
        }
        println!(
            "decodificar+bloquear 120: {:.2}s",
            t3.elapsed().as_secs_f32()
        );
        println!("solo decodificar 180: {:.2}s", t2.elapsed().as_secs_f32());
        println!(
            "{n} fotogramas en {:.2}s (último ts {:.2}s)",
            t.elapsed().as_secs_f32(),
            last as f32 / 1e6
        );
        let t = std::time::Instant::now();
        r.seek(15_000_000).unwrap();
        let (ts, _) = r.next().unwrap().unwrap();
        println!(
            "salto a 15 s: primer ts {:.2}s en {:.2}s",
            ts as f32 / 1e6,
            t.elapsed().as_secs_f32()
        );
    }
}
