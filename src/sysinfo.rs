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
    /// the PC has Wi-Fi, and whether its radio is on
    pub wifi_present: bool,
    pub wifi_on: bool,
    /// the Wi-Fi networks in range, strongest first
    pub networks: Vec<WifiNet>,
    /// the USB drives plugged in
    pub drives: Vec<crate::usb::Drive>,
}

#[derive(Clone, Default, PartialEq)]
pub struct WifiNet {
    pub ssid: String,
    pub signal: u32, // 0..=100
    pub secured: bool,
    pub connected: bool,
    /// the saved profile it connects with (empty: never joined)
    pub profile: String,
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
    crate::open::open(uri, "");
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

/// A sound output (speakers, headphones, a monitor's speakers, ...).
#[derive(Clone, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub default: bool,
}

thread_local! {
    static OUTPUTS: std::cell::RefCell<Vec<Output>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The sound outputs as last read (see `read_outputs`).
pub fn outputs() -> Vec<Output> {
    OUTPUTS.with(|o| o.borrow().clone())
}

/// Read the connected sound outputs again (when the volume menu opens, and after a switch).
pub fn read_outputs() {
    let list = unsafe { list_outputs() }.unwrap_or_default();
    OUTPUTS.with(|o| *o.borrow_mut() = list);
}

unsafe fn list_outputs() -> Option<Vec<Output>> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let def = en.GetDefaultAudioEndpoint(eRender, eConsole).ok().and_then(|d| d.GetId().ok()).map(|p| {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    });
    let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
    let name_key = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let mut out = Vec::new();
    for i in 0..all.GetCount().unwrap_or(0) {
        let Ok(dev) = all.Item(i) else { continue };
        let Ok(p) = dev.GetId() else { continue };
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        let name = dev
            .OpenPropertyStore(STGM_READ)
            .ok()
            .and_then(|st| st.GetValue(&name_key).ok())
            .and_then(|v| PropVariantToStringAlloc(&v).ok())
            .map(|p| {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const c_void));
                s
            })
            .unwrap_or_else(|| "Sound output".to_string());
        out.push(Output { default: def.as_deref() == Some(id.as_str()), id, name });
    }
    Some(out)
}

