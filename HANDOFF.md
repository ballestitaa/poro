# ClipMachine — Estado del Proyecto y Handoff

> Documento vivo para retomar el desarrollo en próximas sesiones o transferir contexto a otro agente sin pérdida de decisiones.

---

## 1. Qué Debe Leer Primero el Próximo Agente

Leer en este orden estricto antes de escribir código:
1. [`ARCHITECTURE.md`](ARCHITECTURE.md) — Stack, diagrama de flujo, hilos, colas SPSC, estructura del ring buffer, contratos de módulos y mitigación de trampas de Windows.
2. [`DECISIONS.md`](DECISIONS.md) — ADRs con las justificaciones técnicas y alternativas descartadas.
3. Este archivo (`HANDOFF.md`) — Estado actual y próximo hito concreto.

---

## 2. Estado Actual del Proyecto

- **2.6.0: tarjetas AMD e Intel.** Antes la grabación fallaba al arrancar (quedaba «en pausa»); ahora codifican con Media Foundation (`mf.rs`). Probado solo en la RTX 4060, forzando ese camino: prueba `media_foundation_encodes_h264_with_an_idr_every_second` y un clip de 8 s a 2560x1440 con reconstrucción del dispositivo, sin errores de decodificación; se perdieron 7 frames de unos 720 durante el volcado. **No verificado en ninguna tarjeta AMD ni Intel.** Si falla allí, pedir `poro.log`.
- **Fase actual**: Fases 1, 2 y 3 completadas, y la app de uso diario (trigger de voz simple + hotkey + bandeja + `config.toml` único) hecha en una versión mínima que sustituye a la Fase 4 original (sin ONNX). Siguiente: **Fase 5 (perfilado y pulido)**; ver 2.7 para lo que queda de voz.
- **Stack**: Rust, workspace en `crates/`, FFI aislada en `clipmachine-nvenc`.
- **Entorno verificado**: RTX 4060, driver 616.92, Rust 1.100 MSVC, monitor 2560x1440@144 Hz.
- **Estado de compilación**: `cargo build --release`, `cargo test --release` (~45 tests, más 1 `#[ignore]` de medición) y `cargo clippy --all-targets` limpios.

### 2.1 Qué existe

| Crate | Contenido |
| :--- | :--- |
| `clipmachine-core` | `now_us()` (QPC), paquetes, `ClipSnapshot` (con `audio: Vec<AudioClipTrack>`), `Config` (TOML, `load`/`save` atómico, `validate`), **`TrackConfig`/`TrackKind`/`default_tracks()`**, `MmcssBoost` (prioridad + MMCSS con revert al soltar). |
| `clipmachine-capture` | Sin cambios: DDA, `ComputeProcessor` (shader fusionado, LUT, HDR), parser `.cube`. |
| `clipmachine-nvenc` | Sin cambios: NVENC H.264 asíncrono zero-copy. |
| `clipmachine-audio` (nuevo) | `spawn_track(cfg, producer, stats) -> TrackHandle`: un hilo por pista. `Timeline` (reloj de muestras anclado a QPC), `AacEncoder`/`AacSink` (MFT AAC-LC 48 kHz estéreo 192 kbps), `wasapi::Capture` (endpoint, loopback y Application Loopback por proceso), `find_root(exe)`. |
| `clipmachine-buffer` | `ReplayRingBuffer` con una cola de audio por pista (`add_track`, `remove_track`, `push_audio(nombre, paquete)`), recorte contra el primer IDR y tope de memoria. |
| `clipmachine-muxer` | `Mp4Muxer`: vídeo H.264 (90 kHz) + N pistas AAC-LC (48 kHz, `mp4a`/`esds`, nombre de la pista como `handler_name`), edit list para el inicio de cada pista. Omite pistas vacías o solo-silencio. `ClipMetadata.audio_tracks` dice cuáles entraron. |
| `clipmachine-ui` (nuevo) | Binario `clipmachine-settings`: ventana de ajustes con egui/eframe (+ `rfd` para elegir carpeta). Proceso aparte que lanza la bandeja; lee y escribe `config.toml`; sale con código 10 si guardó. |
| `clipmachine-voice` (nuevo) | Trigger de voz con SAPI 5 de Windows: `spawn(frase, cooldown, tap, callback)`. `Gate` (48 kHz estéreo -> 16 kHz mono + puerta de energía) y `Recognizer` (stream COM propio). |
| `clipmachine-app` | **Binario `clipmachine-tray` = la app de uso diario (ver 2.7)**. `Recorder`: `start`, **`start_with_voice`**, `dump_clip`, **`list_tracks`, `add_track`, `remove_track`, `config`, `save_config_to`**, `stats`, `stop`. Hilos: `video-capture-encode`, `buffer-coordinator`, `mp4-muxer`, y uno `audio-<nombre>` por pista. Binario `clipmachine` = harness. |

### 2.2 Audio: cómo funciona

- **Pistas = lista en `Config.tracks`**, sin reglas cruzadas (cada pista captura lo suyo; el loopback del sistema incluye todo el sistema, también Discord/Spotify; la exclusión se haría quitando esa pista o más adelante si hace falta). Por defecto: `Sistema` (loopback), `Discord` (`Discord.exe`), `Musica` (`Spotify.exe`), `Microfono`. Máximo 8, nombres únicos sin distinguir mayúsculas. Sin la clave `tracks` en el TOML salen las cuatro; `tracks = []` = sin audio.
- **API de pistas en caliente** (para la futura UI): `Recorder::list_tracks()`, `add_track(TrackConfig)`, `remove_track(nombre)`. Si se llamó antes a `save_config_to(path)`, cada cambio reescribe el TOML (atómico).
- **App objetivo cerrada**: no falla. La pista espera (reintenta cada 2 s) y mantiene su línea de tiempo con silencio; cuando aparece el proceso empieza a capturar sola. Si el proceso se cierra o cambia, vuelve a esperar. Con el audio de una pista en silencio (pico <= 4/32768) durante todo el clip, la pista **no se escribe** en el MP4.
- **Application Loopback**: `ActivateAudioInterfaceAsync("VAD\\Process_Loopback")` con `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` sobre el proceso raíz (el más antiguo del mismo exe cuyo padre no es del mismo exe). Windows 10 2004+. Sin cables virtuales ni drivers.
- **Formato**: todas las pistas se piden a WASAPI como PCM 16 bit, 48 kHz, estéreo con `AUTOCONVERTPCM` (Windows convierte/remuestrea). Mic mono se duplica a estéreo.
- **Sincronización**: el contador de muestras manda; QPC corrige. Anclaje = QPC del arranque del hilo, PTS del paquete k = ancla + k*1024/48000. Error > 30 ms: se inserta silencio o se descartan muestras (resync). Error sostenido > 3 ms (EMA): se duplica/descarta como mucho el 0.5 % de cada buffer (slip). Al abrir una fuente nueva se alinea de golpe (tolerancia 1.5 ms). Sin datos > 40 ms se rellena silencio para que la pista no se retrase.
- **Cola y memoria**: `rtrb` de 256 paquetes (~5 s) por pista, si se llena se descarta el paquete nuevo y se cuenta (`audio_dropped`). En el ring buffer el audio se recorta al primer IDR (o a la ventana máxima si no hay vídeo): memoria acotada, ~192 kbps por pista.
- **Retardo del codificador**: medido con un impulso (`cargo test -p clipmachine-audio --test aac dump_impulse_as_adts -- --ignored`, con `CLIPMACHINE_AAC_OUT=ruta.aac`, y decodificando con ffmpeg): **0 muestras** netas, así que `AAC_PRIMING = 0` en el muxer.

### 2.7 App de uso diario (`clipmachine-tray` + `clipmachine-settings`)

- **Ajustes (HUD)**: `clipmachine-settings.exe` (debe estar junto a `clipmachine-tray.exe`) es una ventana egui oscura con tarjetas: carpeta (con selector), duración del clip, RAM estimada, atajo (se captura pulsando la combinación), voz, resolución/FPS/calidad/monitor con desplegables, pistas de audio (reordenar, quitar, añadir eligiendo entre las apps abiertas) y un interruptor de color. Al guardar escribe `config.toml` (sin los comentarios de la plantilla) y sale con código 10; la bandeja lo detecta y recarga. Mientras está abierta ocupa ~100 MB; cerrada, nada. Los ajustes sin control en la ventana (LUT, gamma, contraste, `stretch`) siguen en el TOML.
- **Grabar tal cual se ve**: el TOML por defecto usa resolución nativa (`width = height = 0`) y `stretch = "force_fill"` (una fuente 4:3 estirada por el driver se estira también en el clip). Se eliminó toda lectura del driver NVIDIA (había un módulo NVAPI que convertía la vibrance digital en saturación; se retiró por decisión del usuario). El color queda solo como parámetros manuales opcionales en `[color]` (`vibrance`, `saturation`, `lut_path`, etc., por defecto sin cambio). Aviso: DDA captura antes de que el driver aplique la vibrance digital, así que un clip puede salir menos saturado que la pantalla; si importa, se corrige a mano con `saturation` o una LUT.

Arranque: `target\release\clipmachine-tray.exe` (sin consola; una sola instancia). Todo se configura en **`config.toml` junto al `.exe`**; si no existe se crea desde [`config.template.toml`](config.template.toml) (embebida en el binario). Un argumento opcional da otra ruta. El log es `clipmachine.log` junto al `config.toml` (se trunca a 1 MB).

