//! Replay ring buffer en RAM, alineado a GOP. Propiedad de un único hilo.

use std::collections::VecDeque;

use clipmachine_core::{AudioClipTrack, ClipSnapshot, EncodedAudioPacket, EncodedVideoPacket, QpcUs};

/// Margen extra sobre la ventana pedida: lo que tarda en llegar el último frame y en atenderse la
/// petición. El GOP parcial del borde se conserva aparte (ver `evict`).
pub const MARGIN_US: u64 = 1_500_000;

/// Holgura del audio para cubrir el GOP parcial con el que empieza el vídeo.
const GOP_US: u64 = 1_500_000;

pub struct ReplayRingBuffer {
    max_window_us: u64,
    video: VecDeque<EncodedVideoPacket>,
    /// Una cola por pista, en orden de alta.
    audio: Vec<(String, VecDeque<EncodedAudioPacket>)>,
    video_bytes: usize,
    audio_bytes: usize,
}

impl ReplayRingBuffer {
    pub fn new(window_us: u64) -> Self {
        Self {
            max_window_us: window_us + MARGIN_US,
            video: VecDeque::new(),
            audio: Vec::new(),
            video_bytes: 0,
            audio_bytes: 0,
        }
    }

    pub fn push_video(&mut self, packet: EncodedVideoPacket) {
        // Tras una pausa más larga que la ventana (sesión bloqueada) lo anterior ya no sirve: un clip
        // que empezara ahí duraría toda la pausa.
        if self.video.back().is_some_and(|last| packet.pts_us.saturating_sub(last.pts_us) > self.max_window_us) {
            self.video.clear();
            self.video_bytes = 0;
        }
        // El buffer siempre empieza en un punto decodificable.
        if self.video.is_empty() && !packet.is_idr {
            return;
        }
        let cutoff = packet.pts_us.saturating_sub(self.max_window_us);
        self.video_bytes += packet.payload.len();
        self.video.push_back(packet);
        self.evict(cutoff);
    }

    /// Añade una pista vacía (no hace nada si ya existe).
    pub fn add_track(&mut self, name: &str) {
        if !self.audio.iter().any(|(n, _)| n == name) {
            self.audio.push((name.to_owned(), VecDeque::new()));
        }
    }

    pub fn remove_track(&mut self, name: &str) {
        self.audio.retain(|(n, _)| n != name);
        self.audio_bytes = self.audio.iter().flat_map(|(_, q)| q).map(|p| p.payload.len()).sum();
    }

    /// Ignora paquetes de pistas desconocidas.
    pub fn push_audio(&mut self, track: &str, packet: EncodedAudioPacket) {
        let Some((_, q)) = self.audio.iter_mut().find(|(n, _)| n == track) else { return };
        self.audio_bytes += packet.payload.len();
        q.push_back(packet);
        self.trim_audio();
    }

    /// Descarta GOPs completos del frente mientras un IDR posterior cubra `cutoff`.
    fn evict(&mut self, cutoff: QpcUs) {
        loop {
            let next_idr = self.video.iter().skip(1).position(|p| p.is_idr).map(|i| i + 1);
            match next_idr {
                Some(i) if self.video[i].pts_us <= cutoff => {
                    for p in self.video.drain(..i) {
                        self.video_bytes -= p.payload.len();
                    }
                }
                _ => break,
            }
        }
        self.trim_audio();
    }

    fn trim_audio(&mut self) {
        // El audio se alinea al primer IDR del vídeo y, si el vídeo falta o está parado (arranque,
        // reconstrucción larga, sesión bloqueada), se acota por la ventana máxima.
        for (_, q) in &mut self.audio {
            let Some(last) = q.back() else { continue };
            let bound = last.pts_us.saturating_sub(self.max_window_us + GOP_US);
            let first = self.video.front().map_or(bound, |v| v.pts_us.max(bound));
            while q.front().is_some_and(|p| p.pts_us < first) {
                self.audio_bytes -= q.pop_front().map_or(0, |p| p.payload.len());
            }
        }
    }

    /// Ventana desde el último IDR <= `end - duration` hasta `end`.
    pub fn snapshot(&self, end_us: QpcUs, duration_us: u64, width: u32, height: u32) -> Option<ClipSnapshot> {
        let end = self.video.partition_point(|p| p.pts_us <= end_us);
        if end == 0 {
            return None;
        }
        // Vídeo parado desde hace más que la ventana (sesión bloqueada): no hay nada que guardar.
        if end_us.saturating_sub(self.video[end - 1].pts_us) > self.max_window_us {
            return None;
        }
        let want = end_us.saturating_sub(duration_us);
        let start = (0..end)
            .rev()
            .find(|&i| self.video[i].is_idr && self.video[i].pts_us <= want)
            .unwrap_or(0);
        let base = self.video[start].pts_us;
        let audio = self
            .audio
            .iter()
            .map(|(name, q)| AudioClipTrack {
                name: name.clone(),
                packets: q.iter().filter(|p| p.pts_us >= base && p.pts_us <= end_us).cloned().collect(),
            })
            .collect();
        Some(ClipSnapshot {
            base_qpc: base,
            end_qpc: end_us,
            width,
            height,
            video: self.video.range(start..end).cloned().collect(),
            audio,
        })
    }

    pub fn video_bytes(&self) -> usize {
        self.video_bytes
    }

    pub fn audio_bytes(&self) -> usize {
        self.audio_bytes
    }

    pub fn video_len(&self) -> usize {
        self.video.len()
    }

