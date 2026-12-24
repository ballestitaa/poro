//! Captura WASAPI en formato fijo 48 kHz / 16 bit / estéreo (Windows convierte).

use std::ptr::null_mut;

use clipmachine_core::{now_us, QpcUs, TrackKind};
use windows::core::{implement, w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IAgileObject, IAgileObject_Impl, BLOB, CLSCTX_ALL};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::timeline::RATE;
use crate::AudioError;

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1, // WAVE_FORMAT_PCM
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    /// Loopback de un proceso: su búfer es muy corto y hay que leerlo en cada aviso.
    per_process: bool,
    /// Copia del último paquete: el búfer de WASAPI se devuelve antes de procesarlo.
    pcm: Vec<i16>,
}

fn flow_of(kind: TrackKind) -> EDataFlow {
    if kind == TrackKind::Microphone { eCapture } else { eRender }
}

fn friendly_name(d: &IMMDevice) -> Option<String> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::STGM_READ;
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        // El nombre es un VT_LPWSTR; `v` libera la cadena al destruirse.
        let p = v.Anonymous.Anonymous.Anonymous.pwszVal;
        if p.is_null() { None } else { p.to_string().ok() }
    }
}

/// Nombres de los dispositivos activos: micrófonos para `Microphone`, salidas para `System`.
pub fn list_devices(kind: TrackKind) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(all) = e.EnumAudioEndpoints(flow_of(kind), DEVICE_STATE_ACTIVE) else { return out };
        for i in 0..all.GetCount().unwrap_or(0) {
            if let Some(n) = all.Item(i).ok().and_then(|d| friendly_name(&d)) {
                out.push(n);
            }
        }
    }
    out
}

/// El dispositivo con ese nombre si existe y está activo; si no, el predeterminado de Windows.
fn pick_device(kind: TrackKind, name: Option<&str>) -> Result<IMMDevice, AudioError> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        if let Some(wanted) = name.map(str::trim).filter(|n| !n.is_empty()) {
            if let Ok(all) = enumerator.EnumAudioEndpoints(flow_of(kind), DEVICE_STATE_ACTIVE) {
                for i in 0..all.GetCount().unwrap_or(0) {
                    if let Ok(d) = all.Item(i) {
                        if friendly_name(&d).is_some_and(|n| n.eq_ignore_ascii_case(wanted)) {
                            return Ok(d);
                        }
                    }
                }
            }
        }
        Ok(enumerator.GetDefaultAudioEndpoint(flow_of(kind), eConsole)?)
    }
}

fn default_device(kind: TrackKind) -> Result<IMMDevice, AudioError> {
    pick_device(kind, None)
}

/// Id del dispositivo que se usaría ahora (para detectar cambios de auriculares).
pub fn device_id(kind: TrackKind, name: Option<&str>) -> Option<String> {
    unsafe {
        let id = pick_device(kind, name).ok()?.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as _));
        s
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Handler {
    event: HANDLE,
}

impl IAgileObject_Impl for Handler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
    fn ActivateCompleted(
        &self,
        _operation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        unsafe { SetEvent(self.event) }
    }
}

fn activate_process_loopback(pid: u32) -> Result<IAudioClient, AudioError> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // ManuallyDrop: el blob vive en la pila; PropVariantClear intentaría liberarlo.
    let variant = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: &mut params as *mut _ as *mut u8,
                    },
                },
            }),
        },
    });
    unsafe {
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        let handler: IActivateAudioInterfaceCompletionHandler = Handler { event }.into();
        let op = ActivateAudioInterfaceAsync(w!("VAD\\Process_Loopback"), &IAudioClient::IID, Some(&*variant), &handler);
        let waited = op.map(|op| {
            let signaled = WaitForSingleObject(event, 5000) == WAIT_OBJECT_0;
            (op, signaled)
        });
        let _ = CloseHandle(event);
        let (op, signaled) = waited?;
        if !signaled {
            return Err(AudioError::Other("timeout activando el loopback por proceso".into()));
        }
        let mut result = windows::core::HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut result, &mut unknown)?;
        result.ok()?;
        Ok(unknown.ok_or_else(|| AudioError::Other("activación sin interfaz".into()))?.cast()?)
    }
}

impl Capture {
    pub fn endpoint(kind: TrackKind, name: Option<&str>) -> Result<Self, AudioError> {
        let device = pick_device(kind, name)?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let loopback = if kind == TrackKind::System { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
        Self::start(client, loopback, false)
    }

    pub fn process(pid: u32) -> Result<Self, AudioError> {
        Self::start(activate_process_loopback(pid)?, AUDCLNT_STREAMFLAGS_LOOPBACK, true)
    }

    fn start(client: IAudioClient, extra_flags: u32, per_process: bool) -> Result<Self, AudioError> {
        unsafe {
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | extra_flags;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format(), None)?;
            let event = CreateEventW(None, false, false, PCWSTR::null())?;
            let capture = client.SetEventHandle(event).and_then(|()| client.GetService()).and_then(|c| {
                client.Start()?;
                Ok(c)
            });
            match capture {
                Ok(capture) => Ok(Self { client, capture, event, per_process, pcm: Vec::new() }),
                Err(e) => {
                    let _ = CloseHandle(event);
                    Err(e.into())
                }
            }
        }
    }

