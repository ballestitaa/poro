# ClipMachine — Arquitectura del Sistema

> **Fuente de verdad técnica** para el diseño de un grabador local de clips estilo Medal para Windows 11 con *replay buffer* continuo en RAM, captura *zero-copy* hacia NVENC y disparo por voz *always-on* (`"clip that"`).

---

## 1. Objetivos y Restricciones No Negociables

| Dimensión | Objetivo / Restricción |
| :--- | :--- |
| **Plataforma** | Windows 11 (x64), GPU NVIDIA con soporte NVENC (Turing / RTX 20xx o superior recomendado). AMD e Intel codifican con Media Foundation (ADR del codificador en `DECISIONS.md`). |
| **Impacto de rendimiento** | ~0–3% FPS en juego. Cero *readback* de frames sin comprimir a CPU (`VRAM -> VRAM -> Bitstream`). |
| **Integridad / Anti-cheat** | **Cero** DLL injection, **cero** hooks en procesos de juego. Solo APIs oficiales de Windows (DXGI/WGC, WASAPI). |
| **Disco** | **Cero** escritura continua en disco durante la grabación pasiva. Solo escritura asíncrona al disparar un clip. |
| **Fidelidad visual** | Respetar resoluciones *stretched* (ej. 4:3 -> 16:9) y compensar color/saturación no capturados por DWM mediante shader HLSL / LUT `.cube`. |
| **Audio** | Doble pista independiente (Sistema/Juego via WASAPI Loopback + Micrófono) sincronizadas por reloj monotónico QPC sin *drift*. |
| **Trigger de voz** | *Always-on* sin push-to-talk, 2 etapas en CPU de baja prioridad (Silero VAD -> KWS local), *cooldown* 8–10 s, tolerante a Discord y con *post-roll* para no cortar el final de la jugada. |

---

## 2. Stack Tecnológico Propuesto

- **Lenguaje principal**: **Rust** (Cargo workspace modular) con una frontera FFI mínima y aislada en un único crate (`clipmachine-nvenc`) para `nvEncodeAPI64.dll` (carga dinámica con `LoadLibraryW` + bindings generados/auditados desde `nvEncodeAPI.h`).
- **APIs de Windows**: `windows` (`windows-rs` oficial de Microsoft) para D3D11, DXGI 1.6, WGC (WinRT), WASAPI, Media Foundation y MMCSS.
- **Shader GPU**: HLSL (`cs_5_0`) compilado offline con `fxc` / `dxc` (o embebido en binario) para un único *Compute Pass* fusionado (`BGRA/RGBA16F -> Stretch/Resize -> 3D LUT / Vibrance -> NV12`).
- **Codificación de vídeo**: **NVIDIA NVENC** (`nvEncodeAPI64.dll`), H.264 / HEVC, *zero-copy* sobre `ID3D11Texture2D` (`NV12`), GOP fijo de 1 segundo (`IDR` cada 60 frames), sin B-frames (`frameIntervalP = 1`, `DTS == PTS`).
- **Codificación de audio**: **Windows Media Foundation AAC-LC MFT** (`CLSID_AACMFTEncoder`, 48 kHz, 160–192 kbps), nativo de Windows 11 sin dependencias externas.
- **Inferencia de voz**: **ONNX Runtime** (`ort` crate, ejecución estrictamente en **CPU** para no competir con las colas GPU del juego):
  - Etapa 1: **Silero VAD v5** (ONNX, ventanas de 32 ms / 512 muestras a 16 kHz).
  - Etapa 2: **Sherpa-ONNX KWS** (Zipformer transducer ONNX, frase configurable `"clip that"` sin reentrenar modelos), detrás de un trait `KeywordSpotter` intercambiable por `openWakeWord`.
- **Colas inter-hilo**: Ring buffers SPSC *lock-free* acotados (`rtrb`).
- **Muxer MP4**: Escritor MP4 en Rust puro (o `mp4`/muxer propio ligero) con soporte multipista de audio (1 pista vídeo + 2 pistas AAC) y escritura atómica (`.tmp` -> rename).

*(Ver [DECISIONS.md](DECISIONS.md) para el análisis detallado de Rust vs C++20 y alternativas descartadas).*

---

## 3. Diagrama de Flujo de Datos (End-to-End)