- **Config único** (`clipmachine_core::Config`, `deny_unknown_fields`): `output_dir`, `clip_seconds`, `buffer_seconds`, `hotkey`, `monitor`, `stretch`, `[video]` (incluye `fps`), `[color]` (LUT y vibrance), `[voice]` (`enabled`, `phrase`, `cooldown_seconds`) y `[[tracks]]`. Los clips se llaman `clip_AAAA-MM-DD_HH-MM-SS.mp4`.
- **Bandeja** (Win32 puro, ventana oculta + `Shell_NotifyIconW`, icono dibujado en código; doble clic = Ajustes): Ajustes, Guardar clip ahora, Abrir carpeta de clips, Pausar/Reanudar, Abrir config.toml (Bloc de notas), Recargar config, Salir. Los avisos son globos de la bandeja. **Pausar = parar el `Recorder` entero** (se descarta el buffer; sin CPU/GPU, ~60 MB). **Recargar** lee el TOML y reinicia el `Recorder`; si el TOML es inválido se avisa y se mantiene la configuración anterior.
- **Hotkey**: `RegisterHotKey` con `MOD_NOREPEAT` (`F9` por defecto; admite `Ctrl+Shift+F9`, etc.; parser en `core::parse_hotkey`). Si el atajo está ocupado, aviso en bandeja.
- **Voz**: reutiliza la pista de micrófono: `AacSink` copia su PCM a una cola `rtrb` (`spawn_track_tapped`, se descarta si está llena) y el hilo `voice-trigger` (prioridad BELOW_NORMAL) lo baja a 16 kHz mono. Una puerta de energía solo deja pasar los tramos con voz (+300 ms previos, +800 ms de cola); mientras nadie habla SAPI no recibe nada y su coste es nulo. SAPI usa un reconocedor en proceso (`SpInprocRecognizer`, `MS-1033-80-DESK` ya instalado) con una gramática de una frase más ~14 señuelos parecidos ("click that", "flip that"...) para que un reconocedor de una sola frase no acepte cualquier sonido. Se dispara con el texto exacto, confianza >= normal y respetando el cooldown (10 s). Necesita una pista `microphone` en `tracks`; si no hay, se avisa en el log.
- **Mediciones** (RTX 4060, Ryzen 7 5800X de 16 hilos, 1080p60 a 30 Mbps, 4 pistas, buffer de 60 s): reposo ~17-19 % de **un** núcleo (~1 % del total); RAM ~260 MB de working set / ~325 MB privada (casi todo es el buffer: `buffer_seconds` x `bitrate_bps`); en pausa 6 hilos y ~60 MB. Reparto por hilo: cada pista de audio 2-3 %, captura+encode 3 %, coordinador < 0.2 %, voz < 0.2 %.
- **Probado**: hotkey real (F9 -> clip de 41 MB en ~1.1 s), pausa/reanudar/recargar válida/recargar inválida/salir mediante mensajes `WM_COMMAND` a la ventana, test de voz con síntesis de Windows (`crates/clipmachine-voice/tests/tts.rs`: la frase dispara 1 vez, otras frases y "click that" no, y el cooldown evita el doble disparo), tests de gate y de `parse_hotkey`.
- **No probado / pendiente**: la voz **con una persona real hablando al micro** (precisión y falsos positivos por hora); el menú contextual con el ratón (solo los comandos); el arranque con Windows (no hay autostart); post-roll (el clip termina en el instante del disparo); notificación sonora al disparar. SAPI solo reconoce inglés con el reconocedor instalado y su precisión es la de un reconocedor de comandos de escritorio, claramente peor que un KWS neuronal (Sherpa-ONNX). Si el reconocedor en-US no está instalado, el trigger de voz se desactiva con un aviso en el log y lo demás funciona.

### 2.3 Cómo probar

```powershell
cargo run --release -- --seconds 12 --clip 8 --out clip.mp4                       # las 4 pistas por defecto
cargo run --release -- --seconds 12 --no-audio --track-process "Juego=game.exe"   # añade una pista en caliente (1 s después de empezar)
cargo run --release -- --seconds 12 --remove-track Discord                        # quita una en caliente
cargo run --release -- --cycles 30                                                # fugas
cargo test --release
```

`ffprobe -show_entries stream=codec_type,start_time:stream_tags=handler_name clip.mp4` muestra las pistas por nombre.

### 2.4 Resultados medidos

| Escenario | Resultado |
| :--- | :--- |
| 1080p60 + 4 pistas, 20 s | 0 drops de vídeo y de cola de audio; tick CPU 0.6/1.1/1.9 ms; MP4 decodifica sin errores; audio arranca a 6-18 ms del vídeo; duraciones de audio = duración del clip (+-0.1 s). |
| Pistas inactivas (Discord y Spotify abiertos sin reproducir) | Salen a ruido de +-1 LSB (-91 dB) en el loopback: se tratan como silencio y la pista se omite del clip. |
| Loopback por proceso con sonido real | Probado con un `powershell.exe` reproduciendo un tono que arrancó 3 s después de empezar: la pista esperó, detectó el proceso, grabó el tono y siguió viva cuando el proceso terminó. |
| Sincronía | Tests de `Timeline` con relojes de dispositivo a +-150 ppm durante 10 min simulados: deriva < 5 ms sin resyncs. En real: ~100 slips por 20 s y por pista. **No se midió sincronía labial A/V extremo a extremo** (ver 2.6). |
| `dump_clip` con audio | Retorna en 40 µs; escritura ~0.3-1 s; 0 drops durante el volcado. |
| Fugas (60 ciclos arrancar/parar con 4 pistas) | Handles +1 (planos). Memoria privada **sube en escalones durante los primeros ~40 ciclos (+27 MB) y se aplana** (ciclos 40-60: +0.7 MB); VRAM 0. Parece caché del asignador/MF; no se confirmó con una prueba larga. |

### 2.5 Decisiones de bajo nivel nuevas

ADR-013 a ADR-016 en [`DECISIONS.md`](DECISIONS.md). Corrigieron además dos errores durante la fase (por si reaparecen): el `PROPVARIANT` de la activación por proceso debe ir en `ManuallyDrop` (su `Drop` libera el blob, que está en la pila: corrupción de heap), y el MFT AAC necesita `SetSampleTime/Duration` en cada entrada o responde `MF_E_NOTACCEPTING`.

### 2.6 Limitaciones conocidas / deuda

- **Sincronía A/V no verificada con un estímulo común** (p. ej. un destello + pitido). Lo medido: retardo del codificador 0, inicio de pistas a 6-18 ms del vídeo y tests de deriva simulada. El objetivo de Fase 3 (< 15 ms) queda por confirmar en la prueba de 45 minutos.
- **No se hizo la prueba de 45+ min** del hito 3.
- **Un solo proceso raíz por ejecutable**: si hay varios sin relación (dos instancias independientes de la app) se captura el de PID menor; si el conjunto cambia, la pista se reabre.
- **Cambio de dispositivo**: no hay `IMMNotificationClient`; cada 2 s se compara el id del dispositivo predeterminado y se reabre si cambió. Auriculares USB desconectados dan error de lectura y reapertura en ~0.5 s.
- **Sin pista mezclada para Discord** (`mix_audio_track_for_discord`, ADR-007): sigue pendiente; el reproductor de Discord solo reproduce la primera pista de audio.
- **Sin remuestreo suave**: la deriva se corrige descartando/duplicando muestras (ver 2.2).
- La pista `Sistema` incluye Discord y Spotify (loopback normal). No hay exclusión.
- Del vídeo (Fase 1-2) siguen pendientes: WGC de respaldo, HEVC, cursor, probar Alt-Tab/HDR/UAC en vivo, `r_frame_rate` ruidoso en `ffprobe`.
- Latencia NVENC con audio activo: p99 llegó a 15 ms en una grabación y a 6 ms en otra (el desktop tenía un vídeo reproduciéndose); sin drops. No se aisló la causa.

## 3. Roadmap y Checklist de Siguientes Fases

### Fase 1 — Scaffolding y Core de Captura + NVENC (Zero-Copy) — HECHA
### Fase 2 — Replay Ring Buffer + Muxer MP4 — HECHA
(Detalles en el historial de este archivo y en `DECISIONS.md` ADR-008 a ADR-012. Falta solo un disparo interactivo por tecla/CLI: el harness vuelca al final.)

### Fase 3 — Audio WASAPI + Sincronización QPC — HECHA (simplificada)
- [x] Lista configurable de pistas, `list_tracks` / `add_track` / `remove_track`, persistencia en `config.toml`.
- [x] WASAPI loopback del sistema, micrófono y Application Loopback por proceso (Discord, Spotify por defecto).
- [x] AAC-LC por Media Foundation, 48 kHz, una cola SPSC y una cola en el ring buffer por pista.
- [x] MP4 multipista con nombre por pista; pistas inactivas omitidas.
- [x] Fuente ausente = espera en silencio, sin error.
- [ ] Prueba de hito 3: 45+ min y sincronía labial < 15 ms (pendiente de ejecutar).
- [ ] Pista mezclada para Discord, `IMMNotificationClient`, remuestreo suave (descartados por ahora).

### Fase 4 — Trigger de Voz — HECHA en versión mínima (SAPI), ver 2.7
- [x] Hilo de baja prioridad con puerta de energía + reconocedor de Windows, cooldown de 10 s y PCM del micro ya capturado (sin segundo stream WASAPI).
- [ ] Si la precisión real no basta: sustituir `Recognizer` por Silero VAD + Sherpa-ONNX KWS (el resto del hilo, la puerta y la cola `tap` se mantienen; solo cambia `sapi.rs`). Modelos `.onnx` fuera del repositorio (carpeta `models/`).
- [ ] Post-roll (`Dump.end_us` en `coordinator.rs` ya admite un final distinto de "ahora") y aviso sonoro al disparar.
- [ ] **Prueba de hito 4**: sesiones reales con Discord activo y teclado mecánico; medir falsos positivos (objetivo 0/hora) y aciertos.

