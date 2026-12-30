//! A tiny software canvas on a 32-bit DIB section: anti-aliased shapes and the few glyphs the
//! taskbar needs (wifi, speaker, microphone, bluetooth, gear, ...). Drawing into one
//! backbuffer and blitting it once keeps painting flicker-free.
use std::ffi::c_void;
use std::mem::zeroed;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;

use crate::util::R;

pub type Col = u32; // 0xRRGGBB

pub const fn c(r: u32, g: u32, b: u32) -> Col {
    (r << 16) | (g << 8) | b
}

pub fn colorref(col: Col) -> COLORREF {
    COLORREF(((col & 0xFF) << 16) | (col & 0xFF00) | ((col >> 16) & 0xFF))
}

#[inline]
fn cov(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    px: *mut u32,
}

impl Canvas {
    #[inline]
    pub fn blend(&self, x: i32, y: i32, col: Col, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        unsafe {
            let p = self.px.add((y * self.w + x) as usize);
            let d = *p;
            let a = a.min(1.0);
            let mix = |s: u32, dd: u32| ((s as f32) * a + (dd as f32) * (1.0 - a)).round() as u32;
            let r = mix((col >> 16) & 255, (d >> 16) & 255);
            let g = mix((col >> 8) & 255, (d >> 8) & 255);
            let b = mix(col & 255, d & 255);
            *p = (r << 16) | (g << 8) | b;
        }
    }

    pub fn fill(&self, r: R, col: Col) {
        let (l, t, rr, b) = (r.l.max(0), r.t.max(0), r.r.min(self.w), r.b.min(self.h));
        for y in t..b {
            for x in l..rr {
                unsafe { *self.px.add((y * self.w + x) as usize) = col };
            }
        }
    }

    fn sdf(&self, x0: f32, y0: f32, x1: f32, y1: f32, col: Col, alpha: f32, f: impl Fn(f32, f32) -> f32) {
        for y in (y0.floor() as i32 - 1)..=(y1.ceil() as i32 + 1) {
            for x in (x0.floor() as i32 - 1)..=(x1.ceil() as i32 + 1) {
                let d = f(x as f32 + 0.5, y as f32 + 0.5);
                self.blend(x, y, col, cov(d) * alpha);
            }
        }
    }

    pub fn disc(&self, cx: f32, cy: f32, r: f32, col: Col, a: f32) {
        self.sdf(cx - r, cy - r, cx + r, cy + r, col, a, |x, y| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r);
    }

    pub fn rrect(&self, r: R, rad: f32, col: Col, a: f32) {
        let (l, t, rr, b) = (r.l as f32, r.t as f32, r.r as f32, r.b as f32);
        let (cx, cy, hx, hy) = ((l + rr) / 2.0, (t + b) / 2.0, (rr - l) / 2.0, (b - t) / 2.0);
        let rad = rad.min(hx).min(hy);
        self.sdf(l, t, rr, b, col, a, |x, y| {
            let qx = (x - cx).abs() - (hx - rad);
            let qy = (y - cy).abs() - (hy - rad);
            (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad
        });
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, col: Col, a: f32) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        self.sdf(x0.min(x1) - w, y0.min(y1) - w, x0.max(x1) + w, y0.max(y1) + w, col, a, |x, y| {
            let t = (((x - x0) * dx + (y - y0) * dy) / len2).clamp(0.0, 1.0);
            ((x - x0 - t * dx).powi(2) + (y - y0 - t * dy).powi(2)).sqrt() - w / 2.0
        });
    }

    /// An arc of a ring centred on (cx,cy): radius r, stroke w, pointing at angle `mid`
    /// (radians, 0 = right, -pi/2 = up), spanning mid +- half.
    pub fn arc(&self, cx: f32, cy: f32, r: f32, w: f32, mid: f32, half: f32, col: Col, a: f32) {
        use std::f32::consts::PI;
        let e = |ang: f32| (cx + r * ang.cos(), cy + r * ang.sin());
        let (p0, p1) = (e(mid - half), e(mid + half));
        let ext = r + w;
        self.sdf(cx - ext, cy - ext, cx + ext, cy + ext, col, a, |x, y| {
            let (dx, dy) = (x - cx, y - cy);
            let dist = (dx * dx + dy * dy).sqrt();
            let mut da = dy.atan2(dx) - mid;
            while da > PI {
                da -= 2.0 * PI;
            }
            while da < -PI {
                da += 2.0 * PI;
            }
            if da.abs() <= half {
                (dist - r).abs() - w / 2.0
            } else {
                let d0 = ((x - p0.0).powi(2) + (y - p0.1).powi(2)).sqrt();
                let d1 = ((x - p1.0).powi(2) + (y - p1.1).powi(2)).sqrt();
                d0.min(d1) - w / 2.0
            }
        });
    }