```mermaid
flowchart LR
    subgraph GPU["GPU / VRAM (Zero-Copy Pipeline)"]
        CAP["DXGI Desktop Duplication<br/>(o WGC fallback)<br/>ID3D11Texture2D BGRA/RGBA16F"]
        CS["HLSL Compute Shader<br/>1. Stretch / Resize<br/>2. Tone-map HDR->SDR<br/>3. 3D LUT .cube / Vibrance<br/>4. RGB -> NV12"]
        POOL["Pool VRAM (3-4 superficies NV12)<br/>pre-registradas en NVENC"]
        NVENC["NVENC Hardware Engine<br/>H.264 / HEVC (GOP=1s, IDR, sin B-frames)"]

        CAP --> CS --> POOL --> NVENC
    end

    subgraph AUDIO["Audio Threads (MMCSS Pro Audio)"]
        LOOP["WASAPI Loopback<br/>+ Silence Watchdog<br/>+ QPC Drift Sync"]
        MIC["WASAPI Mic<br/>+ QPC Drift Sync"]
        AAC1["MF AAC-LC Encoder<br/>(Track 1: Juego/Sistema)"]
        AAC2["MF AAC-LC Encoder<br/>(Track 2: Micrófono)"]

        LOOP --> AAC1
        MIC --> AAC2
    end

    subgraph VOICE["Voice Trigger Thread (Baja Prioridad, CPU)"]
        RES["Resampler 48kHz -> 16kHz<br/>+ Pre-roll PCM 500ms"]
        VAD["Etapa 1: Silero VAD v5<br/>(32ms / 512 samples)"]
        KWS["Etapa 2: Sherpa-ONNX KWS<br/>('clip that', conf >= 0.85)"]
        GUARD["Cooldown 8-10s<br/>+ Anti-falsos positivos"]

        RES --> VAD -->|Voz detectada| KWS --> GUARD
    end

    subgraph CORE["Buffer Coordinator Thread (Single Owner, Sin Locks)"]
        RING["Replay Ring Buffer en RAM<br/>(Video GOPs + Sys AAC + Mic AAC)<br/>Últimos N seg + post-roll"]
        SNAP["Snapshot Inmutable<br/>(Arc clones, <0.5ms)<br/>Desde IDR <= T_end - N hasta T_end"]

        RING --> SNAP
    end

    subgraph IO["MP4 Muxer Thread (Baja Prioridad)"]
        MUX["Normalización QPC -> 90kHz / 48kHz<br/>Mux MP4 multipista<br/>Write .tmp -> Rename .mp4"]
    end

    NVENC -->|"SPSC lock-free<br/>EncodedVideoPacket"| RING
    AAC1 -->|"SPSC lock-free<br/>EncodedAudioPacket"| RING
    AAC2 -->|"SPSC lock-free<br/>EncodedAudioPacket"| RING
    MIC -->|"SPSC lock-free<br/>Raw PCM (drop-oldest)"| RES
    GUARD -->|"TriggerEvent<br/>(detected_qpc)"| RING
    SNAP -->|"Bounded channel<br/>ClipSnapshot"| MUX
```

---

## 4. Arquitectura de Hilos, Prioridades y Colas Lock-Free

El diseño elimina completamente los `Mutex` en el *hot path* mediante **propiedad única** (*single-owner*) y colas **SPSC (Single-Producer Single-Consumer) *lock-free* acotadas**.

