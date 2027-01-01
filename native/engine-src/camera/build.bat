@echo off
rem Builds the virtual camera into native\engine-src\out. Needs the Visual Studio 2022 Build Tools.
set "VS="
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
if not defined VS echo Visual Studio Build Tools not found& exit /b 1
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d "%~dp0"
if not exist ..\out mkdir ..\out
cl /LD /MT /EHsc /std:c++20 /O1 /W3 /nologo /Brepro /Fo..\out\camera.obj camera.cpp /Fe:..\out\replay_camera.dll /link /Brepro /DEF:camera.def