    /// Filled polygon (3x3 supersampled, even-odd).
    pub fn poly(&self, pts: &[(f32, f32)], col: Col, a: f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in pts {
            x0 = x0.min(p.0);
            y0 = y0.min(p.1);
            x1 = x1.max(p.0);
            y1 = y1.max(p.1);
        }
        let inside = |x: f32, y: f32| {
            let mut c = false;
            let mut j = pts.len() - 1;
            for i in 0..pts.len() {
                let (a, b) = (pts[i], pts[j]);
                if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                    c = !c;
                }
                j = i;
            }
            c
        };
        for y in (y0.floor() as i32)..=(y1.ceil() as i32) {
            for x in (x0.floor() as i32)..=(x1.ceil() as i32) {
                let mut n = 0;
                for sy in 0..3 {
                    for sx in 0..3 {
                        if inside(x as f32 + (sx as f32 + 0.5) / 3.0, y as f32 + (sy as f32 + 0.5) / 3.0) {
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    self.blend(x, y, col, a * n as f32 / 9.0);
                }
            }
        }
    }

    // ---------------------------------------------------------------- Material icons
    /// Fills SVG path data (a 24x24 icon, nonzero rule) centred on (cx, cy), `size` pixels wide.
    /// `clip` limits it to a disc (cx, cy, r) in icon units, which gives partial wifi bars.
    /// Any 24x24 Material path, `size` px across, at opacity `a`.
    pub fn path_icon(&self, d: &str, cx: f32, cy: f32, size: f32, col: Col, a: f32) {
        self.icon(d, cx, cy, size, col, a, None);
    }

    fn icon(&self, d: &str, cx: f32, cy: f32, size: f32, col: Col, a: f32, clip: Option<(f32, f32, f32)>) {
        self.icon_subs(parse_path(d), cx, cy, size, col, a, clip);
    }

    /// Like `icon`, turned `deg` degrees clockwise about its centre.
    fn icon_rot(&self, d: &str, cx: f32, cy: f32, size: f32, col: Col, deg: f32) {
        let (sn, cs) = deg.to_radians().sin_cos();
        let subs = parse_path(d)
            .into_iter()
            .map(|sub| sub.into_iter().map(|(x, y)| (12.0 + (x - 12.0) * cs - (y - 12.0) * sn, 12.0 + (x - 12.0) * sn + (y - 12.0) * cs)).collect())
            .collect();
        self.icon_subs(subs, cx, cy, size, col, 1.0, None);
    }

    fn icon_subs(&self, subs: Vec<Vec<(f32, f32)>>, cx: f32, cy: f32, size: f32, col: Col, a: f32, clip: Option<(f32, f32, f32)>) {
        let k = size / 24.0;
        let (ox, oy) = (cx - size / 2.0, cy - size / 2.0);
        // edges in pixel space
        let mut edges: Vec<(f32, f32, f32, f32)> = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for sub in &subs {
            let n = sub.len();
            if n < 2 {
                continue;
            }
            for i in 0..n {
                let (p, q) = (sub[i], sub[(i + 1) % n]);
                let (ax, ay, bx, by) = (ox + p.0 * k, oy + p.1 * k, ox + q.0 * k, oy + q.1 * k);
                x0 = x0.min(ax);
                x1 = x1.max(ax);
                y0 = y0.min(ay);
                y1 = y1.max(ay);
                if ay != by {
                    edges.push((ax, ay, bx, by));
                }
            }
        }
        if edges.is_empty() {
            return;
        }
        const SS: i32 = 4;
        let (px0, px1) = (x0.floor() as i32, x1.ceil() as i32 + 1);
        let width = (px1 - px0).max(1) as usize;
        let mut acc = vec![0.0f32; width];
        let mut xs: Vec<(f32, i32)> = Vec::new();
        for py in (y0.floor() as i32)..=(y1.ceil() as i32) {
            acc.iter_mut().for_each(|v| *v = 0.0);
            for sub in 0..SS {
                let sy = py as f32 + (sub as f32 + 0.5) / SS as f32;
                xs.clear();
                for &(ax, ay, bx, by) in &edges {
                    if (ay <= sy && sy < by) || (by <= sy && sy < ay) {
                        xs.push((ax + (sy - ay) * (bx - ax) / (by - ay), if by > ay { 1 } else { -1 }));
                    }
                }
                xs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                let mut wind = 0;
                let mut start = 0.0f32;
                for &(x, dir) in &xs {
                    if wind == 0 {
                        start = x;
                    }
                    wind += dir;
                    if wind == 0 {
                        // span [start, x)
                        let (xa, xb) = ((start - px0 as f32).max(0.0), (x - px0 as f32).min(width as f32));
                        if xb > xa {
                            let (ia, ib) = (xa.floor() as usize, (xb.floor() as usize).min(width - 1));
                            if ia == ib {
                                acc[ia] += xb - xa;
                            } else {
                                acc[ia] += (ia + 1) as f32 - xa;
                                for v in acc.iter_mut().take(ib).skip(ia + 1) {
                                    *v += 1.0;
                                }
                                acc[ib] += xb - ib as f32;
                            }
                        }
                    }
                }
            }
            for (i, v) in acc.iter().enumerate() {
                if *v > 0.0 {
                    let mut cov = (*v / SS as f32).min(1.0);
                    if let Some((ux, uy, ur)) = clip {
                        let (fx, fy) = ((px0 + i as i32) as f32 + 0.5, py as f32 + 0.5);
                        let dist = ((fx - ox) / k - ux).hypot((fy - oy) / k - uy) - ur;
                        cov *= (0.5 - dist * k).clamp(0.0, 1.0);
                    }
                    self.blend(px0 + i as i32, py, col, a * cov);
                }
            }
        }
    }

    /// level 0..=3 bars lit (3 = strong); `off` is the crossed-out "no network" icon.
    pub fn wifi(&self, cx: f32, cy: f32, s: f32, level: i32, col: Col, dim: Col, off: bool) {
        let sz = s * 1.15;
        if off && level <= 0 {
            self.icon(WIFI_OFF, cx, cy, sz, col, 1.0, None);
            return;
        }
        if level >= 3 {
            self.icon(WIFI_FAN, cx, cy, sz, col, 1.0, None);
        } else {
            self.icon(WIFI_FAN, cx, cy, sz, dim, 1.0, None);
            let r = if level <= 1 { 7.5 } else { 13.0 };
            self.icon(WIFI_FAN, cx, cy, sz, col, 1.0, Some((12.0, 21.5, r)));
        }
    }

    pub fn ethernet(&self, cx: f32, cy: f32, s: f32, col: Col, _bg: Col) {
        self.icon(ETHERNET, cx, cy, s * 0.95, col, 1.0, None);
    }

    pub fn speaker(&self, cx: f32, cy: f32, s: f32, vol: f32, muted: bool, col: Col) {
        let d = if muted || vol <= 0.001 {
            VOL_OFF
        } else if vol < 0.34 {
            VOL_MUTE
        } else if vol < 0.67 {
            VOL_DOWN
        } else {
            VOL_UP
        };
        self.icon(d, cx, cy, s * 1.15, col, 1.0, None);
    }

    pub fn mic(&self, cx: f32, cy: f32, s: f32, muted: bool, col: Col) {
        self.icon(if muted { MIC_OFF } else { MIC }, cx, cy, s * 1.15, col, 1.0, None);
    }

    pub fn bluetooth(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(BLUETOOTH, cx, cy, s * 1.15, col, 1.0, None);
    }

    pub fn gear(&self, cx: f32, cy: f32, s: f32, col: Col, _bg: Col) {
        self.icon(SETTINGS, cx, cy, s * 1.15, col, 1.0, None);
    }

    /// VPN state: a closed lock when on, an open one when off.
    pub fn shield(&self, cx: f32, cy: f32, s: f32, col: Col, lit: bool) {
        self.icon(if lit { LOCK } else { LOCK_OPEN }, cx, cy, s * 1.15, col, 1.0, None);
    }

    pub fn check(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(CHECK, cx, cy, s, col, 1.0, None);
    }

    pub fn chevron(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(EXPAND_MORE, cx, cy, s * 1.3, col, 1.0, None);
    }

    /// EZ Image's snip button.
    pub fn scissors(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(SCISSORS, cx, cy, s, col, 1.0, None);
    }

    /// Points right: a menu row that opens a submenu.
    /// The USB symbol.
    pub fn usb(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(USB, cx, cy, s, col, 1.0, None);
    }

    /// The down chevron turned by `deg` (180: pointing up).
    pub fn chevron_turned(&self, cx: f32, cy: f32, s: f32, col: Col, deg: f32) {
        self.icon_rot(EXPAND_MORE, cx, cy, s * 1.3, col, deg);
    }

    pub fn chevron_right(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(CHEVRON_RIGHT, cx, cy, s, col, 1.0, None);
    }

    pub fn search(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(SEARCH, cx, cy, s, col, 1.0, None);
    }

    pub fn power(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(POWER, cx, cy, s, col, 1.0, None);
    }

    pub fn logout(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(LOGOUT, cx, cy, s, col, 1.0, None);
    }

    /// Material "brightness_3" (a crescent), turned 135 degrees: sleep
    pub fn moon(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon_rot(BRIGHTNESS_3, cx, cy, s, col, 135.0);
    }

    /// Material "ac_unit" (a snowflake): hibernate
    pub fn snowflake(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(AC_UNIT, cx, cy, s, col, 1.0, None);
    }

    pub fn restart(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(RESTART, cx, cy, s, col, 1.0, None);
    }

    pub fn lock(&self, cx: f32, cy: f32, s: f32, col: Col) {
        self.icon(LOCK, cx, cy, s, col, 1.0, None);
    }
}

const SEARCH: &str = "M15.5 14h-.79l-.28-.27C15.41 12.59 16 11.11 16 9.5 16 5.91 13.09 3 9.5 3S3 5.91 3 9.5 5.91 16 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z";
const POWER: &str = "M13 3h-2v10h2V3zm4.83 2.17l-1.42 1.42C17.99 7.86 19 9.81 19 12c0 3.87-3.13 7-7 7s-7-3.13-7-7c0-2.19 1.01-4.14 2.58-5.42L6.17 5.17C4.23 6.82 3 9.26 3 12c0 4.97 4.03 9 9 9s9-4.03 9-9c0-2.74-1.23-5.18-3.17-6.83z";
const LOGOUT: &str = "M17 7l-1.41 1.41L18.17 11H8v2h10.17l-2.58 2.58L17 17l5-5zM4 5h8V3H4c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h8v-2H4V5z";
const RESTART: &str = "M12 5V2L8 6l4 4V7c3.31 0 6 2.69 6 6 0 2.97-2.17 5.43-5 5.91v2.02c3.95-.49 7-3.85 7-7.93 0-4.42-3.58-8-8-8zm-6 8c0-1.65.67-3.15 1.76-4.24L6.34 7.34C4.9 8.79 4 10.79 4 13c0 4.08 3.05 7.44 7 7.93v-2.02c-2.83-.48-5-2.94-5-5.91z";

// Material Icons (Google, Apache 2.0), 24x24 path data.
const WIFI_FAN: &str = "M12.01 21.49L23.64 7c-.45-.34-4.93-4-11.64-4C5.28 3 .81 6.66.36 7l11.63 14.49.01.01.01-.01z";
const WIFI_OFF: &str = "M23.64 7c-.45-.34-4.93-4-11.64-4-1.5 0-2.89.19-4.15.48L18.18 13.8 23.64 7zm-6.6 8.22L3.27 1.44 2 2.72l2.05 2.06C1.91 5.76.59 6.82.36 7l11.63 14.49.01.01.01-.01 3.9-4.86 3.32 3.32 1.27-1.27-3.46-3.46z";
const ETHERNET: &str = "M7.77 6.76L6.23 5.48.82 12l5.41 6.52 1.54-1.28L3.42 12l4.35-5.24zM7 13h2v-2H7v2zm10-2h-2v2h2v-2zm-6 2h2v-2h-2v2zm6.77-7.52l-1.54 1.28L20.58 12l-4.35 5.24 1.54 1.28L23.18 12l-5.41-6.52z";
const VOL_UP: &str = "M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z";
const VOL_DOWN: &str = "M18.5 12c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM5 9v6h4l5 5V4L9 9H5z";
const VOL_MUTE: &str = "M7 9v6h4l5 5V4l-5 5H7z";
const VOL_OFF: &str = "M16.5 12c0-1.77-1.02-3.29-2.5-4.03v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51C20.63 14.91 21 13.5 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06c1.38-.31 2.63-.95 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z";
const MIC: &str = "M12 14c1.66 0 2.99-1.34 2.99-3L15 5c0-1.66-1.34-3-3-3S9 3.34 9 5v6c0 1.66 1.34 3 3 3zm5.3-3c0 3-2.54 5.1-5.3 5.1S6.7 14 6.7 11H5c0 3.41 2.72 6.23 6 6.72V21h2v-3.28c3.28-.48 6-3.3 6-6.72h-1.7z";
const MIC_OFF: &str = "M19 11h-1.7c0 .74-.16 1.43-.43 2.05l1.23 1.23c.56-.98.9-2.09.9-3.28zm-4.02.17c0-.06.02-.11.02-.17V5c0-1.66-1.34-3-3-3S9 3.34 9 5v.18l5.98 5.99zM4.27 3L3 4.27l6.01 6.01V11c0 1.66 1.33 3 2.99 3 .22 0 .44-.03.65-.08l1.66 1.66c-.71.33-1.5.52-2.31.52-2.76 0-5.3-2.1-5.3-5.1H5c0 3.41 2.72 6.23 6 6.72V21h2v-3.28c.91-.13 1.77-.45 2.54-.9L19.73 21 21 19.73 4.27 3z";
const BLUETOOTH: &str = "M17.71 7.71L12 2h-1v7.59L6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 11 14.41V22h1l5.71-5.71-4.3-4.29 4.3-4.29zM13 5.83l1.88 1.88L13 9.59V5.83zm1.88 10.46L13 18.17v-3.76l1.88 1.88z";
const SETTINGS: &str = "M19.14,12.94c0.04-0.3,0.06-0.61,0.06-0.94c0-0.32-0.02-0.64-0.07-0.94l2.03-1.58c0.18-0.14,0.23-0.41,0.12-0.61 l-1.92-3.32c-0.12-0.22-0.37-0.29-0.59-0.22l-2.39,0.96c-0.5-0.38-1.03-0.7-1.62-0.94L14.4,2.81c-0.04-0.24-0.24-0.41-0.48-0.41 h-3.84c-0.24,0-0.43,0.17-0.47,0.41L9.25,5.35C8.66,5.59,8.12,5.92,7.63,6.29L5.24,5.33c-0.22-0.08-0.47,0-0.59,0.22L2.74,8.87 C2.62,9.08,2.66,9.34,2.86,9.48l2.03,1.58C4.84,11.36,4.8,11.69,4.8,12s0.02,0.64,0.07,0.94l-2.03,1.58 c-0.18,0.14-0.23,0.41-0.12,0.61l1.92,3.32c0.12,0.22,0.37,0.29,0.59,0.22l2.39-0.96c0.5,0.38,1.03,0.7,1.62,0.94l0.36,2.54 c0.05,0.24,0.24,0.41,0.48,0.41h3.84c0.24,0,0.44-0.17,0.47-0.41l0.36-2.54c0.59-0.24,1.13-0.56,1.62-0.94l2.39,0.96 c0.22,0.08,0.47,0,0.59-0.22l1.92-3.32c0.12-0.22,0.07-0.47-0.12-0.61L19.14,12.94z M12,15.6c-1.98,0-3.6-1.62-3.6-3.6 s1.62-3.6,3.6-3.6s3.6,1.62,3.6,3.6S13.98,15.6,12,15.6z";
const LOCK: &str = "M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z";
const LOCK_OPEN: &str = "M12 17c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm6-9h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6h1.9c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm0 12H6V10h12v10z";
const BRIGHTNESS_3: &str = "M9 2c-1.05 0-2.05.16-3 .46 4.06 1.27 7 5.06 7 9.54 0 4.48-2.94 8.27-7 9.54.95.3 1.95.46 3 .46 5.52 0 10-4.48 10-10S14.52 2 9 2z";
const AC_UNIT: &str = "M22 11h-4.17l3.24-3.24-1.41-1.42L15 11h-2V9l4.66-4.66-1.42-1.41L13 6.17V2h-2v4.17L7.76 2.93 6.34 4.34 11 9v2H9L4.34 6.34 2.93 7.76 6.17 11H2v2h4.17l-3.24 3.24 1.41 1.42L9 13h2v2l-4.66 4.66 1.42 1.41L11 17.83V22h2v-4.17l3.24 3.24 1.42-1.41L13 15v-2h2l4.66 4.66 1.41-1.42L17.83 13H22z";
const CHECK: &str = "M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";
const EXPAND_MORE: &str = "M16.59 8.59L12 13.17 7.41 8.59 6 10l6 6 6-6z";
const CHEVRON_RIGHT: &str = "M8.59 16.59L13.17 12 8.59 7.41 10 6l6 6-6 6z";
/// Material "usb": the USB drives button.
const USB: &str = "M15 7v4h1v2h-3V5h2l-3-4-3 4h2v8H8v-2.07c.7-.37 1.2-1.08 1.2-1.93 0-1.21-.99-2.2-2.2-2.2-1.21 0-2.2.99-2.2 2.2 0 .85.5 1.56 1.2 1.93V13c0 1.11.89 2 2 2h3v3.05c-.71.37-1.2 1.1-1.2 1.95 0 1.22.99 2.2 2.2 2.2 1.21 0 2.2-.98 2.2-2.2 0-.85-.49-1.58-1.2-1.95V15h3c1.11 0 2-.89 2-2v-2h1V7h-4z";
/// Material "content_cut": EZ Image's snip button.
const SCISSORS: &str = "M9.64 7.64c.23-.5.36-1.05.36-1.64 0-2.21-1.79-4-4-4S2 3.79 2 6s1.79 4 4 4c.59 0 1.14-.13 1.64-.36L10 12l-2.36 2.36C7.14 14.13 6.59 14 6 14c-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4c0-.59-.13-1.14-.36-1.64L12 14l7 7h3v-1L9.64 7.64zM6 8c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm0 12c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm6-7.5c-.28 0-.5-.22-.5-.5s.22-.5.5-.5.5.22.5.5-.22.5-.5.5zM19 3l-6 6 2 2 7-7V3z";

/// SVG path data -> closed polylines (M/L/H/V/C/S/Z, absolute and relative).
fn parse_path(d: &str) -> Vec<Vec<(f32, f32)>> {
    let b = d.as_bytes();
    let mut i = 0usize;
    let mut subs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let (mut x, mut y, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut cmd = b' ';
    let mut last_c2: Option<(f32, f32)> = None;

    fn skip(b: &[u8], i: &mut usize) {
        while *i < b.len() && (b[*i] == b' ' || b[*i] == b',' || b[*i] == b'\n' || b[*i] == b'\r' || b[*i] == b'\t') {
            *i += 1;
        }
    }
    fn num(b: &[u8], i: &mut usize) -> Option<f32> {
        skip(b, i);
        let st = *i;
        if *i < b.len() && (b[*i] == b'-' || b[*i] == b'+') {
            *i += 1;
        }
        let mut digits = 0;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
            digits += 1;
        }
        if *i < b.len() && b[*i] == b'.' {
            *i += 1;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        std::str::from_utf8(&b[st..*i]).ok()?.parse().ok()
    }

    loop {
        skip(b, &mut i);
        if i >= b.len() {
            break;
        }
        if b[i].is_ascii_alphabetic() {
            cmd = b[i];
            i += 1;
            if cmd == b'z' || cmd == b'Z' {
                if cur.len() > 1 {
                    subs.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
                x = sx;
                y = sy;
                last_c2 = None;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let (bx, by) = if rel { (x, y) } else { (0.0, 0.0) };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (Some(nx), Some(ny)) = (num(b, &mut i), num(b, &mut i)) else { break };
                if cur.len() > 1 {
                    subs.push(std::mem::take(&mut cur));
                }
                cur.clear();
                x = bx + nx;
                y = by + ny;
                sx = x;
                sy = y;
                cur.push((x, y));
                cmd = if rel { b'l' } else { b'L' };
                last_c2 = None;
            }
            b'L' => {
                let (Some(nx), Some(ny)) = (num(b, &mut i), num(b, &mut i)) else { break };
                if cur.is_empty() {
                    cur.push((x, y));
                }
                x = bx + nx;
                y = by + ny;
                cur.push((x, y));
                last_c2 = None;
            }
            b'H' => {
                let Some(nx) = num(b, &mut i) else { break };
                if cur.is_empty() {
                    cur.push((x, y));
                }
                x = bx + nx;
                cur.push((x, y));
                last_c2 = None;
            }
            b'V' => {
                let Some(ny) = num(b, &mut i) else { break };
                if cur.is_empty() {
                    cur.push((x, y));
                }
                y = by + ny;
                cur.push((x, y));
                last_c2 = None;
            }
            b'C' | b'S' => {
                let smooth = cmd.to_ascii_uppercase() == b'S';
                let c1 = if smooth {
                    match last_c2 {
                        Some((px, py)) => (2.0 * x - px, 2.0 * y - py),
                        None => (x, y),
                    }
                } else {
                    let (Some(a1), Some(a2)) = (num(b, &mut i), num(b, &mut i)) else { break };
                    (bx + a1, by + a2)
                };
                let (Some(a3), Some(a4), Some(a5), Some(a6)) = (num(b, &mut i), num(b, &mut i), num(b, &mut i), num(b, &mut i)) else { break };
                let c2 = (bx + a3, by + a4);
                let p = (bx + a5, by + a6);
                if cur.is_empty() {
                    cur.push((x, y));
                }
                let p0 = (x, y);
                for s in 1..=14 {
                    let t = s as f32 / 14.0;
                    let u = 1.0 - t;
                    let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    cur.push((w0 * p0.0 + w1 * c1.0 + w2 * c2.0 + w3 * p.0, w0 * p0.1 + w1 * c1.1 + w2 * c2.1 + w3 * p.1));
                }
                x = p.0;
                y = p.1;
                last_c2 = Some(c2);
            }
            _ => break, // arcs and quadratics aren't used by the icons we embed
        }
    }
    if cur.len() > 1 {
        subs.push(cur);
    }
    subs
}

pub struct Back {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub w: i32,
    pub h: i32,
    bits: *mut u32,
}

impl Back {
    pub unsafe fn new(w: i32, h: i32) -> Back {
        let (w, h) = (w.max(1), h.max(1));
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        // Windows had no memory for it: an empty one, so nothing is drawn this time
        let (w, h) = if bits.is_null() { (0, 0) } else { (w, h) };
        let bits = if bits.is_null() { std::ptr::NonNull::<u32>::dangling().as_ptr() } else { bits as *mut u32 };
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bmp.into());
        Back { dc, bmp, old, w, h, bits }
    }

    pub fn canvas(&self) -> Canvas {
        Canvas { w: self.w, h: self.h, px: self.bits }
    }

    /// The pixels, row by row (0x00RRGGBB; GDI leaves the top byte 0).
    pub fn px(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h) as usize) }
    }

    pub fn px_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    pub unsafe fn free(&mut self) {
        SelectObject(self.dc, self.old);
        let _ = DeleteObject(self.bmp.into());
        let _ = DeleteDC(self.dc);
    }
}

