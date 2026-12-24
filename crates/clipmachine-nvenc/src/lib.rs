//! Codificadores H.264 por hardware, zero-copy sobre texturas `ID3D11Texture2D` NV12.
//! Este módulo es la única frontera FFI con `nvEncodeAPI64.dll` (NVIDIA, modo asíncrono,
//! bindings crudos de `kodecs_nvenc::sys`); `mf` cubre AMD e Intel con Media Foundation.

mod mf;

pub use mf::MfEncoder;

use std::collections::VecDeque;
use std::ffi::{c_void, CStr};
use std::ptr::null_mut;
use std::sync::OnceLock;

use clipmachine_core::{EncodedVideoPacket, QpcUs, VideoEncoderConfig};
use kodecs_nvenc::sys::nvEncodeAPI as nv;
use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

#[derive(Debug, thiserror::Error)]
pub enum EncoderError {
    #[error("nvEncodeAPI64.dll no disponible: {0}")]
    Unavailable(String),
    #[error("{call} falló con NVENCSTATUS {status}: {detail}")]
    Api { call: &'static str, status: u32, detail: String },
    #[error("todas las superficies del pool están en vuelo")]
    Busy,
    #[error("uso inválido: {0}")]
    Usage(&'static str),
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
}

/// Codificador hardware zero-copy.
pub trait HardwareVideoEncoder: Send {
    fn register_input_pool(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), EncoderError>;
    fn submit_frame(&mut self, pool_idx: usize, pts_us: QpcUs, force_idr: bool) -> Result<(), EncoderError>;
    /// Devuelve el siguiente AU terminado, sin bloquear.
    fn poll_bitstream(&mut self) -> Result<Option<EncodedVideoPacket>, EncoderError>;
    /// Espera al frame más antiguo en vuelo (para vaciar al cerrar).
    fn wait_bitstream(&mut self, timeout_ms: u32) -> Result<Option<EncodedVideoPacket>, EncoderError>;
    /// El codificador acepta otro frame ahora mismo. Puede ser de una superficie que todavía esté
    /// leyendo: así se repite el último frame sin volver a procesarlo.
    fn can_submit(&self) -> bool;
    /// Nadie está leyendo esta superficie del pool: se puede escribir en ella.
    fn is_idle(&self, idx: usize) -> bool;
    fn reconfigure(&mut self, cfg: &VideoEncoderConfig) -> Result<(), EncoderError>;
}

type CreateInstance = unsafe extern "C" fn(*mut nv::NV_ENCODE_API_FUNCTION_LIST) -> nv::NVENCSTATUS;
type MaxVersion = unsafe extern "C" fn(*mut u32) -> nv::NVENCSTATUS;

/// Tabla de funciones del driver; la DLL queda cargada durante todo el proceso.
fn api() -> Result<&'static nv::NV_ENCODE_API_FUNCTION_LIST, EncoderError> {
    struct Table(nv::NV_ENCODE_API_FUNCTION_LIST);
    // SAFETY: punteros a función inmutables una vez rellenados.
    unsafe impl Send for Table {}
    unsafe impl Sync for Table {}
    static API: OnceLock<Result<Table, String>> = OnceLock::new();

    let load = || -> Result<Table, String> {
        unsafe {
            let dll = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| e.to_string())?;
            let max = GetProcAddress(dll, s!("NvEncodeAPIGetMaxSupportedVersion")).ok_or("símbolo ausente")?;
            let max: MaxVersion = std::mem::transmute(max);
            let mut version = 0;
            let required = (nv::NVENCAPI_MAJOR_VERSION << 4) | nv::NVENCAPI_MINOR_VERSION;
            if max(&mut version) != nv::NVENCSTATUS::NV_ENC_SUCCESS || version < required {
                return Err(format!("driver demasiado antiguo para NVENC API {}", nv::NVENCAPI_MAJOR_VERSION));
            }
            let create = GetProcAddress(dll, s!("NvEncodeAPICreateInstance")).ok_or("símbolo ausente")?;
            let create: CreateInstance = std::mem::transmute(create);
            let mut list: nv::NV_ENCODE_API_FUNCTION_LIST = std::mem::zeroed();
            list.version = nv::NV_ENCODE_API_FUNCTION_LIST_VER;
            let status = create(&mut list);
            if status != nv::NVENCSTATUS::NV_ENC_SUCCESS {
                return Err(format!("NvEncodeAPICreateInstance: {}", status.0));
            }
            Ok(Table(list))
        }
    };
    match API.get_or_init(load) {
        Ok(t) => Ok(&t.0),
        Err(e) => Err(EncoderError::Unavailable(e.clone())),
    }
}

