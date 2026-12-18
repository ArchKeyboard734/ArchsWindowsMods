#Requires AutoHotkey v2.0
#SingleInstance Force
Persistent

; ============================================================================
;  FlickWindows - flick a window and it knows what you meant.
;
;  Drag any window by its title bar and flick it toward another monitor: the
;  window whips over there and goes fullscreen.
;  Flick it upward: it flies up, bumps the top of the screen and goes fullscreen.
;  Flick it downward: it flies down, bumps the bottom and minimizes.
;  Slower drags are just normal drags. Click a flying window to cancel the move.
;
;  Ctrl+Alt+F  -> turn flicking on/off          (tray icon -> Exit to quit)
; ============================================================================

; ------------------------------- TUNING -------------------------------------
SMART_MIN_SPEED     := 1500   ; px/s at release. Slower than this = a normal drop
FLY_GAIN            := 1.4    ; flight speed = your flick speed x this (1 = same speed as the flick)
FLY_MIN_SPEED       := 3000   ; px/s. Flights are never slower than this
FLY_MAX_SPEED       := 14000  ; px/s. ...or faster than this
FULLSCREEN_SCALE    := true   ; grow smoothly to fullscreen while flying (false = snap at the end)
SCALE_MIN_MS        := 150    ; a growing flight never takes less than this...
SCALE_MAX_MS        := 260    ; ...or more than this
SMART_CONE_COS      := 0.5    ; 0.5 = flick must be within 60 degrees of the monitor / "up"
SMART_UP_FULLSCREEN := true   ; flick up (with no monitor above) = fly up, bump the top, fullscreen
SMART_DOWN_MINIMIZE := true   ; flick down (with no monitor below) = fly down, bump the bottom, minimize
MAX_SPEED           := 9000   ; px/s cap on the measured flick
VEL_WINDOW_MS       := 90     ; how much mouse history decides the flick speed
VSYNC_PACING        := true   ; lock animation frames to the display refresh
; ----------------------------------------------------------------------------

CoordMode "Mouse", "Screen"
DllCall("SetProcessDpiAwarenessContext", "ptr", -4)   ; per-monitor DPI v2: real pixels
DllCall("winmm\timeBeginPeriod", "uint", 1)
OnExit((*) => DllCall("winmm\timeEndPeriod", "uint", 1))

QPF := 0
DllCall("QueryPerformanceFrequency", "int64*", &QPF)

Drag := ""        ; title-bar drag currently being tracked
Flights := Map()  ; hwnd -> window currently flying to its target monitor
SkipClasses := Map("Progman", 1, "WorkerW", 1, "Shell_TrayWnd", 1, "Shell_SecondaryTrayWnd", 1)

A_IconTip := "Flick Windows  (Ctrl+Alt+F toggles)"
TrayTip("Drag a window by its title bar and flick it toward another monitor, or up.", "Flick Windows is running")

#SuspendExempt
^!f:: {
    Suspend(-1)
    TrayTip(A_IsSuspended ? "Flicking is OFF" : "Flicking is ON", "Flick Windows")
}
#SuspendExempt False

~LButton:: OnPress()

; ---------------------------------------------------------------------------
QpcMs() {
    static c := 0
    DllCall("QueryPerformanceCounter", "int64*", &c)
    return c * 1000.0 / QPF
}

EnsureTimer() {
    SetTimer(Tick, 10)
}

OnPress() {
    global Drag
    Critical
    MouseGetPos(&mx, &my, &hwnd)
    if !hwnd
        return
    if Flights.Has(hwnd)
        Flights.Delete(hwnd)                      ; click a flying window to cancel the move
    if SkipClasses.Has(WinGetClass("ahk_id " hwnd)) || !IsCaption(hwnd, mx, my)
        return
    rc := GetRects(hwnd)
    Drag := {hwnd: hwnd, sx: mx, sy: my, ox: rc.x, oy: rc.y, moved: false, samples: [[QpcMs(), mx, my]]}
    EnsureTimer()
}

IsCaption(hwnd, x, y) {
    lParam := ((y & 0xFFFF) << 16) | (x & 0xFFFF)
    res := 0
    ok := DllCall("SendMessageTimeoutW", "ptr", hwnd, "uint", 0x84, "ptr", 0, "ptr", lParam
        , "uint", 2, "uint", 50, "ptr*", &res, "ptr")
    return ok && res = 2                          ; 2 = HTCAPTION
}

