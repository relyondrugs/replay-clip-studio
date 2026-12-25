@echo off
rem Builds the recording engine into native\engine-src\out. Needs the Visual Studio 2022 Build Tools.
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d "%~dp0"
if not exist out mkdir out
cl /LD /EHsc /std:c++20 /O2 /W3 /nologo /Brepro /Foout\engine.obj abi-v2\dll_api_v2.cpp /Fe:out\replay_compositor_v2.dll /link /Brepro
