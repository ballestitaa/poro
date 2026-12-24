//! Codificador H.264 por hardware a través de Media Foundation, para las tarjetas que no tienen
//! NVENC (AMD e Intel). Usa el codificador que instala el propio controlador de la tarjeta, sobre
//! las mismas texturas NV12 en VRAM. El MFT de hardware es asíncrono: avisa con eventos de cuándo
//! acepta un frame (`METransformNeedInput`) y de cuándo tiene uno codificado
//! (`METransformHaveOutput`).

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use clipmachine_core::{EncodedVideoPacket, QpcUs, VideoEncoderConfig};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Multithread, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

use crate::{EncoderError, HardwareVideoEncoder};

struct Pending {
    slot: usize,
    pts_us: QpcUs,
}

pub struct MfEncoder {
    transform: IMFTransform,
    activate: IMFActivate,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    textures: Vec<ID3D11Texture2D>,
    /// Frames en vuelo que leen cada textura.
    uses: Vec<u32>,
    pending: VecDeque<Pending>,
    ready: VecDeque<EncodedVideoPacket>,
    /// Frames que el codificador ha pedido y todavía no ha recibido.
    wanted: u32,
    /// SPS y PPS en formato Annex B, para anteponerlos a los IDR que no los traigan.
    header: Vec<u8>,
    size: (u32, u32),
    fps: u32,
    sequence: u64,
}

// SAFETY: los objetos de Media Foundation son de apartamento libre y aquí se usan desde un único
// hilo a la vez.
unsafe impl Send for MfEncoder {}

/// Busca el codificador H.264 por hardware del adaptador sobre el que se creó `device`.
fn find_encoder(device: &ID3D11Device) -> Result<IMFActivate, EncoderError> {
    unsafe {
        let luid = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or(EncoderError::Usage("sin atributos de Media Foundation"))?;
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes)?;

        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )?;
        let mut first = None;
        if !list.is_null() {
            // Cada entrada es una referencia COM que hay que soltar.
            for i in 0..count as usize {
                let item = std::ptr::read(list.add(i));
                first = first.or(item);
            }
            CoTaskMemFree(Some(list as *const _));
        }
        first.ok_or_else(|| {
            EncoderError::Unavailable("la tarjeta gráfica no tiene codificador H.264 por hardware".into())
        })
    }
}

fn video_type(subtype: GUID, cfg: &VideoEncoderConfig) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(cfg.width) << 32 | u64::from(cfg.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, u64::from(cfg.fps) << 32 | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // BT.709 de rango limitado, igual que el pase de color.
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// `(es IDR, trae SPS)`. Las cabeceras van delante de la imagen: basta con mirar hasta el primer
/// trozo de imagen (tipos 1 a 5) en vez de recorrer todo el frame.
fn frame_kind(data: &[u8]) -> (bool, bool) {
    let mut has_sps = false;
    for w in data.windows(4).filter(|w| w[..3] == [0, 0, 1]) {
        match w[3] & 0x1f {
            7 => has_sps = true,
            kind @ 1..=5 => return (kind == 5, has_sps),
            _ => {}
        }
    }
    (false, has_sps)
}

impl MfEncoder {
    pub fn new(device: &ID3D11Device, cfg: &VideoEncoderConfig) -> Result<Self, EncoderError> {
        unsafe {
            // Si el hilo ya tenía COM iniciado, no pasa nada.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;

            // El codificador usa el device desde sus propios hilos.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

            let activate = find_encoder(device)?;
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(EncoderError::Usage("sin gestor de device D3D"))?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let codec: ICodecAPI = transform.cast()?;
            // Cada controlador admite un subconjunto de ajustes: los que rechace se quedan por defecto.
            let set = |api: &GUID, value: VARIANT| {
                if let Err(e) = codec.SetValue(api, &value) {
                    tracing::debug!("codificador: ajuste {api:?} no admitido: {e}");
                }
            };
            set(
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
            );
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(cfg.bitrate_bps));
            set(&CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(cfg.bitrate_bps.saturating_add(cfg.bitrate_bps / 2)));
            set(&CODECAPI_AVEncCommonBufferSize, VARIANT::from(cfg.bitrate_bps));
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(cfg.fps)); // IDR cada segundo
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32)); // DTS == PTS
            set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            // 0 = lo más rápido, 100 = máxima calidad: el bitrate ya fija la calidad.
            set(&CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(33u32));

            // En los codificadores, la salida se fija antes que la entrada.
            let output = video_type(MFVideoFormat_H264, cfg)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            transform.SetOutputType(0, &output, 0)?;
            transform.SetInputType(0, &video_type(MFVideoFormat_NV12, cfg)?, 0)?;

            let events: IMFMediaEventGenerator = transform.cast()?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            Ok(Self {
                transform,
                activate,
                events,
                codec,
                _manager: manager,
                textures: Vec::new(),
                uses: Vec::new(),
                pending: VecDeque::new(),
                ready: VecDeque::new(),
                wanted: 0,
                header: Vec::new(),
                size: (cfg.width, cfg.height),
                fps: cfg.fps,
                sequence: 0,
            })
        }
    }

    /// Atiende los eventos ya disponibles, sin bloquear.
    fn pump(&mut self) -> Result<(), EncoderError> {
        loop {
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            unsafe { event.GetStatus()?.ok()? };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.wanted += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.collect()?;
            }
        }
    }

    /// Saca del codificador un frame ya comprimido.
    fn collect(&mut self) -> Result<(), EncoderError> {
        let info = unsafe { self.transform.GetOutputStreamInfo(0)? };
        let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let sample = if info.dwFlags & provides == 0 {
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
                Some(sample)
            }
        } else {
            None
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(sample), ..Default::default() }];
        let mut status = 0;
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [buffer] = buffers;
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        match result {
            Ok(()) => {}
            // El controlador ajusta el tipo de salida antes del primer frame.
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                let output = self.transform.GetOutputAvailableType(0, 0)?;
                self.transform.SetOutputType(0, &output, 0)?;
                return Ok(());
            },
            Err(e) => return Err(e.into()),
        }
        let sample = sample.ok_or(EncoderError::Usage("el codificador no devolvió datos"))?;
        let mut payload = unsafe {
            let media = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            media.Lock(&mut data, None, Some(&mut len))?;
            let copy = std::slice::from_raw_parts(data, len as usize).to_vec();
            media.Unlock()?;
            copy
        };
        let (is_idr, has_sps) = frame_kind(&payload);
        if is_idr && !has_sps {
            if self.header.is_empty() {
                self.header = self.sequence_header()?;
            }
            payload.splice(0..0, self.header.iter().copied());
        }
        let Some(done) = self.pending.pop_front() else { return Ok(()) };
        self.uses[done.slot] -= 1;
        self.ready.push_back(EncodedVideoPacket {
            pts_us: done.pts_us,
            duration_us: 1_000_000 / self.fps.max(1),
            sequence: self.sequence,
            is_idr,
            payload: payload.into(),
        });
        self.sequence += 1;
        Ok(())
    }

    fn sequence_header(&self) -> Result<Vec<u8>, EncoderError> {
        unsafe {
            let output = self.transform.GetOutputCurrentType(0)?;
            let mut header = vec![0; output.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
            output.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)?;
            Ok(header)
        }
    }
}