    pub fn duration_us(&self) -> u64 {
        match (self.video.front(), self.video.back()) {
            (Some(a), Some(b)) => b.pts_us - a.pts_us + u64::from(b.duration_us),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u64 = 16_667;

    fn packet(i: u64) -> EncodedVideoPacket {
        EncodedVideoPacket {
            pts_us: 1_000_000 + i * FRAME,
            duration_us: FRAME as u32,
            sequence: i,
            is_idr: i.is_multiple_of(60),
            payload: vec![0u8; 100].into(),
        }
    }

    #[test]
    fn stays_bounded_and_starts_on_idr() {
        let mut ring = ReplayRingBuffer::new(10_000_000);
        for i in 0..60 * 600 {
            ring.push_video(packet(i));
        }
        assert!(ring.video.front().unwrap().is_idr);
        assert!(ring.duration_us() >= 11_500_000 && ring.duration_us() <= 12_600_000);
        assert_eq!(ring.video_bytes(), ring.video_len() * 100);
    }

    #[test]
    fn snapshot_covers_requested_window() {
        let mut ring = ReplayRingBuffer::new(30_000_000);
        for i in 0..60 * 20 + 7 {
            ring.push_video(packet(i));
        }
        let end = ring.video.back().unwrap().pts_us;
        let snap = ring.snapshot(end, 5_000_000, 1920, 1080).unwrap();
        assert!(snap.video[0].is_idr);
        let span = end - snap.base_qpc;
        assert!((5_000_000..6_100_000).contains(&span), "{span}");
    }

    #[test]
    fn longer_request_than_buffer_returns_everything() {
        let mut ring = ReplayRingBuffer::new(30_000_000);
        for i in 0..120 {
            ring.push_video(packet(i));
        }
        let end = ring.video.back().unwrap().pts_us;
        assert_eq!(ring.snapshot(end, 60_000_000, 2, 2).unwrap().video.len(), 120);
    }

    fn audio(i: u64) -> EncodedAudioPacket {
        EncodedAudioPacket {
            pts_us: 1_000_000 + i * 21_333,
            sample_count: 1024,
            sample_rate: 48_000,
            silent: false,
            payload: vec![0u8; 10].into(),
        }
    }

    #[test]
    fn audio_tracks_are_clipped_and_bounded() {
        let mut ring = ReplayRingBuffer::new(10_000_000);
        ring.add_track("a");
        ring.add_track("b");
        ring.add_track("a");
        for i in 0..60 * 60 {
            ring.push_video(packet(i));
            let mut a = audio(0);
            a.pts_us = i * FRAME + 1_000_000;
            ring.push_audio("a", a);
            ring.push_audio("zz", audio(i));
        }
        let end = ring.video.back().unwrap().pts_us;
        let snap = ring.snapshot(end, 5_000_000, 2, 2).unwrap();
        assert_eq!(snap.audio.len(), 2);
        assert_eq!(snap.audio[1].name, "b");
        assert!(snap.audio[1].packets.is_empty());
        let a = &snap.audio[0].packets;
        assert!(a.first().unwrap().pts_us >= snap.base_qpc && a.last().unwrap().pts_us <= end);
        assert!(ring.audio_bytes() < 8_000); // ~12,5 s a 60 paquetes/s de 10 bytes
        assert_eq!(ring.audio_bytes(), ring.audio[0].1.len() * 10);
        ring.remove_track("a");
        assert_eq!(ring.snapshot(end, 1, 2, 2).unwrap().audio.len(), 1);
    }

    #[test]
    fn audio_without_video_is_bounded() {
        let mut ring = ReplayRingBuffer::new(1_000_000);
        ring.add_track("a");
        for i in 0..10_000 {
            ring.push_audio("a", audio(i));
        }
        assert!(ring.audio_bytes() <= (4_000_000 / 21_333 + 2) * 10);
    }

    /// La ventana pedida cabe siempre entera, se pida cuando se pida dentro de un GOP.
    #[test]
    fn the_whole_window_is_always_available() {
        let mut ring = ReplayRingBuffer::new(30_000_000);
        for i in 0..60 * 60 {
            ring.push_video(packet(i));
            if i > 60 * 35 {
                // La petición llega con el último frame todavía en camino.
                let end = ring.video.back().unwrap().pts_us + 200_000;
                let snap = ring.snapshot(end, 30_000_000, 2, 2).unwrap();
                assert!(end - snap.base_qpc >= 30_000_000, "frame {i}");
            }
        }
    }

    #[test]
    fn a_long_pause_drops_the_old_video_and_keeps_audio_bounded() {
        let mut ring = ReplayRingBuffer::new(10_000_000);
        ring.add_track("a");
        for i in 0..60 * 20 {
            ring.push_video(packet(i));
        }
        // Una hora sin vídeo (sesión bloqueada) con el audio en marcha.
        let resumed = 1_000_000 + 3_600_000_000;
        for i in 0..3_600_000_000 / 21_333 {
            ring.push_audio("a", audio(i));
        }
        assert!(ring.audio_bytes() < 700 * 10);
        assert!(ring.snapshot(resumed, 10_000_000, 2, 2).is_none());
        let mut back = packet(0);
        back.pts_us = resumed;
        ring.push_video(back);
        assert_eq!((ring.video_len(), ring.video_bytes()), (1, 100));
        assert_eq!(ring.snapshot(resumed, 10_000_000, 2, 2).unwrap().base_qpc, resumed);
    }

    #[test]
    fn leading_non_idr_is_rejected() {
        let mut ring = ReplayRingBuffer::new(1_000_000);
        ring.push_video(packet(1));
        assert_eq!(ring.video_len(), 0);
        assert!(ring.snapshot(u64::MAX, 1, 2, 2).is_none());
    }
}
