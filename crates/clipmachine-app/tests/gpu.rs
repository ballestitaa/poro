//! Pruebas con la GPU real (requieren NVIDIA + un monitor). La lectura a CPU
//! que hace aquí existe solo para verificar el shader.

use clipmachine_capture::*;
use clipmachine_core::{ColorConfig, Config, StretchMode, VideoEncoderConfig};
use clipmachine_nvenc::{HardwareVideoEncoder, MfEncoder, NvencEncoder};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const W: u32 = 640;
const H: u32 = 360;

fn gpu() -> GpuContext {
    GpuContext::for_monitor(0).expect("GPU NVIDIA con monitor")
}

/// Fuente BGRA de color plano.
fn solid(gpu: &GpuContext, w: u32, h: u32, rgb: [u8; 3]) -> ID3D11Texture2D {
    let pixels: Vec<u8> = (0..w * h).flat_map(|_| [rgb[2], rgb[1], rgb[0], 255]).collect();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
    let mut t = None;
    unsafe { gpu.device.CreateTexture2D(&desc, Some(&data), Some(&mut t)).unwrap() };
    t.unwrap()
}

/// Devuelve (Y, U, V) en (x, y).
fn read_yuv(gpu: &GpuContext, nv12: &ID3D11Texture2D, x: usize, y: usize) -> [u8; 3] {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { nv12.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging = None;
    unsafe {
        gpu.device.CreateTexture2D(&desc, None, Some(&mut staging)).unwrap();
        let staging = staging.unwrap();
        gpu.context.CopyResource(&staging, nv12);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
        let base = map.pData as *const u8;
        let pitch = map.RowPitch as usize;
        let luma = *base.add(y * pitch + x);
        let uv = base.add((desc.Height as usize + y / 2) * pitch + (x & !1));
        let out = [luma, *uv, *uv.add(1)];
        gpu.context.Unmap(&staging, 0);
        out
    }
}

fn convert(src_size: (u32, u32), rgb: [u8; 3], color: ColorConfig, stretch: StretchMode, lut: Option<&CubeLut>, at: (usize, usize)) -> [u8; 3] {
    let gpu = gpu();
    let mut p = ComputeProcessor::new(&gpu).unwrap();
    if let Some(lut) = lut {
        p.set_lut(lut).unwrap();
    }
    let src = solid(&gpu, src_size.0, src_size.1, rgb);
    let dst = create_nv12_texture(&gpu.device, W, H).unwrap();
    let params = ColorAndScaleParams { color, stretch, rotation: Default::default() };
    p.process_to_nv12(&src, &dst, &params).unwrap();
    read_yuv(&gpu, &dst, at.0, at.1)
}

fn close(a: [u8; 3], b: [u8; 3]) {
    assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2), "{a:?} != {b:?}");
}

#[test]
fn bt709_limited_range() {
    let c = ColorConfig::default;
    let f = StretchMode::ForceFill;
    close(convert((W, H), [255, 255, 255], c(), f, None, (10, 10)), [235, 128, 128]);
    close(convert((W, H), [0, 0, 0], c(), f, None, (10, 10)), [16, 128, 128]);
    close(convert((W, H), [255, 0, 0], c(), f, None, (10, 10)), [63, 102, 240]);
}

#[test]
fn stretched_source_fills_or_letterboxes() {
    let white = [255, 255, 255];
    let c = ColorConfig::default;
    close(convert((1280, 960), white, c(), StretchMode::ForceFill, None, (4, 180)), [235, 128, 128]);
    close(convert((1280, 960), white, c(), StretchMode::Letterbox, None, (4, 180)), [16, 128, 128]);
    close(convert((1280, 960), white, c(), StretchMode::Letterbox, None, (320, 180)), [235, 128, 128]);
}

#[test]
fn lut_and_saturation_are_applied() {
    // LUT que intercambia rojo y azul.
    let mut text = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                text += &format!("{b} {g} {r}\n");
            }
        }
    }
    let lut = CubeLut::parse(&text).unwrap();
    let f = StretchMode::ForceFill;
    close(convert((W, H), [0, 0, 255], ColorConfig::default(), f, Some(&lut), (10, 10)), [63, 102, 240]);
    let gray = ColorConfig { saturation: 0.0, ..Default::default() };
    let out = convert((W, H), [255, 0, 0], gray, f, None, (10, 10));
    close([out[1], out[2], 128], [128, 128, 128]);
}

