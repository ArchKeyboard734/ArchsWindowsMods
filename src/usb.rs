//! USB drives: which are plugged in, and ejecting them safely (like "Safely Remove Hardware").
use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::IO::DeviceIoControl;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Drive {
    pub letter: char,
    /// its name ("USB DRIVE"), empty when it has none
    pub label: String,
    /// its size in bytes, and how much of it is free
    pub size: u64,
    pub free: u64,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A handle on `\\.\X:` (no access rights: enough to ask about the device).
unsafe fn open_volume(letter: char, access: u32) -> Option<HANDLE> {
    let p = wide(&format!("\\\\.\\{letter}:"));
    CreateFileW(
        PCWSTR(p.as_ptr()),
        access,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        None,
    )
    .ok()
    .filter(|h| !h.is_invalid())
}

/// The drive sits on USB (a stick, or an external disk that Windows calls "fixed").
unsafe fn on_usb(letter: char) -> bool {
    let Some(h) = open_volume(letter, 0) else { return false };
    let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, ..Default::default() };
    let mut out = [0u8; 1024];
    let mut got = 0u32;
    let ok = DeviceIoControl(
        h,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&q as *const _ as *const c_void),
        size_of::<STORAGE_PROPERTY_QUERY>() as u32,
        Some(out.as_mut_ptr() as *mut c_void),
        out.len() as u32,
        Some(&mut got),
        None,
    )
    .is_ok();
    let _ = CloseHandle(h);
    if !ok || (got as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return false;
    }
    let d = (out.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR).read_unaligned();
    d.BusType == BusTypeUsb
}

/// The USB drives plugged in now, by letter.
pub fn list() -> Vec<Drive> {
    let mut out = Vec::new();
    unsafe {
        let mask = GetLogicalDrives();
        for i in 2..26u32 {
            // from C: (A: and B: are floppy letters)
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = wide(&format!("{letter}:\\"));
            let kind = GetDriveTypeW(PCWSTR(root.as_ptr()));
            if kind != 2 && kind != 3 {
                // not removable (2) or fixed (3): a CD, network or RAM drive
                continue;
            }
            if !on_usb(letter) {
                continue;
            }
            let mut name = [0u16; 64];
            let label = if GetVolumeInformationW(PCWSTR(root.as_ptr()), Some(&mut name), None, None, None, None).is_ok() {
                let n = name.iter().position(|c| *c == 0).unwrap_or(name.len());
                String::from_utf16_lossy(&name[..n])
            } else {
                // no medium in it (an empty card reader): nothing to show
                continue;
            };
            let (mut free, mut size) = (0u64, 0u64);
            let _ = GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), Some(&mut size), None);
            out.push(Drive { letter, label, size, free });
        }
    }
    out
}

/// The disk number the volume lives on.
unsafe fn disk_number(h: HANDLE) -> Option<u32> {
    let mut n: STORAGE_DEVICE_NUMBER = zeroed();
    let mut got = 0u32;
    DeviceIoControl(
        h,
        IOCTL_STORAGE_GET_DEVICE_NUMBER,
        None,
        0,
        Some(&mut n as *mut _ as *mut c_void),
        size_of::<STORAGE_DEVICE_NUMBER>() as u32,
        Some(&mut got),
        None,
    )
    .ok()?;
    Some(n.DeviceNumber)
}

/// The device node of disk number `num`, found among the PC's disks.
unsafe fn disk_devinst(num: u32) -> Option<u32> {
    let set = SetupDiGetClassDevsW(Some(&GUID_DEVINTERFACE_DISK), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE).ok()?;
    let mut found = None;
    let mut i = 0u32;
    loop {
        let mut ifd: SP_DEVICE_INTERFACE_DATA = zeroed();
        ifd.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVINTERFACE_DISK, i, &mut ifd).is_err() {
            break;
        }
        i += 1;
        let mut buf = [0u64; 128]; // 1 KB, 8-aligned
        let det = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        (*det).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        let mut dev: SP_DEVINFO_DATA = zeroed();
        dev.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(set, &ifd, Some(det), (buf.len() * 8) as u32, None, Some(&mut dev)).is_err() {
            continue;
        }
        let path = PCWSTR((*det).DevicePath.as_ptr());
        let Ok(h) = CreateFileW(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) else { continue };
        let n = disk_number(h);
        let _ = CloseHandle(h);
        if n == Some(num) {
            found = Some(dev.DevInst);
            break;
        }
    }
    let _ = SetupDiDestroyDeviceInfoList(set);
    found
}

/// Eject the drive at `letter`, the way "Safely Remove Hardware" does. Err says why not
/// (usually: a program still has a file on it open).
pub fn eject(letter: char) -> Result<(), String> {
    unsafe {
        let h = open_volume(letter, 0).ok_or("The drive is gone")?;
        let num = disk_number(h);
        let _ = CloseHandle(h);
        let num = num.ok_or("Windows doesn't say which disk this is")?;
        let dev = disk_devinst(num).ok_or("Windows doesn't list this disk")?;
        // the USB device the disk belongs to is what gets removed
        let mut target = dev;
        let mut parent = 0u32;
        if CM_Get_Parent(&mut parent, dev, 0) == CR_SUCCESS {
            target = parent;
        }
        for t in [target, dev] {
            let mut veto = PNP_VETO_TYPE(0);
            let mut name = [0u16; 260];
            if CM_Request_Device_EjectW(t, Some(&mut veto), Some(&mut name), 0) == CR_SUCCESS && veto.0 == 0 {
                crate::util::log(&format!("usb: ejected {letter}:"));
                return Ok(());
            }
            crate::util::log(&format!("usb: eject {letter}: refused (veto {})", veto.0));
        }
        Err("Something is still using it. Close it and try again".to_string())
    }
}

/// "1.2 GB free of 32 GB"
pub fn sizes(d: &Drive) -> String {
    fn gb(b: u64) -> String {
        let g = b as f64 / 1e9;
        if g >= 100.0 {
            format!("{g:.0} GB")
        } else if g >= 1.0 {
            format!("{g:.1} GB")
        } else {
            format!("{:.0} MB", b as f64 / 1e6)
        }
    }
    if d.size == 0 {
        String::new()
    } else {
        format!("{} free of {}", gb(d.free), gb(d.size))
    }
}
