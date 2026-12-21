//! Línea de tiempo de muestras de una pista, anclada al reloj QPC.
//!
//! El reloj de muestras (contador de frames) manda; QPC solo corrige:
//! - error > 30 ms: resincroniza insertando silencio o descartando muestras;
//! - error sostenido > 3 ms (EMA): desliza 1 muestra por buffer (~0.2 %, inaudible).

use clipmachine_core::QpcUs;

pub const RATE: u64 = 48_000;
pub const FRAME: usize = 1024;
const HARD_US: i64 = 30_000;
/// Tras abrir una fuente se alinea con tolerancia mínima.
const OPEN_US: i64 = 1_500;
/// Pico (de 32768) por debajo del cual un frame cuenta como silencio: el
/// loopback de una app inactiva puede dar ±1-2 LSB de ruido.
const SILENT_PEAK: i16 = 4;
const SLIP_US: f64 = 3_000.0;
/// Si no llega audio, se rellena de silencio hasta `ahora - LAG`.
const LAG_US: u64 = 40_000;
const FRAME_US: f64 = 1e6 / RATE as f64;

/// Recibe frames de 1024 muestras estéreo i16 con su PTS.
pub trait FrameSink {
    fn frame(&mut self, pts_us: QpcUs, pcm: &[i16], silent: bool);
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineCounters {
    pub resyncs: u64,
    pub slips: u64,
}

pub struct Timeline<S: FrameSink> {
    anchor_us: QpcUs,
    /// Frames estéreo aceptados desde el ancla.
    total: u64,
    emitted: u64,
    pending: Vec<i16>,
    ema_us: f64,
    realign: bool,
    pub counters: TimelineCounters,
    pub sink: S,
}

impl<S: FrameSink> Timeline<S> {
    pub fn new(anchor_us: QpcUs, sink: S) -> Self {
        Self {
            anchor_us,
            total: 0,
            emitted: 0,
            pending: Vec::with_capacity(FRAME * 4),
            ema_us: 0.0,
            realign: false,
            counters: TimelineCounters::default(),
            sink,
        }
    }

    /// La próxima entrada se alinea de golpe con QPC (fuente recién abierta).
    pub fn mark_discontinuity(&mut self) {
        self.realign = true;
    }

    pub fn expected_us(&self) -> QpcUs {
        self.anchor_us + self.total * 1_000_000 / RATE
    }

    /// `ts_us`: instante QPC del primer frame de `pcm` (estéreo intercalado).
    pub fn push(&mut self, ts_us: QpcUs, pcm: &[i16]) {
        let mut data = pcm;
        let err = ts_us as i64 - self.expected_us() as i64;
        let hard = if std::mem::take(&mut self.realign) { OPEN_US } else { HARD_US };
        if err > hard {
            self.silence((err as u64 * RATE / 1_000_000) as usize);
            self.ema_us = 0.0;
            self.counters.resyncs += 1;
        } else if err < -hard {
            let drop = ((-err) as u64 * RATE / 1_000_000) as usize;
            data = &data[(drop * 2).min(data.len())..];
            self.ema_us = 0.0;
            self.counters.resyncs += 1;
        } else {
            self.ema_us = self.ema_us * 0.9 + err as f64 * 0.1;
            // Como mucho 0.5 % del buffer por llamada (inaudible).
            let max = (data.len() / 2 / 200).max(1);
            let want = (self.ema_us.abs() / FRAME_US) as usize;
            let n = want.min(max);
            if self.ema_us > SLIP_US && data.len() >= 2 * n {
                // Vamos por detrás del reloj: duplicar frames.
                for _ in 0..n {
                    self.append(&data[..2]);
                }
                self.ema_us -= FRAME_US * n as f64;
                self.counters.slips += n as u64;
            } else if self.ema_us < -SLIP_US && data.len() >= 2 * n {
                data = &data[2 * n..];
                self.ema_us += FRAME_US * n as f64;
                self.counters.slips += n as u64;
            }
        }
        self.append(data);
    }

    /// Mantiene la línea de tiempo avanzando cuando la fuente no entrega nada.
    pub fn fill_silence_until(&mut self, now_us: QpcUs) {
        let target = now_us.saturating_sub(LAG_US);
        let expected = self.expected_us();
        if target > expected + 10_000 {
            self.silence(((target - expected) * RATE / 1_000_000) as usize);
        }
    }

    fn silence(&mut self, frames: usize) {
        // En trozos para no reservar memoria enorme ante un salto grande.
        let mut left = frames;
        while left > 0 {
            let n = left.min(FRAME * 8);
            self.append(&vec![0; n * 2]);
            left -= n;
        }
    }

