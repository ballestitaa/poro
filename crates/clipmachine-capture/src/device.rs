use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use crate::GraphicsError;

const VENDOR_NVIDIA: u32 = 0x10DE;

/// `DuplicateOutput1` exige DPI-awareness per-monitor v2. Llamar antes de capturar.
pub fn init_process_dpi_awareness() {
    // Falla si ya estaba fijado (manifiesto o llamada previa); es inocuo.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Monitores que se pueden grabar, en el orden de `monitor` en la configuración: los de la GPU
/// NVIDIA; sin ninguna (AMD o Intel), los de todas las tarjetas.
fn outputs() -> Result<Vec<(IDXGIAdapter1, IDXGIOutput)>, GraphicsError> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut outputs = Vec::new();
    for a in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else { break };
        let nvidia = unsafe { adapter.GetDesc1()? }.VendorId == VENDOR_NVIDIA;
        for o in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else { break };
            outputs.push((nvidia, adapter.clone(), output));
        }
    }
    if outputs.iter().any(|(nvidia, ..)| *nvidia) {
        outputs.retain(|(nvidia, ..)| *nvidia);
    }
    Ok(outputs.into_iter().map(|(_, adapter, output)| (adapter, output)).collect())
}

/// Ancho y alto en el escritorio de cada monitor grabable.
pub fn list_monitors() -> Vec<(u32, u32)> {
    let size = |(_, output): (IDXGIAdapter1, IDXGIOutput)| {
        let r = unsafe { output.GetDesc() }.map(|d| d.DesktopCoordinates).unwrap_or_default();
        ((r.right - r.left).unsigned_abs(), (r.bottom - r.top).unsigned_abs())
    };
    outputs().map(|all| all.into_iter().map(size).collect()).unwrap_or_default()
}

/// Device D3D11 creado sobre el adaptador dueño del monitor.
pub struct GpuContext {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput,
}

impl GpuContext {
    /// `monitor` cuenta los monitores conectados a la GPU NVIDIA; sin ninguna (AMD o Intel),
    /// cuenta los de todas las tarjetas.
    pub fn for_monitor(monitor: u32) -> Result<Self, GraphicsError> {
        match outputs()?.into_iter().nth(monitor as usize) {
            Some((adapter, output)) => Self::create(adapter, output),
            None => Err(GraphicsError::NoOutput(monitor)),
        }
    }

    /// Con NVIDIA se codifica con NVENC; con el resto, con Media Foundation.
    pub fn is_nvidia(&self) -> bool {
        unsafe { self.adapter.GetDesc1() }.is_ok_and(|d| d.VendorId == VENDOR_NVIDIA)
    }

    fn create(adapter: IDXGIAdapter1, output: IDXGIOutput) -> Result<Self, GraphicsError> {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                // Un despacho por frame no aprovecha los hilos auxiliares del controlador (13 en una
                // RTX 4060), que además despiertan en cada envío.
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        Ok(Self { device: device.expect("device"), context: context.expect("context"), adapter, output })
    }
}