### Fase 5 — Perfilado, Fidelidad Visual y Pulido
- [ ] Perfilado con **PresentMon / CapFrameX / GPUView / Windows Performance Analyzer (WPA)**:
  - [ ] Confirmar impacto <= 3% FPS y ausencia de *frame-time spikes* (1% low / 0.1% low).
  - [ ] Confirmar uso de CPU total < 1–2% en reposo (incluyendo Silero VAD continuo).
  - [ ] Confirmar memoria RAM estable (sin *leaks* tras horas de ejecución).
- [ ] Calibración y pruebas de perfiles `.cube` / Vibrance + juegos 4:3 *stretched* (GPU scaling y Display scaling) + juegos con HDR activo.
- [x] Bandeja, hotkey y recarga de configuración (ver 2.7). Pendiente: autostart con Windows.

---

## 4. Notas para Configuración del Entorno (Cuando se Valide el Stack)

- **NVIDIA Video Codec SDK**: Se requiere únicamente la cabecera `nvEncodeAPI.h` en tiempo de compilación; en tiempo de ejecución se carga dinámicamente `nvEncodeAPI64.dll` desde el driver instalado en Windows.
- **Modelos ONNX**: Los archivos `.onnx` (Silero VAD v5 y modelo Sherpa-ONNX KWS) no deben commitearse directamente si superan unos pocos MB; gestionar mediante carpeta `models/` (en `.gitignore`) y un script de descarga/verificación SHA256.

### Pista "Juego" (kind = "game") y diagnóstico de voz
- `TrackKind::Game` captura por Application Loopback el audio del juego en primer plano. `crates/clipmachine-audio/src/process.rs::GameWatcher` consulta cada 2 s la ventana en primer plano: cuenta como juego si ocupa todo el monitor (pantalla completa o sin bordes) o si el ejecutable está en una carpeta de lanzador (Steam, Epic, Riot, GOG, Ubisoft, Xbox). Se excluyen el shell de Windows, navegadores, Discord, Spotify y la propia app. Se mantiene el último juego hasta que se cierra o aparece otro, de modo que alt-tab no lo pierde. Límite conocido: un juego en ventana fuera de esas carpetas no se detecta (usa una pista `process` con su .exe). Sin probar con un juego real en esta sesión.
- Voz: el reconocedor ahora acepta confianza baja (-1) cuando el texto coincide exactamente, y el log (`clipmachine.log`) registra "sonido detectado en el micro", cada frase oída con su confianza y los reconocimientos fallidos. Si la voz no responde, ese log dice en qué etapa se corta (micro sin señal, no entendido o frase distinta). La prueba con TTS pasa también con voz a ~-24 dB.

### Cursor, ganancia por pista y voz (ronda 3)
- **Puntero del ratón**: DDA entrega el escritorio sin cursor. `crates/clipmachine-app/src/cursor.rs` copia el frame a una textura BGRA GDI-compatible en VRAM y dibuja el puntero real con `DrawIconEx` antes del compute shader (solo en capturas SDR BGRA8; en HDR no se dibuja). Probado con un test (`pointer_is_drawn_onto_the_frame`, mueve el cursor real) y mirando un clip: sale la mano/flecha. Coste no medido de forma aislada.
- **Ganancia por pista**: `gain_db` en cada `[[tracks]]` (-24..48 dB, 0 por defecto, editable en la ventana de ajustes). Motivo: la captura (también la de proceso) es posterior al volumen de Windows; con el volumen del sistema muy bajo (pico de -42 dB medido con Spotify y la salida del sistema coincidiendo) el clip sale casi mudo. En el `config.toml` del usuario, Musica tiene `gain_db = 24.0`.
- **Voz**: el reconocedor tomaba "clip that" por señuelos cercanos ("clip the", "pick that"...). Ahora "clip the/it/this/at/them/dat" se aceptan como la frase y solo quedan 5 señuelos. Con esto la voz ya disparó en la prueba manual del usuario. Si sigue fallando, probar otra frase en `[voice] phrase` (cualquier frase inglesa de 1 a 6 palabras; las más cortas y con sonidos distintos van mejor).
- Test de apoyo ignorado: `wasapi::probe::peak_levels` (`PROBE_EXE=Spotify.exe cargo test -p clipmachine-audio --lib peak_levels -- --ignored --nocapture`) mide el pico de la salida del sistema frente al de un proceso.

## Voz en español con Vosk y audio del sistema (ronda 4)

