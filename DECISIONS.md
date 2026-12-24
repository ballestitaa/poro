# ClipMachine — Registro de Decisiones Técnicas (ADR)

Registro conciso de las elecciones de arquitectura, librerías y APIs, junto con las alternativas descartadas y su justificación real.

---

## ADR-001: Lenguaje Principal — Rust (con FFI aislada para NVENC) vs C++20

- **Decisión**: **Rust** como lenguaje principal del proyecto, encapsulando únicamente la API C de NVENC (`nvEncodeAPI64.dll`) en un crate dedicado (`clipmachine-nvenc`) con carga dinámica.
- **Alternativa descartada**: C++20 puro (CMake + vcpkg + C++/WinRT).
- **Análisis comparativo real**:
  - **WinRT / COM (`windows-rs` vs C++/WinRT)**: `windows-rs` (mantenido oficialmente por Microsoft) ofrece bindings completos y idiomáticos para D3D11, DXGI 1.6, WGC, WASAPI y Media Foundation con gestión RAII automática de `AddRef`/`Release` y propagación limpia de `HRESULT` vía `?`. Equivale o supera en ergonomía a C++/WinRT + WIL.
  - **Concurrencia y memoria**: El sistema tiene 6 hilos concurrentes, 4 colas SPSC *lock-free*, un ring buffer con evicción por GOP y snapshots asíncronos hacia disco. Rust elimina de raíz *data races* y *use-after-free* en la gestión de buffers A/V.
  - **ONNX Runtime**: El crate `ort` tiene soporte maduro en Windows x64, API ergonómica para tensores y control fino de hilos CPU (`intra_op_num_threads = 1`).
  - **NVENC (principal desventaja de Rust)**: No existe un crate oficial de NVIDIA. Sin embargo, la API de NVENC expone toda su funcionalidad a través de **una única función exportada** (`NvEncodeAPICreateInstance`) que rellena una tabla de ~15 punteros a función (`NV_ENCODE_API_FUNCTION_LIST`). Aislar esa FFI en `clipmachine-nvenc` (~500 LOC) es un coste acotado y único, frente al coste recurrente de mantener CMake/vcpkg y seguridad de memoria en C++20.
  - **Cuándo reconsiderar C++20**: Si en fases posteriores se quisiera integrar SDKs C++ pesados sin bindings Rust o depurar intensivamente con herramientas que requieran integración directa con cabeceras C++ del NVIDIA Video Codec SDK. *(Pendiente de validación final del usuario antes de iniciar la Fase 1).*

---

## ADR-002: Captura de Vídeo — DXGI Desktop Duplication (Primario) + WGC (Fallback)

- **Decisión**: **DXGI Desktop Duplication (`IDXGIOutput5::DuplicateOutput1`)** como backend principal, detrás del trait `VideoCaptureSource` para soportar **Windows Graphics Capture (WGC)** como alternativa.
- **Alternativas descartadas**:
  - *Solo WGC por HWND*: Puede fallar o perder el escalado real en juegos *Exclusive Fullscreen* o *stretched* por monitor, y añade latencia de despacho WinRT.
  - *BitBlt / GDI / Readback CPU*: Inaceptable (copia VRAM->RAM por frame, alto consumo de CPU/PCIe, rompe el objetivo de 0–3% FPS).
  - *DLL Injection / Present Hook (estilo OBS Game Capture)*: Explícitamente prohibido por requisitos (riesgo con anti-cheats kernel como Vanguard/FACEIT/EAC).
- **Justificación**: DDA captura directamente la superficie compuesta del monitor en VRAM con el menor overhead posible (~0.5–1% GPU), soporta HDR (`RGBA16F`) mediante `DuplicateOutput1` y preserva el resultado visual de pantalla completa y *stretched*.

---

## ADR-003: Procesado GPU y Color — HLSL Compute Shader Único Fusionado

- **Decisión**: Un único **Compute Shader (`cs_5_0`)** en D3D11 que ejecuta en un solo pase en VRAM: `Stretch/Resize -> Tone-map HDR->SDR (condicional) -> 3D LUT (.cube) / Vibrance -> Conversión RGB a NV12`.
- **Alternativas descartadas**:
  - *`ID3D11VideoProcessor` (VPBlt)*: Convierte BGRA->NV12 en hardware, pero **no soporta 3D LUTs `.cube` ni algoritmos personalizados de Vibrance/HDR tone-mapping**.
  - *Múltiples pases de Pixel Shader*: Más lecturas/escrituras intermedias en VRAM y mayor complejidad de *render targets*.
  - *Procesado en CPU*: Descartado por completo (rompe *zero-copy*).