Tick() {
    Critical
    if VSYNC_PACING && Flights.Count
        DllCall("dwmapi\DwmFlush")
    now := QpcMs()
    if IsObject(Drag)
        TrackDrag(now)
    if Flights.Count
        StepFlights(now)
    if !IsObject(Drag) && !Flights.Count
        SetTimer(Tick, 0)
}

TrackDrag(now) {
    global Drag
    d := Drag
    if !WinExist("ahk_id " d.hwnd) {
        Drag := ""
        return
    }
    MouseGetPos(&mx, &my)
    d.samples.Push([now, mx, my])
    while d.samples.Length > 2 && now - d.samples[1][1] > 250
        d.samples.RemoveAt(1)
    if Abs(mx - d.sx) + Abs(my - d.sy) > 8
        d.moved := true
    if GetKeyState("LButton")
        return
    Drag := ""
    if d.moved
        TryFlick(d, now)
}

; Decide on release whether this drag was a flick, and what it was meant to do.
TryFlick(d, now) {
    hwnd := d.hwnd
    last := d.samples[d.samples.Length]
    first := last
    for s in d.samples {
        if now - s[1] <= VEL_WINDOW_MS {
            first := s
            break
        }
    }
    dt := (last[1] - first[1]) / 1000
    if dt < 0.02
        return
    vx := (last[2] - first[2]) / dt
    vy := (last[3] - first[3]) / dt
    sp := Sqrt(vx * vx + vy * vy)
    if sp < SMART_MIN_SPEED
        return
    if sp > MAX_SPEED {
        k := MAX_SPEED / sp
        vx *= k
        vy *= k
        sp := MAX_SPEED
    }
    rc := GetRects(hwnd)
    if Abs(rc.x - d.ox) + Abs(rc.y - d.oy) < 12   ; the window never really moved
        return
    m0 := BestMonitor(rc.vl, rc.vt, rc.w, rc.h)
    m1 := PickTargetMonitor(m0, vx, vy)
    kind := "move"                                ; fly to another monitor, then fullscreen
    if !m1 {
        if SMART_UP_FULLSCREEN && -vy / sp >= SMART_CONE_COS {
            kind := "bump"                        ; fly up, hit the top edge, fullscreen
            m1 := m0
        } else if SMART_DOWN_MINIMIZE && vy / sp >= SMART_CONE_COS {
            kind := "bumpdown"                    ; fly down, hit the bottom edge, minimize
            m1 := m0
        } else {
            return                                ; a fast drag, but not pointing anywhere
        }
    }
    Flights[hwnd] := {hwnd: hwnd, kind: kind, target: m1, speed: sp, mode: "wait", startAt: now + 25
        , w0: rc.w, h0: rc.h}
    EnsureTimer()
}