| Hilo | Prioridad Windows | Responsabilidad | Entrada | Salida |
| :--- | :--- | :--- | :--- | :--- |
| `video-capture-encode` | `HIGHEST` + MMCSS (`"Capture"`) | Captura DXGI DDA, dispatch del Compute Shader HLSL y envío/lectura asíncrona de NVENC. Todo en el mismo hilo porque `ID3D11DeviceContext` es *single-threaded* (cero contención `ID3D11Multithread`). | Frames del DWM/DXGI | `video_pkt_q` (SPSC -> Coordinator) |
| `audio-loopback` | MMCSS (`"Pro Audio"`) | Captura WASAPI loopback, generación de silencio en inactividad, corrección de *drift* QPC y codificación AAC-LC. | WASAPI Render Loopback | `sys_audio_q` (SPSC -> Coordinator) |
| `audio-mic` | MMCSS (`"Pro Audio"`) | Captura WASAPI mic, corrección de *drift* QPC, bifurcación PCM hacia voz y codificación AAC-LC. | WASAPI Capture | `mic_audio_q` (SPSC -> Coordinator)<br/>`mic_to_voice_q` (SPSC -> Voice) |
| `voice-trigger` | `BELOW_NORMAL` | Resample 48->16 kHz, buffer circular de pre-voz (500 ms), Silero VAD continuo y activación bajo demanda de KWS + *cooldown*. | `mic_to_voice_q` | `trigger_tx` (MPSC -> Coordinator) |
| `buffer-coordinator` | `NORMAL` | Único dueño del **Replay Ring Buffer**. Drena las 3 colas SPSC, descarta paquetes expirados, gestiona el temporizador de `post_roll_ms` y genera `ClipSnapshot`. | `video_pkt_q`, `sys_audio_q`, `mic_audio_q`, `trigger_rx` | `muxer_tx` (Bounded -> Muxer) |
| `mp4-muxer` | `BELOW_NORMAL` | Muxing asíncrono a disco de `ClipSnapshot` en MP4 multipista con escritura atómica y notificación sonora opcional. | `muxer_rx` | Archivo `.mp4` en disco |

### Política de Contrapresión (*Backpressure*) de las Colas SPSC

- `video_pkt_q` (capacidad: 128 paquetes ≈ 2 s): si se llena (anomalía extrema), el productor descarta hasta el siguiente `IDR` y emite métrica de *drop*. Nunca bloquea el hilo de captura.
- `sys_audio_q` / `mic_audio_q` (capacidad: 256 frames AAC ≈ 5 s): si se llena, descarta los paquetes más antiguos o emite aviso; el hilo WASAPI nunca duerme esperando al coordinador.
- `mic_to_voice_q` (capacidad: 64 bloques PCM ≈ 640 ms): política **drop-oldest**; si el hilo de voz se retrasa por carga de CPU, nunca afecta ni al audio del clip ni al juego.

---

## 5. Estructura Exacta del Ring Buffer (A/V + Sincronización QPC)

Almacenar frames crudos 1080p60 NV12 consumiría ~186 MB/s (~11 GB por minuto). En su lugar, el *replay buffer* almacena **paquetes ya codificados** (H.264/HEVC + AAC-LC): a 30 Mbps de vídeo + 320 kbps de audio, **60 segundos ocupan ~228 MB de RAM**.

### Reloj Maestro Único
Todos los paquetes llevan timestamps basados en **`QueryPerformanceCounter` (QPC)** convertidos a microsegundos monotónicos (`i64` o `u64`, `QpcUs`) usando `QueryPerformanceFrequency` (constante en Windows 11).

### Estructuras de Datos

```rust
/// Timestamp monotónico derivado de QueryPerformanceCounter (microsegundos).
pub type QpcUs = u64;

/// Paquete de vídeo codificado (un Access Unit completo).
#[derive(Clone)]
pub struct EncodedVideoPacket {
    pub pts_us: QpcUs,          // Timestamp de captura del frame (DTS == PTS, sin B-frames)
    pub duration_us: u32,       // Duración nominal (ej. 16_667 us para 60 FPS)
    pub sequence: u64,          // Contador monotónico de frames
    pub is_idr: bool,           // true cada 1s (GOP=60). Incluye SPS/PPS embebidos.
    pub payload: Arc<[u8]>,     // Bitstream Annex-B / AVCC inmutable (clone O(1))
}

/// Paquete de audio codificado (un frame AAC-LC = 1024 muestras = 21.33ms @ 48kHz).
#[derive(Clone)]
pub struct EncodedAudioPacket {
    pub pts_us: QpcUs,          // Timestamp QPC de la primera muestra del frame
    pub sample_count: u32,      // 1024 para AAC-LC
    pub sample_rate: u32,       // 48_000
    pub payload: Arc<[u8]>,     // Frame AAC raw (sin cabecera ADTS)
}

/// Ring buffer lógico propiedad exclusiva del hilo `buffer-coordinator`.
pub struct ReplayRingBuffer {
    max_window_us: u64,         // clip_duration_us + post_roll_us + 4_000_000 (margen)
    video: VecDeque<EncodedVideoPacket>,
    sys_audio: VecDeque<EncodedAudioPacket>,
    mic_audio: VecDeque<EncodedAudioPacket>,
}
```

