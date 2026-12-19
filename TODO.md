# AWM to-do

The working list, so it survives interruptions. Done items move to the bottom.

## Now

- [ ] Bar resize vs window resize: a window's edge next to a bar must never be resizable
      (AWM takes the resize over). Still slips through sometimes: AWM now logs each takeover
      attempt ("sizing:" lines in the log) to find out why.
- [ ] Windows against a bar follow its inner edge when the bar's width changes (written,
      needs checking)
- [ ] Tray icon menu: use AWM's own styled menu (not the Windows one) and keep it in step
      with Settings (Start with Windows, taskbars per screen, ...)
- [ ] GitHub language bar shows AutoHotkey and C#: mark helper files so it shows Rust only
- [ ] Taskbar volume menu: choose the audio output device
- [ ] Taskbar network menu: Wi-Fi on/off (also while on Ethernet) and a list of nearby
      networks to connect to
- [ ] USB drives: show when one is plugged in, and eject it from the taskbar
- [ ] "Run AWM as administrator" option (off by default), so admin windows like Task
      Manager can be flicked, minimised and restored from the taskbar

## Ideas

- [ ] Music visualiser module (EZ Viz): loopback audio, FFT, beat detection, full-screen
      scenes coloured from the album cover
- [ ] Beat strip / edge glow in the bar, snow on the bar in winter, a bar pet

## Done

- [x] Settings: two columns; "Where the taskbars are" per screen (brings hidden bars back)
- [x] Settings window can be dragged again
- [x] Store-app icons: unplated logos, normal size while loading, icons for their windows
- [x] Letter placeholder stays small on wide bars
- [x] Windows taskbar no longer flashes into view
