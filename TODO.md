# AWM to-do

The working list, so it survives interruptions. Done items move to the bottom.

## Now

- [ ] Bar resize vs window resize: a window's edge next to a bar must never be resizable
      (AWM takes the resize over). Still slips through sometimes: AWM now logs each takeover
      attempt ("sizing:" lines in the log) to find out why.
- [ ] Windows against a bar follow its inner edge when the bar's width changes (written,
      needs checking)
- [ ] Check with a real USB drive: the bar button shows up, Eject works, the message when a
      program still uses the drive
- [ ] Check "Run as administrator": the UAC prompt, the hand-over, start at sign-in through
      the task, and Task Manager can be minimised and restored
- [ ] Push the local commits to GitHub (needs a GitHub sign-in on this PC)

## Ideas

- [ ] Music visualiser module (EZ Viz): loopback audio, FFT, beat detection, full-screen
      scenes coloured from the album cover
- [ ] Beat strip / edge glow in the bar, snow on the bar in winter, a bar pet

## Done

- [x] "Run as administrator" in Settings (General): relaunches through UAC; starts at sign-in
      through an elevated scheduled task in place of the Run entry
- [x] USB drives: a bar button while one is plugged in; eject (like Safely Remove) and open
- [x] Network menu: Wi-Fi switch on its own row, nearby networks, click to join or leave
- [x] Volume menu: output device dropdown above the slider; plain round slider knob
- [x] Tray icon menu: AWM's own styled menu, in step with Settings
- [x] GitHub language bar: helper files marked as vendored (Rust only once pushed)
- [x] Settings: two columns; "Where the taskbars are" per screen (brings hidden bars back)
- [x] Settings window can be dragged again
- [x] Store-app icons: unplated logos, normal size while loading, icons for their windows
- [x] Letter placeholder stays small on wide bars
- [x] Windows taskbar no longer flashes into view