### Algoritmo de Evicción y Snapshot (GOP-Aligned + Post-Roll)

1. **Ingesta y Evicción**:
   - Al insertar un `EncodedVideoPacket`, se calcula `cutoff = latest_pts_us.saturating_sub(max_window_us)`.
   - Solo se descartan paquetes del frente de `video` si existe un `IDR` posterior que siga cubriendo `cutoff`, garantizando que el buffer siempre empieza en un punto decodificable válido.
   - `sys_audio` y `mic_audio` descartan paquetes con `pts_us < first_video_pts_us`.

2. **Compensación de latencia (*Post-Roll*) y Snapshot**:
   ```mermaid
   sequenceDiagram
       participant Player as Jugador
       participant Voice as Voice Trigger (CPU)
       participant Coord as Buffer Coordinator
       participant Mux as MP4 Muxer (I/O)

       Note over Player: Ocurre jugada en T_play
       Player->>Voice: Dice "clip that" (T_play + ~2s)
       Voice->>Voice: VAD (32ms) -> KWS (~150ms) -> Cooldown OK
       Voice->>Coord: TriggerEvent(T_detect)
       Note over Coord: Programa T_end = T_detect + post_roll (ej. 2.0s)<br/>para no cortar reacciones/final de jugada
       Coord->>Coord: Sigue ingiriendo A/V hasta T_end
       Coord->>Coord: Busca último IDR <= (T_end - clip_duration)<br/>Clona Arc<[u8]> de Video + Sys + Mic (<0.5ms)
       Coord->>Mux: ClipSnapshot { base_qpc, video, sys_audio, mic_audio }
       Mux->>Mux: Normaliza pts = pts_us - base_qpc<br/>Escribe MP4 atómico (.tmp -> .mp4)
   ```
   - `base_qpc = snapshot.video[0].pts_us` (el `IDR` inicial).
   - Todos los paquetes de audio se recortan al rango `[base_qpc, T_end]` y sus timestamps se normalizan restando `base_qpc`.

---

## 6. Contratos de Módulos e Interfaces Clave

Workspace propuesto:

```text
clipmachine/
├── crates/
│   ├── clipmachine-core/      # Tipos comunes (QpcUs, paquetes, config, errores, reloj QPC)
│   ├── clipmachine-capture/   # DXGI DDA + WGC fallback + D3D11 Device + HLSL Compute Pass
│   ├── clipmachine-nvenc/     # FFI aislada a nvEncodeAPI64.dll + VRAM Surface Pool
│   ├── clipmachine-audio/     # WASAPI Loopback/Mic + Drift Sync + MF AAC-LC Encoder
│   ├── clipmachine-voice/     # Resampler + Silero VAD (ONNX) + KWS (Sherpa-ONNX) + Cooldown
│   ├── clipmachine-buffer/    # ReplayRingBuffer + Coordinator + ClipSnapshot
│   ├── clipmachine-muxer/     # Escritor MP4 multipista atómico
│   └── clipmachine-app/       # Binario principal, tray icon/CLI, telemetría y orquestación
```

### Traits / Contratos Principales