#[test]
fn nvenc_emits_idr_every_second_and_accepts_reconfigure() {
    let gpu = gpu();
    let cfg = VideoEncoderConfig { width: W, height: H, fps: 30, bitrate_bps: 4_000_000 };
    let pool: Vec<_> = (0..4).map(|_| create_nv12_texture(&gpu.device, W, H).unwrap()).collect();
    let mut enc = NvencEncoder::new(&gpu.device, &cfg).unwrap();
    enc.register_input_pool(&pool).unwrap();
    let mut out = Vec::new();
    for i in 0..75u64 {
        enc.submit_frame(i as usize % 4, i * 33_333, i == 0).unwrap();
        out.push(enc.wait_bitstream(2000).unwrap().expect("bitstream"));
    }
    let idr: Vec<u64> = out.iter().filter(|p| p.is_idr).map(|p| p.sequence).collect();
    assert_eq!(idr, [0, 30, 60]);
    assert!(out[0].payload.starts_with(&[0, 0, 0, 1]));
    enc.reconfigure(&VideoEncoderConfig { bitrate_bps: 2_000_000, ..cfg }).unwrap();
    enc.submit_frame(0, 75 * 33_333, false).unwrap();
    assert!(enc.wait_bitstream(2000).unwrap().unwrap().is_idr);
}

/// El camino de AMD e Intel. Aquí corre sobre el codificador de Media Foundation de la tarjeta
/// que haya en la máquina.
#[test]
fn media_foundation_encodes_h264_with_an_idr_every_second() {
    let gpu = gpu();
    let (w, h) = (1280, 720);
    let cfg = VideoEncoderConfig { width: w, height: h, fps: 30, bitrate_bps: 4_000_000 };
    let pool: Vec<_> = (0..4).map(|_| create_nv12_texture(&gpu.device, w, h).unwrap()).collect();
    let mut enc = MfEncoder::new(&gpu.device, &cfg).unwrap();
    enc.register_input_pool(&pool).unwrap();
    let mut out = Vec::new();
    let (mut sent, mut tries) = (0u64, 0);
    while out.len() < 75 {
        out.extend(enc.poll_bitstream().unwrap());
        let slot = sent as usize % 4;
        if sent < 75 && enc.free_slot(slot) {
            enc.submit_frame(slot, sent * 33_333, sent == 0).unwrap();
            sent += 1;
        }
        tries += 1;
        assert!(tries < 5000, "enviados {sent}, recibidos {}", out.len());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let idr: Vec<u64> = out.iter().filter(|p| p.is_idr).map(|p| p.sequence).collect();
    assert_eq!(idr, [0, 30, 60]);
    let first = &out[0].payload;
    assert!(first.windows(4).any(|x| x[..3] == [0, 0, 1] && x[3] & 0x1f == 7), "falta el SPS");
    assert!(first.windows(4).any(|x| x[..3] == [0, 0, 1] && x[3] & 0x1f == 8), "falta el PPS");
}

#[test]
fn config_validation() {
    assert!(Config::default().validate().is_ok());
    let mut bad = Config::default();
    bad.video.width = 1921;
    assert!(bad.validate().is_err());
}

#[test]
fn track_list_add_remove_and_persist() {
    use clipmachine_app::Recorder;
    use clipmachine_core::TrackConfig;

    let path = std::env::temp_dir().join("clipmachine_tracks_test.toml");
    let _ = std::fs::remove_file(&path);
    let recorder = Recorder::start(Config { tracks: vec![], ..Default::default() }).unwrap();
    assert!(recorder.list_tracks().is_empty());
    recorder.save_config_to(&path).unwrap();

    // Una app que no está abierta no es un error.
    recorder.add_track(TrackConfig::process("Nada", "no-such-app-xyz.exe")).unwrap();
    recorder.add_track(TrackConfig::microphone("Mic")).unwrap();
    assert!(recorder.add_track(TrackConfig::system("mic")).is_err());
    assert!(recorder.add_track(TrackConfig { name: "x".into(), ..TrackConfig::process("x", "") }).is_err());
    let names: Vec<_> = recorder.list_tracks().into_iter().map(|t| t.name).collect();
    assert_eq!(names, ["Nada", "Mic"]);
    assert_eq!(Config::load(&path).unwrap().tracks, recorder.list_tracks());

    recorder.remove_track("nada").unwrap();
    assert!(recorder.remove_track("Nada").is_err());
    assert_eq!(Config::load(&path).unwrap().tracks.len(), 1);

    // Un clip solo contiene pistas con sonido: la de la app cerrada se omite.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let out = std::env::temp_dir().join("clipmachine_tracks_test.mp4");
    let meta = recorder.dump_clip(1.0, &out).wait().unwrap();
    assert!(!meta.audio_tracks.contains(&"Nada".to_string()));
    let _ = std::fs::remove_file(out);
    let _ = std::fs::remove_file(path);
}
