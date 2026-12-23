//! Hilo `video-capture-encode`: pacer a fps constante, DDA -> compute -> codificador (NVENC o Media Foundation).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use clipmachine_capture::{
    create_nv12_texture, is_device_lost, CaptureError, ColorAndScaleParams, ComputeProcessor, DxgiCapture, GpuContext,
    GpuFrameProcessor, GraphicsError, VideoCaptureSource,
};
use clipmachine_core::{now_us, Config, EncodedVideoPacket, MmcssBoost, QpcUs, VideoEncoderConfig};
use clipmachine_nvenc::{HardwareVideoEncoder, MfEncoder, NvencEncoder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer,
    WaitForMultipleObjects, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS,
};

use crate::cursor::{CursorAt, CursorPainter};
use crate::{RecorderError, Stats};

const POOL: usize = 4;
const BACKOFF_MS: [u64; 3] = [50, 200, 500];

pub struct Args {
    pub config: Config,
    pub packets: rtrb::Producer<EncodedVideoPacket>,
    pub stats: Arc<Stats>,
    pub stop: Arc<AtomicBool>,
    pub inject_device_lost: Arc<AtomicBool>,
    pub ready: Sender<Result<(u32, u32), RecorderError>>,
}

struct Pipeline {
    // Orden de campos = orden de destrucción: codificador -> pool -> shader -> DDA -> device.
    encoder: Box<dyn HardwareVideoEncoder>,
    pool: Vec<ID3D11Texture2D>,
    processor: ComputeProcessor,
    /// Último frame del escritorio, copiado en VRAM para soltar DDA cuanto antes.
    latest: Option<ID3D11Texture2D>,
    capture: DxgiCapture,
    gpu: GpuContext,
    params: ColorAndScaleParams,
    cursor: CursorPainter,
    /// Esquina superior izquierda del monitor en el escritorio virtual.
    origin: (i32, i32),
    next_slot: usize,
    /// `latest` cambió desde el último frame procesado.
    fresh: bool,
    /// Superficie y puntero del último frame procesado.
    shown: Option<(usize, Option<CursorAt>)>,
    submitted: VecDeque<QpcUs>,
    retry_at: QpcUs,
    attempts: usize,
    lost: bool,
}

impl Pipeline {
    fn build(config: &Config, canvas: &mut (u32, u32)) -> Result<Self, RecorderError> {
        let gpu = GpuContext::for_monitor(config.monitor)?;
        let capture = DxgiCapture::new(&gpu)?;
        let desc = capture.output_desc();
        // El lienzo se fija una vez: sobrevive a cambios de modo y reconstrucciones.
        if *canvas == (0, 0) {
            *canvas = match (config.video.width, config.video.height) {
                (0, 0) => {
                    let (w, h) = (desc.width & !1, desc.height & !1);
                    if matches!(desc.rotation.0, 2 | 4) { (h, w) } else { (w, h) }
                }
                size => size,
            };
        }
        let video = VideoEncoderConfig { width: canvas.0, height: canvas.1, ..config.video.clone() };
        let mut processor = ComputeProcessor::new(&gpu)?;
        if let Some(path) = &config.color.lut_path {
            processor.load_cube_lut(path)?;
        }
        let pool = (0..POOL)
            .map(|_| create_nv12_texture(&gpu.device, video.width, video.height))
            .collect::<Result<Vec<_>, _>>()?;
        let mut encoder: Box<dyn HardwareVideoEncoder> = if gpu.is_nvidia() {
            Box::new(NvencEncoder::new(&gpu.device, &video)?)
        } else {
            Box::new(MfEncoder::new(&gpu.device, &video)?)
        };
        encoder.register_input_pool(&pool)?;
        Ok(Self {
            params: ColorAndScaleParams {
                color: config.color.clone(),
                stretch: config.stretch,
                rotation: desc.rotation,
            },
            cursor: CursorPainter::default(),
            origin: unsafe { gpu.output.GetDesc() }.map_or((0, 0), |d| (d.DesktopCoordinates.left, d.DesktopCoordinates.top)),
            encoder,
            pool,
            processor,
            latest: None,
            capture,
            gpu,
            next_slot: 0,
            fresh: false,
            shown: None,
            submitted: VecDeque::new(),
            retry_at: 0,
            attempts: 0,
            lost: false,
        })
    }

