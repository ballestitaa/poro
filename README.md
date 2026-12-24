# Poro

Grabador de clips para Windows 11 al estilo Medal, pero local y ligero: mantiene en memoria los últimos segundos de pantalla y audio y, cuando pulsas un atajo (o dices una frase), guarda un clip MP4. Sin cuentas, sin nube.

## Qué hace

- **Captura de pantalla completa** con la tarjeta gráfica (H.264 por hardware: NVENC en NVIDIA, el codificador del controlador en AMD e Intel) y un buffer circular en RAM (unos 100 MB con la configuración por defecto).
- **Pistas de audio separadas** dentro del mismo MP4: todo el sistema, un micrófono concreto, una aplicación (`Discord.exe`, `Spotify.exe`...) o el juego en primer plano, que se detecta solo. Cada una con su dispositivo y su ganancia automática.
- **Guardado por atajo** (`F9` por defecto) o **por voz** (di «poro clipea eso»; modelo openWakeWord entrenado para Poro que se ejecuta sin conexión con ONNX Runtime). Desde el hub, «Tu voz» te deja crear tus propias frases: grabas 8 tomas, las escuchas, regrabas las que no te gusten y se entrena en local en un segundo. Puedes guardar varias frases y activar una cada vez; un botón vuelve a «poro clipea eso».
- **Carpeta por juego**: los clips van a `Videos\Poro\<juego>\` o a `Videos\Poro\Desktop\`.
- **Aviso de clip guardado** (tarjeta con el poro arriba a la derecha y un sonido), que también sale en tus grabaciones.
- **Hub de clips** (`poro-hub.exe`): biblioteca con miniaturas ordenadas por juego, búsqueda, **favoritos** con su propia pestaña, y el reproductor/editor en la misma ventana (una línea por pista de audio con su volumen, silencio y solo; exporta una copia con los ajustes sin recodificar el vídeo; renombrar y eliminar a la papelera). La barra superior muestra si Poro está grabando y los atajos activos.
- **Tu poro** (hub → «Tu poro»): color de pelo y de cuernos, 14 sombreros, gafas y antifaces, ropa y pinturas, cada cosa con su color. Tu poro sale así en el aviso, en el icono de la bandeja, en los iconos de las ventanas y dentro de la app. Se guarda en `aspecto.toml`.
- Entrada **«Editar clip»** en el clic derecho de los `.mp4` (en Windows 11, bajo «Mostrar más opciones»).
- **Ajustes** con interfaz gráfica; todo se guarda en un único `config.toml`.

## Instalar

1. Descarga `Poro-Setup-X.Y.Z.exe` de la [última release](../../releases/latest).
2. Ejecútalo. No pide permisos de administrador; instala en `%LOCALAPPDATA%\Programs\Poro`.
3. Windows SmartScreen avisará de «editor desconocido» porque el instalador no está firmado: «Más información» → «Ejecutar de todas formas».
4. Abre Poro: se abre el hub y aparece un icono en la bandeja (clic izquierdo: hub; clic derecho: menú). En **Ajustes** añade tus pistas de audio y elige la carpeta de clips.

Para **actualizar**, ejecuta el instalador de la versión nueva: detecta la instalación anterior, lo indica claramente («ACTUALIZACIÓN 1.0.0 → 1.2.1») y conserva tu `config.toml`, tus pistas y tus clips (deja una copia en `config.anterior.toml`).

### Requisitos

- Windows 11 (probado en 24H2/25H2) y una tarjeta gráfica con codificador H.264 por hardware. Está probado con **NVIDIA**; en **AMD** e Intel todavía no se ha probado en un equipo real.
- Un micrófono, si quieres el guardado por voz.

## Compilar

Rust estable (MSVC) y Python 3.

```powershell
cargo build --release -p clipmachine-app -p clipmachine-ui -p clipmachine-player
```

Para el instalador hace falta, en `vendor\runtime\` (no está en el repositorio por tamaño), `onnxruntime.dll` 1.22.x de [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases) para Windows x64 (`lib\onnxruntime.dll` dentro de `onnxruntime-win-x64-1.22.0.zip`). Los tres modelos del detector de voz y `neg_embeddings.bin` (negativos para entrenar tu frase; lo genera `tools\export_neg_embeddings.py`) sí están en el repositorio, en `wakeword\`.

```powershell
python package.py                       # crea crates\poro-setup\payload.bin
cargo build --release -p poro-setup     # target\release\poro-setup.exe
```

Más detalle de la arquitectura en `ARCHITECTURE.md`, las decisiones en `DECISIONS.md` y el estado y los pendientes en `HANDOFF.md`.

## Publicar una versión (mantenedor)

```powershell
.\release.ps1 -Version 1.2.2 -Notes "Qué cambia"
```

Sube la versión, compila, genera `dist\Poro-Setup-1.2.2.exe`, hace commit, etiqueta `v1.2.2`, empuja y crea la release de GitHub con el instalador adjunto. Los pasos completos están en `CLAUDE.md`.

## Licencias de terceros

ONNX Runtime (MIT) y openWakeWord (Apache 2.0; modelos base `melspectrogram` y `embedding_model`) se distribuyen con sus licencias. El clasificador `poro_clipea_eso.onnx` está entrenado para este proyecto.

## Actualizaciones

Poro comprueba en GitHub si hay una versión nueva al abrir el hub y cada 6 horas (la bandeja avisa con un globo). Si la hay, el hub muestra una franja con el botón «Actualizar ahora», que descarga el instalador, verifica su huella SHA-256 y actualiza conservando tus ajustes.

## Ajustes útiles

- **Sensibilidad de la voz** (ajustes → Voz): un slider con un medidor en vivo de lo que oye el detector.
- **Espacio en disco** (ajustes → Clips): tope en GB y/o días; lo más antiguo va a la papelera y los favoritos nunca se borran.
- **Copiar para Discord** (detalle de un clip, clic derecho en la biblioteca o Ctrl+C): deja el clip en el portapapeles, con tu recorte y tus volúmenes si los has cambiado (no hace falta exportarlo antes) y reducido a menos de 10 MB si hace falta (necesita [ffmpeg](https://ffmpeg.org/) instalado, por ejemplo con `winget install Gyan.FFmpeg`).
- **Fue correcto / Fue un falso positivo** (detalle de un clip guardado por voz): la frase personalizada se reentrena sola con tu respuesta y solo cambia si sigue reconociendo tus tomas.
- **Iniciar con Windows** (ajustes → Clips → Arranque).
- **Mover a otro juego** (clic derecho en un clip, o «Mover a…» con varios marcados).
- Los clips sin abrir llevan la marca **Nuevo**; el editor **recuerda** el recorte y los volúmenes de cada clip y tiene un **volumen general** de escucha que no cambia el clip.
- **Carátulas**: el hub busca la carátula de cada juego por su nombre en Steam, la App Store y Wikipedia (sin cuenta ni clave; solo se envía el nombre del juego) y la guarda en `caratulas\`. Clic derecho sobre un juego para elegir otra imagen o buscarla otra vez.
- **Atajos del editor**: espacio, flechas, `,` y `.` (fotograma a fotograma), `I`/`O` (recorte), `F` (pantalla completa), `C` (copiar la imagen), `M` (silencio), Re Pág/Av Pág (clip anterior o siguiente) y Supr.
- **Poro gigante**: broma activada por defecto; al guardar un clip, un poro ocupa la pantalla segundo y medio. Se quita en ajustes → Acerca de → Broma (`giant_poro` en `config.toml`).
- **Lectura en voz alta** (al crear o editar una frase): lees un minuto de texto, con trozos de tu frase y charla normal, y Poro lo usa como ejemplos de lo que no debe guardar un clip.
- **Fuga de Discord**: si lo que activa la voz sube y baja a la vez que la pista de Discord (un amigo que se cuela por el micro), se ignora.
- **Practicar** (hub → «Tu voz», o el botón «Practicar mi frase» de la biblioteca): graba tu frase las veces que quieras para que te reconozca mejor.
- **Recortar** (editor de un clip): arrastra los topes de la línea de tiempo o pulsa I / O, y exporta solo ese trozo con tus volúmenes y silencios, sin recodificar el vídeo.
- **Dudas del detector** (hub → «Tu voz»): si Poro duda sin guardar clip, guarda 3 s del micro (máximo 30, se borran a los 3 días; se puede desactivar en ajustes → Voz) para que digas si dijiste la frase y aprenda de tu voz en partida.

