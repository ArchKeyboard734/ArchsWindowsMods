<div align="center">

<img src="res/awm.svg" alt="AWM logo" width="160">

# AWM

**Arch's Windows Mods**: a better taskbar, Start, window flicking and snipping for Windows 10 and 11.<br>
One small program. No installer, no runtime, nothing to set up.

[![Latest release](https://img.shields.io/github/v/release/ArchKeyboard734/ArchsWindowsMods?label=release&color=e31300)](../../releases/latest)
[![Windows 10 | 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4)](#get-started)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-b7410e)](#build-it-yourself)

### [⬇ Download awm.exe](../../releases/latest/download/awm.exe)

</div>

---

## Report a problem

First, [search the open issues](https://github.com/ArchKeyboard734/ArchsWindowsMods/issues?q=is%3Aissue%20is%3Aopen).
If someone has already reported the problem, add any new details there. Otherwise,
[open a new issue](https://github.com/ArchKeyboard734/ArchsWindowsMods/issues/new) with your AWM and Windows
versions, what you did, what you expected and what happened.

## What's in it

### 🧭 Taskbar

**Annoyed by how badly the Windows taskbar works on the side of your screen?** AWM's is made for it.
Put a bar on any edge of every monitor, one or two columns of icons wide, and pick what each screen
shows: your apps, tray icons, media controls, network, volume and a big clock. Hover an app for a live
preview of its windows, see downloads fill up right under the icon, and get a flash when an app wants
your attention.

<p align="center"><img src="res/readme/taskbar.png" width="680" alt="The same made-up apps on the left side of the screen: Windows 10's taskbar has one column of small icons and is full, AWM's has two columns of bigger icons and room to spare"></p>
<p align="center"><sub>The same apps on both. They are made up, and the Windows 10 taskbar is a drawing of one at its default width.</sub></p>

Want even more room for your apps? Make the quick settings small. **Small quick settings icons** in
Settings does all of them, or right-click just one on the bar and pick **Small icon** (for the scissors,
that button is in the gallery).

<p align="center"><img src="res/readme/small.png" width="680" alt="Two AWM taskbars with the same apps: with normal quick settings, and with small ones that fit in one row and leave room for 4 more apps"></p>

### 🚀 Start

**Know what you want, but not feeling like typing all of it?** Press the Windows key and type `btd6` for
Bloons TD 6, `tf2` for Team Fortress 2 or `gta 5` for Grand Theft Auto V. Typos are fine too: `spotofy`
still finds Spotify. Your programs, Store apps, and Steam and Epic games are all in one place, and
when several fit, the one you used last comes first.

<p align="center"><img src="res/readme/start.png" width="760" alt="AWM's Start with a list of apps, and next to it a search for claculater that finds Calculator"></p>

### 👋 Flick windows

**Ever wanted your windows to feel a bit more fluid?** Grab one by its title bar and throw it. Flick it
at another monitor and it flies over and goes fullscreen there. Flick it up for fullscreen, or down to
minimise it.

### ✂️ EZ Image

**Tired of having your screenshots, copied images and image editor in three different places?** Now they
are in one. Snip a window or an area, and it lands in the same gallery as the images you copy (GIFs,
SVGs and links to them too). Click one to crop it, draw on it, pixelate the private bits or rotate
it, then paste it or drag it straight into another app.

<p align="center"><img src="res/readme/editor.png" width="800" alt="The image editor: a picture being cropped, with a red ring and arrow drawn on it and a number plate pixelated"></p>

---

Everything moves smoothly: popups, menus and buttons slide and fade in and out, nothing just pops.
There's more on each part under [The modules](#the-modules).

## Get started

1. [Download `awm.exe`](../../releases/latest/download/awm.exe) and run it. Keep it anywhere you like.
2. AWM appears in the tray as its star. **Right-click the star** for Settings. Every module has its
   own switch there, with its options under it. Options grey out while their module is off; click
   one and the switch to turn on first flashes red.
3. That's it. AWM starts with Windows from then on (you can switch that off in Settings).
   Slow to appear when you sign in? Windows opens startup apps one by one: turn on **Start before
   other apps** in Settings to put AWM first.
   On its first run, AWM's taskbar starts with the apps you had pinned to the Windows taskbar.

**Back to normal in one click:** right-click the star and pick **Turn AWM off**. The Windows
taskbar comes back, and the star turns grey and stays in the tray so you can turn AWM on again.
AWM remembers each part's setting, and it doesn't start with Windows while it is off.

## The modules

<details open>
<summary><b>Taskbar</b></summary>

- Put it on any edge of any monitor. Drag its inner edge to resize it (more rows of icons appear
  as it grows), drag an empty spot to move it, and right-click an empty spot for its menu and
  **Customise taskbar**.
- Pinned apps and open apps: a white box for the active one, a line under the others. Live window
  previews on hover, download progress on the app's underline, and flashes when an app wants
  your attention (with its badge, like Discord's unread count).
- Click the icon of the app in front to minimise it, even if its window has no minimise button.
- Tray icons, including the ones Windows hides behind its arrow (in the bar's overflow popup).
  On Windows 11 AWM hosts the notification area itself and passes everything on to Windows.
- Quick settings: media controls, EZ Image, network and volume, in any order (drag them). Pull
  the network or volume icon away from the bar for the quick-settings panel.
  Right-click one for "Small icon" to make it as small as the tray icons (for the scissors that
  button is in the gallery), or make them all small in Settings.
- Hover an app that is playing something for previous, play/pause and next under its name.
- A big clock that fits the bar, whatever its size or orientation.
</details>

<details open>
<summary><b>Start</b></summary>

- The Windows key and the Start button open AWM's Start: search, pinned apps, Store apps, Steam
  and Epic games.
- When more than one app fits what you type, the one you used most lately comes first. The ones
  you use most are also at the top of the full list.
- Show only programs or only games with the buttons under the search box, or with Ctrl+Tab. If an
  app is in the wrong one, right-click it to move it.
- Type it any way you like: initials (`cs2`, `vscode`), words in any order, `gta 5` for Grand
  Theft Auto V, a program's file name (`regedit`), or with a typo.
- What you use is only kept on your PC, in `%APPDATA%\AWM\start.txt`. Right-click an app to have
  it forgotten.
- Sleep, Restart and Shut down at the bottom. Restart and Shut down need a second click, so a
  slip never ends your session.
- A Hibernate button can be added in Settings (it turns hibernation on in Windows if needed).
</details>

<details open>
<summary><b>Flick windows</b></summary>

Grab a window by its title bar, flick, and let go:
- toward another monitor: it flies over and goes fullscreen there
- up: fullscreen
- down: minimised
</details>

<details open>
<summary><b>EZ Image</b></summary>

- The scissors button on the taskbar snips: click a window to take just that window, or drag out
  an area (Space moves the selection, and edges snap to windows, AWM's own Settings and bars
  included). What you get is the screen as it was when you pressed the button, full-screen games too.
- Set a snip delay in the gallery (click or scroll on the clock) to open a menu first. It is used up
  by one snip, unless you turn on "Keep". Click the scissors again to stop the countdown.
- Every image you copy is kept. Flick off the scissors (or right-click it) for the gallery: click
  an image to edit it, or copy, download, delete, pin, or drag images into other apps.
- GIFs keep moving: copy one in your browser and AWM gets it from the website it is on, keeps it in
  the gallery and puts it on the clipboard as a file, so you can paste it in a chat or a folder
  without saving it first. It only does this for `https` addresses of a GIF (Settings turns it off).
- Copy a link to an image, a GIF, a video or a sound, and the file itself is ready to paste (where only
  text fits, you still paste the link). Images and GIFs go in the gallery too. AWM only opens `https`
  links that end like such a file, right after you copy one, without cookies, and up to 64 MB (256 MB for
  video and sound). Settings turns it off.
- SVGs work too, copied as a file or as a link: they become an ordinary picture of at least 1024 pixels.
- Settings can open every new snip in the editor right away.

The editor:
- Crop handles, pen, rectangle, line, eraser, pixelate, rotate and undo/redo. Your last tool, colour
  and sizes are remembered, and the size is shown in pixels (scroll on it to change it).
- Drawings are kept apart from the picture under them: the eraser takes away only what you drew,
  also when you open the image again later. Copies and downloads have the drawings in them.
- Spin the dial beside the picture to turn it to any angle (scroll on it for a degree at a time,
  hold Shift for steps of 15, click the angle for 0°).
- The rainbow swatch opens a colour picker (or type a code like `3583B9`), and the dropper under it
  takes a colour from the picture.
- Scroll to zoom in on what you point at (it moves to the middle), drag with the middle button (or
  Space) to move around, Ctrl+0 to fit the image again.
- The save button, or a click anywhere outside the editor, saves the edited image over the one in
  the gallery (and copies it). The X closes the editor without saving.
</details>

## Good to know

- Settings live in `%APPDATA%\AWM\awm.ini` (`key = value`). Any key can also be set with an
  environment variable `AWM_<KEY>`. For a debug log, set `AWM_LOG` to a file path (as administrator
  it is always `%APPDATA%\AWM\awm.log`).
- If you turn on "Run as administrator" in Settings, keep `awm.exe` in a folder that only
  administrators can change, such as `C:\Program Files\AWM`. Otherwise another program could swap
  it for something else.
- If AWM ever crashes, it puts the Windows taskbar back first. Should that stay hidden anyway, run
  `awm.exe --restore`.

## Build it yourself

You need Rust and a MinGW-w64 gcc on PATH (for example
`winget install BrechtSanders.WinLibs.POSIX.UCRT`).

```powershell
cargo build --release
```

The program is at `target\x86_64-pc-windows-gnu\release\awm.exe`.

To publish a release, set the version in `Cargo.toml`, `res/awm.rc` and `res/awm.manifest`, then
push a matching tag (for example `v0.3.0`); GitHub Actions builds `awm.exe` and publishes it. After
changing anything in `res/awm.rc` or the manifest, rebuild `res/awm-icon.o` (the command is in
`build.rs`). The logo is `res/awm.svg`;
`res/svgico.cs` turns it into the icon files. `legacy/` holds the old AutoHotkey prototype.