- El reconocedor SAPI se sustituyó por Vosk (`crates/clipmachine-voice/src/vosk.rs`), porque Windows solo trae reconocedor en inglés y daba falsos positivos ("hola" disparaba el clip). `libvosk.dll` se carga en tiempo de ejecución con `libloading` desde la carpeta del ejecutable; el modelo `vosk-model-small-es-0.42` va en `model\` junto al ejecutable. Los archivos fuente están en `vendor\runtime\` y hay que copiarlos a `target\release\` (cuatro DLL y la carpeta `model`). La variable `CLIPMACHINE_VOSK_DIR` cambia esa carpeta (la usan los tests).
- La gramática es cerrada: solo la frase (por defecto "graba eso") y `[unk]`. Salta con el resultado parcial o final que coincida exactamente, normalizado sin tildes. La puerta de voz (`gate.rs`) no cambia.
- No hay voz sintética en español en el sistema, así que los tests solo comprueban que el motor carga y que frases en inglés no disparan. La frase real hay que probarla a mano con micro; no está verificada con la voz del usuario.
- Audio del PC: el usuario no tenía pista "Sistema" en su `config.toml`; se añadió con `gain_db = 15`. La ganancia positiva pasa ahora por un limitador suave (`soft_limit` en `clipmachine-audio/src/lib.rs`) en lugar de recortar. La primera pista del MP4 es la que reproducen la mayoría de reproductores, por eso conviene que sea audible.
- El test `cursor::tests::pointer_is_drawn_onto_the_frame` falla si Windows tiene el puntero oculto (por ejemplo, mientras se escribe); no es una regresión.
- Nivelación automática (`Agc` en `clipmachine-audio/src/lib.rs`): las pistas que no son de micrófono suben solas hacia -20 dBFS RMS (hasta +30 dB, sube despacio y baja deprisa, no amplifica el silencio). Motivo: un clip real mostró Sistema a -29 dB de media incluso con +15 dB manuales, porque las apps suenan bajas en el mezclador de Windows. `gain_db` se suma encima; en la config del usuario se quitaron los `gain_db` manuales. Falta confirmar con un clip nuevo.
- Carpeta por juego: el tray lanza un hilo (`spawn_game_watch` en `tray.rs`) que cada 2 s usa `GameWatcher` para saber el juego en curso. Los clips se guardan en `output_dir\<juego>\` y, si no hay juego, en `output_dir\Desktop\`. El nombre sale de la carpeta del juego en Steam/Epic/etc. o, si no, del ejecutable sin sufijos (`game_label` en `process.rs`, con test). No lee el nombre comercial del archivo de versión del exe. No probado con un juego real.
- Spotify: un clip real mostró la pista Spotify capturada pero a -45 dB de media (pico -18 dB), igual de baja que Brave, así que no era DRM ni un proceso mal elegido: la nivelación automática debería arreglarlo. Pendiente de confirmar.

## Editor de clips (`clipmachine-player`)

- Nuevo binario `clipmachine-player.exe` (eframe), proceso aparte como el HUD. Se abre desde el menú del tray ("Editor de clips...") y sin argumentos carga el clip más reciente de `output_dir` (incluidas las carpetas por juego); también acepta una ruta `.mp4` o soltar un archivo en la ventana.
- Arriba el vídeo; abajo una línea por pista de audio con onda, deslizador de volumen (−60..+18 dB; −60 es silencio), botones M (silenciar) y S (solo). Clic o arrastre en una onda para moverse; Espacio reproduce; ←/→ ±5 s.
- `mp4.rs` es un lector mínimo solo para los MP4 de nuestro muxer. `audio.rs` decodifica AAC con `symphonia` (pura Rust) a f32, dibuja la onda y mezcla en vivo con `cpal` (el reloj de reproducción es el del audio). `video.rs` decodifica con el SourceReader de Media Foundation en NV12 y convierte a RGBA reducido (máx. 1280 px de ancho) en un hilo propio; descarta fotogramas tardíos para no perder sincronía.
- Exportar copia (`export.rs`): copia el vídeo H.264 sin recodificar y escribe una primera pista «Mezcla» con las ganancias del editor, más (opcional) las pistas separadas con su ganancia, recodificadas a AAC con el muxer propio. Nunca sobrescribe el original.
- Rendimiento medido en un clip 2560×1440@60: decodificar ≈ 110-240 fps, pero decodificar + convertir ronda 40-50 fps en esta máquina con otras apps abiertas; el editor se sincroniza saltando fotogramas, así que el vídeo puede ir algo menos fluido que 60 fps en reproducción. Posible mejora: convertir en otro hilo.
- Tests: `mp4::muxer_output_roundtrips`; con un clip real (`CLIPMACHINE_TEST_CLIP`) están los ignorados `real_clip_decodes`, `real_clip_decode_speed` y `real_clip_export_roundtrip`. El export verificado con ffmpeg (decodifica sin errores, 4 pistas de audio).

## Aviso de clip, «Editar clip» y pulido de las UIs (ronda 5)

- `clipmachine-app/src/popup.rs`: tarjeta «Clip guardado» al estilo Medal (GDI puro, arriba a la izquierda, fundido, sin robar el foco) y sonido sintetizado en memoria (`PlaySoundW`). La ventana se marca con `WDA_EXCLUDEFROMCAPTURE` para que no salga en la grabación; **no verificado** que la duplicación de escritorio (DDA) lo respete. Clic en la tarjeta abre el editor con ese clip (`WM_OPEN_CLIP`). Config: `popup` y `sound` (ambos `true` por defecto) en `config.toml` y en la tarjeta «Avisos» del HUD. El test ignorado `popup_renders` la dibuja a un BMP (con `CLIPMACHINE_POPUP_CAPTURABLE=1`, porque la exclusión de captura también deja en negro `PrintWindow`).
- `register_shell_verb` (tray) escribe en HKCU `Software\Classes\SystemFileAssociations\.mp4\shell\ClipMachineEdit` la entrada «Editar clip» del clic derecho de los `.mp4`. En Windows 11 aparece en el menú clásico («Mostrar más opciones» o Mayús+clic derecho); un botón en el menú nuevo exigiría una extensión de shell empaquetada (`IExplorerCommand`), que no se ha hecho. Se rescribe en cada arranque del tray.
- Menú del tray: «Editor de clips...». HUD: botón «Editor de clips», interruptores, etiquetas alineadas y textos de voz corregidos (español).
- Editor: botón de reproducir redondo, regla de tiempo, ondas que se iluminan al avanzar, botón ↺ para volver a 0 dB, cabecera con resolución y duración.

## Ronda 6: audio del juego dentro de Brave y consumo de RAM

- `find_track_root` (process.rs): si el juego en marcha cuelga del árbol de la app de una pista (Roblox lanzado desde Brave queda como hijo de `brave.exe`), capturar la raíz metía el audio del juego en esa pista. En ese caso se captura el proceso de la misma app que tiene una sesión de audio (`wasapi::session_pids`) y no es el juego ni un ancestro (en Chromium, el servicio de audio). `brave.exe` se añadió a `NOT_GAMES`. No verificado con Roblox real.
- RAM: el anillo ocupa `buffer_seconds × bitrate`. Medido: tray con 336 MB de working set con 60 s a 30 Mbps (unos 225 MB de anillo y unos 60 MB de base). Valores por defecto y de la config del usuario: `buffer_seconds = 35`, `bitrate_bps = 24 Mbps` (unos 105 MB de anillo). Por debajo de `clip_seconds` no se puede bajar el buffer.
- Medición de RAM (harness, 5 pistas): la base sin buffer es de unos 225 MB de memoria confirmada (controladores D3D11/NVENC y MF) y el buffer añade 70 MB tras 39 s con pantalla casi estática. Pero la memoria residente privada (la que enseña el Administrador de tareas) era de 137 MB y cae a 14–25 MB tras `EmptyWorkingSet`. El tray llama a `EmptyWorkingSet` cada 15 s (`spawn_memory_trim`, tray.rs). No verificado en el tray real tras el cambio.

## Ronda 7: renombrado a Poro e instalador

- Nombres de usuario: ejecutables `poro.exe` (bandeja), `poro-settings.exe`, `poro-player.exe`; títulos, carpeta de clips por defecto `Videos\Poro`, log `poro.log`, mutex y clases de ventana. Los crates conservan el prefijo `clipmachine-` y el binario de pruebas sigue siendo `clipmachine.exe`.
- `config.template.toml` ya no trae pistas (`tracks = []`) y deja la carpeta de clips en la de vídeos de cada usuario; cada uno añade sus pistas desde Ajustes.
- `.cargo/config.toml`: `+crt-static` para que los .exe no necesiten el runtime de Visual C++.
- Instalador: `package.py` crea `crates/poro-setup/payload.bin` (zlib) con los archivos de `target/release`, y `cargo build --release -p poro-setup` lo incrusta en `poro-setup.exe`; copia en `dist\Poro-Setup.exe`. Instala por usuario en `%LOCALAPPDATA%\Programs\Poro` sin administrador, crea accesos directos (menú Inicio y opcionalmente escritorio), opcionalmente `Run` de HKCU, y registra `uninstall.exe` en «Aplicaciones instaladas». `--silent --dir X [--test]` instala sin ventana (`--test` solo copia). Verificado: copia de archivos, arranque de `poro.exe` desde la carpeta instalada con la config generada (sin pistas), acceso directo y clave de desinstalación. **No verificado:** pulsar «Instalar» en la ventana, el desinstalador (`--uninstall`) y el aspecto en otro PC. Requiere una tarjeta con codificador H.264 por hardware.
- Selector de dispositivo: `TrackConfig.device` (nombre del dispositivo, solo `system`/`microphone`; sin él, el predeterminado de Windows; si el nombre no existe, también el predeterminado). `clipmachine_audio::list_devices(kind)` lista los activos por nombre. En Ajustes cada pista de micrófono/salida tiene su desplegable y el formulario «Añadir pista» empieza en Micrófono. Verificado con el test `lists_named_devices_and_picks_by_name` y una captura; no verificado grabando la voz de otro micrófono.
- Reproductor con clips de 1080p: el decodificador alinea el alto del plano Y (1080 -> 1088), y el plano UV empieza después; antes se calculaba con el alto del vídeo y salía una franja verde y colores desplazados. Ahora el alto del plano sale del tamaño del búfer (`video.rs`). Verificado con un clip de 1080p generado con el harness.
- Voz: (1) con `[unk]` en la gramática, «oye graba eso» llegaba como «[unk] graba eso» y no coincidía; ahora se quitan las marcas y basta con que la frase aparezca como palabras seguidas; (2) la voz se sube de nivel (AGC hasta +26 dB hacia -21 dBFS RMS) antes de dársela a Vosk, para micrófonos flojos; umbral mínimo del gate 100. Probado solo con tests unitarios; sin voz humana real.

## Versión 1.2.0 (la instalada antes se conoce como 1.0.0; el instalador la registró como 0.1.0)

- Frases largas (3 o más palabras): la gramática cerrada convertía «vaya mierda de canal» en «vaya mierda de juego». Ahora un segundo reconocedor de vocabulario abierto (`verifier` en `vosk.rs`) confirma el mismo enunciado: cada palabra de la frase debe aparecer en orden y casi igual (parecido > 0,8, así «juego»/«fuego» no valen; en frases de 5 o más palabras se tolera una fallada por cada 5). Las frases cortas siguen solo con la gramática. Cuesta unos segundos más de espera (hay que esperar al final del enunciado) y algo de RAM solo mientras se habla. Probado con tests unitarios de la comparación y con carga del motor; **sin voz humana real**.
- Antirrebote del trigger: cada vez que se oye la frase (dispare o no) la espera `cooldown_seconds` empieza de nuevo. Decirla varias veces seguidas da un solo clip, y no vuelve a haber otro hasta que pasen `cooldown_seconds` sin oírla.
- Instalador con actualización: detecta la instalación previa por la clave de desinstalación de HKCU. Reutiliza su carpeta, mantiene las casillas (escritorio, iniciar con Windows), conserva `config.toml` (no viaja en el instalador), guarda una copia en `config.anterior.toml`, trae la config si se cambia de carpeta y reabre Poro si estaba abierto. Muestra «Actualizar», «Reinstalar» o aviso si la instalada es más nueva. Verificado: actualización silenciosa simulada desde 0.1.0 (config intacta, versión 1.2.0) y captura de la ventana en modo actualización. Versión del workspace: 1.2.0.

## Versión 1.2.1

- Cooldown de voz: solo cuenta el clip realmente disparado. Una frase que no llega a disparar (reconocimiento fallido o descartado por el verificador) no inicia la espera, así que se puede repetir. Las frases oídas dentro de la espera tras un clip no hacen nada y no la alargan (se vuelve al comportamiento simple; sustituye al antirrebote de la 1.2.0).
- Tarjeta «Clip guardado»: ahora arriba a la derecha, sin la exclusión de captura (`WDA_EXCLUDEFROMCAPTURE` quitada), así que sale en los clips y al compartir pantalla. Es ventana propiedad de la ventana oculta de la bandeja (con `WS_EX_TOOLWINDOW`) para no tener pestaña propia en Alt+Tab. **No verificado** en un Alt+Tab real; el causante de la «pestaña invisible» se supone que era la exclusión de captura.
- Instalador: aviso destacado de actualización («ACTUALIZACIÓN 1.0.0 → 1.2.1») y título de ventana «Actualizar Poro a la X».
- Repositorio público en GitHub con `release.ps1` y `CLAUDE.md` (procedimiento de publicación).

## Versión 1.2.2

- Voz con frases largas hablando deprisa (visto en el `poro.log` de la versión instalada: la gramática solo oía «juego» y el texto libre salía como «vaya miedo de juego»): (1) el reconocedor abierto da hasta 5 hipótesis y se usa la que mejor encaja; (2) cada palabra vale con parecido > 0,6 (antes 0,8; «miedo» vale por «mierda»); (3) si el texto libre trae todas las palabras, dispara aunque la gramática no la oyera; (4) si la gramática oyó la frase, basta con que falte una palabra que se parezca al menos 0,3; (5) la gramática también acepta la frase sin la primera o sin la última palabra (frases de 4 o más). Sigue rechazando «vaya mierda de canal» (0 de parecido con «juego»). Probado con tests unitarios y con el log real; no con voz humana nueva.

## Versión 1.3.0: hub de clips

- `poro-player.exe` pasa a ser **`poro-hub.exe`** (mismo crate `clipmachine-player`). Es la ventana principal: barra lateral (Biblioteca, Favoritos, lista de juegos con recuentos, almacenamiento), barra superior con el estado de la grabación (mutex `Local\PoroTray`), el atajo y la frase de voz, rejilla de tarjetas con miniatura y duración, y vista de detalle (reproductor, líneas de audio, panel derecho con nombre editable, datos, favorito, exportar, mostrar en carpeta y eliminar a la papelera). Esc o «← Biblioteca» vuelve a la rejilla. Diseño inspirado en las capturas de `Downloads\medal-ui`, sin copiar recursos.
- `library.rs`: lee la carpeta de clips (raíz = «Sin juego», `Desktop` = «Escritorio», el resto, el nombre de la carpeta), la relee cada 3 s y recoge miniaturas de un hilo con Media Foundation (fotograma a un tercio del clip). Caché en `miniaturas\<clave>_<duración ms>.png` junto al exe (clave = ruta + tamaño + fecha). Favoritos en `favoritos.txt` junto al exe (una ruta por línea).
- Una sola ventana del hub (`Local\PoroHub`): un segundo arranque escribe `abrir.txt` con el clip pedido y trae la ventana al frente; la ventana en marcha lo recoge. La ventana se llama «Poro — Clips» (la ventana oculta de la bandeja se llama «Poro»).
- Bandeja: clic izquierdo abre el hub, clic derecho el menú; abrir `poro.exe` con la bandeja ya en marcha abre el hub; el popup de clip guardado y «Editar clip» del clic derecho abren el clip en el hub. La bandeja vigila `config.toml` (cada 2 s) y recarga cuando cambia, así los ajustes se aplican aunque los abra el hub.
- Instalador: los accesos directos apuntan a `poro-hub.exe --iniciar` (arranca también la bandeja si no estaba), borra el antiguo `poro-player.exe` y cierra también `poro-hub.exe` al actualizar.
- Sin verificar: el hub con una biblioteca grande (cientos de clips: las miniaturas se cargan todas en texturas), el arranque desde el acceso directo del instalador y el clic izquierdo de la bandeja en una sesión real.

## Versión 1.4.0: voz con openWakeWord y hub rediseñado

- **Voz**: Vosk desaparece del todo (código, DLL, modelo de 110 MB, instalador). `clipmachine-voice` encadena `melspectrogram.onnx` -> `embedding_model.onnx` -> `poro_clipea_eso.onnx` con el crate `ort` 2.0.0-rc.10 (`load-dynamic`) y `onnxruntime.dll` 1.22.0 junto al exe (se carga por ruta con `ort::init_from`, para no coger la versión antigua de System32). Mismos parámetros que `wakeword_trainer/test_mic.py`: bloques de 1280 muestras, 480 de solape, ventanas 76x32 y 16x96, umbral 0,65, 3 frames seguidos y 4 s de espera entre disparos. El audio es el del micro ya capturado (48 kHz estéreo -> 16 kHz mono por media de 3 muestras), sin puerta de ruido ni ganancia automática. Un hilo propio, prioridad baja, un solo hilo de ONNX.
- La frase queda fija («poro clipea eso»): `voice.phrase` y `voice.cooldown_seconds` salieron de la config y del panel de ajustes. Los `config.toml` antiguos con esas claves se siguen leyendo (se ignoran).
- Modelos en `wakeword/` (3 MB, en el repositorio) y `onnxruntime.dll` en `vendor/runtime` (solo en la máquina del usuario). El instalador los copia a `wakeword\` y borra `libvosk.dll`, las DLL de MinGW y `model\` de instalaciones anteriores.
- Pruebas: con las 25 grabaciones reales (`poroclip_voicetraining/data/positive_real`) el detector acierta 18 de 25, igual que `test_mic.py` con las mismas grabaciones; con 60 negativos sintéticos, 2 falsos positivos. El hilo completo (cola de 48 kHz estéreo -> callback) dispara una sola vez con una grabación real. Esas pruebas son `#[ignore]` y usan `CLIPMACHINE_WAKE_POSITIVES` / `CLIPMACHINE_WAKE_NEGATIVES`.
- **HUD** (hub y ajustes) rehecho a partir de las capturas de Medal: negro casi puro, paneles gris muy oscuro, acento (verde lima hasta la 1.4.0, blanco desde la 1.5.0) solo para la acción principal y lo activo, barra de iconos a la izquierda, panel de biblioteca (Todos, Favoritos, juegos, almacenamiento con barra), barra superior con estado y atajos (tecla + acción), tarjetas con miniatura, estado vacío con tres tarjetas ilustradas, y detalle con panel derecho. Ajustes con navegación por secciones y tarjetas de calidad seleccionables. Iconos de Segoe Fluent Icons (`SegoeIcons.ttf`, de Windows 11); el aspecto vive en `crates/clipmachine-player/src/theme.rs` y los ajustes lo incluyen con `#[path]`.
- Sin verificar: la voz con el micrófono real dentro de la bandeja (solo con el hilo y las grabaciones), el consumo de RAM del tray con ONNX Runtime cargado, y los falsos positivos con música o charla de fondo durante horas.


