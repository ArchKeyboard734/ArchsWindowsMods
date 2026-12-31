//! A picture of the screens as they are now, from the graphics card (Desktop Duplication, what
//! screen recorders use). GDI's copy of the screen (BitBlt) has a full-screen game as it was seconds
//! ago: that draws straight to the screen, and Windows' own picture of the desktop stands still.
use std::sync::Mutex;
use std::time::Duration;

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};
use windows::Win32::Graphics::Dxgi::*;

use crate::util::now_ms;

/// How long to wait for a screen's picture.
const WAIT_MS: f64 = 120.0;

/// How long the graphics card is kept ready after it was last needed.
const KEEP_MS: f64 = 15_000.0;

/// Opening the graphics card takes 100 ms, all the rest 30: it is done ahead (`warm`).
struct Card {
    factory: IDXGIFactory1,
    /// (which adapter, its device)
    devs: Vec<(u32, ID3D11Device, ID3D11DeviceContext)>,
    used: f64,
}
// (used by one thread at a time, see CARD, which is all these ask for)
unsafe impl Send for Card {}

static CARD: Mutex<Option<Card>> = Mutex::new(None);

impl Card {
    unsafe fn new() -> Result<Card, String> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(err("factory"))?;
        let mut devs = Vec::new();
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            if adapter.EnumOutputs(0).is_err() {
                continue; // no screen on this one
            }
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).map_err(err("device"))?;
            devs.extend(dev.zip(ctx).map(|(d, c)| (a, d, c)));
        }
        Ok(Card { factory, devs, used: now_ms() })
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("{what}: {:?}", e.code())
}

/// A copy may be wanted soon: get ready for it, in the background.
pub fn warm() {
    if let Ok(mut c) = CARD.try_lock() {
        if let Some(c) = c.as_mut() {
            c.used = now_ms();
            return;
        }
    } else {
        return; // busy with it already
    }
    std::thread::spawn(|| {
        let lock = || CARD.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut c = lock();
            if c.is_some() {
                return;
            }
            *c = unsafe { Card::new() }.ok();
        }
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let mut c = lock();
            if c.as_ref().is_none_or(|c| now_ms() - c.used > KEEP_MS) {
                *c = None;
                return;
            }
        }
    });
}

struct Screen {
    dup: IDXGIOutputDuplication,
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    at: (i32, i32),
}

/// Copy all the screens into `to`: BGRA, `w` x `h`, its corner at (`x`, `y`) of the desktop. When a
/// screen can't be had this way (it says why) GDI has to do it.
pub unsafe fn copy(to: &mut [u8], x: i32, y: i32, w: i32, h: i32) -> Result<(), String> {
    // (when it is being opened just now, this waits for that)
    let mut kept = CARD.lock().unwrap_or_else(|e| e.into_inner());
    let warm = kept.is_some();
    let mut card = match kept.take().filter(|c| c.factory.IsCurrent().as_bool()) {
        Some(c) => c,
        None => Card::new()?,
    };
    copy_with(&card, to, x, y, w, h)?;
    // (only when somebody is there to put it away: the thread of `warm`)
    if warm {
        card.used = now_ms();
        *kept = Some(card);
    }
    Ok(())
}

unsafe fn copy_with(card: &Card, to: &mut [u8], x: i32, y: i32, w: i32, h: i32) -> Result<(), String> {
    let mut all = Vec::new();
    for (a, dev, ctx) in &card.devs {
        let adapter = card.factory.EnumAdapters1(*a).map_err(err("adapter"))?;
        for o in 0.. {
            let Ok(out) = adapter.EnumOutputs(o) else { break };
            let desc = out.GetDesc().map_err(err("screen"))?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err("a turned screen".into());
            }
            let dup = out.cast::<IDXGIOutput1>().and_then(|o| o.DuplicateOutput(dev)).map_err(err("duplicate"))?;
            all.push(Screen { dup, dev: dev.clone(), ctx: ctx.clone(), at: (desc.DesktopCoordinates.left - x, desc.DesktopCoordinates.top - y) });
        }
    }
    // all of them, or there would be a black one in the snip
    if all.is_empty() || all.len() != crate::util::monitors().len() {
        return Err(format!("{} screens", all.len()));
    }
    for s in &all {
        s.copy(to, w, h)?;
    }
    Ok(())
}

impl Screen {
    unsafe fn copy(&self, to: &mut [u8], w: i32, h: i32) -> Result<(), String> {
        let t = now_ms();
        loop {
            let left = WAIT_MS - (now_ms() - t);
            if left <= 0.0 {
                return Err("no picture in time".into());
            }
            let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            self.dup.AcquireNextFrame(left as u32 + 1, &mut info, &mut res).map_err(|e| format!("frame: {:?}", e.code()))?;
            let done = match res {
                // (only the mouse moved: there is no picture yet)
                Some(res) if info.LastPresentTime != 0 => self.read(&res, to, w, h).map(|_| true).map_err(|e| format!("read: {:?}", e.code())),
                _ => Ok(false),
            };
            let _ = self.dup.ReleaseFrame();
            if done? {
                return Ok(());
            }
        }
    }

    unsafe fn read(&self, res: &IDXGIResource, to: &mut [u8], w: i32, h: i32) -> windows::core::Result<()> {
        let tex: ID3D11Texture2D = res.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(DXGI_ERROR_UNSUPPORTED.into());
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut mine = None;
        self.dev.CreateTexture2D(&desc, None, Some(&mut mine))?;
        let mine: ID3D11Texture2D = mine.ok_or_else(|| windows::core::Error::from(DXGI_ERROR_UNSUPPORTED))?;
        self.ctx.CopyResource(&mine, &tex);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(&mine, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let (l, r) = (self.at.0.max(0), (self.at.0 + desc.Width as i32).min(w));
        for y in self.at.1.max(0)..(self.at.1 + desc.Height as i32).min(h) {
            if r > l {
                let n = (r - l) as usize * 4;
                let src = (map.pData as *const u8).add((y - self.at.1) as usize * map.RowPitch as usize + (l - self.at.0) as usize * 4);
                let at = (y as usize * w as usize + l as usize) * 4;
                to[at..at + n].copy_from_slice(std::slice::from_raw_parts(src, n));
            }
        }
        self.ctx.Unmap(&mine, 0);
        Ok(())
    }
}