/// Draw text with GDI (ClearType) into the backbuffer.
pub unsafe fn text(dc: HDC, font: isize, s: &str, r: R, col: Col, flags: DRAW_TEXT_FORMAT) {
    if s.is_empty() {
        return; // DrawTextW reads the first letter even when told there is none, which crashes
    }
    let old = SelectObject(dc, HGDIOBJ(font as *mut c_void));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, colorref(col));
    let mut w: Vec<u16> = s.encode_utf16().collect();
    let mut rc = r.rect();
    DrawTextW(dc, &mut w, &mut rc, flags | DT_NOPREFIX);
    SelectObject(dc, old);
}

pub unsafe fn make_font(px: i32, weight: i32) -> isize {
    CreateFontW(
        -px,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        windows::core::w!("Segoe UI"),
    )
    .0 as isize
}

#[test]
fn text_that_is_empty_draws_nothing() {
    unsafe {
        let mut b = Back::new(40, 20);
        let f = make_font(12, 400);
        let r = R { l: 0, t: 0, r: 40, b: 20 };
        text(b.dc, f, "", r, c(255, 255, 255), DT_LEFT);
        assert!(b.px().iter().all(|p| p & 0xFF_FFFF == 0));
        text(b.dc, f, "A", r, c(255, 255, 255), DT_LEFT);
        assert!(b.px().iter().any(|p| p & 0xFF_FFFF != 0));
        b.free();
        let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
    }
}
