//! Live system state for the quick-settings icons: volume / microphone (main thread, COM),
//! Wi-Fi / Ethernet / Bluetooth / Mullvad VPN (a background thread polls every 2 s).
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Devices::Bluetooth::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Clone, Default, PartialEq)]
pub struct Net {
    pub wifi_up: bool,
    pub ssid: String,
    pub signal: u32, // 0..=100
    pub eth_up: bool,
    pub bt_present: bool,
    pub bt_connected: u32,
    pub vpn_known: bool,
    pub vpn_connected: bool,
    pub vpn_text: String,
    pub vpn: Vpn,
}

/// Details of the Mullvad connection (from `mullvad status --json`).
#[derive(Clone, Default, PartialEq)]
pub struct Vpn {
    pub state: String,   // connected, connecting, disconnected, disconnecting, error
    pub city: String,    // where the traffic comes out (the visible location)
    pub country: String,
    pub host: String,    // exit server, e.g. us-was-wg-002
    pub entry: String,   // multihop entry city, when there is one
    pub ip: String,      // the visible IPv4
    pub features: Vec<String>,
}

static NET: Mutex<Option<Net>> = Mutex::new(None);

pub fn net() -> Net {
    NET.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn open_uri(uri: &str) {
    unsafe {
        let u = wide(uri);
        ShellExecuteW(None, windows::core::w!("open"), PCWSTR(u.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ============================================================================
//  Audio (call from the thread that ran init())
// ============================================================================
pub fn init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    std::thread::spawn(worker);
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Audio {
    pub has_out: bool,
    pub vol: f32,
    pub muted: bool,
    pub has_mic: bool,
    pub mic_muted: bool,
}

unsafe fn endpoint(flow: EDataFlow) -> Option<IAudioEndpointVolume> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let dev = en.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
    dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
}

pub fn audio() -> Audio {
    unsafe {
        let mut a = Audio::default();
        if let Some(e) = endpoint(eRender) {
            a.has_out = true;
            a.vol = e.GetMasterVolumeLevelScalar().unwrap_or(0.0);
            a.muted = e.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        }
        if let Some(e) = endpoint(eCapture) {
            a.has_mic = true;
            a.mic_muted = e.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        }
        a
    }
}

pub fn set_volume(v: f32) {
    unsafe {
        if let Some(e) = endpoint(eRender) {
            let _ = e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
            if v > 0.0 {
                let _ = e.SetMute(false, std::ptr::null());
            }
        }
    }
}

pub fn toggle_mute() {
    unsafe {
        if let Some(e) = endpoint(eRender) {
            let m = e.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            let _ = e.SetMute(!m, std::ptr::null());
        }
    }
}

pub fn toggle_mic() {
    unsafe {
        if let Some(e) = endpoint(eCapture) {
            let m = e.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            let _ = e.SetMute(!m, std::ptr::null());
        }
    }
}

// ============================================================================
//  Network / Bluetooth / VPN worker
// ============================================================================
fn mullvad_cli() -> Option<PathBuf> {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
    for sub in ["Mullvad VPN\\resources\\mullvad.exe", "Mullvad VPN\\mullvad.exe"] {
        let p = PathBuf::from(&pf).join(sub);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Mullvad VPN is installed (its controls only show then). Looked up at most every few seconds.
pub fn vpn_installed() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static AT: AtomicU64 = AtomicU64::new(0); // (seconds since start << 1) | installed
    let now = (crate::util::now_ms() / 1000.0) as u64 + 1;
    let v = AT.load(Ordering::Relaxed);
    if v != 0 && now - (v >> 1) < 10 {
        return v & 1 == 1;
    }
    let ok = mullvad_cli().is_some();
    AT.store((now << 1) | ok as u64, Ordering::Relaxed);
    ok
}

fn run_cli(args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let cli = mullvad_cli()?;
    let out = std::process::Command::new(cli).args(args).creation_flags(0x0800_0000).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn vpn_toggle() {
    std::thread::spawn(|| {
        let connected = net().vpn_connected;
        let _ = run_cli(&[if connected { "disconnect" } else { "connect" }]);
    });
}

fn vpn_status() -> (bool, bool, String, Vpn) {
    let Some(out) = run_cli(&["status", "--json"]) else { return (false, false, String::new(), Vpn::default()) };
    let v = Vpn {
        state: json_str(&out, "state").unwrap_or_default(),
        city: json_str(&out, "city").unwrap_or_default(),
        country: json_str(&out, "country").unwrap_or_default(),
        host: json_str(&out, "hostname").unwrap_or_default(),
        entry: json_str(&out, "entry_city").unwrap_or_default(),
        ip: json_str(&out, "ipv4").unwrap_or_default(),
        features: {
            let mut f: Vec<String> = json_list(&out, "feature_indicators").iter().map(|f| feature_name(f)).collect();
            f.sort(); // the CLI lists them in no fixed order
            f
        },
    };
    if v.state.is_empty() {
        // an older CLI without --json: the plain first line
        let Some(out) = run_cli(&["status"]) else { return (false, false, String::new(), Vpn::default()) };
        let line = out.lines().next().unwrap_or("").trim().to_string();
        return (true, line.starts_with("Connected"), line, Vpn::default());
    }
    let connected = v.state == "connected";
    (true, connected, v.state.clone(), v)
}

/// The string value of the first `"key":"..."` in `s` (null and non-strings give None).
fn json_str(s: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let i = s.find(&pat)? + pat.len();
    let rest = &s[i..];
    Some(rest[..rest.find('"')?].to_string())
}

/// The strings of the array `"key":[...]` in `s`.
fn json_list(s: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{key}\":[");
    let Some(i) = s.find(&pat) else { return Vec::new() };
    let rest = &s[i + pat.len()..];
    let body = &rest[..rest.find(']').unwrap_or(0)];
    body.split(',').map(|x| x.trim().trim_matches('"').to_string()).filter(|x| !x.is_empty()).collect()
}

fn feature_name(f: &str) -> String {
    match f {
        "DaitaMultihop" => "DAITA multihop",
        "Daita" => "DAITA",
        "QuantumResistance" => "Quantum-resistant",
        "Multihop" => "Multihop",
        "Shadowsocks" => "Shadowsocks",
        "Udp2Tcp" => "UDP-over-TCP",
        "LanSharing" => "LAN sharing",
        "DnsContentBlockers" => "DNS blocking",
        "CustomDns" => "Custom DNS",
        "LockdownMode" => "Lockdown",
        "SplitTunneling" => "Split tunnelling",
        "ServerIpOverride" => "IP override",
        "CustomMtu" => "Custom MTU",
        other => other,
    }
    .to_string()
}

unsafe fn wifi_state() -> (bool, String, u32) {
    let mut ver = 0u32;
    let mut h = HANDLE::default();
    if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
        return (false, String::new(), 0);
    }
    let mut result = (false, String::new(), 0u32);
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() {
        let n = (*list).dwNumberOfItems as usize;
        let first = (*list).InterfaceInfo.as_ptr();
        for i in 0..n {
            let info = &*first.add(i);
            if info.isState != wlan_interface_state_connected {
                continue;
            }
            let mut size = 0u32;
            let mut data: *mut c_void = std::ptr::null_mut();
            if WlanQueryInterface(h, &info.InterfaceGuid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) == 0
                && !data.is_null()
            {
                let attr = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                let ssid = &attr.wlanAssociationAttributes.dot11Ssid;
                let len = (ssid.uSSIDLength as usize).min(32);
                let name = String::from_utf8_lossy(&ssid.ucSSID[..len]).to_string();
                result = (true, name, attr.wlanAssociationAttributes.wlanSignalQuality);
                WlanFreeMemory(data);
                break;
            }
        }
        WlanFreeMemory(list as *const c_void);
    }
    let _ = WlanCloseHandle(h, None);
    result
}

unsafe fn ethernet_up() -> bool {
    let mut size = 0u32;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_INCLUDE_GATEWAYS;
    let _ = GetAdaptersAddresses(0, flags, None, None, &mut size);
    if size == 0 {
        return false;
    }
    let mut buf = vec![0u8; size as usize + 64];
    let p = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
    if GetAdaptersAddresses(0, flags, None, Some(p), &mut size) != 0 {
        return false;
    }
    let mut cur = p;
    while !cur.is_null() {
        let a = &*cur;
        if a.IfType == 6 && a.OperStatus.0 == 1 && !a.FirstGatewayAddress.is_null() {
            return true;
        }
        cur = a.Next;
    }
    false
}

unsafe fn bluetooth_state() -> (bool, u32) {
    let params = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32 };
    let mut radio = HANDLE::default();
    let Ok(hf) = BluetoothFindFirstRadio(&params, &mut radio) else { return (false, 0) };
    let mut connected = 0u32;
    let mut sp: BLUETOOTH_DEVICE_SEARCH_PARAMS = zeroed();
    sp.dwSize = size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32;
    sp.fReturnConnected = TRUE;
    sp.hRadio = radio;
    let mut info: BLUETOOTH_DEVICE_INFO = zeroed();
    info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
    if let Ok(hd) = BluetoothFindFirstDevice(&sp, &mut info) {
        connected += 1;
        while BluetoothFindNextDevice(hd, &mut info).is_ok() {
            connected += 1;
        }
        let _ = BluetoothFindDeviceClose(hd);
    }
    let _ = BluetoothFindRadioClose(hf);
    let _ = CloseHandle(radio);
    (true, connected)
}

fn worker() {
    let mut tick = 0u32;
    let mut vpn = (false, false, String::new(), Vpn::default());
    let mut bt = (false, 0u32);
    loop {
        unsafe {
            let (wifi_up, ssid, signal) = wifi_state();
            let eth_up = ethernet_up();
            if tick % 2 == 0 {
                vpn = vpn_status();
            }
            if tick % 5 == 0 {
                bt = bluetooth_state();
            }
            let n = Net {
                wifi_up,
                ssid,
                signal,
                eth_up,
                bt_present: bt.0,
                bt_connected: bt.1,
                vpn_known: vpn.0,
                vpn_connected: vpn.1,
                vpn_text: vpn.2.clone(),
                vpn: vpn.3.clone(),
            };
            if let Ok(mut g) = NET.lock() {
                *g = Some(n);
            }
        }
        tick = tick.wrapping_add(1);
        std::thread::sleep(std::time::Duration::from_millis(2000));
    }
}