/// Llama a una entrada de la tabla y convierte NVENCSTATUS en error.
macro_rules! call {
    ($self:expr, $name:ident ( $($arg:expr),* )) => {{
        let f = $self.api.$name.ok_or(EncoderError::Usage(concat!(stringify!($name), " ausente")))?;
        let status = unsafe { f($($arg),*) };
        $self.check(stringify!($name), status)
    }};
}

/// Superficie del pool.
struct Input {
    registered: nv::NV_ENC_REGISTERED_PTR,
    mapped: nv::NV_ENC_INPUT_PTR,
    format: nv::NV_ENC_BUFFER_FORMAT,
    /// Frames en vuelo que la leen; se desmapea al llegar a 0.
    uses: u32,
    /// Mantiene viva la textura mientras esté registrada.
    _texture: ID3D11Texture2D,
}

/// Búfer de salida con su aviso de frame terminado.
struct Output {
    bitstream: nv::NV_ENC_OUTPUT_PTR,
    event: HANDLE,
    busy: bool,
}

struct Pending {
    input: usize,
    output: usize,
    pts_us: QpcUs,
}

pub struct NvencEncoder {
    api: &'static nv::NV_ENCODE_API_FUNCTION_LIST,
    handle: *mut c_void,
    init: nv::NV_ENC_INITIALIZE_PARAMS,
    config: Box<nv::NV_ENC_CONFIG>,
    inputs: Vec<Input>,
    outputs: Vec<Output>,
    pending: VecDeque<Pending>,
    sequence: u64,
    _device: ID3D11Device,
}