## Versión 1.5.0: logo del poro, acento blanco y animaciones

- **Logo**: el poro (`assets/poro.png`, recortado en círculo) sustituye al círculo con la «P». Va como icono de los ejecutables (`poro`, `poro-hub`, `poro-settings`, `poro-setup`, y por tanto accesos directos y desinstalador), como icono de las ventanas de egui, arriba a la izquierda en el hub y los ajustes (redondo) y en la cabecera del instalador. La bandeja usa ese logo a 32x32 (a color grabando, en grises sin grabar), con el aspecto que haya elegido el usuario (ver 2.8.0).
- Cómo se incrusta el icono: cada crate con ejecutable (`clipmachine-app`, `clipmachine-player`, `clipmachine-ui`, `poro-setup`) tiene un `build.rs` que enlaza `assets/poro.res`. Ese `.res` se compila con `rc /fo poro.res poro.rc` (el `.rc` apunta a `poro.ico`) y va versionado, así no hace falta el SDK de Windows para compilar. `assets/generar_iconos.py` regenera PNG, ICO y BGRA desde la imagen original.
- **Acento blanco**: `ACCENT` pasa de verde lima a blanco (con texto oscuro encima) en el hub, los ajustes y el instalador. Ya no queda verde lima en la interfaz.
- **Animaciones ligeras** (egui, sin hilos ni dependencias nuevas; ayudantes `anim` y `mix` en `theme.rs`): transición de color y pulsación en los botones; tarjetas que aparecen con fundido y subida escalonada, se elevan, acercan la miniatura y dibujan el borde al pasar el ratón; estrella con crecimiento; botones de la barra de iconos y filas del panel con barra blanca de selección que crece; fundido al cambiar de página, de juego o de sección de ajustes; interruptores con deslizamiento; tarjetas de calidad con elevación y marca; el punto de «Grabando» late; el logo crece al pasar el ratón; el instalador entra con un pequeño rebote. Mientras algo se anima se pide repintado; en reposo el hub sigue repintando cada 500 ms.
- Sin verificar: el icono de la bandeja en un Windows real con distintas escalas de pantalla (se comprobó el icono de los `.exe` y las ventanas con capturas), y las animaciones con una biblioteca de cientos de clips.

## Versión 2.0.0

- Mismo contenido que la 1.5.0 (logo del poro, acento blanco, animaciones, voz con openWakeWord); el usuario decidió numerarla como 2.0.0 para marcar el rediseño completo. La 1.5.0 queda publicada en GitHub como paso intermedio.

## Versión 2.1.0: avisos de actualización

- `clipmachine-core/src/update.rs`: consulta `api.github.com/repos/ballestitaa/poro/releases/latest` con `curl.exe` (incluido en Windows 10/11, sin ventana; no se añade ninguna librería de red). Saca la versión y el instalador `Poro-Setup-X.Y.Z.exe` (solo se acepta una dirección bajo `github.com/ballestitaa/poro/releases/download/`). No se envía ningún dato del usuario.
- **Hub**: al abrirse y cada 6 horas comprueba si hay una versión posterior. Si la hay, sale una franja bajo la barra superior con «Actualizar ahora» y «Luego». «Actualizar ahora» descarga el instalador a la carpeta temporal, comprueba su SHA-256 con `certutil` contra la huella que publica GitHub (si no coincide, lo descarta) y lo ejecuta con `--silent`: cierra Poro, actualiza conservando los ajustes y lo vuelve a abrir.
- **Bandeja**: a la hora de arrancar y cada 6 horas hace la misma comprobación y, si hay versión nueva, muestra un globo una sola vez por versión (la actualización se hace desde el hub).
- No es una actualización totalmente automática a propósito: instalar sin que el usuario lo pida cierra Poro y podría cortar una grabación.
- Probado: lectura de la release real de GitHub y comparación de la huella con `certutil`; tests unitarios del análisis y de la comparación de versiones. **Sin verificar**: el flujo completo «Actualizar ahora» (hace falta una release posterior a la instalada) y el globo de la bandeja. La versión 2.0.0 instalada no trae el comprobador: la 2.1.0 hay que instalarla a mano una vez.

## Versión 2.2.0: frase de voz personalizada

