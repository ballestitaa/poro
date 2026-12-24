//! Codificador AAC-LC con el MFT nativo de Windows (48 kHz, estéreo, 192 kbps).

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use clipmachine_core::{EncodedAudioPacket, QpcUs};
use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::timeline::{FrameSink, FRAME, RATE};
use crate::{AudioError, AudioStats};

/// CLSID_AACMFTEncoder (no está en los bindings).
const CLSID_AAC_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

pub struct AacEncoder {
    mft: IMFTransform,
    /// Muestra de salida y su búfer, los mismos para todos los frames.
    output: (IMFSample, IMFMediaBuffer),
    /// Frames de entrada ya enviados (para los timestamps del MFT).
    sent: i64,
}

fn pcm_type() -> Result<IMFMediaType, AudioError> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4)?;
        Ok(t)
    }
}

impl AacEncoder {
    pub fn new() -> Result<Self, AudioError> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_ENCODER, None, CLSCTX_INPROC_SERVER)?;
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?; // 192 kbps
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // AAC crudo, sin ADTS
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &pcm_type()?, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let out_size = mft.GetOutputStreamInfo(0)?.cbSize.max(8192);
            let output = (MFCreateSample()?, MFCreateMemoryBuffer(out_size)?);
            output.0.AddBuffer(&output.1)?;
            Ok(Self { mft, output, sent: 0 })
        }
    }

    /// Entrega 1024 frames estéreo; devuelve los AU AAC que el codificador ya pueda dar.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<Vec<u8>>, AudioError> {
        debug_assert_eq!(pcm.len(), FRAME * 2);
        unsafe {
            let bytes = std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2);
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            // Unidades de 100 ns.
            sample.SetSampleTime(self.sent * FRAME as i64 * 10_000_000 / RATE as i64)?;
            sample.SetSampleDuration(FRAME as i64 * 10_000_000 / RATE as i64)?;
            self.sent += 1;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        let mut out = Vec::new();
        while let Some(au) = self.pull()? {
            out.push(au);
        }
        Ok(out)
    }

    fn pull(&mut self) -> Result<Option<Vec<u8>>, AudioError> {
        unsafe {
            let (sample, buffer) = &self.output;
            buffer.SetCurrentLength(0)?;
            let mut data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(Some(sample.clone())),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let result = self.mft.ProcessOutput(0, &mut data, &mut status);
            // Recuperar la propiedad para que los Drop liberen las interfaces.
            drop(ManuallyDrop::into_inner(std::mem::replace(&mut data[0].pSample, ManuallyDrop::new(None))));
            drop(ManuallyDrop::into_inner(std::mem::replace(&mut data[0].pEvents, ManuallyDrop::new(None))));
            match result {
                Ok(()) => {
                    let mut ptr = std::ptr::null_mut();
                    let mut len = 0;
                    buffer.Lock(&mut ptr, None, Some(&mut len))?;
                    let au = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                    buffer.Unlock()?;
                    Ok(Some(au))
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }
}

/// Une timeline y codificador y publica paquetes en la cola SPSC de la pista.
pub struct AacSink {
    encoder: AacEncoder,
    /// El codificador tiene retardo: la salida k corresponde a la entrada k.
    meta: VecDeque<(QpcUs, bool)>,
    producer: rtrb::Producer<EncodedAudioPacket>,
    stats: Arc<AudioStats>,
    /// Copia opcional del PCM (estéreo i16 a 48 kHz) para el reconocedor de voz.
    /// Si la cola está llena se descarta: el audio del clip nunca espera por la voz.
    tap: Option<rtrb::Producer<i16>>,
    silence: SilenceSkip,
}

/// Frames en silencio seguidos que se codifican antes de dejar de hacerlo (~0,2 s): así el
/// codificador no tiene sonido pendiente y su última salida ya es puro silencio.
const SILENT_WARMUP: u32 = 10;

/// Con la pista callada no hace falta codificar: cada frame sale como la última salida del
/// codificador. La cola `meta` sigue en orden, así que al volver el sonido el retardo es el mismo.
#[derive(Default)]
struct SilenceSkip {
    run: u32,
    packet: Option<Arc<[u8]>>,
}

impl SilenceSkip {
    /// El AU que sirve para este frame sin pasar por el codificador, si lo hay.
    fn reuse(&mut self, silent: bool) -> Option<Arc<[u8]>> {
        self.run = if silent { self.run.saturating_add(1) } else { 0 };
        self.packet.clone().filter(|_| self.run > SILENT_WARMUP)
    }

    fn encoded(&mut self, au: &Arc<[u8]>) {
        self.packet = (self.run >= SILENT_WARMUP).then(|| au.clone());
    }
}

impl AacSink {
    pub fn new(
        producer: rtrb::Producer<EncodedAudioPacket>,
        stats: Arc<AudioStats>,
        tap: Option<rtrb::Producer<i16>>,
    ) -> Result<Self, AudioError> {
        Ok(Self { encoder: AacEncoder::new()?, meta: VecDeque::new(), producer, stats, tap, silence: SilenceSkip::default() })
    }

    /// Publica un AU con los datos de la entrada más antigua pendiente.
    fn publish(&mut self, payload: Arc<[u8]>) {
        let Some((pts_us, silent)) = self.meta.pop_front() else { return };
        let packet = EncodedAudioPacket { pts_us, sample_count: FRAME as u32, sample_rate: RATE as u32, silent, payload };
        if self.producer.push(packet).is_ok() {
            self.stats.packets.fetch_add(1, Relaxed);
        } else {
            self.stats.dropped_queue.fetch_add(1, Relaxed);
        }
    }
}

impl FrameSink for AacSink {
    fn frame(&mut self, pts_us: QpcUs, pcm: &[i16], silent: bool) {
        if let Some(tap) = &mut self.tap {
            if let Ok(mut chunk) = tap.write_chunk_uninit(pcm.len()) {
                let (a, b) = chunk.as_mut_slices();
                let (head, tail) = pcm.split_at(a.len());
                for (slot, v) in a.iter_mut().zip(head) {
                    slot.write(*v);
                }
                for (slot, v) in b.iter_mut().zip(tail) {
                    slot.write(*v);
                }
                // SAFETY: se inicializaron los `pcm.len()` huecos reservados.
                unsafe { chunk.commit_all() };
            }
        }
        self.meta.push_back((pts_us, silent));
        if let Some(au) = self.silence.reuse(silent) {
            self.publish(au);
            return;
        }
        let outputs = match self.encoder.encode(pcm) {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!("AAC: {e}");
                self.meta.pop_back();
                return;
            }
        };
        for au in outputs {
            let au: Arc<[u8]> = au.into();
            self.silence.encoded(&au);
            self.publish(au);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_long_silence_skips_the_encoder() {
        let mut s = SilenceSkip::default();
        let au: Arc<[u8]> = vec![1u8].into();
        for _ in 0..SILENT_WARMUP {
            assert!(s.reuse(true).is_none());
            s.encoded(&au);
        }
        assert!(s.reuse(true).is_some());
        assert!(s.reuse(false).is_none(), "con sonido se vuelve a codificar");
        s.encoded(&au);
        assert!(s.reuse(true).is_none(), "tras el sonido hay que volver a calentar");
    }
}