// SAFETY: la sesión NVENC se usa desde un único hilo a la vez.
unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
    pub fn new(device: &ID3D11Device, cfg: &VideoEncoderConfig) -> Result<Self, EncoderError> {
        let api = api()?;
        let mut encoder = Self {
            api,
            handle: null_mut(),
            init: unsafe { std::mem::zeroed() },
            config: Box::new(unsafe { std::mem::zeroed() }),
            inputs: Vec::new(),
            outputs: Vec::new(),
            pending: VecDeque::new(),
            sequence: 0,
            _device: device.clone(),
        };

        let mut open: nv::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { std::mem::zeroed() };
        open.version = nv::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
        open.deviceType = nv::NV_ENC_DEVICE_TYPE::NV_ENC_DEVICE_TYPE_DIRECTX;
        open.device = device.as_raw();
        open.apiVersion = nv::NVENCAPI_VERSION;
        // Si falla, Drop destruye la sesión parcial (lo exige la API).
        call!(encoder, nvEncOpenEncodeSessionEx(&mut open, &mut encoder.handle))?;
        encoder.initialize(cfg)?;
        Ok(encoder)
    }

    fn check(&self, call: &'static str, status: nv::NVENCSTATUS) -> Result<(), EncoderError> {
        if status == nv::NVENCSTATUS::NV_ENC_SUCCESS {
            return Ok(());
        }
        let detail = match self.api.nvEncGetLastErrorString {
            Some(f) if !self.handle.is_null() => unsafe {
                let p = f(self.handle);
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            },
            _ => String::new(),
        };
        Err(EncoderError::Api { call, status: status.0, detail })
    }

    fn initialize(&mut self, cfg: &VideoEncoderConfig) -> Result<(), EncoderError> {
        let codec = nv::NV_ENC_CODEC_H264_GUID;
        // P2 en una sola pasada: el bitrate fija la calidad y el codificador trabaja mucho menos
        // que con P4.
        let preset = nv::NV_ENC_PRESET_P2_GUID;
        let tuning = nv::NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_LOW_LATENCY;

        let mut preset_config: Box<nv::NV_ENC_PRESET_CONFIG> = Box::new(unsafe { std::mem::zeroed() });
        preset_config.version = nv::NV_ENC_PRESET_CONFIG_VER;
        preset_config.presetCfg.version = nv::NV_ENC_CONFIG_VER;
        call!(self, nvEncGetEncodePresetConfigEx(self.handle, codec, preset, tuning, &mut *preset_config))?;
        *self.config = preset_config.presetCfg;
        self.apply_rate(cfg);

        let c = &mut *self.config;
        c.version = nv::NV_ENC_CONFIG_VER;
        c.profileGUID = nv::NV_ENC_H264_PROFILE_HIGH_GUID;
        c.frameIntervalP = 1; // sin B-frames: DTS == PTS
        c.rcParams.set_enableLookahead(0);
        c.rcParams.multiPass = nv::NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED;
        // SAFETY: el codec es H.264, miembro activo de la unión.
        let h264 = unsafe { &mut c.encodeCodecConfig.h264Config };
        h264.set_repeatSPSPPS(1);
        let vui = &mut h264.h264VUIParameters;
        vui.videoSignalTypePresentFlag = 1;
        vui.videoFormat = nv::NV_ENC_VUI_VIDEO_FORMAT::NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        vui.videoFullRangeFlag = 0;
        vui.colourDescriptionPresentFlag = 1;
        vui.colourPrimaries = nv::NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        vui.transferCharacteristics =
            nv::NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        vui.colourMatrix = nv::NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT709;

        let p = &mut self.init;
        p.version = nv::NV_ENC_INITIALIZE_PARAMS_VER;
        p.encodeGUID = codec;
        p.presetGUID = preset;
        p.tuningInfo = tuning;
        p.encodeWidth = cfg.width;
        p.encodeHeight = cfg.height;
        p.darWidth = cfg.width;
        p.darHeight = cfg.height;
        p.maxEncodeWidth = cfg.width;
        p.maxEncodeHeight = cfg.height;
        p.frameRateNum = cfg.fps;
        p.frameRateDen = 1;
        p.enableEncodeAsync = 1;
        p.enablePTD = 1;
        p.encodeConfig = &mut *self.config;
        call!(self, nvEncInitializeEncoder(self.handle, &mut self.init))
    }

    fn apply_rate(&mut self, cfg: &VideoEncoderConfig) {
        let c = &mut *self.config;
        c.gopLength = cfg.fps; // IDR cada segundo
        c.encodeCodecConfig.h264Config.idrPeriod = cfg.fps;
        let rc = &mut c.rcParams;
        rc.rateControlMode = nv::NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_VBR;
        rc.averageBitRate = cfg.bitrate_bps;
        rc.maxBitRate = cfg.bitrate_bps.saturating_add(cfg.bitrate_bps / 2);
        rc.vbvBufferSize = cfg.bitrate_bps;
        rc.vbvInitialDelay = cfg.bitrate_bps;
    }

    fn receive(&mut self, timeout_ms: u32) -> Result<Option<EncodedVideoPacket>, EncoderError> {
        let Some(front) = self.pending.front() else { return Ok(None) };
        let (input, output, pts_us) = (front.input, front.output, front.pts_us);
        if unsafe { WaitForSingleObject(self.outputs[output].event, timeout_ms) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        self.pending.pop_front();

        let mut lock: nv::NV_ENC_LOCK_BITSTREAM = unsafe { std::mem::zeroed() };
        lock.version = nv::NV_ENC_LOCK_BITSTREAM_VER;
        lock.outputBitstream = self.outputs[output].bitstream;
        call!(self, nvEncLockBitstream(self.handle, &mut lock))?;
        // Única copia a RAM: el bitstream ya comprimido.
        let data = unsafe {
            std::slice::from_raw_parts(lock.bitstreamBufferPtr as *const u8, lock.bitstreamSizeInBytes as usize)
        };
        let payload = data.into();
        let is_idr = lock.pictureType == nv::NV_ENC_PIC_TYPE::NV_ENC_PIC_TYPE_IDR;
        call!(self, nvEncUnlockBitstream(self.handle, self.outputs[output].bitstream))?;
        self.outputs[output].busy = false;
        self.inputs[input].uses -= 1;
        self.unmap_unused(input)?;

        let sequence = self.sequence;
        self.sequence += 1;
        Ok(Some(EncodedVideoPacket {
            pts_us,
            duration_us: 1_000_000 / self.init.frameRateNum.max(1),
            sequence,
            is_idr,
            payload,
        }))
    }

    fn unmap_unused(&mut self, idx: usize) -> Result<(), EncoderError> {
        if self.inputs[idx].uses == 0 && !self.inputs[idx].mapped.is_null() {
            let mapped = std::mem::replace(&mut self.inputs[idx].mapped, null_mut());
            call!(self, nvEncUnmapInputResource(self.handle, mapped))?;
        }
        Ok(())
    }

    /// Registra una superficie y crea un búfer de salida.
    fn add_slot(&mut self, texture: &ID3D11Texture2D) -> Result<(), EncoderError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };

        // Entran en la lista antes de registrar nada: Drop limpia a medias.
        self.inputs.push(Input {
            registered: null_mut(),
            mapped: null_mut(),
            format: nv::NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12,
            uses: 0,
            _texture: texture.clone(),
        });
        self.outputs.push(Output { bitstream: null_mut(), event: HANDLE::default(), busy: false });
        let idx = self.inputs.len() - 1;

        let mut reg: nv::NV_ENC_REGISTER_RESOURCE = unsafe { std::mem::zeroed() };
        reg.version = nv::NV_ENC_REGISTER_RESOURCE_VER;
        reg.resourceType = nv::NV_ENC_INPUT_RESOURCE_TYPE::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
        reg.width = desc.Width;
        reg.height = desc.Height;
        reg.resourceToRegister = texture.as_raw();
        reg.bufferFormat = nv::NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12;
        reg.bufferUsage = nv::NV_ENC_BUFFER_USAGE::NV_ENC_INPUT_IMAGE;
        call!(self, nvEncRegisterResource(self.handle, &mut reg))?;
        self.inputs[idx].registered = reg.registeredResource;

        let mut bs: nv::NV_ENC_CREATE_BITSTREAM_BUFFER = unsafe { std::mem::zeroed() };
        bs.version = nv::NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
        call!(self, nvEncCreateBitstreamBuffer(self.handle, &mut bs))?;
        self.outputs[idx].bitstream = bs.bitstreamBuffer;

        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        if let Err(e) = self.register_event(event) {
            unsafe { CloseHandle(event)? };
            return Err(e);
        }
        self.outputs[idx].event = event;
        Ok(())
    }

    fn register_event(&self, event: HANDLE) -> Result<(), EncoderError> {
        let mut params: nv::NV_ENC_EVENT_PARAMS = unsafe { std::mem::zeroed() };
        params.version = nv::NV_ENC_EVENT_PARAMS_VER;
        params.completionEvent = event.0;
        call!(self, nvEncRegisterAsyncEvent(self.handle, &mut params))
    }

    fn end_of_stream(&mut self) -> Result<(), EncoderError> {
        let Some(event) = self.outputs.first().map(|s| s.event).filter(|e| !e.is_invalid()) else { return Ok(()) };
        let mut pic: nv::NV_ENC_PIC_PARAMS = unsafe { std::mem::zeroed() };
        pic.version = nv::NV_ENC_PIC_PARAMS_VER;
        pic.encodePicFlags = nv::_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_EOS.0;
        pic.completionEvent = event.0;
        unsafe { ResetEvent(event)? };
        call!(self, nvEncEncodePicture(self.handle, &mut pic))?;
        unsafe { WaitForSingleObject(event, 500) };
        Ok(())
    }
}