    /// Copia el frame nuevo (si lo hay) a `latest`, VRAM -> VRAM.
    fn grab(&mut self, stats: &Stats) -> Result<(), CaptureError> {
        if self.lost {
            if now_us() < self.retry_at {
                return Ok(());
            }
            match self.capture.recreate() {
                Ok(()) => {
                    self.lost = false;
                    self.attempts = 0;
                    self.params.rotation = self.capture.output_desc().rotation;
                }
                Err(CaptureError::DeviceLost) => return Err(CaptureError::DeviceLost),
                // Escritorio seguro (UAC, Win+L) o cambio de modo en curso.
                Err(e) => {
                    tracing::debug!("recreando duplicación: {e}");
                    self.schedule_retry();
                    return Ok(());
                }
            }
        }
        let frame = match self.capture.acquire_frame(0) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(()),
            Err(CaptureError::AccessLost) => {
                stats.access_lost.fetch_add(1, Relaxed);
                self.lost = true;
                self.schedule_retry();
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let mut src = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.texture.GetDesc(&mut src) };
        let stale = self.latest.as_ref().is_none_or(|t| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { t.GetDesc(&mut d) };
            (d.Width, d.Height, d.Format) != (src.Width, src.Height, src.Format)
        });
        if stale {
            let desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                ..src
            };
            let mut texture = None;
            unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
            self.latest = texture;
        }
        unsafe { self.gpu.context.CopyResource(self.latest.as_ref().expect("latest"), &frame.texture) };
        self.capture.release_frame()?;
        self.fresh = true;
        stats.captured.fetch_add(1, Relaxed);
        Ok(())
    }

    fn schedule_retry(&mut self) {
        let ms = BACKOFF_MS[self.attempts.min(BACKOFF_MS.len() - 1)];
        self.attempts += 1;
        self.retry_at = now_us() + ms * 1000;
    }

    /// Envía el frame actual al codificador. Si ni el escritorio ni el puntero han cambiado se
    /// reenvía la superficie anterior, sin volver a usar la GPU para procesarla.
    fn encode(&mut self, pts: QpcUs, force_idr: bool, stats: &Stats) -> Result<bool, RecorderError> {
        let Some(latest) = &self.latest else { return Ok(false) };
        let cursor = self.cursor.sample(&self.gpu.device, self.origin);
        let at = cursor.as_ref().map(|c| c.at);
        let repeat = self.shown.filter(|&(slot, shown)| !self.fresh && shown == at && self.encoder.free_slot(slot));
        let slot = match repeat {
            Some((slot, _)) => slot,
            None => {
                let slot = self.next_slot;
                if !self.encoder.free_slot(slot) {
                    stats.dropped_busy.fetch_add(1, Relaxed);
                    return Ok(false);
                }
                self.processor.set_cursor(cursor.map(|c| (c.sprite, c.at.x, c.at.y)));
                self.processor.process_to_nv12(latest, &self.pool[slot], &self.params)?;
                self.next_slot = (slot + 1) % POOL;
                self.shown = Some((slot, at));
                self.fresh = false;
                slot
            }
        };
        self.submitted.push_back(now_us());
        self.encoder.submit_frame(slot, pts, force_idr)?;
        Ok(true)
    }

    fn device_removed(&self) -> bool {
        unsafe { self.gpu.device.GetDeviceRemovedReason() }.is_err_and(|e| is_device_lost(e.code()))
    }
}

/// Entrega paquetes al coordinador; si la cola se llena, descarta hasta el próximo IDR.
struct Sink {
    packets: rtrb::Producer<EncodedVideoPacket>,
    skipping: bool,
}

impl Sink {
    fn push(&mut self, packet: EncodedVideoPacket, stats: &Stats) {
        stats.encoded.fetch_add(1, Relaxed);
        if self.skipping && !packet.is_idr {
            stats.dropped_queue.fetch_add(1, Relaxed);
            return;
        }
        self.skipping = self.packets.push(packet).is_err();
        if self.skipping {
            stats.dropped_queue.fetch_add(1, Relaxed);
        }
    }

    /// Recoge lo terminado. `wait_ms` > 0 espera a los frames pendientes.
    fn drain(&mut self, p: &mut Pipeline, wait_ms: u32, stats: &Stats) -> Result<(), RecorderError> {
        loop {
            let packet = if wait_ms == 0 { p.encoder.poll_bitstream()? } else { p.encoder.wait_bitstream(wait_ms)? };
            let Some(packet) = packet else { return Ok(()) };
            if let Some(sent) = p.submitted.pop_front() {
                stats.encode.record(now_us().saturating_sub(sent));
            }
            self.push(packet, stats);
        }
    }
}

