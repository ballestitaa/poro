<#
Publica una versión nueva de Poro: sube la versión, compila, empaqueta el instalador,
hace commit + etiqueta + push y crea la release de GitHub con el instalador adjunto.

Uso:  .\release.ps1 -Version 1.2.2 -Notes "Qué cambia en esta versión"
Antes: cargo clippy y los tests en verde, y HANDOFF.md al día (lo hace quien publica).
#>
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Notes
)
# Los programas nativos escriben progreso por stderr: se vigila su código de salida, no el flujo.
$ErrorActionPreference = 'Continue'
function Check($what) { if ($LASTEXITCODE) { throw "$what falló" } }
Set-Location $PSScriptRoot
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Versión no válida: $Version (usa 1.2.3)" }
if (-not (Test-Path vendor\runtime\libvosk.dll)) { throw "Falta vendor\runtime (DLLs de Vosk y modelo): mira el README" }

# 1. Versión del workspace (única línea `version = "..."` de [workspace.package]).
$toml = Get-Content Cargo.toml -Raw
$toml = [regex]::Replace($toml, '(?m)^version = "[^"]*"', "version = `"$Version`"", 1)
Set-Content Cargo.toml $toml -NoNewline -Encoding utf8

# 2. Compilar y empaquetar.
cargo build --release -p clipmachine-app -p clipmachine-ui -p clipmachine-player
Check "cargo build"
python package.py
Check "package.py"
cargo build --release -p poro-setup
Check "cargo build poro-setup"
New-Item -ItemType Directory -Force dist | Out-Null
$asset = "dist\Poro-Setup-$Version.exe"
Copy-Item target\release\poro-setup.exe $asset -Force
Copy-Item target\release\poro-setup.exe dist\Poro-Setup.exe -Force

# 3. Git: commit, etiqueta y push.
git add -A
git commit -m "Poro $Version" -m $Notes
Check "git commit"
git tag "v$Version"
Check "git tag"
git push origin HEAD
Check "git push"
git push origin "v$Version"
Check "git push de la etiqueta"

# 4. Release con el instalador.
gh release create "v$Version" $asset --title "Poro $Version" --notes $Notes
Check "gh release create"
Write-Host "Release v$Version publicada."