```rust
/// Fuente de captura de vídeo zero-copy en VRAM.
pub trait VideoCaptureSource: Send {
    /// Adquiere el siguiente frame en VRAM. Retorna Ok(None) en timeout sin cambios.
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>, CaptureError>;
    /// Libera el frame actual antes de la siguiente adquisición.
    fn release_frame(&mut self) -> Result<(), CaptureError>;
    /// Reconstruye el pipeline tras pérdida de dispositivo o cambio de modo.
    fn recreate(&mut self) -> Result<(), CaptureError>;
    /// Geometría y formato actual de la superficie capturada.
    fn output_desc(&self) -> CaptureOutputDesc;
}

pub struct CapturedFrame {
    pub texture: ID3D11Texture2D, // Reside en VRAM
    pub capture_qpc_us: QpcUs,
    pub is_hdr_scrgb: bool,
}

/// Procesador GPU en VRAM: Stretch/Resize + Color/3D LUT + Conversión RGB->NV12.
pub trait GpuFrameProcessor: Send {
    fn process_to_nv12(
        &mut self,
        src: &ID3D11Texture2D,
        dst_nv12: &ID3D11Texture2D,
        params: &ColorAndScaleParams,
    ) -> Result<(), GraphicsError>;
    fn load_cube_lut(&mut self, lut_path: &Path) -> Result<(), GraphicsError>;
}

/// Codificador hardware zero-copy (NVENC).
pub trait HardwareVideoEncoder: Send {
    fn register_input_pool(&mut self, textures: &[ID3D11Texture2D]) -> Result<(), EncoderError>;
    fn submit_frame(&mut self, pool_idx: usize, pts_us: QpcUs, force_idr: bool) -> Result<(), EncoderError>;
    fn poll_bitstream(&mut self) -> Result<Option<EncodedVideoPacket>, EncoderError>;
    fn reconfigure(&mut self, cfg: &VideoEncoderConfig) -> Result<(), EncoderError>;
}

/// Detector de palabra clave desacoplado (Etapa 2 de voz).
pub trait KeywordSpotter: Send {
    /// Alimenta muestras PCM 16 kHz mono f32. Retorna detección si supera el umbral.
    fn accept_waveform(&mut self, pcm_16k: &[f32]) -> Result<Option<KwsMatch>, VoiceError>;
    fn reset(&mut self);
}

/// Muxer de clips a disco.
pub trait ClipMuxer: Send {
    fn write_clip(&self, snapshot: ClipSnapshot, out_path: &Path) -> Result<ClipMetadata, MuxError>;
}
```

---

## 7. Mitigación de Trampas Típicas de Windows Graphics y Multimedia

### 7.1 Fidelidad de Color, Digital Vibrance, LUTs y HDR
- **Qué captura DWM / DXGI DDA**: el *framebuffer* compuesto (el juego + composición de ventanas).
- **Qué IGNORA DWM / DXGI DDA**: todo lo que ocurre *después* del framebuffer en el motor de pantalla (*display engine / CRTC*):
  1. **NVIDIA Digital Vibrance** (matriz de color del CRTC).
  2. **Curvas gamma hardware / perfiles ICC VCGT** (`SetDeviceGammaRamp`).
  3. **Ajustes OSD del monitor** (Black Equalizer, Color Vibrance físico).
- **Mitigación**:
  - En nuestro **HLSL Compute Shader** (mismo pase que `RGB -> NV12`, coste < 0.2 ms en VRAM), aplicamos opcionalmente:
    1. **LUT 3D `.cube`** cargada en una `ID3D11Texture3D` con muestreo trilineal (`SamplerState`), permitiendo replicar exactamente calibraciones o perfiles de color tipo ReShade/monitor.
    2. **Parámetros analíticos de Vibrance / Saturación / Gamma / Contraste** (algoritmo de saturación selectiva que aproxima NVIDIA Digital Vibrance sin reventar tonos de piel ni blancos).
  - **HDR activo en Windows 11**: usar `IDXGIOutput5::DuplicateOutput1` solicitando `DXGI_FORMAT_R16G16B16A16_FLOAT` además de `B8G8R8A8_UNORM`. Si la superficie viene en `scRGB` (HDR), el mismo Compute Shader aplica *tone mapping* (ej. Reinhard/ACES simplificado + gamma BT.709) antes de convertir a NV12 8-bit, evitando el clásico clip "lavado/gris".

### 7.2 Juegos *Stretched* (4:3 -> 16:9) y Cambios de Resolución (*Resize*)
- **Caso A (Escalado en GPU en Panel NVIDIA)**: El DWM/output ya entrega `1920x1080` estirado. Nuestro shader simplemente procesa 1:1.
- **Caso B (Escalado en Monitor / Cambio de modo real a `1280x960`)**: DXGI DDA entrega una textura `1280x960`. Si se codifica tal cual, el MP4 se verá con barras negras 4:3.
- **Mitigación**:
  - Modo `StretchMode::ForceFillTarget` (por defecto para *stretched*): el Compute Shader muestrea la textura fuente completa (`UV 0..1`) sobre el lienzo de salida fijo de NVENC (ej. `1920x1080`), estirando la imagen en GPU con coste casi nulo y compatibilidad 100% universal en Discord/VLC/navegadores.
  - Cuando el juego cambia de resolución (Alt-Tab / cambio de modo): `AcquireNextFrame` devuelve `DXGI_ERROR_ACCESS_LOST` o cambia `desc.Width/Height`. Solo se recrea la sesión DDA y el SRV fuente; **el pool NV12 y la sesión NVENC NO se destruyen** porque el lienzo de salida sigue siendo `1920x1080`. Resultado: transición sin cortes en el *replay buffer*.