- **Justificación**: Un único pase Compute consume < 0.2 ms en RTX, evita copias intermedias y entrega directamente `NV12` listo para `NvEncRegisterResource`.

---

## ADR-004: Replay Buffer — Bitstream Codificado en RAM (GOP-Aligned)

- **Decisión**: Almacenar en RAM los paquetes **ya codificados** (H.264/HEVC con GOP=1s, sin B-frames + AAC-LC) en lugar de frames crudos.
- **Alternativas descartadas**:
  - *Frames crudos en RAM/VRAM*: 1080p60 NV12 requiere ~186 MB/s (>11 GB para 60 s). Inviable.
  - *Buffer circular en disco (archivos temporales)*: Desgaste constante de SSD y contención I/O en juegos que hacen *asset streaming*.
- **Justificación**: 60 segundos a 30 Mbps ocupan ~225 MB de RAM, el volcado a disco no requiere recodificar (instantáneo) y `frameIntervalP = 1` (sin B-frames) hace que `DTS == PTS`, simplificando enormemente el muxer MP4.

---

## ADR-005: Codificador de Audio — Windows Media Foundation AAC-LC MFT

- **Decisión**: **Media Foundation AAC Encoder MFT** (`CLSID_AACMFTEncoder`) nativo de Windows 11.
- **Alternativas descartadas**:
  - *`libfdk-aac` / FFmpeg*: Dependencias C pesadas, problemas de licencia GPL/non-free y aumento innecesario del tamaño del binario.
  - *Opus en MP4*: Excelente calidad, pero soporte inconsistente en el reproductor nativo de Windows, editores antiguos y algunos clientes de Discord.
- **Justificación**: Ya viene instalado en Windows 11, consume < 0.2% CPU para dos pistas estéreo/mono a 48 kHz y genera AAC-LC 100% compatible con cualquier reproductor y plataforma.

---

## ADR-006: Pipeline de Voz — Silero VAD v5 + Sherpa-ONNX KWS en CPU

- **Decisión**:
  - **Etapa 1**: **Silero VAD v5** (ONNX, 32 ms / 512 muestras @ 16 kHz).
  - **Etapa 2**: **Sherpa-ONNX KWS** (Zipformer transducer ONNX), tras un trait `KeywordSpotter` que permite enchufar `openWakeWord` si en el futuro se entrena un modelo dedicado.
  - **Ejecución**: Estrictamente en **CPU** (`intra_op_num_threads = 1`, hilo `BELOW_NORMAL`).
- **Alternativas descartadas**:
  - *Ejecución ONNX en GPU (CUDA / DirectML)*: Introduce contención en colas GPU y posibles micro-stutters (*frame-time spikes*) en juegos competitivos. En CPU con 1 hilo, Silero VAD usa < 0.1% CPU total.
  - *Solo `openWakeWord`*: Muy ligero (~2 MB), pero exige entrenar un clasificador sintético propio para la frase `"clip that"` y dificulta que el usuario cambie la frase en el futuro.
  - *Vosk*: Mayor consumo de RAM y runtime C++ Kaldi más pesado para una gramática de 2 palabras.
  - *Whisper (tiny/base)*: Latencia y consumo de CPU desproporcionados para detección de una sola frase *always-on*.
- **Justificación**: Silero VAD garantiza consumo casi nulo en silencio; Sherpa-ONNX KWS permite definir `"clip that"` (u otra frase) por texto con control directo de umbral de confianza y *boosting* sin entrenar modelos.

---

## ADR-007: Pistas de Audio en MP4 — Multipista Independiente

- **Decisión**: Guardar **1 pista de vídeo + 2 pistas de audio AAC independientes** (Track 1: Juego/Sistema, Track 2: Micrófono), con opción futura de añadir una pista 0 mezclada si se sube directamente a plataformas que solo reproducen la pista 1 (como Discord).
- **Justificación**: Estándar en herramientas estilo Medal/OBS: permite editar o silenciar el micrófono a posteriori. *(Nota de implementación: en la Fase 4 añadiremos una opción de configuración `mix_audio_track_for_discord: bool` para exportar pista 1 mezclada + pistas separadas o solo mezclada según preferencia del usuario).*

