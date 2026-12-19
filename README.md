# AWM — Arch's Windows Mods

One small Rust program for Windows 10/11: no installer, no runtime. It lives in the tray as a
red star, and every part can be turned on or off in its Settings (right-click the star).
To put Windows back to normal in one go, right-click the star and pick **Turn AWM off** (or
switch off "AWM on" in Settings). The star turns grey and stays in the tray to turn it back on;
AWM remembers it was off across restarts, and every module's own setting is kept.

Download `awm.exe` from [Releases](../../releases) and run it.

## Modules

**Taskbar** — one per monitor, in place of the Windows ones (hidden while AWM runs).
- Any edge of any monitor. Drag the inner edge to resize (more rows of icons appear as it grows),
  drag an empty spot to move it, right-click an empty spot for its menu and "Customise taskbar".
- Pinned apps, open apps (white box for the active one, a line under the others), live window
  previews on hover, download progress on the app's underline, attention flashes.
- Tray icons mirrored from the real notification area.
- Quick settings: media controls, EZ Image, network and volume, in any order (drag them).
  Pull the network or volume icon away from the bar for the quick-settings panel.
- A big clock that fits the bar.

**Flick windows** — grab a window by its title bar, flick, let go:
- toward another monitor: it flies over and goes fullscreen there
- up: fullscreen; down: minimised

**Start** — the Windows key and the Start button open AWM's own Start: search, pinned apps, Store
apps, Steam and Epic games.

**EZ Image** — a scissors button on the taskbar.
- Click it to snip (click a window to take just that window, or drag out an area; Space moves the
  selection, edges snap to windows).
- Every image you copy is kept. Flick off the scissors (or right-click it) for the gallery:
  copy, edit, download, delete, pin, drag images into other apps.
- The editor: crop handles, pen, rectangle, line, pixelate, rotate, undo/redo, Save as new or
  Overwrite.

If AWM ever dies while the Windows taskbars are hidden, run `awm.exe --restore`.

## Build

Needs Rust and a MinGW-w64 gcc on PATH (e.g. `winget install BrechtSanders.WinLibs.POSIX.UCRT`).

```powershell
cargo build --release
```
Output: `target\x86_64-pc-windows-gnu\release\awm.exe`

Releases build themselves: push a tag like `v0.2.0` and GitHub Actions builds `awm.exe` and
publishes it on the Releases page (`.github/workflows/release.yml`).

## Config

`%APPDATA%\AWM\awm.ini` (`key = value`); any key can also be set with an env var `AWM_<KEY>`.
Debug log: set `AWM_LOG` to a file path.

`legacy/` holds the old AutoHotkey prototype.
