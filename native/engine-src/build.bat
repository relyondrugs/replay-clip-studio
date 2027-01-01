@echo off
rem Builds the recording engine into native\engine-src\out. Needs the Visual Studio 2022 Build Tools.
set "VS="
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
if not defined VS echo Visual Studio Build Tools not found& exit /b 1
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d "%~dp0"
if not exist out mkdir out
cd pads
rc /nologo /fo ..\out\pads.res pads.rc || exit /b 1
cd ..
cl /LD /EHsc /std:c++20 /O2 /W3 /nologo /Brepro /Foout\engine.obj abi-v2\dll_api_v2.cpp out\pads.res /Fe:out\replay_compositor_v2.dll /link /Brepro
