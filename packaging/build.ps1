# Builds "Replay Clip Studio.exe": one file with the recorder, ffmpeg and ffprobe inside.
#   .\packaging\build.ps1 -Tools <folder with ffmpeg.exe and ffprobe.exe>
# -Tools is only needed the first time, or for a new ffmpeg.
param([string]$Tools)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
if ($Tools) { python packaging\bundle.py $Tools; if ($LASTEXITCODE) { throw 'Packing failed' } }
if (!(Test-Path target\bundle\tools.bin)) { throw 'Run once with -Tools <folder>' }
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
# No Visual C++ runtime needed, and no folder names of this PC inside the program.
# (Separated by character 31, because folder names can contain spaces.)
$flags = '-C', 'target-feature=+crt-static', "--remap-path-prefix=$root=app", "--remap-path-prefix=$cargoHome=cargo"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
$ErrorActionPreference = 'Continue' # Cargo reports progress as error output
& "$cargoHome\bin\cargo.exe" build --locked --release --target-dir target\package --features desktop-ui,package --example rust_desktop
if ($LASTEXITCODE) { throw 'Build failed' }
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force target\dist | Out-Null
$out = 'target\dist\Replay Clip Studio.exe'
Copy-Item target\package\release\examples\rust_desktop.exe $out -Force
$hash = (Get-FileHash $out -Algorithm SHA256).Hash.ToLower()
"$hash  Replay Clip Studio.exe" | Out-File target\dist\SHA256.txt -Encoding ascii
Get-Item $out | Select-Object Name, Length
$hash
