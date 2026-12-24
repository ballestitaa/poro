//! Captura zero-copy (DXGI Desktop Duplication) y pase de compute en VRAM.

mod cube;
mod dda;
mod device;
mod processor;

use std::path::Path;

use clipmachine_core::{ColorConfig, QpcUs, StretchMode};
use windows::core::HRESULT;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_MODE_ROTATION};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};

pub use cube::CubeLut;
pub use dda::DxgiCapture;
pub use device::{init_process_dpi_awareness, list_monitors, GpuContext};
pub use processor::{create_nv12_texture, ComputeProcessor, CursorSprite};

#[derive(Debug, thiserror::Error)]
pub enum GraphicsError {
    #[error("D3D11/DXGI: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("no hay ninguna tarjeta gráfica con el monitor {0} conectado")]
    NoOutput(u32),
    #[error("compilando el shader: {0}")]
    Shader(String),
    #[error("LUT .cube: {0}")]
    Lut(String),
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// Duplicación perdida (Alt-Tab, UAC, cambio de modo): basta `recreate()`.
    #[error("duplicación perdida")]
    AccessLost,
    /// El `ID3D11Device` ya no sirve: reconstruir todo el pipeline.
    #[error("dispositivo GPU perdido")]
    DeviceLost,
    #[error(transparent)]
    Graphics(#[from] GraphicsError),
}

pub fn is_device_lost(code: HRESULT) -> bool {
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG].contains(&code)
}

impl From<windows::core::Error> for CaptureError {
    fn from(e: windows::core::Error) -> Self {
        if e.code() == DXGI_ERROR_ACCESS_LOST {
            Self::AccessLost
        } else if is_device_lost(e.code()) {
            Self::DeviceLost
        } else {
            Self::Graphics(e.into())
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CaptureOutputDesc {
    pub width: u32,
    pub height: u32,
    pub format: DXGI_FORMAT,
    pub rotation: DXGI_MODE_ROTATION,
}

pub struct CapturedFrame {
    /// Superficie en VRAM, válida hasta `release_frame()`.
    pub texture: ID3D11Texture2D,
    pub capture_qpc_us: QpcUs,
    pub is_hdr_scrgb: bool,
    /// `false`: solo cambió el puntero; la superficie trae la misma imagen que la anterior.
    pub image_changed: bool,
}

/// Fuente de captura de vídeo zero-copy en VRAM.
pub trait VideoCaptureSource: Send {
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>, CaptureError>;
    fn release_frame(&mut self) -> Result<(), CaptureError>;
    fn recreate(&mut self) -> Result<(), CaptureError>;
    fn output_desc(&self) -> CaptureOutputDesc;
}

#[derive(Clone, Debug)]
pub struct ColorAndScaleParams {
    pub color: ColorConfig,
    pub stretch: StretchMode,
    pub rotation: DXGI_MODE_ROTATION,
}

/// Stretch/Resize + color/LUT + conversión RGB->NV12 en GPU.
pub trait GpuFrameProcessor: Send {
    fn process_to_nv12(
        &mut self,
        src: &ID3D11Texture2D,
        dst_nv12: &ID3D11Texture2D,
        params: &ColorAndScaleParams,
    ) -> Result<(), GraphicsError>;
    fn load_cube_lut(&mut self, lut_path: &Path) -> Result<(), GraphicsError>;
}