### 7.3 Pérdida de Dispositivo DXGI (`DXGI_ERROR_ACCESS_LOST` / `DEVICE_REMOVED`)
- Causas habituales: Alt-Tab desde Exclusive Fullscreen, diálogo UAC, bloqueo de pantalla (`Win+L`), activación de HDR, reinicio de driver GPU (`TDR`).
- **Máquina de estados del hilo `video-capture-encode`**:
  - `DXGI_ERROR_ACCESS_LOST`: liberar `IDXGIOutputDuplication`, *backoff* exponencial corto (50 ms -> 200 ms -> 500 ms), recrear duplicación sin destruir el `ID3D11Device` ni NVENC.
  - `DXGI_ERROR_DEVICE_REMOVED` / `DEVICE_RESET`: reconstrucción completa ordenada (`NVENC -> Pool NV12 -> Shader -> D3D11Device -> DDA`), enviando una señal de `force_idr = true` al reanudar.
  - Durante la recuperación, el audio sigue funcionando y al volver el vídeo el coordinador alinea el siguiente `IDR` sin crashear.

### 7.4 Drift de Audio y Silencio en WASAPI Loopback
- **Trampa 1 — Silencio en WASAPI Loopback**: Si ningún proceso reproduce audio, WASAPI Loopback deja de disparar eventos (`WaitForSingleObject` hace timeout infinito) y aparecen huecos temporales.
  - **Mitigación**: Abrir un *silent render client* (stream de silencio en `AUDCLNT_SHAREMODE_SHARED` sobre el mismo endpoint) o usar un timeout de 20 ms en el bucle de espera para inyectar buffers de silencio marcados con QPC actual.
- **Trampa 2 — Deriva de reloj (*Clock Drift*)**: El cristal del DAC/ADC (48 kHz) difiere del reloj QPC en ±50–200 ppm (hasta 720 ms/hora).
  - **Mitigación**: Usar `pu64QPCPosition` de `IAudioCaptureClient::GetBuffer` y compararlo con el `expected_qpc` acumulado por muestras:
    - Error `< 5 ms`: ignorar (jitter normal del planificador de Windows).
    - Error sostenido `5–40 ms` (EMA): aplicar micro-resampleo dinámico (±0.2%–0.5%, inaudible) para converger sin *clicks*.
    - Discontinuidad `> 50 ms` (`AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY` o reconexión de auriculares USB): reanclar timestamp e insertar silencio/descartar exceso.
- **Trampa 3 — Cambio de dispositivo de audio en caliente**: Implementar `IMMNotificationClient` para detectar cambio de dispositivo predeterminado o desconexión de auriculares y reiniciar limpiamente el hilo WASAPI afectado.

### 7.5 Falsos Positivos y Latencia en el Trigger de Voz (Discord)
- **Aislamiento de fuente**: El pipeline de voz **solo** escucha el micrófono físico (`mic_to_voice_q`), nunca el loopback de Discord/juego.
- **Dos etapas estrictas**: Silero VAD (~0.1–0.3 ms por ventana de 32 ms) mantiene KWS completamente dormido el 90%+ del tiempo.
- **Pre-roll de audio de 500 ms**: Cuando VAD pasa de silencio a voz, se envían primero los últimos 500 ms del buffer circular PCM para no mutilar la sílaba inicial `"clip..."`.
- **Filtros anti-disparo accidental**:
  - Umbral de confianza KWS alto (`>= 0.85`, configurable).
  - Duración mínima de locución (`>= 250 ms`) + *noise gate* RMS mínimo para ignorar golpes de teclado mecánico / clics.
  - **Cooldown antirrebotes de 8–10 segundos** (por defecto `10 s`) tras cualquier disparo aceptado.
  - **Post-roll configurable (`2.0 s` por defecto)** para incluir el remate de la jugada y las reacciones tras decir `"clip that"`.
