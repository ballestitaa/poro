use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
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

/// Device D3D11 creado sobre el adaptador NVIDIA dueño del monitor.
pub struct GpuContext {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput,
}

impl GpuContext {
    pub fn for_monitor(monitor: u32) -> Result<Self, GraphicsError> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut seen = 0;
        for a in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else { break };
            if unsafe { adapter.GetDesc1()? }.VendorId != VENDOR_NVIDIA {
                continue;
            }
            for o in 0.. {
                let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else { break };
                if seen == monitor {
                    return Self::create(adapter, output);
                }
                seen += 1;
            }
        }
        Err(GraphicsError::NoOutput(monitor))
    }

    fn create(adapter: IDXGIAdapter1, output: IDXGIOutput) -> Result<Self, GraphicsError> {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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