StepFlights(now) {
    done := []
    for hwnd, g in Flights {
        if !WinExist("ahk_id " hwnd) {
            done.Push(hwnd)
            continue
        }
        if g.mode = "wait" {
            if now < g.startAt
                continue
            ; the system may have snapped/maximized it on release: leave it alone then
            if WinGetMinMax("ahk_id " hwnd) != 0 {
                done.Push(hwnd)
                continue
            }
            rc := GetRects(hwnd)
            if rc.w != g.w0 || rc.h != g.h0 {
                done.Push(hwnd)
                continue
            }
            MonitorGetWorkArea(g.target, &wl, &wt, &wr, &wb)
            g.il := rc.il
            g.it := rc.it
            g.vw := rc.w
            g.vh := rc.h
            g.sx := rc.x
            g.sy := rc.y
            g.sw := rc.ww                         ; starting size of the whole window rect
            g.sh := rc.wh
            g.ww := rc.ww                         ; size to restore to later
            g.wh := rc.wh
            if g.kind = "bump" {
                ; straight up until the top of the window hits the top of the screen
                g.tx := ClampSpan(rc.vl, rc.w, wl, wr) - rc.il
                g.ty := wt - rc.it
            } else if g.kind = "bumpdown" {
                ; straight down until the bottom of the window hits the bottom of the screen
                g.tx := ClampSpan(rc.vl, rc.w, wl, wr) - rc.il
                g.ty := ClampSpan(wb - rc.h, rc.h, wt, wb) - rc.it
            } else {
                g.tx := ClampSpan((wl + wr - rc.w) / 2, rc.w, wl, wr) - rc.il
                g.ty := ClampSpan((wt + wb - rc.h) / 2, rc.h, wt, wb) - rc.it
            }
            g.tw := rc.ww
            g.th := rc.wh
            g.canMax := (WinGetStyle("ahk_id " hwnd) & 0x10000) != 0     ; WS_MAXIMIZEBOX
            g.scale := FULLSCREEN_SCALE && g.canMax && g.kind != "bumpdown"
            ; where "un-fullscreen" will bring it back to: the flick's destination (original size)
            g.rx := g.kind = "bump" ? rc.x : g.tx
            g.ry := g.kind = "bump" ? rc.y : g.ty
            if g.scale {
                ; grow to exactly fill the work area (the window rect also covers the invisible borders)
                g.tx := wl - rc.il
                g.ty := wt - rc.it
                g.tw := (wr - wl) + (rc.ww - rc.w)
                g.th := (wb - wt) + (rc.wh - rc.h)
            }
            ; carry the flick's momentum: fly at (flick speed x gain), never crawling, never absurd
            dist := Max(Sqrt((g.tx - g.sx) ** 2 + (g.ty - g.sy) ** 2), Abs(g.tw - g.sw), Abs(g.th - g.sh))
            v := Min(Max(g.speed * FLY_GAIN, FLY_MIN_SPEED), FLY_MAX_SPEED)
            g.ms := Max(dist / v * 1000, 40)
            if g.scale                            ; give the grow time to be seen, but keep it snappy
                g.ms := Min(Max(g.ms, SCALE_MIN_MS), SCALE_MAX_MS)
            g.t0 := now
            g.mode := "fly"
            continue
        }

        t := Min((now - g.t0) / g.ms, 1)
        ; starts at the flick's speed and eases into the landing; the downward flick stays
        ; constant-speed so it hits the bottom edge at full speed
        p := g.kind = "bumpdown" ? t : 1 - (1 - t) ** 2
        x := g.sx + (g.tx - g.sx) * p
        y := g.sy + (g.ty - g.sy) * p
        if g.scale
            MoveSize(hwnd, x, y, g.sw + (g.tw - g.sw) * p, g.sh + (g.th - g.sh) * p)
        else
            MoveTo(hwnd, x, y)
        if t >= 1 {
            if g.kind = "bumpdown"
                MinimizeKeepSpot(hwnd, g)
            else if g.scale
                MaximizeKeepSpot(hwnd, g)         ; already full size: this just locks in "maximized"
            else if g.canMax
                WinMaximize("ahk_id " hwnd)
            done.Push(hwnd)
        }
    }
    for hwnd in done
        Flights.Delete(hwnd)
}

; The other monitor the flick is pointing at (0 if none is within the cone).
PickTargetMonitor(m0, vx, vy) {
    MonitorGet(m0, &l, &t, &r, &b)
    cx := (l + r) / 2
    cy := (t + b) / 2
    sp := Sqrt(vx * vx + vy * vy)
    ux := vx / sp
    uy := vy / sp
    best := 0
    bestCos := SMART_CONE_COS
    loop MonitorGetCount() {
        if A_Index = m0
            continue
        MonitorGet(A_Index, &ml, &mt, &mr, &mb)
        dx := (ml + mr) / 2 - cx
        dy := (mt + mb) / 2 - cy
        dist := Sqrt(dx * dx + dy * dy)
        if dist = 0
            continue
        cosA := (dx * ux + dy * uy) / dist
        if cosA >= bestCos {
            best := A_Index
            bestCos := cosA
        }
    }
    return best
}

; Minimize a window that has been flown to the bottom edge, but remember its ORIGINAL
; spot as the restore position, so it doesn't come back from the taskbar at the bottom.
MinimizeKeepSpot(hwnd, g) {
    DllCall("SetWindowPos", "ptr", hwnd, "ptr", 0, "int", Round(g.tx), "int", Round(g.ty)
        , "int", 0, "int", 0, "uint", 0x15)       ; synchronous move to the final spot
    wp := Buffer(44, 0)
    NumPut("uint", 44, wp, 0)
    if !DllCall("GetWindowPlacement", "ptr", hwnd, "ptr", wp) {
        WinMinimize("ahk_id " hwnd)
        return
    }
    dx := Round(g.sx - g.tx)
    dy := Round(g.sy - g.ty)
    NumPut("int", NumGet(wp, 28, "int") + dx, wp, 28)   ; rcNormalPosition.left
    NumPut("int", NumGet(wp, 32, "int") + dy, wp, 32)   ;                  .top
    NumPut("int", NumGet(wp, 36, "int") + dx, wp, 36)   ;                  .right
    NumPut("int", NumGet(wp, 40, "int") + dy, wp, 40)   ;                  .bottom
    NumPut("uint", 2, wp, 8)                            ; showCmd = SW_SHOWMINIMIZED
    DllCall("SetWindowPlacement", "ptr", hwnd, "ptr", wp)
}