/// Make `id` the default sound output, for every kind of sound (like picking it in the Windows
/// sound flyout). Windows has no public call for this; this is the interface its own sound
/// settings use (IPolicyConfig), as tools like EarTrumpet do.
pub fn set_default_output(id: &str) {
    use windows::core::Interface;
    unsafe {
        const CLSID_POLICY_CONFIG: windows::core::GUID = windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
        const IID_POLICY_CONFIG: windows::core::GUID = windows::core::GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
        let Ok(unk) = CoCreateInstance::<_, windows::core::IUnknown>(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) else {
            crate::util::log("audio: the policy config interface is not available");
            return;
        };
        let mut pc: *mut c_void = std::ptr::null_mut();
        if unk.query(&IID_POLICY_CONFIG, &mut pc).is_err() || pc.is_null() {
            crate::util::log("audio: IPolicyConfig is not available");
            return;
        }
        // vtable: IUnknown (3), then 10 methods before SetDefaultEndpoint(id, role)
        let vt = *(pc as *const *const usize);
        let set: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> windows::core::HRESULT = std::mem::transmute(*vt.add(13));
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
        let w = wide(id);
        for role in [eConsole, eMultimedia, eCommunications] {
            let hr = set(pc, PCWSTR(w.as_ptr()), role.0);
            if hr.is_err() {
                crate::util::log(&format!("audio: switching output failed ({hr:?})"));
            }
        }
        release(pc);
    }
    read_outputs();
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
    use windows::core::w;
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    // (not %ProgramFiles%: any program can change that, and AWM runs what it finds here)
    let pf = crate::startup::reg_text(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion"), w!("ProgramFilesDir")).unwrap_or_else(|| "C:\\Program Files".into());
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

/// Eject a USB drive in the background; how it went shows in the USB menu.
pub fn eject_drive(letter: char) {
    if let Ok(mut g) = EJECT.lock() {
        *g = Some((letter, None));
    }
    std::thread::spawn(move || {
        let r = crate::usb::eject(letter);
        if let Ok(mut g) = EJECT.lock() {
            *g = Some((letter, Some(r)));
        }
        POKE.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

/// The last eject: its drive, and how it went (None: still going).
pub static EJECT: Mutex<Option<(char, Option<Result<(), String>>)>> = Mutex::new(None);

// ============================================================================
//  Wi-Fi: on/off, nearby networks, connect
// ============================================================================
static SCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static POKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Look for networks now (the network menu opened).
pub fn wifi_scan() {
    SCAN.store(true, std::sync::atomic::Ordering::Relaxed);
    POKE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Turn the Wi-Fi radio on or off, the way Windows' own Wi-Fi button does (Windows then uses
/// Ethernet, if it is plugged in). Runs in the background.
pub fn set_wifi(on: bool) {
    std::thread::spawn(move || unsafe {
        use windows::Devices::Radios::{Radio, RadioKind, RadioState};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = Radio::RequestAccessAsync().and_then(|o| o.join());
        let mut done = false;
        if let Ok(list) = Radio::GetRadiosAsync().and_then(|o| o.join()) {
            for i in 0..list.Size().unwrap_or(0) {
                let Ok(r) = list.GetAt(i) else { continue };
                if r.Kind().ok() != Some(RadioKind::WiFi) {
                    continue;
                }
                let st = if on { RadioState::On } else { RadioState::Off };
                match r.SetStateAsync(st).and_then(|o| o.join()) {
                    Ok(s) => {
                        done = true;
                        crate::util::log(&format!("wifi: turned {} ({:?})", if on { "on" } else { "off" }, s.0));
                    }
                    Err(e) => crate::util::log(&format!("wifi: switching failed: {e}")),
                }
            }
        }
        if !done {
            crate::util::log("wifi: no Wi-Fi radio to switch");
        }
        POKE.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

/// Join a network that has a saved profile; leave the current one with `None`.
pub fn wifi_connect(profile: Option<String>) {
    std::thread::spawn(move || unsafe {
        let mut ver = 0u32;
        let mut h = HANDLE::default();
        if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
            return;
        }
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() && (*list).dwNumberOfItems > 0 {
            let guid = (*list).InterfaceInfo[0].InterfaceGuid;
            let r = match &profile {
                Some(p) => {
                    let w = wide(p);
                    let params = WLAN_CONNECTION_PARAMETERS {
                        wlanConnectionMode: wlan_connection_mode_profile,
                        strProfile: PCWSTR(w.as_ptr()),
                        pDot11Ssid: std::ptr::null_mut(),
                        pDesiredBssidList: std::ptr::null_mut(),
                        dot11BssType: dot11_BSS_type_any,
                        dwFlags: 0,
                    };
                    WlanConnect(h, &guid, &params, None)
                }
                None => WlanDisconnect(h, &guid, None),
            };
            if r != 0 {
                crate::util::log(&format!("wifi: {} failed ({r})", if profile.is_some() { "connecting" } else { "disconnecting" }));
            }
        }
        if !list.is_null() {
            WlanFreeMemory(list as *const c_void);
        }
        let _ = WlanCloseHandle(h, None);
        POKE.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

/// The networks in range on interface `guid`, one entry per name, strongest first.
unsafe fn wifi_networks(h: HANDLE, guid: &windows::core::GUID) -> Vec<WifiNet> {
    let mut out: Vec<WifiNet> = Vec::new();
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    if WlanGetAvailableNetworkList(h, guid, 0, None, &mut list) != 0 || list.is_null() {
        return out;
    }
    let n = (*list).dwNumberOfItems as usize;
    let first = (*list).Network.as_ptr();
    for i in 0..n {
        let a = &*first.add(i);
        let len = (a.dot11Ssid.uSSIDLength as usize).min(32);
        if len == 0 {
            continue; // hidden network
        }
        let ssid = String::from_utf8_lossy(&a.dot11Ssid.ucSSID[..len]).to_string();
        let pl = a.strProfileName.iter().position(|c| *c == 0).unwrap_or(a.strProfileName.len());
        let net = WifiNet {
            ssid,
            signal: a.wlanSignalQuality,
            secured: a.bSecurityEnabled.as_bool(),
            connected: a.dwFlags & 1 != 0, // WLAN_AVAILABLE_NETWORK_CONNECTED
            profile: String::from_utf16_lossy(&a.strProfileName[..pl]),
        };
        match out.iter_mut().find(|x| x.ssid == net.ssid) {
            Some(x) => {
                x.connected |= net.connected;
                x.signal = x.signal.max(net.signal);
                if x.profile.is_empty() {
                    x.profile = net.profile;
                }
            }
            None => out.push(net),
        }
    }
    WlanFreeMemory(list as *const c_void);
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    out
}

struct WifiInfo {
    up: bool,
    ssid: String,
    signal: u32,
    present: bool,
    on: bool,
    nets: Vec<WifiNet>,
}

unsafe fn wifi_state() -> WifiInfo {
    let mut ver = 0u32;
    let mut h = HANDLE::default();
    let mut out = WifiInfo { up: false, ssid: String::new(), signal: 0, present: false, on: false, nets: Vec::new() };
    if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
        return out;
    }
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() {
        let n = (*list).dwNumberOfItems as usize;
        let first = (*list).InterfaceInfo.as_ptr();
        if n > 0 {
            let guid = (*first).InterfaceGuid;
            out.present = true;
            // the radio: on when every part of it is on, in software and by its hardware switch
            let mut size = 0u32;
            let mut data: *mut c_void = std::ptr::null_mut();
            if WlanQueryInterface(h, &guid, wlan_intf_opcode_radio_state, None, &mut size, &mut data, None) == 0 && !data.is_null() {
                let rs = &*(data as *const WLAN_RADIO_STATE);
                let k = (rs.dwNumberOfPhys as usize).min(rs.PhyRadioState.len());
                out.on = k > 0 && rs.PhyRadioState[..k].iter().all(|p| p.dot11SoftwareRadioState == dot11_radio_state_on && p.dot11HardwareRadioState == dot11_radio_state_on);
                WlanFreeMemory(data);
            }
            if out.on {
                if SCAN.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    let _ = WlanScan(h, &guid, None, None, None);
                }
                out.nets = wifi_networks(h, &guid);
            }
        }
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
                out.up = true;
                out.ssid = name;
                out.signal = attr.wlanAssociationAttributes.wlanSignalQuality;
                WlanFreeMemory(data);
                break;
            }
        }
        WlanFreeMemory(list as *const c_void);
    }
    let _ = WlanCloseHandle(h, None);
    out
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
            let wf = wifi_state();
            let eth_up = ethernet_up();
            if tick % 2 == 0 {
                vpn = vpn_status();
            }
            if tick % 5 == 0 {
                bt = bluetooth_state();
            }
            let n = Net {
                wifi_up: wf.up,
                ssid: wf.ssid,
                signal: wf.signal,
                wifi_present: wf.present,
                wifi_on: wf.on,
                networks: wf.nets,
                drives: crate::usb::list(),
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
        // every 2 s, or at once when something changed (a switch, a scan asked for)
        for _ in 0..20 {
            if POKE.swap(false, std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