struct Pacer {
    timer: HANDLE,
}

impl Pacer {
    fn new() -> windows::core::Result<Self> {
        let timer = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?
        };
        Ok(Self { timer })
    }

    /// Duerme hasta `deadline`. Devuelve `true` si antes se señaló `wake`
    /// (el codificador terminó un frame).
    fn sleep_until(&self, deadline: QpcUs, wake: Option<HANDLE>) -> bool {
        let now = now_us();
        if deadline <= now {
            return false;
        }
        // Negativo = relativo, en unidades de 100 ns.
        let due = -(((deadline - now) * 10) as i64);
        unsafe {
            if SetWaitableTimer(self.timer, &due, 0, None, None, false).is_err() {
                std::thread::sleep(Duration::from_micros(deadline - now));
                return false;
            }
            match wake {
                Some(event) => WaitForMultipleObjects(&[event, self.timer], false, INFINITE) == WAIT_OBJECT_0,
                None => {
                    WaitForSingleObject(self.timer, INFINITE);
                    false
                }
            }
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.timer) };
    }
}

pub fn run(args: Args) {
    let Args { config, packets, stats, stop, inject_device_lost, ready } = args;
    let mut canvas = (0, 0);
    let built = Pipeline::build(&config, &mut canvas).and_then(|p| {
        let pacer = Pacer::new().map_err(GraphicsError::from)?;
        Ok((p, pacer))
    });
    let (pipeline, pacer) = match built {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(canvas));
    let _boost = MmcssBoost::new("Capture", THREAD_PRIORITY_HIGHEST);

    let mut pipeline = Some(pipeline);
    let mut sink = Sink { packets, skipping: false };
    let period = 1_000_000.0 / f64::from(config.video.fps);
    let start = now_us();
    let mut tick: u64 = 0;
    let mut force_idr = true;
    // El tick k se calcula desde el origen: sin error acumulado.
    let due = |k: u64| start + (k as f64 * period) as u64;
    let elapsed_ticks = || ((now_us() - start) as f64 / period) as u64;

    while !stop.load(Relaxed) {
        // Mientras espera el tick, recoge los frames según el codificador los termina.
        let mut drain_error = None;
        while let Some(p) = pipeline.as_mut() {
            if !pacer.sleep_until(due(tick), p.encoder.pending_event()) {
                break;
            }
            if let Err(e) = sink.drain(p, 0, &stats) {
                drain_error = Some(e);
                break;
            }
        }
        if pipeline.is_none() {
            pacer.sleep_until(due(tick), None);
        }
        let began = now_us();
        let Some(p) = pipeline.as_mut() else {
            // Sin GPU utilizable: reintentar la reconstrucción completa.
            match Pipeline::build(&config, &mut canvas) {
                Ok(p) => {
                    pipeline = Some(p);
                    force_idr = true;
                }
                Err(e) => {
                    tracing::warn!("reconstrucción fallida: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            tick = elapsed_ticks() + 1;
            continue;
        };

        let result = (|| -> Result<(), RecorderError> {
            if let Some(e) = drain_error {
                return Err(e);
            }
            if inject_device_lost.swap(false, Relaxed) {
                return Err(CaptureError::DeviceLost.into());
            }
            sink.drain(p, 0, &stats)?;
            p.grab(&stats)?;
            if p.encode(due(tick), force_idr, &stats)? {
                force_idr = false;
            }
            Ok(())
        })();
        stats.tick.record(now_us().saturating_sub(began));

        if let Err(e) = result {
            if matches!(e, RecorderError::Capture(CaptureError::DeviceLost)) || p.device_removed() {
                tracing::warn!("dispositivo perdido, reconstruyendo: {e}");
            } else {
                tracing::error!("error del pipeline, reconstruyendo: {e}");
            }
            stats.device_rebuilds.fetch_add(1, Relaxed);
            pipeline = None; // destruir antes de crear: una duplicación por salida
            continue;
        }

        tick += 1;
        // Ticks ya vencidos por completo: se cuentan como drop, no se recuperan.
        let current = elapsed_ticks();
        if current > tick {
            stats.dropped_late.fetch_add(current - tick, Relaxed);
            tick = current;
        }
    }

    if let Some(p) = pipeline.as_mut() {
        if let Err(e) = sink.drain(p, 500, &stats) {
            tracing::debug!("vaciando el codificador: {e}");
        }
    }
}