impl HardwareVideoEncoder for NvencEncoder {
    fn register_input_pool(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), EncoderError> {
        if !self.inputs.is_empty() {
            return Err(EncoderError::Usage("el pool ya está registrado"));
        }
        textures.iter().try_for_each(|t| self.add_slot(t))
    }

    fn submit_frame(&mut self, idx: usize, pts_us: QpcUs, force_idr: bool) -> Result<(), EncoderError> {
        if idx >= self.inputs.len() {
            return Err(EncoderError::Usage("índice de pool fuera de rango"));
        }
        let Some(output) = self.outputs.iter().position(|o| !o.busy) else { return Err(EncoderError::Busy) };
        if self.inputs[idx].mapped.is_null() {
            let mut map: nv::NV_ENC_MAP_INPUT_RESOURCE = unsafe { std::mem::zeroed() };
            map.version = nv::NV_ENC_MAP_INPUT_RESOURCE_VER;
            map.registeredResource = self.inputs[idx].registered;
            call!(self, nvEncMapInputResource(self.handle, &mut map))?;
            self.inputs[idx].mapped = map.mappedResource;
            self.inputs[idx].format = map.mappedBufferFmt;
        }

        let mut pic: nv::NV_ENC_PIC_PARAMS = unsafe { std::mem::zeroed() };
        pic.version = nv::NV_ENC_PIC_PARAMS_VER;
        pic.inputWidth = self.init.encodeWidth;
        pic.inputHeight = self.init.encodeHeight;
        pic.inputBuffer = self.inputs[idx].mapped;
        pic.bufferFmt = self.inputs[idx].format;
        pic.outputBitstream = self.outputs[output].bitstream;
        pic.completionEvent = self.outputs[output].event.0;
        pic.inputTimeStamp = pts_us;
        pic.pictureStruct = nv::NV_ENC_PIC_STRUCT::NV_ENC_PIC_STRUCT_FRAME;
        if force_idr {
            pic.encodePicFlags = nv::_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_FORCEIDR.0
                | nv::_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS.0;
        }
        unsafe { ResetEvent(self.outputs[output].event)? };
        if let Err(e) = call!(self, nvEncEncodePicture(self.handle, &mut pic)) {
            let _ = self.unmap_unused(idx);
            return Err(e);
        }
        self.inputs[idx].uses += 1;
        self.outputs[output].busy = true;
        self.pending.push_back(Pending { input: idx, output, pts_us });
        Ok(())
    }

