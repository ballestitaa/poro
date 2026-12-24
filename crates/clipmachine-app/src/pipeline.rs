//! Hilo `video-capture-encode`: pacer a fps constante, DDA -> compute -> codificador (NVENC o Media Foundation).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use clipmachine_buffer::MARGIN_US;
use clipmachine_capture::{
    create_nv12_texture, is_device_lost, CaptureError, CapturedFrame, ColorAndScaleParams, ComputeProcessor, DxgiCapture,
    GpuContext, GpuFrameProcessor, GraphicsError, VideoCaptureSource,
};
use clipmachine_core::{now_us, Config, EncodedVideoPacket, MmcssBoost, QpcUs, VideoEncoderConfig};
use clipmachine_nvenc::{HardwareVideoEncoder, MfEncoder, NvencEncoder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS,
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
    capture: DxgiCapture,
    gpu: GpuContext,
    params: ColorAndScaleParams,
    cursor: CursorPainter,
    /// Esquina superior izquierda del monitor en el escritorio virtual.
    origin: (i32, i32),
    next_slot: usize,
    /// Superficie y puntero del último frame procesado.
    shown: Option<(usize, Option<CursorAt>)>,
    submitted: VecDeque<QpcUs>,
    retry_at: QpcUs,
    attempts: usize,
    lost: bool,
    /// Último instante con la duplicación viva, para dejar de codificar si tarda en volver.
    alive_at: QpcUs,
    /// Lo que abarca el búfer: pasado ese tiempo sin captura solo contiene una imagen congelada.
    window_us: u64,
    paused: bool,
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
            capture,
            gpu,
            next_slot: 0,
            shown: None,
            submitted: VecDeque::new(),
            retry_at: 0,
            attempts: 0,
            lost: false,
            alive_at: now_us(),
            window_us: u64::from(config.buffer_seconds) * 1_000_000 + MARGIN_US,
            paused: false,
        })
    }

    /// El frame nuevo del escritorio, si lo hay. También llega cuando solo cambió el puntero, con la
    /// misma imagen. Hay que soltarlo con `release_frame` en cuanto se procese.
    fn grab(&mut self, stats: &Stats) -> Result<Option<CapturedFrame>, CaptureError> {
        if self.lost {
            if now_us() < self.retry_at {
                return Ok(None);
            }
            self.processor.forget_source();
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
                    return Ok(None);
                }
            }
        }
        self.alive_at = now_us();
        let frame = match self.capture.acquire_frame(0) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(None),
            Err(CaptureError::AccessLost) => {
                stats.access_lost.fetch_add(1, Relaxed);
                self.lost = true;
                self.schedule_retry();
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        stats.captured.fetch_add(u64::from(frame.image_changed), Relaxed);
        Ok(Some(frame))
    }

    fn schedule_retry(&mut self) {
        let ms = BACKOFF_MS[self.attempts.min(BACKOFF_MS.len() - 1)];
        self.attempts += 1;
        self.retry_at = now_us() + ms * 1000;
    }

    /// Captura y envía un frame al codificador. El escritorio se procesa directamente desde la
    /// superficie de la duplicación, sin copia intermedia. Si ni él ni el puntero han cambiado se
    /// reenvía la superficie anterior, sin volver a usar la GPU para procesarla.
    fn encode(&mut self, pts: QpcUs, force_idr: bool, stats: &Stats) -> Result<bool, RecorderError> {
        let slot = self.next_slot;
        if !self.encoder.can_submit() || !self.encoder.is_idle(slot) {
            // Sin adquirir nada: la duplicación acumula los cambios hasta el siguiente tick.
            stats.dropped_busy.fetch_add(1, Relaxed);
            return Ok(false);
        }
        if let Some(frame) = self.grab(stats)? {
            let cursor = self.cursor.sample(&self.gpu.device, self.origin);
            let at = cursor.as_ref().map(|c| c.at);
            let shown = self.shown.filter(|&(_, shown)| !frame.image_changed && shown == at);
            if shown.is_none() {
                self.processor.set_cursor(cursor.map(|c| (c.sprite, c.at.x, c.at.y)));
                self.processor.process_to_nv12(&frame.texture, &self.pool[slot], &self.params)?;
                self.next_slot = (slot + 1) % POOL;
                self.shown = Some((slot, at));
            }
            self.capture.release_frame()?;
        }
        // Sesión bloqueada o pantalla no capturable durante más tiempo del que guarda el búfer: ya
        // solo contiene la misma imagen congelada, así que se deja descansar al codificador.
        if self.lost && now_us().saturating_sub(self.alive_at) > self.window_us {
            self.paused = true;
            return Ok(false);
        }
        let Some((slot, _)) = self.shown else { return Ok(false) };
        let force_idr = std::mem::take(&mut self.paused) || force_idr;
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

    /// Duerme hasta `deadline`.
    fn sleep_until(&self, deadline: QpcUs) {
        let now = now_us();
        if deadline <= now {
            return;
        }
        // Negativo = relativo, en unidades de 100 ns.
        let due = -(((deadline - now) * 10) as i64);
        unsafe {
            if SetWaitableTimer(self.timer, &due, 0, None, None, false).is_err() {
                std::thread::sleep(Duration::from_micros(deadline - now));
            } else {
                WaitForSingleObject(self.timer, INFINITE);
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
        // Un solo despertar por frame: lo que el codificador terminó se recoge en el siguiente tick.
        pacer.sleep_until(due(tick));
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
            if inject_device_lost.swap(false, Relaxed) {
                return Err(CaptureError::DeviceLost.into());
            }
            sink.drain(p, 0, &stats)?;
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