---

## ADR-008: Bindings NVENC — `kodecs-nvenc::sys` sin su wrapper

- **Decisión**: usar solo el módulo `sys` (bindgen sobre `nvEncodeAPI.h`, NVENC API 12.1) del crate `kodecs-nvenc` (fijado a `=0.5.0`, `default-features = false`). La carga de `nvEncodeAPI64.dll` (`LoadLibraryExW` con `LOAD_LIBRARY_SEARCH_SYSTEM32`), la tabla de funciones y el wrapper son propios, en `clipmachine-nvenc`.
- **Alternativas descartadas**: depender de su wrapper `safe` (orientado a CUDA/Linux; nosotros usamos D3D11); descargar y generar bindings propios con `bindgen` (necesita `libclang` y la cabecera, sin ganancia real).
- **Justificación**: cumple "FFI aislada en un solo crate" sin mantener ~12k líneas generadas. Los structs son de ancho fijo (`u32`/punteros), así que el layout generado para Linux coincide con MSVC x64; lo confirman los tests con GPU real (init, encode y reconfigure funcionan).
- **Riesgo**: crate de terceros pequeño. Si se abandona, se vendoriza `sys/` (licencia MIT, viene de NVIDIA Video Codec SDK).

## ADR-009: Pacer de fps constante y re-codificación del último frame

- **Decisión**: el hilo de captura corre un temporizador de alta resolución (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) a `fps`. En cada tick: recoge lo ya codificado, adquiere con timeout 0, procesa la superficie de DDA directamente al siguiente slot NV12 y la libera. Si no cambiaron ni el escritorio ni el puntero, se re-codifica la misma superficie NV12, aunque el envío anterior siga en vuelo.
- **Por qué**: DDA solo entrega frames cuando hay cambios; con un escritorio estático eso daría un vídeo de fps variable (y un ring buffer sin IDR cada segundo). Con CFR, GOP=fps garantiza un IDR por segundo exacto y la cola SPSC tiene un caudal predecible.
- **Sin copia intermedia (2.7.1)**: antes se copiaba cada frame a `latest` por si después solo se movía el puntero. No hace falta: en ese caso DDA entrega también la imagen, idéntica (prueba ignorada `pointer_only_frames_carry_the_same_image`: 1792 de 1792). Si no hay slot libre no se adquiere nada, y DDA acumula los cambios.
- **Pausa**: si la duplicación lleva perdida más tiempo del que abarca el búfer (sesión bloqueada), se deja de codificar hasta que vuelva; el búfer ya solo tenía una imagen congelada.
- **Drops**: ticks que vencen enteros mientras el hilo estaba ocupado (`dropped_late`), sin slot NV12 libre (`dropped_busy`) o cola SPSC llena (`dropped_queue`, descarta hasta el siguiente IDR).

## ADR-010: NVENC asíncrono con eventos manual-reset

- **Decisión**: `enableEncodeAsync = 1`, un evento por superficie, `ManualReset` (se resetea justo antes de cada `nvEncEncodePicture`). Los paquetes terminados se recogen al empezar cada tick, sin bloquear. (Hasta la 2.7.0 el hilo despertaba también con cada evento; recogerlos un tick después ahorra la mitad de los despertares y solo retrasa el último frame de un clip, como mucho, un periodo. Por eso la latencia «encode» de las estadísticas vale ahora un periodo.)
- **Alternativa descartada**: modo síncrono (`nvEncLockBitstream` bloqueante tras cada frame): bloquea el hilo ~3-5 ms por frame y a 144 fps consume casi todo el periodo. La primera versión con espera fija de 8 ms lo demostró: p99 de latencia 16 ms y tick de ~5 ms, frente a 3.4 ms y 0.5 ms con eventos.
- **Detalle**: las entradas se mapean (`MapInputResource`) al enviarlas y se desmapean cuando ningún frame en vuelo las usa (cuenta de usos); las salidas (bitstream + evento) son independientes de las entradas. El registro del recurso es único.

## ADR-011: Shader en runtime y UAV por plano sobre NV12

