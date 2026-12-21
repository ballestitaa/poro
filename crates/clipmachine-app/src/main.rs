//! Harness: graba N segundos, vuelca un clip y reporta latencia, drops y memoria.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clipmachine_app::Recorder;
use clipmachine_core::Config;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

const USAGE: &str = "uso: clipmachine [--config F] [--seconds N] [--clip N] [--out F.mp4] [--lut F.cube]
                   [--device-lost] [--cycles N]
                   [--no-audio] [--track-process Nombre=app.exe] [--remove-track Nombre]
  --seconds N     duración de la grabación (10)
  --clip N        segundos a exportar (5)
  --device-lost   reconstruye el pipeline GPU a mitad de la grabación
  --no-audio      sin pistas de audio
  --track-process añade en caliente una pista por proceso (repetible)
  --remove-track  quita en caliente una pista (repetible)
  --cycles N      prueba de fugas: N arranques/paradas midiendo memoria y handles";

struct Args {
    config: Config,
    seconds: f64,
    clip: f64,
    out: PathBuf,
    device_lost: bool,
    cycles: u32,
    add: Vec<(String, String)>,
    remove: Vec<String>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        config: Config::default(),
        seconds: 10.0,
        clip: 5.0,
        out: "clip.mp4".into(),
        device_lost: false,
        cycles: 0,
        add: Vec::new(),
        remove: Vec::new(),
    };
    let mut no_audio = false;
    let mut lut = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("falta el valor de {flag}"));
        let num = |s: String| s.parse::<f64>().map_err(|_| format!("número inválido: {s}"));
        match flag.as_str() {
            "--config" => {
                a.config = Config::load(std::path::Path::new(&value()?)).map_err(|e| e.to_string())?;
            }
            "--seconds" => a.seconds = num(value()?)?,
            "--clip" => a.clip = num(value()?)?,
            "--out" => a.out = value()?.into(),
            "--lut" => lut = Some(PathBuf::from(value()?)),
            "--device-lost" => a.device_lost = true,
            "--no-audio" => no_audio = true,
            "--track-process" => {
                let v = value()?;
                let (name, exe) = v.split_once('=').ok_or("formato: Nombre=app.exe")?;
                a.add.push((name.into(), exe.into()));
            }
            "--remove-track" => a.remove.push(value()?),
            "--cycles" => a.cycles = num(value()?)? as u32,
            _ => return Err(USAGE.into()),
        }
    }
    if no_audio {
        a.config.tracks.clear();
    }
    if lut.is_some() {
        a.config.color.lut_path = lut;
    }
    Ok(a)
}

/// (memoria privada, handles, VRAM local del proceso)
fn resources() -> (u64, u32, u64) {
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    let mut handles = 0;
    let mut vram = 0;
    unsafe {
        let p = GetCurrentProcess();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let _ = GetProcessMemoryInfo(p, &mut mem as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size);
        let _ = GetProcessHandleCount(p, &mut handles);
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if let Ok(a3) = windows::core::Interface::cast::<IDXGIAdapter3>(&adapter) {
                    if a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).is_ok() {
                        vram += info.CurrentUsage;
                    }
                }
            }
        }
    }
    (mem.PrivateUsage as u64, handles, vram)
}

fn report_resources(label: &str) -> (u64, u32, u64) {
    let r = resources();
    println!("{label}: private={:.1}MB handles={} vram={:.1}MB", r.0 as f64 / 1e6, r.1, r.2 as f64 / 1e6);
    r
}

fn record(a: &Args) -> Result<(), String> {
    let recorder = Recorder::start(a.config.clone()).map_err(|e| e.to_string())?;
    let (w, h) = recorder.canvas();
    println!("grabando {w}x{h}@{} durante {}s", a.config.video.fps, a.seconds);
    for t in recorder.list_tracks() {
        println!("pista: {} ({:?} {})", t.name, t.kind, t.process.as_deref().unwrap_or("-"));
    }
    let start = Instant::now();
    let mut injected = false;
    let mut changed = false;
    let mut next_report = 2.0;
    while start.elapsed().as_secs_f64() < a.seconds {
        std::thread::sleep(Duration::from_millis(100));
        if !recorder.is_capturing() {
            return Err("el hilo de captura terminó".into());
        }
        if !changed && start.elapsed().as_secs_f64() >= 1.0 {
            changed = true;
            for (name, exe) in &a.add {
                recorder.add_track(clipmachine_core::TrackConfig::process(name, exe)).map_err(|e| e.to_string())?;
            }
            for name in &a.remove {
                recorder.remove_track(name).map_err(|e| e.to_string())?;
            }
            println!("pistas ahora: {:?}", recorder.list_tracks().iter().map(|t| &t.name).collect::<Vec<_>>());
        }
        if a.device_lost && !injected && start.elapsed().as_secs_f64() >= a.seconds / 2.0 {
            println!("inyectando pérdida de dispositivo");
            recorder.simulate_device_lost();
            injected = true;
        }
        if start.elapsed().as_secs_f64() >= next_report {
            println!("{}", recorder.stats());
            report_resources("recursos");
            next_report += 5.0;
        }
    }
    let before = recorder.stats();
    let t = Instant::now();
    let handle = recorder.dump_clip(a.clip, &a.out);
    println!("dump_clip retornó en {:?}", t.elapsed());
    let meta = handle.wait().map_err(|e| e.to_string())?;
    println!(
        "clip {} frames={} dur={:.2}s {:.1}MB audio={:?} escrito en {:?}; drops durante el volcado={}",
        meta.path.display(),
        meta.frames,
        meta.duration_us as f64 / 1e6,
        meta.bytes as f64 / 1e6,
        meta.audio_tracks,
        t.elapsed(),
        recorder.stats().dropped() - before.dropped(),
    );
    println!("final: {}", recorder.stop());
    Ok(())
}

fn cycles(a: &Args) -> Result<(), String> {
    let run = || -> Result<(), String> {
        let r = Recorder::start(a.config.clone()).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(600));
        r.stop();
        Ok(())
    };
    // Calentamiento: el driver reserva cachés en los primeros arranques.
    for _ in 0..3 {
        run()?;
    }
    let first = report_resources("tras calentamiento");
    for i in 1..=a.cycles {
        run()?;
        if i % 10 == 0 || i == a.cycles {
            report_resources(&format!("ciclo {i}"));
        }
    }
    let last = resources();
    println!(
        "delta en {} ciclos: private={:+.1}MB handles={:+} vram={:+.1}MB",
        a.cycles,
        (last.0 as f64 - first.0 as f64) / 1e6,
        i64::from(last.1) - i64::from(first.1),
        (last.2 as f64 - first.2 as f64) / 1e6,
    );
    Ok(())
}

fn main() -> ExitCode {
    tracing_subscriber::fmt().init();
    let result = parse().and_then(|a| if a.cycles > 0 { cycles(&a) } else { record(&a) });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
