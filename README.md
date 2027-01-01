<img src="packaging/logo.png" width="96" alt="Replay Clip Studio logo">

# Replay Clip Studio

A free, open source clipping app for Windows. It holds on to the last moments of your game, and saves them as a clip when you press a shortcut.

Website: https://replayclipstudio.pages.dev

## Get it

Download one of these:

- **[Replay Clip Studio Setup.exe](https://github.com/relyondrugs/replay-clip-studio/raw/downloads/Replay.Clip.Studio.Setup.exe)** installs it for you, with a Start menu entry. No administrator rights needed.
- **[Replay Clip Studio.exe](https://github.com/relyondrugs/replay-clip-studio/raw/downloads/Replay.Clip.Studio.exe)** is the same app as one file, with nothing to install.

From version 0.4.0 the app updates itself. When it starts, and every half hour, it asks GitHub for a new version, checks that it is signed by this project, and installs it when nothing is recording. Turn that off under Settings, Updates and help. To update by hand, choose Exit next to the clock, then run the new version. An update only replaces the app: your clips, scenes, sources and settings are never part of it and stay as they are. [What's new](CHANGELOG.md) lists every update.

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

- Instant replay from 15 seconds to 30 minutes, and long recordings, up to 60 fps
- Keeps the replay in a temporary file on your drive to use very little memory, or in memory if you prefer
- Starts with any game, or only the ones you choose, each with its own quality and length
- Clips that also get the next seconds, shortcuts for short and long clips, and saving with a controller
- Scenes and sources: games, windows, screens, cameras, pictures, text and web pages
- A virtual camera that shows your scene in Discord, Zoom or your browser, and settings for each camera: resolution, frame rate, format, exposure, focus and more
- A 3D controller for your clips that lights up with what you press: color each part, add your own pictures, or play a GIF on the touchpad
- A separate sound track for each device or program, with meters, levels and a noise filter for your microphone
- Switch scenes and add sources or sound devices while replay is on. A device added later is silent in the part of the clip from before it was added
- A sound when you clip: choose from five, or turn it off
- A small "Clip saved" sign over your game that never shows up in your clips
- A library with folders and favorites that also takes videos from other folders, joins clips and lets you drag them into a chat
- An editor with a trimmer per sound track, speed for each part, looks, and vertical or square clips with blurred sides
- Text, pictures, GIFs and music in the editor
- Move your camera and other sources, or take them out, after the clip is made (a switch in Settings, Replay)
- Runs in the tray with the window fully closed, to use less memory

## Beta

It has mostly been tested on one PC with an NVIDIA card. AMD was tested on the graphics of a Ryzen 7 7800X3D, not yet on a Radeon card. Intel encoding, cameras and more than one PC still need testing. If something goes wrong, open Settings, Updates and help, and press Report a problem. It makes a short report to paste into a [new issue](https://github.com/relyondrugs/replay-clip-studio/issues/new). Nothing is sent by itself. Crashes are noted in `%LOCALAPPDATA%\Replay Clip Studio Native\problems.txt`, only on your PC.

## Privacy

No accounts, no ads and no tracking. The app only contacts GitHub, to look for updates, and websites that you add as a source. [PRIVACY.txt](PRIVACY.txt) lists everything and how to turn it off.

## Code signing policy

The app is not signed yet. We are preparing to use free code signing provided by [SignPath.io](https://signpath.io), with a certificate by [SignPath Foundation](https://signpath.org).

- Authors, reviewers and approver: [relyondrugs](https://github.com/relyondrugs)
- The [full policy](https://replayclipstudio.pages.dev/code-signing.html) and [privacy page](https://replayclipstudio.pages.dev/privacy.html)

## Remove it

Installed: use Windows Settings, Apps. Your clips are kept.

The single exe: turn off "Start with Windows" in Settings, choose Exit next to the clock, then delete the exe and `%LOCALAPPDATA%\Replay Clip Studio Native`. Your clips stay in Videos.

## Build it

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## License

Replay Clip Studio is free software under the [GNU General Public License, version 3 or later](LICENSE). It comes without any warranty.

## Other people's work inside

The 3D controllers are changed versions of "Xbox Elite Controller" by Rusfort and "Playstation 5 Dualsense" by AHarmlessPotato, both CC BY 4.0 ([links and changes](native/engine-src/pads/CREDITS.txt)). This project is not connected to Microsoft or Sony.

The game logos are made from files by [Simple Icons](https://simpleicons.org) (CC0) and Wikimedia Commons, where they are marked as public domain ([list](assets/games/README.txt)). Game names and logos are trademarks of their owners and only show which game is meant. This project is not connected to any of them.

The download contains FFmpeg (GPL version 3, build from gyan.dev), the Barlow fonts (SIL Open Font License), Microsoft's WebView2 loader (BSD license) and Rust packages. The original clip sound was made for this project with ElevenLabs and the other four with [packaging/make_sounds.py](packaging/make_sounds.py). All are shared under the app's own license. The texts are in [packaging/licenses](packaging/licenses) and in the app under Settings, Updates and help, Licenses.