- **Decisión**: `D3DCompile` en el arranque sobre `shader.hlsl` embebido (`include_str!`); un hilo de grupo procesa un bloque 2x2: escribe 4 muestras Y (`R8_UNORM`) y 1 UV (`R8G8_UNORM`) por UAV sobre los planos de la textura NV12 (`BIND_UNORDERED_ACCESS | BIND_RENDER_TARGET`). El chroma es el promedio 2x2 (sin submuestreo desplazado).
- **Por qué no `fxc` offline**: no está en PATH y `d3dcompiler_47.dll` viene con Windows. El arranque cuesta unas decenas de ms. Si se quiere eliminar la dependencia, precompilar en `build.rs`.
- **Color**: BT.709 rango limitado (VUI y `colr` del MP4 coinciden). Verificado con tests numéricos (blanco 235/128/128, negro 16/128/128, rojo 63/102/240).

## ADR-012: Lienzo fijo y reconstrucción completa ante `DEVICE_REMOVED`

- **Decisión**: el lienzo (`video.width/height`, o 0x0 = nativo al arrancar) se fija una sola vez y sobrevive a todas las reconstrucciones. `ACCESS_LOST` -> solo `recreate()` de DDA con backoff 50/200/500 ms (se sigue re-codificando el último frame). `DEVICE_REMOVED/RESET/HUNG` o cualquier error de NVENC/GPU -> se destruye todo el pipeline (NVENC -> pool -> shader -> DDA -> device) y se vuelve a construir, con `force_idr` en el primer frame.
- **Por qué**: como SPS/PPS no cambian, los GOPs previos y posteriores a la reconstrucción pueden convivir en el mismo clip MP4 (verificado con `--device-lost`).
- **Limitación**: una reconstrucción interrumpe el vídeo unas décimas de segundo (los PTS siguen siendo reales).

---

## ADR-013: Audio como lista de pistas independientes

- **Decisión**: `Config.tracks: Vec<TrackConfig { name, kind: system|microphone|process, process? }>`. Cada pista es un hilo autónomo con su captura, su línea de tiempo, su codificador AAC y su cola SPSC; el ring buffer guarda una cola por pista (clave = nombre). Alta y baja en caliente con `Recorder::add_track/remove_track`.
- **Alternativas descartadas**: pistas fijas (`sys_audio`, `mic_audio`) como en ARCHITECTURE §5 (no admite Discord/Spotify ni UI); mezcla en el coordinador (acopla pistas y exige alinear antes de codificar); lógica de exclusión de procesos en el loopback del sistema (`EXCLUDE_TARGET_PROCESS_TREE` complicaría la lista; el usuario pidió no tener reglas cruzadas).
- **Consecuencia**: ARCHITECTURE §4/§5 (dos pistas fijas) queda superado por esta lista. El MP4 lleva el nombre de cada pista como `handler_name`.

## ADR-014: Application Loopback por proceso en lugar de cables virtuales

- **Decisión**: `ActivateAudioInterfaceAsync` con `VAD\Process_Loopback` (`INCLUDE_TARGET_PROCESS_TREE`), sin drivers ni dependencias. El proceso se localiza con `CreateToolhelp32Snapshot` por nombre de ejecutable; se reevalúa cada 2 s.
- **Limitación aceptada**: Windows 10 2004+, y la API captura el árbol de procesos, no una sesión concreta.
- **Contra qué se decidió**: VB-Cable/Voicemeeter (instalación y cambios en la configuración de audio del usuario) y hooks en la app (viola el requisito anti-cheat).

## ADR-015: Línea de tiempo por contador de muestras con corrección por deslizamiento

- **Decisión**: PTS = ancla + muestras_emitidas/48000; QPC solo corrige. Rellena silencio cuando la fuente calla, resincroniza saltos > 30 ms y desliza hasta el 0.5 % del buffer cuando el error EMA supera 3 ms.
- **Por qué no micro-resampleo** (ARCHITECTURE §7.4): una duplicación/descarte de 1-2 muestras cada 10 ms equivale a +-0.2-0.5 % y es inaudible, con ~40 líneas y sin filtro de remuestreo. Se puede sustituir si aparecen artefactos.
- **Garantías**: la línea de tiempo nunca tiene huecos ni solapes (todos los paquetes son contiguos), lo que permite un único `stts` por pista en el MP4.

## ADR-016: Silencio y pistas omitidas

- **Decisión**: un frame cuenta como silencio si su pico es <= 4/32768 (el loopback de apps inactivas da +-1 LSB). Las pistas siguen emitiendo paquetes (marcados `silent`) para conservar el reloj; el muxer descarta la pista si todos sus paquetes del clip son silenciosos.
- **Consecuencia**: no hay pistas vacías en los clips, pero una pista pausada durante todo el clip tampoco aparece.

