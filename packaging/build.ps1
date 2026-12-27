# Builds "Replay Clip Studio.exe", one file with the recorder, ffmpeg and ffprobe inside,
# and its installer.
#   .\packaging\build.ps1 -Tools <folder with ffmpeg.exe and ffprobe.exe>
# -Tools is only needed the first time, or for a new ffmpeg.
#   .\packaging\build.ps1 -InstallerOnly
# makes the installer again around the program in target\dist, after that was signed.
param([string]$Tools, [switch]$InstallerOnly)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
$out = 'target\dist\Replay Clip Studio.exe'
if (!$InstallerOnly) {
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
Copy-Item target\package\release\examples\rust_desktop.exe $out -Force
}
# The installer, when NSIS is on this PC.
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$setup = 'target\dist\Replay Clip Studio Setup.exe'
$nsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
Remove-Item $setup -ErrorAction SilentlyContinue
if (Test-Path $nsis) {
    & $nsis /V2 "/DVERSION=$version" packaging\installer.nsi
    if ($LASTEXITCODE) { throw 'Installer failed' }
} else { Write-Warning 'NSIS is not installed, so no installer was made' }
$files = Get-Item $out, $setup -ErrorAction SilentlyContinue
$files | ForEach-Object { (Get-FileHash $_ -Algorithm SHA256).Hash.ToLower() + '  ' + $_.Name } |
    Out-File target\dist\SHA256.txt -Encoding ascii
$files | Select-Object Name, Length
Get-Content target\dist\SHA256.txt
