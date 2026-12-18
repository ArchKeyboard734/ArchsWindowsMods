# AWM to-do

## Modules

### EZ Image (the image module)

Code: `src/ezimage.rs` (store, clipboard), `src/ezsnip.rs` (snip), `src/ezgallery.rs` (gallery,
full-size view) and `src/ezedit.rs` (editor).

**Button**
- [x] A scissors button on the taskbar, in its own quick-settings row (can be dragged to any
  place among the quick settings).
- [x] Its own row ("EZ Image") in the bar's "Customise taskbar" submenu.
- [x] Module toggle in AWM Settings.

**Recent images**
- [x] Every copied image is kept: image data, and copied image files too (setting `ez_files`).
- [x] At most 128 images (`ez_max`); when full, the oldest goes.
- [x] Auto-delete off by default (`ez_expire_min = 0`); when set, counted from the last edit.
  Snips expire too. Pinned images never do.
- [x] The same image copied twice is kept once (it moves to the front).
- [x] Content that apps mark as private (password managers) is skipped.
- [x] Stored as PNGs in %APPDATA%\AWM\ezimage, so they survive a restart.
- [x] Pin an image (pin button at the top of each tile; pinned ones show a badge).
- [x] Pause recording (header button, and in Settings).

**Snip**
- [x] Clicking the scissors captures all monitors at that instant; drag out the part you want.
- [x] Magnifier at the cursor, size label, clicking a window snips just that window (the
  highlight glides from window to window), Esc / right-click cancels.
- [x] Can snip the taskbars (AWM's hidden tooltips no longer get picked instead).
- [x] The snip is copied to the clipboard and lands in the gallery. No editor opens.
- [x] Hold Space while dragging to move the selection.
- [x] Edges snap to windows while dragging.
- [x] Lighter: the dim layer, ring, label and magnifier are separate windows; moving the
  selection only changes window regions, nothing full-screen is repainted. Builds are optimised.

**Gallery**
- [x] Opened by flicking off the scissors (or right-clicking it); flies out from the bar.
- [x] A grid of the recent images, newest first, scrolls with the wheel. Snip, pause and clear
  buttons in the header.
- [x] Hover buttons: copy, edit, download, delete (to the Recycle Bin), pin. A used button shows
  a tick.
- [x] Clicking an image opens it full size (unfolds from its tile; click or Esc closes).
  Clicking out of it closes the gallery too.
- [x] Drag images out of the grid into other apps.
- [x] Clear all (two clicks; pinned images stay).
- [ ] Not seen yet by me: check the look with real images (captures skip it on purpose).

**Editor**
- [x] Opens from the gallery's edit button.
- [x] Crop handles on the picture's edges from the start; the crop is applied only when copying
  or saving, so it can be undone and adjusted.
- [x] Pen, rectangle, line, pixelate; 6 square swatches; a size slider; rotate.
- [x] Shift keeps lines to 8 directions (and boxes square).
- [x] Undo: Ctrl+Z. Redo: Ctrl+Shift+Z and Ctrl+Y. Copy: Ctrl+C. Overwrite: Ctrl+S.
- [x] "Save as new" (into Pictures\AWM and the gallery) and "Overwrite".
- [x] Closing with unsaved edits needs a second click.

**Settings**
- [x] An "EZ IMAGE" section in AWM Settings: keep copied image files, delete after 60 minutes,
  pause. (`ez_max` is still ini-only.)

## Taskbar

- [x] Quick settings (media, EZ Image, network, volume) can be dragged into any order (saved as
  `qs_order`).
- [ ] Tray, network/volume and clock could slide instead of jumping when toggled in
  "Customise taskbar".
- Maybe: volume mixer.

## Module ideas (not chosen yet)

- Alt+Tab switcher
- Tiling / snap zones
- Workspaces (virtual desktops)
- Mouse gestures
- Notification centre
- Desktop widgets
- Hotkeys and key remaps