---

## ADR-017: Trigger de voz con SAPI de Windows en lugar de VAD + KWS neuronal

- **Decisión**: reconocer "clip that" con el reconocedor en proceso de SAPI 5 (`SpInprocRecognizer`), alimentado por un stream COM propio con el PCM del micro que ya captura la pista de audio. Una puerta de energía previa evita darle audio mientras nadie habla.
- **Por qué**: es lo más ligero con menos fricción en Rust/Windows: viene con el sistema, sin ONNX Runtime, sin modelos descargables, sin DLL externas ni licencias. Coste en reposo cero y unos pocos MB.
- **Costes aceptados**: solo inglés (reconocedor en-US instalado), precisión de comandos de escritorio, y un reconocedor de una sola frase acepta cualquier sonido, de modo que se añaden señuelos parecidos a la gramática y se exige confianza normal. `ARCHITECTURE.md` y la antigua Fase 4 (Silero + Sherpa-ONNX) siguen siendo el plan de reserva si falla en pruebas reales.
- **Detalle que costó un cuelgue**: SAPI trata una lectura corta como fin de stream y lee durante `SetInput`; el stream propio bloquea hasta completar cada lectura y arranca con 0,5 s de silencio.

## ADR-018: Una sola configuración y bandeja Win32 sin dependencias

- **Decisión**: `config.toml` junto al ejecutable (portable, creado desde una plantilla embebida) y ventana oculta + `Shell_NotifyIconW` con la API `windows` existente. Pausar detiene el `Recorder` completo; recargar lo reinicia.
- **Por qué**: cero hilos nuevos de UI, bucle de mensajes bloqueante (0 % en reposo), nada de Electron/Tauri/web. Parar el `Recorder` es la forma más barata y fiable de dejar el consumo en ~0 durante una pausa, a costa de perder el buffer.

## ADR-019: Ajustes en un proceso egui aparte (el color por NVAPI se retiró)

- **Decisión**: la ventana de ajustes es `clipmachine-settings.exe` (eframe + egui, tema oscuro propio), lanzada por la bandeja y comunicada solo por el archivo `config.toml` y el código de salida. Se probó leer la vibrance digital de NVIDIA por NVAPI y aplicarla como saturación, pero se retiró: el usuario prefiere cero heurísticas sobre el driver y color solo manual (`[color]` en `config.toml`).
- **Por qué**: eframe necesita el hilo principal para su bucle de eventos, que ya ocupa la bandeja; un proceso aparte evita mezclar bucles y no cuesta memoria cuando está cerrada. Aviso: DDA captura antes de la etapa de salida de la GPU, así que la vibrance del driver no entra en el clip.
- **Costes**: añade `eframe` y `rfd` (compilación más larga, ~1,5 min en limpio); `config.toml` pierde los comentarios al guardar desde la ventana.

## ADR-020: AMD e Intel codifican con Media Foundation

- **Decisión**: con una tarjeta NVIDIA se sigue usando NVENC directo; con cualquier otra, el MFT H.264 por hardware de Media Foundation del mismo adaptador (`clipmachine-nvenc/src/mf.rs`), sobre las mismas texturas NV12 en VRAM.
- **Por qué**: lo instala el propio controlador, no añade dependencias y sirve para AMD e Intel con un solo camino. Integrar el SDK AMF de AMD exigiría bindings C++ propios y solo cubriría AMD.
- **Costes**: sus eventos no son un `HANDLE`, así que los paquetes se recogen una vez por tick (unos 16 ms de latencia a 60 fps, sin efecto en el clip). Cada controlador admite un subconjunto de los ajustes de `ICodecAPI`.

## ADR-021: El poro personalizado se dibuja en código sobre el dibujo original

- **Decisión**: el pelo, las pinturas y la tela se tiñen píxel a píxel conservando el sombreado de `poro_asomado.png`; sombreros y complementos son trazados vectoriales que rasteriza `tiny-skia`. El aspecto va en `aspecto.toml`, aparte de `config.toml`.
- **Por qué**: con imágenes ya hechas harían falta cientos de combinaciones o una capa por pieza y color; así cada pieza admite cualquier color y se ve nítida a cualquier tamaño. El archivo aparte evita que cambiar de sombrero reinicie la grabación.
- **Costes**: una dependencia más (`tiny-skia`, Rust puro) y las piezas nuevas se dibujan escribiendo coordenadas.
