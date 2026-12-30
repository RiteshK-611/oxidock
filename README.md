<div align="center">

# oxidock

**A macOS-style magnifying dock that lives inside the Windows 11 taskbar. Written in Rust.**

![Windows 11](https://img.shields.io/badge/Windows_11-0078D4?logo=windows11&logoColor=white)
![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-B7410E?logo=rust&logoColor=white)
![Dependencies: 2](https://img.shields.io/badge/dependencies-2-success)
![Status: early](https://img.shields.io/badge/status-early-orange)

<img src="docs/demo.gif" alt="oxidock magnifying the taskbar icons as the cursor sweeps across, then opening a live preview of Task Manager" width="880">

</div>

oxidock replaces the app buttons on your taskbar with a dock that magnifies under the cursor, bounces on launch and shows live window previews. Everything else stays native: the tray, the clock, Start, Search, jump lists and your pinned apps. There's nothing new to configure. It reads the taskbar you already have and draws itself on top of it.

## Highlights

- **Smooth magnification.** Icons grow to 2× under the cursor and ease back over about three icons on either side, like the macOS dock.
- **It's your taskbar, just nicer.** Pinned apps and their order are read live from the real taskbar, in the same order as on the taskbar. Pin, unpin or reorder the way you always do.
- **Live window previews.** Hover a running app to see each of its windows, drawn live by Windows itself (DWM thumbnails, the same mechanism the taskbar uses). Each card fits its window's shape. Click a card to switch to that window, or use × to close it.
- **Native right-click menus.** Right-click opens the taskbar's own jump list for that app.
- **Taskbar behaviour you already know.** Click to open, focus or minimize. Click again to cycle through an app's windows. Running and focused indicators are drawn, and notification badges appear as a dot.
- **Gets out of the way.** It hides for full-screen apps and Task View, and follows an auto-hiding taskbar.
- **Matches your theme.** Light and dark taskbars are both supported, picked up from the taskbar's own colour.
- **Multi-monitor and per-monitor DPI aware.** Every taskbar gets its own dock, sharp at any scaling.
- **Crash-safe.** A tiny watcher process gives your taskbar back even if the dock is killed.
- **No GPU, no runtime.** Drawn on the CPU into a layered window, and only redrawn when something changes. Transparent pixels pass clicks through to whatever is underneath.

## By the numbers

Measured on Windows 11 (build 26300), 1920×1080, 8 logical CPUs, release build:

| | |
|---|---|
| Source | ~2,500 lines of Rust, tests included, in 5 files |
| Direct dependencies | 2 ([`egui`](https://github.com/emilk/egui) for shapes and text, [`windows`](https://github.com/microsoft/windows-rs) for Win32), plus [`embed-resource`](https://github.com/nabijaczleweli/rust-embed-resource) at build time for the icon |
| Executable | 4.5 MB, single `.exe`, no installer, no runtime |
| Memory | ~16 MB, plus ~3.4 MB for the watcher (Task Manager, private working set) |
| CPU at idle | 0 % in Task Manager; ~0.4–0.9 % of total CPU measured over 30 s (cursor polled every 50 ms, app list refreshed every 500 ms) |
| Magnification | 30 pt resting icons → 60 pt under the cursor |
| Preview delay | 350 ms hover to open, 300 ms grace to reach the cards |

## Getting started

### Download

Grab `oxidock.exe` from the [latest release](https://github.com/RiteshK-611/oxidock/releases/latest), put it in a folder it can stay in (for example `%LOCALAPPDATA%\Programs\oxidock`) and run it. There's nothing to install. The executable isn't code-signed yet, so Windows SmartScreen may warn you the first time: click **More info**, then **Run anyway**.

Requires Windows 11 with the taskbar at the bottom of the screen. A taskbar at the top or on a side is left as it is.

### Build from source

Needs a recent stable [Rust](https://rustup.rs) toolchain (developed with 1.100).

```powershell
git clone https://github.com/RiteshK-611/oxidock.git
cd oxidock
cargo build --release
.\target\release\oxidock.exe
```

### Using it

| Action | Result |
|---|---|
| Hover the taskbar | Icons magnify around the cursor |
| Click an app that isn't running | Launches it (the icon bounces) |
| Click a running app | Brings it to the front. If it's already in front, minimizes it (one window) or cycles through its windows (several) |
| Hover a running app | Live previews of its windows |
| Click a preview / its × | Switches to that window / closes it |
| Right-click an app | The taskbar's own jump list |
| Click oxidock's tray icon | oxidock's menu: **Start with Windows** and **Quit oxidock** |

Only one copy runs at a time. Starting it again while it's running does nothing.

oxidock's tray icon (a raised copper tile between two blue ones) starts out hidden behind the **^** arrow in the notification area, like every new tray icon in Windows 11. To keep it in view, drag it onto the taskbar, or turn on oxidock under Settings > Personalization > Taskbar > Other system tray icons.

### Start with Windows

Tick **Start with Windows** in oxidock's menu. It's added to your own startup apps, so no admin rights are needed, and you'll also find it under Task Manager › Startup apps. If you move `oxidock.exe` to another folder, the tick goes off: tick it again from the new location.

### Settings

Settings are optional. To change them, create `%APPDATA%\oxidock\settings.ini`, then quit and start oxidock again:

```ini
# Resting icon size in points (20 to 40)
icon_size = 30
# How much the icon under the cursor grows (1.0 to 2.5)
magnification = 2.0
# Hover time before window previews open, in milliseconds (0 to 2000)
preview_delay_ms = 350
```

### Update

Quit oxidock from its menu, replace `oxidock.exe` with the new one and start it again. If Start with Windows was on and the path didn't change, it stays on.

### Uninstall

1. Untick **Start with Windows** in oxidock's menu.
2. Choose **Quit oxidock**. Your normal taskbar comes back straight away.
3. Delete `oxidock.exe`, and the `oxidock` folders in `%APPDATA%` and `%LOCALAPPDATA%` if they exist.

That's all. The only file oxidock itself writes is a crash log, `%LOCALAPPDATA%\oxidock\crash.log`, and only if something goes wrong.

## How it works

1. **Reading the taskbar.** A background thread uses UI Automation to read every taskbar's buttons, pinned apps and badges every 500 ms. It resolves names and icons through the shell's `AppsFolder` and matches open windows to apps by their AppUserModelID (or their exe).
2. **Taking over the buttons.** The dock cuts a hole in the taskbar exactly where the app buttons are (a window region) and draws over it, painting a gradient that blends into the taskbar's own colours. The tray and clock outside the hole stay untouched. If the dock exits or is killed, the region is removed and the taskbar looks the way it did.
3. **Drawing.** egui turns the dock into triangles, which oxidock rasterizes on the CPU into a per-pixel-alpha layered window. No graphics driver is loaded, and frames that look the same as the last one aren't redrawn.
4. **Previews.** `DwmRegisterThumbnail` lets Windows compose a live picture of each window straight into the preview window. Each picture is cropped to the window's visible frame and fitted to its card.

```
src/
├── main.rs    dock layout, magnification, previews, input
├── apps.rs    background thread: pinned + running apps
├── win.rs     Win32 / UI Automation / DWM wrappers
├── settings.rs  the optional settings file
└── render.rs  egui → CPU rasterizer → layered window
```

## Known limitations

- Only tested on Windows 11 with a bottom taskbar, on one or two monitors.
- Badges show as a dot. The taskbar doesn't expose their count or image.
- Per-tab previews (Edge, Teams) aren't shown. You get one card per window.
- When an app's preview cards don't fit across the screen, they're shown as a list of titles instead.
- There's no settings UI. Use the [settings file](#settings).
- The executable isn't code-signed.

## Reporting issues

Found a bug or have an idea? [Open an issue](https://github.com/RiteshK-611/oxidock/issues/new). For bugs, please include:

- Your Windows version and build (`winver`)
- Display scaling and the number and arrangement of monitors
- Taskbar settings that differ from the default (auto-hide, alignment, small icons)
- What you did, what you expected, and what happened. A screenshot or short recording helps a lot.
- `%LOCALAPPDATA%\oxidock\crash.log`, if it exists

If your taskbar is ever left in a strange state, end `oxidock.exe` in Task Manager. The watcher restores it, and signing out and back in resets it completely.

## Contributing

Pull requests are welcome.

1. Fork the repo and create a branch from `main`.
2. Make your change and match the style of the surrounding code. Keep it small: oxidock aims to stay a few small files with two dependencies.
3. Run `cargo test` and `cargo build --release`, then try the dock on your own taskbar. Hovering, clicking, previews, right-click and quitting should all still work.
4. Open a pull request that describes what changed and why, with a screenshot or GIF for anything visual.

For larger changes, please open an issue first so we can agree on the approach.

### Releasing

Bump `version` in `Cargo.toml`, then push a matching tag (the workflow rejects a tag that doesn't match):

```powershell
git tag v0.3.0
git push origin v0.3.0
```

The [Release workflow](.github/workflows/release.yml) tests and builds the dock on Windows, then publishes a GitHub release with `oxidock.exe` and a zip.

## License

Licensed under the [Apache License 2.0](LICENSE).
