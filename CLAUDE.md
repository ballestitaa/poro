# Poro: instrucciones para quien trabaje en este repositorio

Proyecto: grabador de clips local para Windows 11 (Rust). Antes de tocar nada, lee `ARCHITECTURE.md`, `DECISIONS.md` y `HANDOFF.md`. El README explica qué es y cómo se instala.

## Reglas de trabajo con el usuario

- Responde en español. Lo que se escribe en archivos (código, comentarios, documentación, commits, notas de la release) va en español normal, sin jerga abreviada.
- No mates procesos que no hayas lanzado tú: el usuario tiene su propio Poro / `clipmachine-tray.exe` abierto. Para desplegar con la app abierta, renombra el `.exe` en marcha a `.exe.old` (NTFS lo permite), compila y pide al usuario que reinicie desde el menú de la bandeja.
- Los comandos lentos (`cargo build`, tests) van en partes y con tiempo límite. Los archivos temporales, en el directorio de scratchpad de la sesión, no en el repositorio.
- Las capturas y clips del usuario muestran su pantalla personal: no comentes su contenido ni los subas al repositorio (`*.mp4` está ignorado).
- No subas nunca a Git: `target/`, `dist/`, `vendor/`, `payload.bin`, configuraciones personales (`config.toml`, `*.log`) ni claves.

## Comprobaciones antes de cada versión

```powershell
cargo clippy --release --workspace --all-targets   # sin avisos
cargo test --release --workspace                   # en verde
```

Si algún cambio no se ha podido probar (voz con una persona real, juego real, otro PC), dilo en `HANDOFF.md` y en las notas de la release.

## Publicar una versión nueva (hazlo siempre sin que te lo pidan paso a paso)

Cada vez que se despliega una versión nueva en la máquina del usuario, se publica también en GitHub:

1. Decide el número de versión (`MAYOR.MENOR.PARCHE`): parche para arreglos, menor para funciones nuevas.
2. Clippy y tests en verde; `HANDOFF.md` y `README.md` al día con lo que cambia.
3. Ejecuta `.\release.ps1 -Version X.Y.Z -Notes "<qué cambia, en español, con lo no verificado>"`. El script sube la versión del workspace (`Cargo.toml`), compila, empaqueta (`package.py`), genera `dist\Poro-Setup-X.Y.Z.exe`, hace commit y etiqueta `vX.Y.Z`, empuja y crea la release de GitHub con el instalador adjunto.
4. Despliega en la máquina del usuario: su Poro instalado vive en `%LOCALAPPDATA%\Programs\Poro` (renombra a `.old` los `.exe` en marcha de esa carpeta, copia los `poro*.exe` nuevos de `target\release` y, si cambió, `onnxruntime.dll`/`wakeword\`); no ejecutes el instalador sobre su Poro abierto sin avisarle, porque lo cierra. Pídele que reinicie Poro desde el menú de la bandeja.
5. Comprueba con `gh release view vX.Y.Z` que el instalador está adjunto, y dile al usuario el enlace.

Repositorio: el público `poro` de la cuenta de GitHub con la que está iniciada la sesión de `gh`. `vendor/runtime` (`onnxruntime.dll`) vive solo en la máquina del usuario; sin él no se puede empaquetar. Los modelos del detector de voz están en `wakeword/` y sí van al repositorio.

## Instalador (`crates/poro-setup`)

Instala por usuario en `%LOCALAPPDATA%\Programs\Poro`, registra la desinstalación en HKCU y, si ya hay una instalación, actualiza conservando `config.toml` (el instalador nunca lo incluye). Pruebas sin tocar el sistema: `poro-setup.exe --silent --test --dir <carpeta>` solo copia archivos. Una prueba con registro real debe limpiar después la clave `HKCU\...\Uninstall\Poro` y el acceso directo del menú Inicio.