- **`clipmachine-voice`**: `Detector` se divide en `Features` (mel + embedding) y un clasificador final, que es `poro_clipea_eso.onnx` o, si existe `custom_wakeword.bin` junto a `config.toml`, un modelo lineal (`custom::LinearModel`). El umbral, los frames seguidos y la espera entre disparos son los mismos. Si el archivo está corrupto se avisa en el log y se usa el modelo por defecto. `Paths` tiene un campo nuevo, `data_dir`.
- **Entrenamiento** (`custom::train_custom`): cada toma (3 s: 1 s de silencio previo, que solo llena los búferes del espectrograma, y 2 s para hablar) aporta su ventana de 16×96 con más energía y las desplazadas hasta ±2 embeddings, así que 8 tomas dan unas 40 muestras positivas. Los negativos salen de `wakeword\neg_embeddings.bin` (2000 ventanas, 12 MB). Regresión logística con entradas estandarizadas, BCE con peso por clase (los falsos positivos pesan 5 veces más), L2 y Adam (100 épocas); el entrenamiento en sí tarda unas décimas de segundo, y con la carga de los modelos ONNX y el cálculo de los embeddings de las tomas el total ronda 1,5 s. El formato de `custom_wakeword.bin` está documentado en `custom.rs`.
- **`tools/export_neg_embeddings.py`** genera `neg_embeddings.bin` a partir de los `.wav` negativos (300 sintéticos `hardneg_*` y unos 600 de habla real `jordi_*`: 700 ventanas de los primeros y 1300 de los segundos). Solo hay que repetirlo si cambian los audios. `package.py` ahora empaqueta también los `.bin` de `wakeword\`.
- **Hub**: botón «Entrenar voz» en la barra superior abre `voice_train.rs`: 8 tomas guiadas («Pulsa y di tu frase — 1/8»), medidor de nivel, rechazo de tomas sin voz, entrenamiento en un hilo y botón «Volver a «poro clipea eso»». El hub abre su propio micrófono con cpal (el de la pista `microphone` de `config.toml` si coincide por nombre; si no, el predeterminado).
- **Recarga**: la bandeja vigila también `custom_wakeword.bin` (misma vigilancia que `config.toml`) y reinicia el grabador entero al cambiar, así que se descarta el búfer de ese momento.
- **Comprobado**: tests unitarios del entrenador y del formato; prueba real ignorada (`custom_phrase_trains_from_eight_takes`) con 8 tomas de una voz sintética: acierta 40/40 con otras tomas de esa voz, 0/100 falsos positivos con habla real y 7/100 con frases parecidas (el modelo por defecto da 2/60 en otra muestra, sin que sean comparables).
- **Sin verificar**: grabar tomas con un micrófono y voz reales desde la ventana (solo se comprobó que el hub arranca); la calidad con tu voz; la recarga en caliente en la bandeja; que el nombre del micrófono de `config.toml` coincida con el de cpal en todos los equipos; el consumo de memoria del hub mientras tiene cargado ONNX Runtime tras entrenar.
- **Ajustes y actualizador (cambios dentro de la misma 2.2.0)**: la ventana de ajustes tiene una sección «Acerca de» con la versión instalada. El actualizador ya no lanza el instalador y se olvida: `download_and_install` espera a que termine y, si falla, muestra el motivo (lee `poro-setup-error.txt`); si el hub sigue abierto tras instalar, avisa de que hay que reabrirlo. El instalador, por su parte, ahora vuelve a abrir el hub si estaba abierto (antes solo reabría la bandeja, así que al actualizar desde el hub este desaparecía y parecía que no había pasado nada) y detecta lo que estaba en marcha aunque no encuentre la clave de desinstalación. La causa exacta del fallo que vio el usuario con el botón de la 2.1.0 no se pudo reproducir; esta es la hipótesis más probable y se corrigió en el instalador, que es lo que descarga un hub 2.1.0. Sin verificar: una actualización real de 2.1.0 a 2.2.0 con el instalador corregido.

## Versión 2.3.0: varias frases de voz, sensibilidad, Discord, falsos positivos y auto-borrado

- **Fallo corregido**: al grabar las tomas, decir «poro clipea eso» hacía que la bandeja guardara un clip (el detector por defecto seguía escuchando). Ahora el hub renueva mientras graba el archivo `voice_training.lock` junto a `config.toml` (`custom::mark_training`) y el hilo de voz ignora los disparos mientras el aviso tiene menos de 4 s (`custom::is_training`). Solo funciona con la bandeja ya en 2.3.0: tras actualizar hay que reiniciarla.
- **Varias frases**: cada frase vive en `voice_phrases\<nombre>\` con sus 8 tomas (`take1.wav` … `take8.wav`, 16 kHz mono) y su `model.bin`; `voice_phrases\active.txt` guarda cuál está activa. Activar una copia su `model.bin` a `custom_wakeword.bin` (el archivo que ya vigila la bandeja), así que el detector no cambia. Solo hay una frase activa a la vez.
- **Hub** (`voice_train.rs`): la ventana tiene una lista de frases (activar, editar, borrar con confirmación, «Nueva frase», «Volver a «poro clipea eso»») y un editor con las 8 tomas, cada una con «▶ Escuchar» (`PlaySoundW`) y «Regrabar»; «Guardar y activar» reentrena con las tomas guardadas. `custom::train_custom` pasó a `custom::train_to(paths, takes, out)`. La barra superior muestra el nombre de la frase activa.
- **Sin verificar**: la ventana nueva no se ha visto funcionando (solo compila, pasa clippy y los tests); grabar y escuchar tomas reales; que la bandeja ignore de verdad la frase mientras se graba.

### También en la 2.3.0

- **Sensibilidad de la voz**: `[voice] threshold` en `config.toml` (0.65 por defecto, entre 0.45 y 0.85). Los ajustes (`poro-settings`, sección Voz) tienen el slider y un medidor con la probabilidad actual del detector. Al soltar el slider se guarda solo el umbral en `config.toml` y la bandeja lo aplica en vivo (`Recorder::set_voice_threshold`, sin reiniciar el grabador ni perder el búfer; si cambia cualquier otra cosa, recarga entera como antes). El medidor funciona con un aviso (`voice_monitor.flag`, que renuevan los ajustes) y un archivo (`voice_level.txt`) que el hilo de voz escribe solo mientras el aviso es reciente.
- **Copiar para Discord** (`discord.rs`, botón en el detalle del clip): si el clip pesa más de 9,5 MB lo recomprime con `ffmpeg` (que no viene con Poro: se busca junto a Poro, en el PATH y en los paquetes de WinGet) a unos 8,5 MB, con `h264_nvenc` y `libx264` si NVENC falla, mezclando todas las pistas de audio en una (Discord solo reproduce la primera) y bajando a 720p/480p si el bitrate es muy bajo; si sigue pasando de 9,8 MB reintenta con un 20 % menos. El resultado va a `%TEMP%\poro-discord` y se copia al portapapeles como lista de archivos (`CF_HDROP`). Un clip pequeño se copia tal cual. Comprobado con un clip sintético de 90 MB (a 8,5 MB en 7 s); la prueba `recompresses_a_big_clip_and_copies_it` está ignorada porque necesita ffmpeg y pisa el portapapeles.
- **Falso positivo**: el hilo de voz entrega a la bandeja la ventana de 16×96 embeddings que provocó el disparo (`OnTrigger = Fn(&[f32])`), y la bandeja la guarda junto al clip como `<clip>.emb` solo en los clips por voz. El botón «Fue un falso positivo» del hub la añade a `extra_neg_embeddings.bin` (junto a `config.toml`, mismo formato que `neg_embeddings.bin`) y borra el `.emb`. `train_to` incluye esos negativos repetidos 8 veces; solo afecta a las frases personalizadas al reentrenarlas («Editar» → «Guardar y activar»), no a `poro_clipea_eso.onnx`. El `.emb` se renombra y se borra con su clip.
- **Auto-borrado** (`clipmachine-core::retention`): `[retention] max_gb` y `max_days`, ambos opcionales y desactivados por defecto (sección Clips de los ajustes). Al arrancar la bandeja, tras guardar cada clip y al cambiar esta configuración se mandan a la papelera los clips más antiguos (`.mp4` de la carpeta y de sus subcarpetas de juego) hasta cumplir los límites; el tope de GB cuenta todos los clips. Nunca se tocan los de `favoritos.txt` ni el clip recién guardado. La bandeja avisa con un globo.
- **Favoritos protegidos**: el hub ya no deja eliminar un clip favorito (botón desactivado con aviso; hay que quitar antes la estrella).
- **Detalle del clip responsive**: el panel de detalles se adapta al ancho (240–310 px), se desplaza si la ventana es baja, las acciones van arriba y los datos abajo, «Eliminar» comparte fila con «Mostrar en la carpeta», las pistas ceden altura al vídeo y la ayuda de teclas se oculta si no cabe. Comprobado con capturas a 1360×860 y 990×610.
- **Sin verificar**: el medidor y el slider con la bandeja grabando de verdad, que el auto-borrado dispare solo en la bandeja (solo hay pruebas unitarias y una con carpetas temporales), el botón de falso positivo con un clip real por voz, y «Copiar para Discord» pegado en Discord de verdad.

## Versión 2.3.1: búsqueda manual de actualizaciones

- Los ajustes (sección «Acerca de») tienen el botón «Buscar actualizaciones»: consulta GitHub y, si hay versión nueva, muestra «Actualizar ahora», que descarga el instalador y lo ejecuta (`update::download_and_install`). La comprobación automática no cambia (hub al abrirse; bandeja al minuto de arrancar y cada 6 horas).
- Sin verificar: el botón con clics reales y la actualización completa desde los ajustes.

## Versión 2.3.2 («2.3.2-cuidadoJavier»): pausa de la voz, entrenamiento sin clips y una sola entrada en la barra de tareas

- Ajustes → Voz: botón «Pausar: no guardar clips por voz» / «Reanudar». Guarda solo `voice.enabled` en `config.toml` al momento (la bandeja reinicia el grabador sin la voz) y no hace falta pulsar Guardar.
- La ventana «Entrenar frase de voz» del hub renueva el aviso `voice_training.lock` en cada repintado mientras está abierta (antes solo mientras grababa una toma), y el aviso dura 6 s. La bandeja ignora la frase mientras haya un aviso reciente.
- El medidor de sensibilidad tolera 5 s sin renovar el aviso (`MONITOR_LIFE`) en vez de 2 s. Importante: el medidor y la protección durante el entrenamiento solo funcionan con la bandeja de la 2.3.x en marcha; una bandeja abierta desde una versión anterior no los tiene y hay que reiniciarla («Salir» y abrir Poro).
- Todas las ventanas (bandeja, hub, ajustes, instalador) llaman a `clipmachine_core::set_app_id()` (`Poro.Clips`) al arrancar para que Windows las agrupe bajo un solo icono en la barra de tareas.
- **Falso positivo inmediato** (sustituido en la 2.4.0, ver abajo: `unlearn` deformaba el modelo): «Fue un falso positivo» ya no exige reentrenar. `custom::learn_false_positive` guarda la ventana en `extra_neg_embeddings.bin` y corrige al instante el modelo lineal activo (`custom_wakeword.bin`) y su copia en `voice_phrases\<frase>\model.bin` con `LinearModel::unlearn`: un paso que baja la salida de esa ventana a un logit de −4 (≈2 %) moviendo los pesos en su dirección, de modo que las ventanas parecidas también bajan. La bandeja recarga el modelo sola al cambiar el archivo. Después el hub pregunta «¿Quieres borrar el clip?» (no se pregunta si es favorito). Con «poro clipea eso» por defecto (ONNX) no se puede corregir y el hub lo avisa.
- Sin verificar: el falso positivo con un clip real por voz y que el modelo corregido siga detectando tu frase, la agrupación en la barra de tareas con varias ventanas abiertas a la vez, el botón de pausa de extremo a extremo y el medidor con una bandeja 2.3.2 grabando.
- La release se llama «Poro 2.3.2-cuidadoJavier» pero la etiqueta y la versión son `2.3.2`, para que las versiones anteriores sigan viendo la actualización (comparan solo números). `update::is_newer` ahora ignora cualquier sufijo no numérico.

## Versión 2.3.3: arreglo de los avisos entre procesos

- Causa del medidor de sensibilidad que «se veía un momento y luego no» y de los clips que seguían saliendo al entrenar la voz: los avisos `voice_monitor.flag` y `voice_training.lock` se renuevan reescribiéndolos y se miran por su fecha de modificación, pero reescribir un archivo vacío con otro vacío no cambia esa fecha en NTFS, así que el aviso caducaba a los pocos segundos de crearse. Ahora cada escritura lleva contenido distinto (`custom::stamp`).
- Comprobado con una bandeja y unos ajustes de prueba: la fecha del aviso y del nivel seguía actualizándose 20 s después de abrir la sección Voz. Sin verificar: la protección durante el entrenamiento con la ventana real del hub y un micrófono.

## Versión 2.4.0: la voz aprende de tu uso real (sin `unlearn`)

- **Causa de que cada vez acertara menos**: `LinearModel::unlearn` (2.3.2) movía los pesos en la dirección de la ventana marcada. Las ventanas de embeddings se parecen mucho entre sí (coseno medio 0,66 entre ventanas cualesquiera), así que cada falso positivo bajaba ~3,9 logits **todo** el habla, la frase propia incluida, y las correcciones se acumulaban. Se ha quitado `unlearn` y `learn_false_positive`.
- **Ahora**: «Fue un falso positivo» guarda la ventana en `extra_neg_embeddings.bin` (global) y «Fue correcto» (nuevo, también en el detalle de un clip por voz) la guarda en `voice_phrases\<frase>\extra_pos_embeddings.bin` (por frase, porque lo positivo para una no lo es para otra). Después la frase activa se reentrena sola en segundo plano (`custom::retrain_phrase`, ~2 s) con sus 8 tomas, los 2000 negativos base, los falsos positivos repetidos 8 veces y los positivos reales repetidos 4 veces. El hub avisa al terminar. Con «poro clipea eso» por defecto no hay nada que reentrenar y el hub lo dice.
- **Protección**: el modelo nuevo solo sustituye al anterior (`model.bin` de la frase y `custom_wakeword.bin`) si sigue reconociendo al menos 3 de cada 4 de tus tomas (`Report::takes_detected`). Si no, se queda el anterior y el hub lo explica.
- **Dudas**: con frase personalizada y `voice.save_doubts = true` (por defecto; interruptor en Ajustes → Voz), el hilo de voz guarda 3 s de audio del micro (`voice_doubts\duda_<segundos>.wav`, 16 kHz mono) cuando la probabilidad sube de 0,3 y vuelve a bajar sin llegar al umbral, con voz audible, al menos 20 s entre dos dudas, máximo 30 sin revisar y borrado a los 3 días. Se guarda el instante de máxima probabilidad (la frase queda al final del audio). En «Entrenar frase de voz» → «Dudas del detector» se escuchan y se responde «Sí la dije» / «No la dije» / «Descartar» (renombra el archivo a `.si.wav` / `.no.wav`). «Reentrenar con lo aprendido» convierte las respondidas en ventanas (las 3 últimas posibles, `tail_windows`): las «sí» a los positivos de la frase y las «no» a los falsos positivos, y borra su audio.
- «Guardar y activar» en el editor de una frase existente también suma sus positivos reales.
- El audio de las dudas es del micro y se guarda sin que el usuario lo pida en cada caso: por eso hay interruptor, límite y caducidad. Está fuera del repositorio (junto a `config.toml`).
- **Comprobado**: tests unitarios del vigilante de dudas, de los archivos de dudas (guardar, listar, responder, caducar), de los positivos por frase y del umbral de tomas; prueba real ignorada `retrain_keeps_recognizing_the_takes` sobre una copia de tus datos (tus 8 tomas reales, 18 falsos positivos y dos dudas de prueba): 8/8 tomas reconocidas, el detector en directo dispara con 8/8 y 0 % de falsos positivos en los negativos base.
- **Sin verificar**: que con tu voz en partida acierte más (hay que usarlo unos días), que el umbral de duda (0,3) guarde una cantidad razonable (si son demasiadas, subirlo; si son pocas, bajarlo: `DOUBT_MIN_PROB` en `custom.rs`), los botones nuevos con clics reales, la lista de dudas con una bandeja 2.4 grabando de verdad y el reentrenado tras «Fue correcto» con un clip real.

## Versión 2.4.1: practicar la frase y recortar clips

- **Practicar** (ventana «Entrenar frase de voz», solo en la frase activa): grabaciones correctas de más, hasta 50, guardadas en `voice_phrases\<frase>\practice_<n>.wav`. Cada una enseña la probabilidad máxima que le daba el modelo antes de aprenderla (`custom::score`), se puede escuchar y borrar. «Aprender» reentrena; `takes_detected` sigue contando solo las 8 tomas. «Guardar y activar» y el reentrenado desde clips también las suman.
- **Recortar**: topes amarillos arrastrables en la línea de tiempo del editor, botones «Empezar aquí» / «Acabar aquí» (teclas I / O) y «Quitar». Reproducir se para al final del recorte. «Exportar copia» saca solo ese trozo con los volúmenes, silencios y solos puestos. El vídeo no se recodifica, así que el inicio retrocede al fotograma clave anterior (hasta 1 s). El recorte se olvida al cambiar de clip y el original no se toca.
- Sensibilidad: la queja de «se degrada» del 21-12 era el umbral en 0,75; con 0,65 volvió a ir bien.
- **Comprobado**: tests del recorte (fotograma clave, audio) y de las prácticas, y exportación real recortada de un clip (vídeo y audio de la misma duración).
- **Sin verificar**: la práctica con el micrófono real en el hub, los botones y topes nuevos con ratón y teclado, y que más prácticas mejoren la detección en partida.

## Versión 2.4.2: falsos positivos por frase

- Los falsos positivos («Fue un falso positivo» y las dudas «No la dije») son ahora de cada frase (`voice_phrases\<frase>\extra_neg_embeddings.bin`), igual que los positivos. Antes eran comunes. El archivo común antiguo se mueve a la frase activa la primera vez que se entrena o se marca algo (`custom::migrate_negatives`). Las marcas van a la frase activa en el momento de marcar.
- Comprobado con un test de la separación y de la migración. Sin verificar: la migración y el botón con los datos reales desde el hub.


## 2.5.0: interfaz azul hielo y tarjeta del poro

- La tarjeta «Clip guardado» usa `assets/popup.png` (imagen del usuario, recortada y con esquinas transparentes) en una ventana con transparencia por píxel (`UpdateLayeredWindow`); el texto se dibuja encima con GDI. El test ignorado `popup_renders` la compone a un BMP (`CLIPMACHINE_POPUP_BMP`).
- Hub, ajustes e instalador comparten paleta azul noche con acento azul hielo, bordes finos en las tarjetas y esquinas más redondeadas.
- Comprobado con capturas del hub y de los ajustes (copias de prueba con clips falsos). **No verificado**: la tarjeta sobre un juego real, otras escalas de pantalla y las pantallas del editor, del entrenamiento de voz y del instalador con la paleta nueva.

## 2.5.1: hub rediseñado, carátulas y poro gigante

- **Hub rediseñado** (`library_ui.rs`): barra lateral, portada con «Guardar clip ahora» y «Practicar mi frase», agrupación por fecha o juego, orden, selección múltiple y borrado con confirmación. «Tu voz» es una página propia (`--voz` la abre). Editor con pantalla completa, captura de imagen, clip anterior/siguiente y «Para Discord».
- **Carátulas** (`covers.rs`): `curl.exe` en un hilo, Steam → App Store → Wikipedia, solo con coincidencia exacta de nombre; decodifica con WIC y guarda en `caratulas\` (`.img`, y `.no` durante 7 días si no hay). `NAMES` traduce ejecutables como `RobloxPlayerBeta` al nombre real; la carpeta de los clips no cambia.
- **Poro gigante** (`popup::giant_poro`, `giant_poro = true`): ventana en capas del alto de la pantalla, atravesable por los clics, sin foco y excluida de la captura. Al volver a una versión anterior hay que quitar `giant_poro` de `config.toml`, porque las claves desconocidas se rechazan.
- **Sin verificar**: el poro gigante sobre un juego en pantalla completa exclusiva (puede no verse o causar un tirón), «Practicar» con una voz real en la página nueva, y el menú de carátulas con una imagen propia.
- `cursor::tests::pointer_is_drawn_onto_the_frame` falla de vez en cuando si el puntero está oculto; en la última pasada completa salió en verde.

## 2.6.2: menos falsos positivos (lectura y fuga de Discord)

- **Fuga de Discord** (`clipmachine-voice/src/bleed.rs`): la pista de la aplicación de Discord (`kind = "process"`, ejecutable que empieza por `discord`) se copia también al hilo de voz. Al disparar, se compara el volumen del micro (tramos de 10 ms, último segundo y medio) con el de Discord probando desfases de -200 a +400 ms; con una correlación de 0,75 o más se ignora el disparo y se espera 1,5 s. No necesita entrenamiento y sirve con cualquier frase. Sin pista de Discord no hace nada.
- **Lectura en voz alta** (`reading.rs`, editor de frases): se guarda `reading.wav` en la carpeta de la frase y todas sus ventanas son negativos (contadas 3 veces). La frase escrita (`phrase.txt`) sirve para preparar trozos parecidos y quitar las líneas que la contengan. Al guardar, `check_reading` entrena sin el último quinto de la lectura y avisa de cuántos clips se habrían guardado en esa parte. El reentrenado también usa la lectura.
- **Comprobado**: clippy sin avisos y tests en verde (incluidos los del filtro, con audio sintético). Una prueba temporal con las 8 tomas reales y una lectura de ruido sintético entrenó bien (8/8 tomas reconocidas).
- **Sin verificar**: el filtro con una fuga real de cascos y hablando encima de Discord (los umbrales `MIN_CORRELATION` y los desfases pueden necesitar ajuste; el log `clipmachine.log` anota «frase oída por Discord» con el parecido), cuánto bajan los falsos positivos con una lectura de voz real y la pantalla nueva del editor (no se ha visto). No cubre Discord en el navegador, el sonido del juego ni una pista de Discord añadida con la bandeja ya en marcha.

## 2.6.3: frases propias dichas deprisa

- Con una frase propia, 2 lecturas seguidas (160 ms) de 0,9 o más ya disparan; el resto sigue pidiendo 3 (240 ms). La frase de fábrica no cambia.
- `poro.log` anota «la frase superó el umbral pero duró poco» cuando una racha se queda corta.
- **Sin verificar**: que esto sea lo que le pasaba a la frase «rubén clipea eso» (no hay log del fallo) y si suben los falsos positivos.

## 2.7.0: mejoras de uso

- **Para Discord** usa la versión editada (`discord::share`): si hay recorte o volúmenes cambiados, exporta una copia temporal (`%TEMP%\poro-discord-edit`, pista «Mezcla») y esa es la que reduce y copia. El recorte empieza en el fotograma clave anterior, como al exportar. También desde la biblioteca (clic derecho o Ctrl+C sobre la tarjeta).
- **Ajustes por clip** (`ediciones.txt`) y **clips sin abrir** (`vistos.txt`; la primera vez, los que ya había no cuentan), junto a `favoritos.txt`. **Volumen general** de escucha en `volumen.txt`.
- **Mover a otro juego**: cambia el archivo de carpeta, con su `.emb`, favorito y ajustes.
- **Iniciar con Windows** en Ajustes → Clips: la entrada `Run` de HKCU del instalador, aplicada al momento.
- **Comprobado**: tests; copia editada con un clip sintético (recorte de 5 a 12 s: 7,03 s y una pista); capturas de la biblioteca, el editor y los ajustes. El test `track_list_add_remove_and_persist` falla a veces en paralelo con los otros de GPU y pasa en serie (`--test-threads=1`).
- **Sin verificar**: con ratón y teclado, el menú «Mover», Ctrl+C y el volumen general; pegar en Discord; activar y desactivar el arranque y reiniciar Windows (si se desactivó desde el Administrador de tareas, el interruptor seguirá saliendo encendido).

## 2.8.0: «Tu poro», personalizar el poro

- **Crate `poro-look`**: `Look` (se guarda en `aspecto.toml`, junto al `.exe`; si falta o no se entiende, el poro de siempre) y las imágenes que salen de él: `poro` (asomado), `logo` (redondo) y `card` (tarjeta del aviso). Los dibujos están en `art.rs`, con trazados de estilo SVG sobre `assets/poro_asomado.png` (ADR-021).
- **Dónde se ve**: aviso de clip guardado (el sombrero asoma por encima de la tarjeta), poro gigante, icono de la bandeja, iconos de las ventanas del hub y de los ajustes, logo y cabecera del hub. El icono de los `.exe`, los accesos directos y el instalador llevan el poro de siempre: va dentro del ejecutable.
- **Página «Tu poro»** (`look_ui.rs`): también se abre pulsando el logo o el poro de la cabecera. Guarda sola; la bandeja vigila `aspecto.toml` (cada 2 s) y solo rehace el icono, sin reiniciar la grabación. Los ajustes leen el aspecto al abrirse.
- **Añadir una pieza**: una variante en la enumeración de `lib.rs` y su dibujo en `art.rs`. Para mirarlas todas: `PORO_LAMINA=<carpeta>` y `cargo test --release -p poro-look -- --ignored`.
- **Comprobado**: tests (teñir no toca ojos ni lengua, todas las opciones dibujan algo, guardar y deshacer), láminas de todas las piezas, capturas del hub a 1360x860 y 980x600 y la tarjeta del aviso compuesta a 150 %.
- **Sin verificar**: la página con ratón de verdad, el cambio del icono de la bandeja en marcha, el aviso y el poro gigante personalizados en pantalla y el icono de la ventana en la barra de tareas (si está anclada, Windows puede seguir enseñando el del acceso directo).

## 2.7.1: repaso de recursos del sistema de grabación

- **Vídeo**: sin la copia de cada frame a VRAM; el shader lee la superficie de la duplicación (ADR-009). El hilo despierta una vez por frame en lugar de dos o tres (ADR-010). El device D3D11 se crea con `PREVENT_INTERNAL_THREADING_OPTIMIZATIONS`: 6 hilos menos del controlador.
- **Sesión bloqueada**: pasado lo que dura el búfer sin poder capturar, se deja de codificar hasta que vuelva la pantalla. El búfer descarta lo anterior a una pausa así y acota el audio.
- **Memoria**: la bandeja conserva `clip_seconds` + 1,5 s y el GOP parcial (antes `buffer_seconds` + 4 s): de unos 39 s a unos 32 s. `buffer_seconds` sigue en `config.toml` por compatibilidad, pero la bandeja no lo usa, y se ha quitado «Memoria de grabación» de los ajustes. El muxer escribe desde los paquetes del búfer, sin duplicar el clip en RAM al guardar.
- **Audio**: las pistas de aplicaciones cerradas despiertan 10 veces por segundo (antes 33) y comparten la lista de procesos. Se reutilizan los búferes de WASAPI y de salida del AAC.
- **Voz**: el hilo duerme hasta que puede haber un bloque de 80 ms (antes, cada 25 ms) y mira los archivos de aviso cada 0,5 s o solo si hay disparo o duda.
- **AMD/Intel**: para saber si un frame es clave ya no se recorre entero.
- **Medido** contra la 2.7.0, las dos a la vez con la misma pantalla en movimiento (RTX 4060, 30 fps, 5 pistas, binario `clipmachine`, sin voz): CPU de 1,72 % a 1,09 % de un núcleo, 3D de 1,73 % a 0,82 %, despertares de 589 a 440 por segundo, hilos de 29 a 23. El codificador de vídeo queda igual (9,9 % y 9,3 %). Estas cifras usan ciclos de CPU: no se comparan con las de la 2.6.4, sacadas del contador de Windows.
- **Comprobado**: clips a 30 y 60 fps, reconstrucción tras perder la GPU, un tono suave por el sistema y por una aplicación (mismo nivel que en la 2.7.0), 40 ciclos de arranque y parada sin crecimiento sostenido y el hilo de voz con la frase sintética.
- **Descartado**: grabar a menos fps con la pantalla quieta (daría clips de fps variable, que algunos editores llevan mal) y bajar NVENC a P1 (perdería calidad).
- **Sin verificar**: un juego real, bloquear la sesión de verdad (la pausa solo tiene pruebas del búfer), HDR, pantalla girada, AMD/Intel con su tarjeta y la voz con tu micro.

## 2.6.4: menos gráfica y procesador al grabar, y ajustes de vídeo

- **Issue #1** (ajustes): la resolución no cambiaba (el desplegable escribía en una copia) y el monitor ofrecía siempre 4. Ahora se listan los monitores conectados con su tamaño (`clipmachine_capture::list_monitors`, mismo orden que `monitor`).
- **Codificador**: NVENC pasa de P4 a P2 en una sola pasada. Con `ffmpeg h264_nvenc` y los mismos ajustes la diferencia es de 0,05 dB de PSNR. En Media Foundation (AMD/Intel) se pide `CODECAPI_AVEncCommonQualityVsSpeed = 33`.
- **Puntero**: ya no se copia el frame entero ni se usa GDI en cada tick. Cada forma se dibuja una vez (sobre negro y sobre blanco) y el shader la compone (`CursorSprite`).
- **Shader**: variante `PLAIN` sin aritmética de color cuando no hay ajustes, LUT ni HDR.
- **Pantalla quieta**: si no cambian ni el escritorio ni el puntero se recodifica la superficie anterior sin pasar por el shader.
- **Audio**: con una pista callada no se llama al codificador AAC (se repite su último paquete de silencio). Micrófono y sistema se leen cada 30 ms; las pistas por proceso siguen leyéndose en cada aviso (con 20 ms o más perdían audio). No se recorre la lista de procesos mientras el capturado siga vivo.
- **Voz**: con el micro en silencio (RMS < 50) no se ejecutan los modelos; al volver el sonido primero se procesa lo saltado. La prueba ignorada `gated_detector_matches_the_continuous_one` comprueba que las probabilidades son idénticas.
- **Otros**: el coordinador despierta cada 200 ms (antes 50) y la memoria se recorta cada minuto (antes cada 15 s).
- **Medido** (RTX 4060, escritorio 1920x1440 a 30 fps, 4 pistas, con el binario `clipmachine`, sin voz): codificador de vídeo del 7,4 % al 4,6 %, 3D del 0,4 % al 0,23 %, CPU por hilos de un 11,5 % a un 4,9 % de un núcleo.
- **Sin verificar**: el ahorro y la detección de la voz dentro de la bandeja con el micro real, el puntero en un clip mirado a ojo (hay una prueba con GPU), AMD/Intel y un juego real.
