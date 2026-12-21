//! Contadores atómicos e histogramas de latencia de tamaño fijo.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use clipmachine_audio::AudioStats;

/// Cubos de 100 µs hasta 100 ms; el último acumula el resto.
const BUCKETS: usize = 1001;
const BUCKET_US: u64 = 100;

pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    max_us: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self { buckets: std::array::from_fn(|_| AtomicU64::new(0)), max_us: AtomicU64::new(0) }
    }
}

impl Histogram {
    pub fn record(&self, us: u64) {
        self.buckets[((us / BUCKET_US) as usize).min(BUCKETS - 1)].fetch_add(1, Relaxed);
        self.max_us.fetch_max(us, Relaxed);
    }

    fn summary(&self) -> Latency {
        let counts: Vec<u64> = self.buckets.iter().map(|b| b.load(Relaxed)).collect();
        let total: u64 = counts.iter().sum();
        let percentile = |p: u64| {
            let target = (total * p).div_ceil(100);
            let mut seen = 0;
            let i = counts.iter().position(|c| {
                seen += c;
                seen >= target && target > 0
            });
            i.map_or(0, |i| (i as u64 + 1) * BUCKET_US)
        };
        Latency { p50_us: percentile(50), p99_us: percentile(99), max_us: self.max_us.load(Relaxed) }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Latency {
    pub p50_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Default)]
pub struct Stats {
    pub encoded: AtomicU64,
    pub captured: AtomicU64,
    pub dropped_late: AtomicU64,
    pub dropped_busy: AtomicU64,
    pub dropped_queue: AtomicU64,
    pub access_lost: AtomicU64,
    pub device_rebuilds: AtomicU64,
    pub ring_bytes: AtomicU64,
    pub ring_us: AtomicU64,
    pub audio: Arc<AudioStats>,
    /// Envío a NVENC -> bitstream recogido.
    pub encode: Histogram,
    /// Tiempo del hilo de captura por tick (adquirir, dispatch, submit).
    pub tick: Histogram,
}

#[derive(Clone, Copy, Debug)]
pub struct StatsSnapshot {
    pub encoded: u64,
    /// Frames nuevos del escritorio (el resto son repeticiones a fps constante).
    pub captured: u64,
    pub dropped_late: u64,
    pub dropped_busy: u64,
    pub dropped_queue: u64,
    pub access_lost: u64,
    pub device_rebuilds: u64,
    pub ring_bytes: u64,
    pub ring_us: u64,
    pub audio_packets: u64,
    pub audio_dropped: u64,
    pub audio_resyncs: u64,
    pub audio_slips: u64,
    pub encode: Latency,
    pub tick: Latency,
}

impl StatsSnapshot {
    pub fn dropped(&self) -> u64 {
        self.dropped_late + self.dropped_busy + self.dropped_queue
    }
}

impl Stats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            encoded: self.encoded.load(Relaxed),
            captured: self.captured.load(Relaxed),
            dropped_late: self.dropped_late.load(Relaxed),
            dropped_busy: self.dropped_busy.load(Relaxed),
            dropped_queue: self.dropped_queue.load(Relaxed),
            access_lost: self.access_lost.load(Relaxed),
            device_rebuilds: self.device_rebuilds.load(Relaxed),
            ring_bytes: self.ring_bytes.load(Relaxed),
            ring_us: self.ring_us.load(Relaxed),
            audio_packets: self.audio.packets.load(Relaxed),
            audio_dropped: self.audio.dropped_queue.load(Relaxed),
            audio_resyncs: self.audio.resyncs.load(Relaxed),
            audio_slips: self.audio.slips.load(Relaxed),
            encode: self.encode.summary(),
            tick: self.tick.summary(),
        }
    }
}

impl fmt::Display for StatsSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |us: u64| us as f64 / 1000.0;
        write!(
            f,
            "encoded={} captured={} drops={} (late={} busy={} queue={}) access_lost={} rebuilds={} \
             ring={:.1}s/{:.1}MB encode p50/p99/max={:.1}/{:.1}/{:.1}ms tick={:.1}/{:.1}/{:.1}ms audio={}pkts drops={} resyncs={} slips={}",
            self.encoded,
            self.captured,
            self.dropped(),
            self.dropped_late,
            self.dropped_busy,
            self.dropped_queue,
            self.access_lost,
            self.device_rebuilds,
            ms(self.ring_us) / 1000.0,
            self.ring_bytes as f64 / 1e6,
            ms(self.encode.p50_us),
            ms(self.encode.p99_us),
            ms(self.encode.max_us),
            ms(self.tick.p50_us),
            ms(self.tick.p99_us),
            ms(self.tick.max_us),
            self.audio_packets,
            self.audio_dropped,
            self.audio_resyncs,
            self.audio_slips,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let h = Histogram::default();
        for _ in 0..99 {
            h.record(250);
        }
        h.record(5_000);
        let s = h.summary();
        assert_eq!((s.p50_us, s.p99_us, s.max_us), (300, 300, 5_000));
    }
}