ClampSpan(p, size, lo, hi) {
    return size >= hi - lo ? lo : Max(lo, Min(p, hi - size))
}

MoveSize(hwnd, x, y, w, h) {
    ; NOZORDER | NOACTIVATE | ASYNCWINDOWPOS  (moves and resizes)
    DllCall("SetWindowPos", "ptr", hwnd, "ptr", 0, "int", Round(x), "int", Round(y)
        , "int", Round(w), "int", Round(h), "uint", 0x4014)
}

; The window is already at its full-size rect. Maximize it, but make Windows remember the
; ORIGINAL size (placed where the flick sent it) as the restore size, not the full-screen one.
MaximizeKeepSpot(hwnd, g) {
    DllCall("SetWindowPos", "ptr", hwnd, "ptr", 0, "int", Round(g.tx), "int", Round(g.ty)
        , "int", Round(g.tw), "int", Round(g.th), "uint", 0x14)   ; synchronous exact final rect
    wp := Buffer(44, 0)
    NumPut("uint", 44, wp, 0)
    if !DllCall("GetWindowPlacement", "ptr", hwnd, "ptr", wp) {
        WinMaximize("ahk_id " hwnd)
        return
    }
    ox := NumGet(wp, 28, "int") - Round(g.tx)           ; screen -> workspace coordinate offset
    oy := NumGet(wp, 32, "int") - Round(g.ty)
    NumPut("int", Round(g.rx) + ox, wp, 28)             ; rcNormalPosition.left
    NumPut("int", Round(g.ry) + oy, wp, 32)             ;                  .top
    NumPut("int", Round(g.rx) + ox + g.ww, wp, 36)      ;                  .right
    NumPut("int", Round(g.ry) + oy + g.wh, wp, 40)      ;                  .bottom
    NumPut("uint", 3, wp, 8)                            ; showCmd = SW_SHOWMAXIMIZED
    DllCall("SetWindowPlacement", "ptr", hwnd, "ptr", wp)
}

MoveTo(hwnd, x, y) {
    ; NOSIZE | NOZORDER | NOACTIVATE | ASYNCWINDOWPOS
    DllCall("SetWindowPos", "ptr", hwnd, "ptr", 0, "int", Round(x), "int", Round(y)
        , "int", 0, "int", 0, "uint", 0x4015)
}

; Window rect plus the "visible" rect (Windows 10 windows have invisible resize borders).
GetRects(hwnd) {
    wBuf := Buffer(16, 0)
    fBuf := Buffer(16, 0)
    DllCall("GetWindowRect", "ptr", hwnd, "ptr", wBuf)
    if DllCall("dwmapi\DwmGetWindowAttribute", "ptr", hwnd, "uint", 9, "ptr", fBuf, "uint", 16, "int") != 0
        DllCall("RtlMoveMemory", "ptr", fBuf, "ptr", wBuf, "uptr", 16)
    wl := NumGet(wBuf, 0, "int")
    wt := NumGet(wBuf, 4, "int")
    fl := NumGet(fBuf, 0, "int")
    ft := NumGet(fBuf, 4, "int")
    fx2 := NumGet(fBuf, 8, "int")
    fy2 := NumGet(fBuf, 12, "int")
    return {x: wl, y: wt, ww: NumGet(wBuf, 8, "int") - wl, wh: NumGet(wBuf, 12, "int") - wt
        , il: fl - wl, it: ft - wt, vl: fl, vt: ft, w: fx2 - fl, h: fy2 - ft}
}

; Monitor with the most overlap with the rect (nearest centre if it overlaps none).
BestMonitor(l, t, w, h) {
    best := 1
    bestArea := -1
    bestDist := 1e18
    cx := l + w / 2
    cy := t + h / 2
    loop MonitorGetCount() {
        MonitorGet(A_Index, &ml, &mt, &mr, &mb)
        ow := Min(l + w, mr) - Max(l, ml)
        oh := Min(t + h, mb) - Max(t, mt)
        area := (ow > 0 && oh > 0) ? ow * oh : 0
        dist := (cx - (ml + mr) / 2) ** 2 + (cy - (mt + mb) / 2) ** 2
        if area > bestArea || (area = 0 && bestArea = 0 && dist < bestDist) {
            best := A_Index
            bestArea := area
            bestDist := dist
        }
    }
    return best
}