    fn append(&mut self, pcm: &[i16]) {
        self.total += (pcm.len() / 2) as u64;
        self.pending.extend_from_slice(pcm);
        while self.pending.len() >= FRAME * 2 {
            let pts = self.anchor_us + self.emitted * FRAME as u64 * 1_000_000 / RATE;
            let silent = self.pending[..FRAME * 2].iter().all(|s| s.abs() <= SILENT_PEAK);
            self.sink.frame(pts, &self.pending[..FRAME * 2], silent);
            self.pending.drain(..FRAME * 2);
            self.emitted += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collect(Vec<(QpcUs, bool)>);

    impl FrameSink for Collect {
        fn frame(&mut self, pts_us: QpcUs, _pcm: &[i16], silent: bool) {
            self.0.push((pts_us, silent));
        }
    }

    /// Simula un dispositivo cuyo reloj va `ppm` más rápido que QPC.
    fn run(ppm: f64, seconds: u64, device_period_ms: u64) -> Timeline<Collect> {
        let start = 10_000_000;
        let mut t = Timeline::new(start, Collect::default());
        let rate = 48_000.0 * (1.0 + ppm / 1e6);
        let frames_per = (rate * device_period_ms as f64 / 1000.0) as usize;
        let mut produced = 0u64;
        let buffers = seconds * 1000 / device_period_ms;
        for i in 0..buffers {
            // QPC al inicio de este buffer según el reloj real del dispositivo.
            let ts = start + (produced as f64 / rate * 1e6) as u64;
            let pcm = vec![1i16; frames_per * 2];
            t.push(ts, &pcm);
            produced += frames_per as u64;
            let _ = i;
        }
        t
    }

    fn drift_us(t: &Timeline<Collect>, produced_frames: u64, ppm: f64) -> i64 {
        let device_end = (produced_frames as f64 / (48_000.0 * (1.0 + ppm / 1e6)) * 1e6) as i64;
        let timeline_end = (t.expected_us() - 10_000_000) as i64;
        timeline_end - device_end
    }

    #[test]
    fn follows_fast_device_clock_without_growing_error() {
        for ppm in [150.0, -150.0, 0.0] {
            let t = run(ppm, 600, 10);
            let produced = 600 * 1000 / 10 * (48_000.0 * (1.0 + ppm / 1e6) * 0.010) as u64;
            let d = drift_us(&t, produced, ppm);
            assert!(d.abs() < 5_000, "ppm {ppm}: deriva {d} us");
            assert!(t.counters.resyncs == 0, "ppm {ppm}: {} resyncs", t.counters.resyncs);
        }
    }

    #[test]
    fn pts_are_contiguous_and_aligned_to_anchor() {
        let t = run(0.0, 5, 10);
        let pts = &t.sink.0;
        assert_eq!(pts[0].0, 10_000_000);
        for w in pts.windows(2) {
            let d = w[1].0 as i64 - w[0].0 as i64;
            assert!((21_332..=21_334).contains(&d), "{d}");
        }
    }

    #[test]
    fn gap_is_filled_with_silence_and_realigned() {
        let mut t = Timeline::new(0, Collect::default());
        t.push(0, &vec![1; 480 * 2]);
        // 500 ms sin datos; el siguiente buffer llega con su QPC real.
        t.push(510_000, &vec![1; 480 * 2]);
        assert_eq!(t.counters.resyncs, 1);
        let end = t.expected_us() as i64;
        assert!((end - 520_000).abs() < 1_000, "{end}");
    }

    #[test]
    fn near_silence_counts_as_silent() {
        let mut t = Timeline::new(0, Collect::default());
        let noise: Vec<i16> = (0..FRAME * 2).map(|i| if i % 2 == 0 { 2 } else { -1 }).collect();
        t.push(0, &noise);
        t.push(21_333, &vec![900; FRAME * 2]);
        assert_eq!(t.sink.0.iter().map(|p| p.1).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn first_data_after_open_realigns_immediately() {
        let mut t = Timeline::new(0, Collect::default());
        t.fill_silence_until(1_000_000);
        t.mark_discontinuity();
        // 10 ms por detrás de lo esperado: sin la marca se arrastraría durante segundos.
        let ts = t.expected_us() + 10_000;
        t.push(ts, &vec![1; 480 * 2]);
        assert_eq!(t.counters.resyncs, 1);
        assert!((t.expected_us() as i64 - (ts as i64 + 10_000)).abs() < 100);
    }

    #[test]
    fn idle_source_keeps_timeline_advancing_as_silence() {
        let mut t = Timeline::new(1_000_000, Collect::default());
        for ms in (0..2000).step_by(20) {
            t.fill_silence_until(1_000_000 + ms * 1000);
        }
        let n = t.sink.0.len();
        assert!((90..=94).contains(&n), "{n}");
        assert!(t.sink.0.iter().all(|&(_, silent)| silent));
    }

    #[test]
    fn late_data_after_silence_fill_realigns_without_drops() {
        let mut t = Timeline::new(0, Collect::default());
        t.fill_silence_until(1_000_000);
        t.push(1_000_000, &vec![1; 480 * 2]);
        let end = t.expected_us() as i64;
        assert!((end - 1_010_000).abs() < 1_000, "{end}");
    }
}