impl HardwareVideoEncoder for MfEncoder {
    fn register_input_pool(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), EncoderError> {
        if !self.textures.is_empty() {
            return Err(EncoderError::Usage("el pool ya está registrado"));
        }
        self.textures = textures.to_vec();
        self.uses = vec![0; textures.len()];
        Ok(())
    }

    fn can_submit(&self) -> bool {
        self.wanted > 0
    }

    fn is_idle(&self, idx: usize) -> bool {
        self.uses.get(idx) == Some(&0)
    }

    fn submit_frame(&mut self, idx: usize, pts_us: QpcUs, force_idr: bool) -> Result<(), EncoderError> {
        if idx >= self.textures.len() {
            return Err(EncoderError::Usage("índice de pool fuera de rango"));
        }
        if !self.can_submit() {
            return Err(EncoderError::Busy);
        }
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &self.textures[idx], 0, false)?;
            // Sin longitud, algunos controladores tratan el buffer como vacío.
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_us as i64 * 10)?;
            sample.SetSampleDuration(10_000_000 / i64::from(self.fps.max(1)))?;
            if force_idr {
                if let Err(e) = self.codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) {
                    tracing::debug!("codificador: no admite forzar un IDR: {e}");
                }
            }
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.wanted -= 1;
        self.uses[idx] += 1;
        self.pending.push_back(Pending { slot: idx, pts_us });
        Ok(())
    }

    fn poll_bitstream(&mut self) -> Result<Option<EncodedVideoPacket>, EncoderError> {
        self.pump()?;
        Ok(self.ready.pop_front())
    }

    fn wait_bitstream(&mut self, timeout_ms: u32) -> Result<Option<EncodedVideoPacket>, EncoderError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            if let Some(packet) = self.poll_bitstream()? {
                return Ok(Some(packet));
            }
            if self.pending.is_empty() || Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn reconfigure(&mut self, cfg: &VideoEncoderConfig) -> Result<(), EncoderError> {
        if (cfg.width, cfg.height) != self.size || cfg.fps != self.fps {
            return Err(EncoderError::Usage("cambiar la resolución o los fps requiere recrear el encoder"));
        }
        unsafe { self.codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(cfg.bitrate_bps))? };
        Ok(())
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::frame_kind;

    #[test]
    fn frame_kind_stops_at_the_first_slice() {
        assert_eq!(frame_kind(&[0, 0, 0, 1, 9, 16, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3]), (true, true));
        assert_eq!(frame_kind(&[0, 0, 0, 1, 0x65, 3, 0, 0, 1, 0x65, 3]), (true, false));
        assert_eq!(frame_kind(&[0, 0, 1, 6, 5, 0, 0, 1, 0x41, 9, 0, 0, 1, 0x65, 1]), (false, false));
        assert_eq!(frame_kind(&[]), (false, false));
    }
}
