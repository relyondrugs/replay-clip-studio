# Development

Needs Rust (MSVC toolchain), the Visual Studio 2022 Build Tools, and ffmpeg and ffprobe on PATH.

    cargo build --locked --release --features desktop-ui --example rust_desktop
    cargo test --locked --release --features desktop-ui --lib --example rust_desktop

A normal build keeps its settings and clips in `.native-dev` inside the checkout.

## The download

    .\packaging\build.ps1 -Tools <folder with ffmpeg.exe and ffprobe.exe>

This makes `target\dist\Replay Clip Studio.exe` and its SHA-256. `packaging/bundle.py` packs ffmpeg and ffprobe as one LZMA stream; `src/tools.rs` unpacks and checks them once per version. The recorder DLL is also inside and its hash is checked before every load. `packaging/app.rc` holds the icon and version; run `rc.exe -fo app.res app.rc` after changing it.

With [NSIS](https://nsis.sourceforge.io) installed it also makes `Replay Clip Studio Setup.exe` from `packaging/installer.nsi`.

## Every update

1. Raise the version in `Cargo.toml` and `packaging/app.rc`, then run `rc.exe`.
2. Add what changed to the top of `CHANGELOG.md`. The app shows that part under What's new.
3. Run the tests and `packaging\build.ps1`, then commit and push `main`.
4. Run `python packaging/publish.py`. It puts the files on the `downloads` branch and signs `latest.txt`, which every installed copy reads. This reaches everyone by itself, so try the build first.
5. Change the version in `site/index.html` and publish the website.

## Signed releases

`.github/workflows/build.yml` builds everything from this repository on GitHub: the recorder, the program and the installer. FFmpeg is downloaded from its publisher and checked against a fixed hash. Every push is built and tested without signing.

Set up once, after SignPath has accepted the project:

1. In SignPath, make the project `replay-clip-studio` with the signing policy `release-signing`, and two artifact configurations, `program` and `installer`, from `packaging/signpath/`. Link the GitHub repository as its trusted build system.
2. On GitHub, under Settings, Secrets and variables, Actions, add the secret `SIGNPATH_API_TOKEN` and the variable `SIGNPATH_ORGANIZATION_ID`.

For each release, instead of running `build.ps1` in step 3 above:

1. Under Actions, Build, press Run workflow and tick the sign box. Approve the two requests in SignPath, first the program, then the installer.
2. Download `signed-release` and put both files in `target\dist`.
3. Go on with step 4. `publish.py` signs the update information for the signed program, so it must be the last thing that touches the files.

The uninstaller inside the installer is not signed. When the first signed version is out, change the first paragraph of `site/code-signing.html` and the two notes in `README.md`.

## Automatic updates

`src/updater.rs` downloads with Windows' own curl, checks an ECDSA P-256 signature and SHA-256, swaps the program by renaming, and goes back to the old one if the new one does not start. It never restarts while replay, a recording or a save is on, or while replay waits for a game.

The private key is `~/.replay-clip-studio/update-key.pem` and must never be in this repository. Without it, existing copies can not be updated any more. A version that turns out to be bad is fixed by publishing a higher one; copies never go down.

To test, build with `--features desktop-ui,package,update-test`. `REPLAY_TEST_VERSION`, `REPLAY_TEST_PAGE`, `REPLAY_TEST_KEY` and `REPLAY_TEST_WAIT` then replace the real values. Never ship that build.

## How it fits together

The program runs twice. The first copy owns the tray, shortcuts and recorder and never opens a window. It starts the second with `--window`, and they talk over private pipes (`src/compositor_remote.rs`, `examples/support/window_link.rs`). Closing the window ends the second copy.

- `native/engine-src`: the recorder in C++ (Windows Graphics Capture, Direct3D 11, Media Foundation, WASAPI). `build.bat`, then `python install.py`, which updates the pinned hash. `camera` in it is the virtual camera, a DirectShow source with its own `build.bat`; run that one first.
- `crates/checked-engine`: loads the recorder. `src/compositor_runtime.rs`: its worker.
- `examples/rust_desktop.rs` and `examples/support/`: the app. `page_*.rs` are the pages, `live_studio.rs` scenes and sources, `games.rs` the chosen game and keeping replay on.
- `src/game_finder.rs`: the game list and which programs belong to it. Add a game there.
- `crates/desktop-shell`: tray, Recycle Bin, pickers, startup. `crates/browser-overlay`: web pages (WebView2, loaded only when used).

## Rules

- Never start a camera, microphone or screen by itself, and never replace a chosen source with another one.
- Never lower quality or use the processor for encoding without saying so.
- A minimised, resized or restarted game must not end replay.
- No constant redrawing while idle, hidden or covered by a game.

## Testing the window

Build with `--features desktop-ui,ui-script`: input then comes from standard input or `REPLAY_SCRIPT_PORT`, the real mouse is ignored and the window opens without taking focus. `--capture <folder> ReplayGuiFixture-<name>` limits it to one generated window. Never ship that build.

## Checking the layout

Builds with `ui-script` can check themselves for overlaps. `REPLAY_STUDIO_FAKE_SOUND=6` adds
made-up sound devices with moving levels, and `REPLAY_STUDIO_LAYOUT=<file>` lists every text or
control that covers another one in the current picture. An empty file means nothing overlaps.

`examples/memory_check.rs` prints replay memory every two seconds without opening a screen, camera or sound. Its first lines explain the sources. Use it to check that memory falls again after a busy picture.

Sound devices are opened only by replay, recording or the "Check sound" button, never at start.

## Website

`site/` is the whole website: plain HTML, CSS and JavaScript with no build step and nothing loaded from other sites. To see it, run `python -m http.server 8123 --bind 127.0.0.1 --directory site` and open `http://localhost:8123`. The app on the page is a demo written in HTML, so update it when the real capture screen changes. In `site/media/`, the snow race (`sled.mp4`) and its three sound tracks were generated with AI. The other videos are Fortnite gameplay, cropped and blurred to hide player names, with the sound removed. Keep the Epic Games notice in the footer while they are used. It is hosted on Cloudflare Pages at https://replayclipstudio.pages.dev. To publish a change, zip the contents of `site/` and upload it as a new deployment. The Download buttons use the `downloads` branch, which `packaging/publish.py` fills.
