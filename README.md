# Replay Clip Studio

A free, open source clipping app for Windows. It keeps the last seconds of your game in memory, and saves them as a clip when you press a shortcut.

## Get it

Download `Replay Clip Studio.exe` from the Releases page and open it. It is one file, with nothing to install.

- Needs 64-bit Windows 10 or 11 and a graphics card that can encode video (NVIDIA, AMD or Intel).
- The app is not signed yet, so Windows may say it protected your PC. Only continue (More info, then Run anyway) if you downloaded it from this project.
- On its first start it unpacks its video tools (about 460 MB) to `%LOCALAPPDATA%\Replay Clip Studio Native\app`.

## Clip a game

1. Choose your game at the top left. If it is not open yet, the app waits for it.
2. Under Sound, press + to add your game sound or microphone. The headphones button shows their levels without recording.
3. Turn on Replay buffer.
4. Press Ctrl+Shift+F9, or Save clip.

Nothing is recorded until you turn on replay or press Record, or choose "Turn on when my game opens". Clips stay on your PC, in `Videos\Replay Clip Studio`.

## What it does

- Instant replay (15, 30 or 60 seconds) and long recordings, up to 60 fps
- Scenes and sources: games, windows, screens, cameras, pictures, text and web pages
- A separate sound track for each device, with meters and levels
- Switch scenes and add sources or sound devices while replay is on. A device added later is silent in the part of the clip from before it was added
- A clip-saved sound, made with ElevenLabs
- A library with folders and favorites, and an editor with a trimmer per sound track
- Runs in the tray with the window fully closed, to use less memory

## Early version

It has mostly been tested on one PC with an NVIDIA card. AMD and Intel encoding, cameras and more than one PC still need testing. Please open an issue with what you see.

## Remove it

Turn off "Start with Windows" in Settings, choose Exit next to the clock, then delete the exe and `%LOCALAPPDATA%\Replay Clip Studio Native`. Your clips stay in Videos.

## Build it

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Other people's work inside

The download contains FFmpeg (GPL version 3, build from gyan.dev), the Barlow fonts (SIL Open Font License) and Rust packages. The texts are in [packaging/licenses](packaging/licenses) and in the app under Settings, General, Licenses.