    fn poll_bitstream(&mut self) -> Result<Option<EncodedVideoPacket>, EncoderError> {
        self.receive(0)
    }

    fn wait_bitstream(&mut self, timeout_ms: u32) -> Result<Option<EncodedVideoPacket>, EncoderError> {
        self.receive(timeout_ms)
    }

    fn can_submit(&self) -> bool {
        self.outputs.iter().any(|o| !o.busy)
    }

    fn is_idle(&self, idx: usize) -> bool {
        self.inputs.get(idx).is_some_and(|i| i.uses == 0)
    }

    /// Cambia bitrate/GOP/fps en caliente (la resolución exige una sesión nueva).
    fn reconfigure(&mut self, cfg: &VideoEncoderConfig) -> Result<(), EncoderError> {
        if cfg.width != self.init.encodeWidth || cfg.height != self.init.encodeHeight {
            return Err(EncoderError::Usage("cambiar la resolución requiere recrear el encoder"));
        }
        self.apply_rate(cfg);
        self.init.frameRateNum = cfg.fps;
        let mut params: nv::NV_ENC_RECONFIGURE_PARAMS = unsafe { std::mem::zeroed() };
        params.version = nv::NV_ENC_RECONFIGURE_PARAMS_VER;
        params.reInitEncodeParams = self.init;
        params.reInitEncodeParams.encodeConfig = &mut *self.config;
        params.set_forceIDR(1);
        call!(self, nvEncReconfigureEncoder(self.handle, &mut params))
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        while !self.pending.is_empty() {
            match self.receive(500) {
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        if let Err(e) = self.end_of_stream() {
            tracing::debug!("NVENC EOS: {e}");
        }
        let h = self.handle;
        for input in &self.inputs {
            if let Some(f) = self.api.nvEncUnmapInputResource.filter(|_| !input.mapped.is_null()) {
                unsafe { f(h, input.mapped) };
            }
        }
        for slot in std::mem::take(&mut self.outputs) {
            unsafe {
                if !slot.event.is_invalid() {
                    if let Some(f) = self.api.nvEncUnregisterAsyncEvent {
                        let mut p: nv::NV_ENC_EVENT_PARAMS = std::mem::zeroed();
                        p.version = nv::NV_ENC_EVENT_PARAMS_VER;
                        p.completionEvent = slot.event.0;
                        f(h, &mut p);
                    }
                    let _ = CloseHandle(slot.event);
                }
                if !slot.bitstream.is_null() {
                    if let Some(f) = self.api.nvEncDestroyBitstreamBuffer {
                        f(h, slot.bitstream);
                    }
                }
            }
        }
        for input in std::mem::take(&mut self.inputs) {
            if let Some(f) = self.api.nvEncUnregisterResource.filter(|_| !input.registered.is_null()) {
                unsafe { f(h, input.registered) };
            }
        }
        if let Some(f) = self.api.nvEncDestroyEncoder {
            unsafe { f(self.handle) };
        }
    }
}
