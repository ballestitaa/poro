# Poro

Grabador de clips para Windows 11 al estilo Medal, pero local y ligero: mantiene en memoria los últimos segundos de pantalla y audio y, cuando pulsas un atajo (o dices una frase), guarda un clip MP4. Sin cuentas, sin nube.

## Qué hace

- **Captura de pantalla completa** con la GPU NVIDIA (NVENC, H.264) y un buffer circular en RAM (unos 100 MB con la configuración por defecto).
- **Pistas de audio separadas** dentro del mismo MP4: todo el sistema, un micrófono concreto, una aplicación (`Discord.exe`, `Spotify.exe`...) o el juego en primer plano, que se detecta solo. Cada una con su dispositivo y su ganancia automática.
- **Guardado por atajo** (`F9` por defecto) o **por voz** («graba eso» u otra frase, reconocida sin conexión con Vosk).
- **Carpeta por juego**: los clips van a `Videos\Poro\<juego>\` o a `Videos\Poro\Desktop\`.
- **Aviso estilo Medal** al guardar (tarjeta arriba a la derecha y un sonido), que también sale en tus grabaciones.
- **Hub de clips** (`poro-hub.exe`): biblioteca con miniaturas ordenadas por juego, búsqueda, **favoritos** con su propia pestaña, y el reproductor/editor en la misma ventana (una línea por pista de audio con su volumen, silencio y solo; exporta una copia con los ajustes sin recodificar el vídeo; renombrar y eliminar a la papelera). La barra superior muestra si Poro está grabando y los atajos activos.
- Entrada **«Editar clip»** en el clic derecho de los `.mp4` (en Windows 11, bajo «Mostrar más opciones»).
- **Ajustes** con interfaz gráfica; todo se guarda en un único `config.toml`.

## Instalar

1. Descarga `Poro-Setup-X.Y.Z.exe` de la [última release](../../releases/latest).
2. Ejecútalo. No pide permisos de administrador; instala en `%LOCALAPPDATA%\Programs\Poro`.
3. Windows SmartScreen avisará de «editor desconocido» porque el instalador no está firmado: «Más información» → «Ejecutar de todas formas».
4. Abre Poro: se abre el hub y aparece un icono en la bandeja (clic izquierdo: hub; clic derecho: menú). En **Ajustes** añade tus pistas de audio y elige la carpeta de clips.

Para **actualizar**, ejecuta el instalador de la versión nueva: detecta la instalación anterior, lo indica claramente («ACTUALIZACIÓN 1.0.0 → 1.2.1») y conserva tu `config.toml`, tus pistas y tus clips (deja una copia en `config.anterior.toml`).

### Requisitos

- Windows 11 (probado en 24H2/25H2) y una **GPU NVIDIA** con NVENC.
- Un micrófono, si quieres el guardado por voz.

## Compilar

Rust estable (MSVC) y Python 3.

```powershell
cargo build --release -p clipmachine-app -p clipmachine-ui -p clipmachine-player
```

Para el instalador hacen falta, en `vendor\runtime\` (no está en el repositorio por tamaño):

- `libvosk.dll`, `libgcc_s_seh-1.dll`, `libstdc++-6.dll`, `libwinpthread-1.dll`: de [Vosk](https://github.com/alphacep/vosk-api/releases) para Windows x64.
- `model\`: el modelo [`vosk-model-small-es-0.42`](https://alphacephei.com/vosk/models) descomprimido.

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

Vosk y el modelo español se distribuyen con licencia Apache 2.0. Las DLL de MinGW (`libgcc`, `libstdc++`, `libwinpthread`) llevan sus propias licencias con excepción de runtime.