    /// Espera hasta que toque volver a leer. Los dispositivos entregan un paquete cada 10 ms en
    /// un búfer holgado: recogerlos de tres en tres despierta el hilo la tercera parte de veces
    /// (cada uno conserva su instante QPC). Con un proceso así se perdería audio.
    pub fn wait(&self) {
        if self.per_process {
            unsafe { WaitForSingleObject(self.event, 20) };
        } else {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    /// Lee todos los paquetes disponibles: `(QPC del primer frame, PCM estéreo)`.
    pub fn drain(&mut self, mut out: impl FnMut(QpcUs, &[i16])) -> Result<(), AudioError> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data = null_mut();
                let mut frames = 0;
                let mut flags = 0;
                let mut qpc = 0u64;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let ts = if qpc != 0 {
                    qpc / 10 // unidades de 100 ns
                } else {
                    now_us().saturating_sub(u64::from(frames) * 1_000_000 / RATE)
                };
                self.pcm.clear();
                if flags & 0x2 != 0 {
                    // AUDCLNT_BUFFERFLAGS_SILENT: el contenido no es válido.
                    self.pcm.resize(frames as usize * 2, 0);
                } else {
                    self.pcm.extend_from_slice(std::slice::from_raw_parts(data as *const i16, frames as usize * 2));
                }
                self.capture.ReleaseBuffer(frames)?;
                out(ts, &self.pcm);
            }
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// PIDs con una sesión de audio en el dispositivo de salida predeterminado.
pub fn session_pids() -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(dev) = default_device(TrackKind::System) else { return out };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = mgr.GetSessionEnumerator() else { return out };
        for k in 0..list.GetCount().unwrap_or(0) {
            let Ok(c) = list.GetSession(k) else { continue };
            if let Ok(c2) = c.cast::<IAudioSessionControl2>() {
                let pid = c2.GetProcessId().unwrap_or(0);
                if pid != 0 {
                    out.push(pid);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod probe {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    /// Mide el pico de la salida del sistema y del proceso `PROBE_EXE` durante 6 s.
    #[test]
    #[ignore]
    fn peak_levels() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let exe = std::env::var("PROBE_EXE").unwrap();
        let pid = crate::find_root(&exe).expect("proceso");
        let mut sys = Capture::endpoint(TrackKind::System, None).unwrap();
        let mut app = Capture::process(pid).unwrap();
        let (mut ps, mut pa) = (0i32, 0i32);
        let end = now_us() + 6_000_000;
        while now_us() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = sys.drain(|_, pcm| ps = ps.max(pcm.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0)));
            let _ = app.drain(|_, pcm| pa = pa.max(pcm.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0)));
        }
        println!("pico sistema {ps}, pico {exe} (pid {pid}) {pa}");
    }

    #[test]
    fn lists_named_devices_and_picks_by_name() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mics = list_devices(TrackKind::Microphone);
        println!("micrófonos: {mics:?}");
        let outs = list_devices(TrackKind::System);
        println!("salidas: {outs:?}");
        assert!(!outs.is_empty());
        let by_name = device_id(TrackKind::System, Some(&outs[0])).unwrap();
        let fallback = device_id(TrackKind::System, Some("no existe")).unwrap();
        assert_eq!(fallback, device_id(TrackKind::System, None).unwrap());
        assert!(!by_name.is_empty());
        assert!(Capture::endpoint(TrackKind::System, Some(&outs[0])).is_ok());
    }

    /// Lista los dispositivos de salida activos con volumen y pico actual.
    #[test]
    #[ignore]
    fn list_render_devices() {
        use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let default = device_id(TrackKind::System, None).unwrap_or_default();
            let all = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).unwrap();
            for i in 0..all.GetCount().unwrap() {
                let d = all.Item(i).unwrap();
                let id = d.GetId().unwrap().to_string().unwrap();
                let vol: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None).unwrap();
                let meter: IAudioMeterInformation = d.Activate(CLSCTX_ALL, None).unwrap();
                let mut peak = 0.0f32;
                for _ in 0..50 {
                    peak = peak.max(meter.GetPeakValue().unwrap_or(0.0));
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                println!(
                    "{} id={} volumen={:.0}% mute={} pico={:.4}",
                    if id == default { "[PREDETERMINADO]" } else { "                " },
                    id,
                    vol.GetMasterVolumeLevelScalar().unwrap_or(0.0) * 100.0,
                    vol.GetMute().map(|m| m.as_bool()).unwrap_or(false),
                    peak
                );
                let mgr: windows::Win32::Media::Audio::IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None).unwrap();
                let list = mgr.GetSessionEnumerator().unwrap();
                for k in 0..list.GetCount().unwrap() {
                    let c = list.GetSession(k).unwrap();
                    let c2: windows::Win32::Media::Audio::IAudioSessionControl2 = c.cast().unwrap();
                    let m: IAudioMeterInformation = c.cast().unwrap();
                    println!(
                        "      sesión pid={} estado={:?} pico={:.4}",
                        c2.GetProcessId().unwrap_or(0),
                        c.GetState().map(|x| x.0).unwrap_or(-1),
                        (0..10).map(|_| { std::thread::sleep(std::time::Duration::from_millis(30)); m.GetPeakValue().unwrap_or(0.0) }).fold(0.0f32, f32::max)
                    );
                }
            }
        }
    }
}
