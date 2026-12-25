use crate::config::AppConfig;
use crate::logger::log_event;
use crate::network::NetworkState;
use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageFormat};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FillRect, GetDC, GetDIBits,
    GetMonitorInfoW, InvalidateRect, MonitorFromWindow, ReleaseDC, SelectObject, SetBkMode,
    SetDIBitsToDevice, SetStretchBltMode, SetTextColor, StretchBlt, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    HBITMAP, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, DrawIconEx, GetClientRect, GetCursorInfo,
    GetIconInfo, GetMessageW, GetSystemMetrics, GetWindowLongW, GetWindowRect, RegisterClassW,
    SetWindowLongW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, CURSORINFO, CURSOR_SHOWING, CW_USEDEFAULT, DI_NORMAL, GWL_STYLE, ICONINFO, MSG,
    SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SW_SHOW, WM_DESTROY, WM_KEYDOWN, WM_PAINT,
    WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

pub const VIRTUAL_SCREEN_PORT: u16 = 45896;
const FMT_JPEG: u8 = 1;
const FMT_TILE_JPEG: u8 = 2;
const FMT_PONG: u8 = 3;
const FMT_ENCRYPTED: u8 = 0xFE;
const TILE_SZ: usize = 128;

// Driver virtual MttVDD (IddCx) empaquetado directamente dentro de compartirpc.exe (~189 KB)
const VDD_CAT: &[u8] = include_bytes!("../driver/x64/MttVDD.cat");
const VDD_DLL: &[u8] = include_bytes!("../driver/x64/MttVDD.dll");
const VDD_INF: &[u8] = include_bytes!("../driver/x64/MttVDD.inf");
const VDD_XML: &[u8] = include_bytes!("../driver/x64/vdd_settings.xml");

static SENDER_ACTIVE: AtomicBool = AtomicBool::new(false);
static VIEWER_OPEN: AtomicBool = AtomicBool::new(false);
static VIEWER_INTERACTIVE: AtomicBool = AtomicBool::new(false);
static DID_EXTEND_DISPLAY: AtomicBool = AtomicBool::new(false);
static VIEWER_HWND: AtomicIsize = AtomicIsize::new(0);
static VIEWER_PEER_IP: Mutex<Option<String>> = Mutex::new(None);
static VIEWER_UDP: Mutex<Option<UdpSocket>> = Mutex::new(None);

pub fn restore_display_on_exit() {
    if DID_EXTEND_DISPLAY.swap(false, Ordering::SeqCst) {
        let _ = std::process::Command::new("DisplaySwitch.exe")
            .arg("/internal")
            .spawn();
        log_event("Pantalla virtual: restaurado a solo pantalla interna (/internal)");
    }
}

pub fn set_viewer_interactive(on: bool) {
    VIEWER_INTERACTIVE.store(on, Ordering::SeqCst);
}

fn send_viewer_abs_mouse(x: i32, y: i32, w: i32, h: i32) {
    let nx = ((x.clamp(0, w.max(1)) as f32 / w.max(1) as f32) * 65535.0) as u16;
    let ny = ((y.clamp(0, h.max(1)) as f32 / h.max(1) as f32) * 65535.0) as u16;
    let Some(ip) = VIEWER_PEER_IP.lock().ok().and_then(|g| g.clone()) else {
        return;
    };
    let pkt = crate::protocol::UdpInputPacket::MouseMoveAbs { nx, ny }.to_bytes();
    if let Ok(mut g) = VIEWER_UDP.lock() {
        let sock = g.get_or_insert_with(|| {
            UdpSocket::bind("0.0.0.0:0").expect("udp viewer socket")
        });
        if let Some(enc) = crate::crypto::encrypt_bytes(&pkt) {
            let mut out = Vec::with_capacity(1 + enc.len());
            out.push(0xFE);
            out.extend_from_slice(&enc);
            let _ = sock.send_to(&out, (ip.as_str(), crate::protocol::KVM_UDP_PORT));
        } else {
            let _ = sock.send_to(&pkt, (ip.as_str(), crate::protocol::KVM_UDP_PORT));
        }
    }
}

#[derive(Clone, Debug)]
pub struct MonitorEntry {
    pub index: usize,
    #[allow(dead_code)]
    pub device_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
}

impl MonitorEntry {
    pub fn label(&self) -> String {
        let tag = if self.is_primary { "Principal" } else { "Secundario / Virtual" };
        format!("Monitor {} · {}x{} ({tag})", self.index + 1, self.width, self.height)
    }
}

pub fn driver_extract_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("CompartirPC").join("driver")
}

/// Comprueba rápidamente si el driver MttVDD ya está registrado en Windows.
pub fn is_vdd_installed() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let out = std::process::Command::new("pnputil")
        .args(["/enum-drivers"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(o) = out {
        let txt = String::from_utf8_lossy(&o.stdout).to_ascii_lowercase();
        return txt.contains("mttvdd") || txt.contains("virtual display driver");
    }
    false
}

/// Extrae el driver MttVDD empaquetado, crea el dispositivo Root\MttVDD y lo instala con setupapi/newdev.
pub fn install_embedded_vdd() {
    thread::spawn(|| {
        let dir = driver_extract_dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            log_event(format!("ERROR creando carpeta del driver: {e}"));
            return;
        }
        let writes = [
            ("MttVDD.cat", VDD_CAT),
            ("MttVDD.dll", VDD_DLL),
            ("MttVDD.inf", VDD_INF),
            ("vdd_settings.xml", VDD_XML),
        ];
        for (name, bytes) in writes {
            if let Err(e) = fs::write(dir.join(name), bytes) {
                log_event(format!("ERROR extrayendo {name}: {e}"));
                return;
            }
        }

        let inf = dir.join("MttVDD.inf");
        let ps_script_path = dir.join("install_vdd.ps1");
        let xml_path = dir.join("vdd_settings.xml");

        // Script elevado que copia vdd_settings.xml, añade el driver al store y crea el adaptador Root\MttVDD
        let ps_script = format!(
            r#"
$ErrorActionPreference = 'Stop'
$inf = '{inf}'
$xmlSrc = '{xml}'
New-Item -ItemType Directory -Force -Path 'C:\VirtualDisplayDriver' | Out-Null
Copy-Item -Path $xmlSrc -Destination 'C:\VirtualDisplayDriver\vdd_settings.xml' -Force

pnputil /add-driver "$inf" /install | Out-Host

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class VddInstaller {{
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid ClassGuid, IntPtr hwndParent);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern bool SetupDiCreateDeviceInfoW(IntPtr DeviceInfoSet, string DeviceName, ref Guid ClassGuid, string DeviceDescription, IntPtr hwndParent, uint CreationFlags, ref SP_DEVINFO_DATA DeviceInfoData);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern bool SetupDiSetDeviceRegistryPropertyW(IntPtr DeviceInfoSet, ref SP_DEVINFO_DATA DeviceInfoData, uint Property, byte[] PropertyBuffer, uint PropertyBufferSize);
    [DllImport("setupapi.dll", SetLastError=true)]
    public static extern bool SetupDiCallClassInstaller(uint InstallFunction, IntPtr DeviceInfoSet, ref SP_DEVINFO_DATA DeviceInfoData);
    [DllImport("setupapi.dll", SetLastError=true)]
    public static extern bool SetupDiDestroyDeviceInfoList(IntPtr DeviceInfoSet);
    [DllImport("newdev.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern bool UpdateDriverForPlugAndPlayDevicesW(IntPtr hwndParent, string HardwareId, string FullInfPath, uint InstallFlags, out bool bRebootRequired);
    [StructLayout(LayoutKind.Sequential)]
    public struct SP_DEVINFO_DATA {{
        public uint cbSize;
        public Guid ClassGuid;
        public uint DevInst;
        public IntPtr Reserved;
    }}
    public static void Install(string infPath) {{
        Guid displayGuid = new Guid("4D36E968-E325-11CE-BFC1-08002BE10318");
        IntPtr set = SetupDiCreateDeviceInfoList(ref displayGuid, IntPtr.Zero);
        if (set == new IntPtr(-1)) throw new Exception("SetupDiCreateDeviceInfoList failed");
        try {{
            SP_DEVINFO_DATA data = new SP_DEVINFO_DATA();
            data.cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA));
            if (!SetupDiCreateDeviceInfoW(set, "Display", ref displayGuid, "Virtual Display Driver", IntPtr.Zero, 1, ref data)) {{
                throw new Exception("SetupDiCreateDeviceInfoW failed: " + Marshal.GetLastWin32Error());
            }}
            byte[] hwid = System.Text.Encoding.Unicode.GetBytes("Root\\MttVDD\0\0");
            if (!SetupDiSetDeviceRegistryPropertyW(set, ref data, 1, hwid, (uint)hwid.Length)) {{
                throw new Exception("SetupDiSetDeviceRegistryPropertyW failed: " + Marshal.GetLastWin32Error());
            }}
            if (!SetupDiCallClassInstaller(0x19, set, ref data)) {{
                throw new Exception("DIF_REGISTERDEVICE failed: " + Marshal.GetLastWin32Error());
            }}
            bool reboot = false;
            if (!UpdateDriverForPlugAndPlayDevicesW(IntPtr.Zero, "Root\\MttVDD", infPath, 1, out reboot)) {{
                throw new Exception("UpdateDriverForPlugAndPlayDevicesW failed: " + Marshal.GetLastWin32Error());
            }}
        }} finally {{
            SetupDiDestroyDeviceInfoList(set);
        }}
    }}
}}
"@

[VddInstaller]::Install($inf)
"#,
            inf = inf.display().to_string().replace('\'', "''"),
            xml = xml_path.display().to_string().replace('\'', "''"),
        );

        if let Err(e) = fs::write(&ps_script_path, ps_script) {
            log_event(format!("ERROR escribiendo install_vdd.ps1: {e}"));
            return;
        }

        log_event("Creando adaptador virtual Root\\MttVDD (acepta el aviso de Administrador)...");
        let launch_cmd = format!(
            "Start-Process -FilePath powershell -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{}\"' -Verb RunAs -Wait",
            ps_script_path.display()
        );
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &launch_cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        // Extender escritorio automáticamente tras instalar
        let _ = std::process::Command::new("DisplaySwitch.exe")
            .arg("/extend")
            .spawn();
        log_event("Instalación MttVDD completada. Comprueba si ya aparece Monitor 2.");
    });
}

unsafe extern "system" fn enum_monitors_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<MonitorEntry>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut MONITORINFO).as_bool() {
        let r = info.monitorInfo.rcMonitor;
        let name_end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let dev = String::from_utf16_lossy(&info.szDevice[..name_end]);
        let is_primary = (info.monitorInfo.dwFlags & 1) != 0;
        list.push(MonitorEntry {
            index: list.len(),
            device_name: dev,
            x: r.left,
            y: r.top,
            width: (r.right - r.left).max(1),
            height: (r.bottom - r.top).max(1),
            is_primary,
        });
    }
    BOOL(1)
}

pub fn list_monitors() -> Vec<MonitorEntry> {
    let mut list: Vec<MonitorEntry> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitors_proc),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    list
}

fn pick_monitor(monitor_pref: u32) -> (i32, i32, i32, i32) {
    let monitors = list_monitors();
    if monitors.is_empty() {
        unsafe {
            return (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN).max(1),
                GetSystemMetrics(SM_CYSCREEN).max(1),
            );
        }
    }

    let chosen = if monitor_pref == 0 {
        monitors
            .iter()
            .find(|m| !m.is_primary)
            .or_else(|| monitors.first())
    } else {
        monitors
            .get((monitor_pref - 1) as usize)
            .or_else(|| monitors.first())
    };

    match chosen {
        Some(m) => (m.x, m.y, m.width, m.height),
        None => (0, 0, 1280, 720),
    }
}

struct FrameBuffer {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

static LATEST_FRAME: Mutex<Option<FrameBuffer>> = Mutex::new(None);

pub fn set_sender_active(active: bool) {
    SENDER_ACTIVE.store(active, Ordering::SeqCst);
    if !active {
        restore_display_on_exit();
    }
    log_event(if active {
        "Pantalla virtual: transmisión JPEG ACTIVADA".to_string()
    } else {
        "Pantalla virtual: transmisión DETENIDA".to_string()
    });
}

pub fn is_sender_active() -> bool {
    SENDER_ACTIVE.load(Ordering::Relaxed)
}

pub fn start_virtual_screen_sender(
    config: Arc<Mutex<AppConfig>>,
    net_state: Arc<Mutex<NetworkState>>,
) {
    thread::Builder::new()
        .name("vscreen-sender".to_string())
        .spawn(move || loop {
            if !SENDER_ACTIVE.load(Ordering::Relaxed) {
                restore_display_on_exit();
                thread::sleep(Duration::from_millis(250));
                continue;
            }

            let peer_ip = net_state
                .lock()
                .ok()
                .and_then(|s| {
                    let ip = s.active_peer_ip.as_ref()?;
                    s.discovered_peers
                        .iter()
                        .find(|p| &p.ip == ip && p.is_online())
                        .map(|p| p.ip.clone())
                });
            let Some(ip) = peer_ip else {
                restore_display_on_exit();
                thread::sleep(Duration::from_millis(500));
                continue;
            };

            let (fps, monitor_pref, target_res) = config
                .lock()
                .map(|c| {
                    (
                        c.virtual_screen_fps.clamp(5, 60),
                        c.virtual_screen_monitor,
                        c.virtual_screen_res.clone(),
                    )
                })
                .unwrap_or((30, 0, "1280x720".to_string()));
            let frame_delay = Duration::from_millis((1000 / fps as u64).max(16));
            let (out_w, out_h) = match target_res.as_str() {
                "1920x1080" => (1920, 1080),
                "1280x720" => (1280, 720),
                _ => (960, 540),
            };

            let Ok(addr) = format!("{ip}:{VIRTUAL_SCREEN_PORT}").parse() else {
                thread::sleep(Duration::from_millis(500));
                continue;
            };
            let stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(1200)) {
                Ok(s) => s,
                Err(_) => {
                    // Si el visor del otro PC está cerrado, aseguramos volver a pantalla interna
                    restore_display_on_exit();
                    thread::sleep(Duration::from_millis(600));
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

            // Solo extender la pantalla virtual cuando el otro PC ABRE el visor.
            // Cuando lo cierre o desconecte, se restaurará automáticamente (/internal).
            if list_monitors().len() == 1 && is_vdd_installed() {
                let _ = std::process::Command::new("DisplaySwitch.exe")
                    .arg("/extend")
                    .spawn();
                DID_EXTEND_DISPLAY.store(true, Ordering::SeqCst);
                log_event("Pantalla virtual: extendiendo monitor virtual (/extend)");
                thread::sleep(Duration::from_millis(500));
            }

            let (mx, my, mw, mh) = pick_monitor(monitor_pref);
            log_event(format!("Pantalla virtual JPEG -> transmitiendo ({mw}x{mh} en {mx},{my}) a {ip}"));

            // Pipeline de 2 hilos: captura/codificación en paralelo al envío TCP (cero backlog)
            // Mutex compartido para responder FMT_PONG al instante sin esperar al siguiente frame
            let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(2);
            let alive = Arc::new(AtomicBool::new(true));
            let alive_net = Arc::clone(&alive);
            let alive_ping = Arc::clone(&alive);
            let ping_stream_opt = stream.try_clone().ok();
            let stream_writer = Arc::new(Mutex::new(stream));
            let pong_writer = Arc::clone(&stream_writer);
            if let Some(mut ping_stream) = ping_stream_opt {
                thread::spawn(move || {
                    let mut pbuf = [0u8; 8];
                    let _ = ping_stream.set_read_timeout(Some(Duration::from_millis(500)));
                    while alive_ping.load(Ordering::Relaxed) {
                        match ping_stream.read_exact(&mut pbuf) {
                            Ok(()) => {
                                let ts = u64::from_le_bytes(pbuf).max(1);
                                let mut pong_pkt = [0u8; 9];
                                pong_pkt[0] = FMT_PONG;
                                pong_pkt[1..9].copy_from_slice(&ts.to_le_bytes());
                                if let Ok(mut w) = pong_writer.lock() {
                                    if w.write_all(&pong_pkt).is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                                ) =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            let send_handle = thread::spawn(move || {
                let mut sent_frames = 0u32;
                let mut sent_bytes = 0usize;
                let mut stat_tick = std::time::Instant::now();
                let mut last_mode;
                while alive_net.load(Ordering::Relaxed) {
                    let Ok(packet) = rx.recv_timeout(Duration::from_millis(100)) else {
                        continue;
                    };
                    if packet.is_empty() {
                        continue;
                    }
                    last_mode = if packet[0] == FMT_TILE_JPEG { "TILE" } else { "FULL" };
                    let write_err = stream_writer
                        .lock()
                        .map(|mut w| {
                            if let Some(enc) = crate::crypto::encrypt_bytes(&packet) {
                                let len = enc.len() as u32;
                                w.write_all(&[FMT_ENCRYPTED]).is_err()
                                    || w.write_all(&len.to_le_bytes()).is_err()
                                    || w.write_all(&enc).is_err()
                            } else {
                                w.write_all(&packet).is_err()
                            }
                        })
                        .unwrap_or(true);
                    if write_err {
                        alive_net.store(false, Ordering::SeqCst);
                        break;
                    }
                    sent_frames += 1;
                    sent_bytes += packet.len();
                    if stat_tick.elapsed() >= Duration::from_secs(2) {
                        let fps = sent_frames as f32 / stat_tick.elapsed().as_secs_f32();
                        let kb = (sent_bytes / sent_frames.max(1) as usize) / 1024;
                        log_event(format!("VSTREAM [{last_mode}]: {fps:.1} FPS · ~{kb} KB/frame"));
                        sent_frames = 0;
                        sent_bytes = 0;
                        stat_tick = std::time::Instant::now();
                    }
                }
            });

            let mut dxgi: Option<crate::dxgi_capture::DxgiCapturer> =
                match crate::dxgi_capture::DxgiCapturer::new_for_monitor(mx, my) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        log_event(format!("DXGI no disponible ({e}), usando respaldo GDI"));
                        None
                    }
                };
            let mut capturer = GdiCapturer::new();
            let mut bgra_buf: Vec<u8> = Vec::new();
            let mut rgb_buf: Vec<u8> = Vec::new();
            let mut tile_rgb: Vec<u8> = Vec::with_capacity(TILE_SZ * TILE_SZ * 3);
            let mut tile_jpeg: Vec<u8> = Vec::with_capacity(32 * 1024);
            let mut prev_tile_hashes: Vec<u64> = Vec::new();
            let mut prev_dims: (u32, u32) = (0, 0);
            let mut last_full_at = std::time::Instant::now() - Duration::from_secs(10);
            let mut dxgi_retry_at = std::time::Instant::now() + Duration::from_secs(3);
            let mut adaptive_q: u8 = 85;

            while SENDER_ACTIVE.load(Ordering::Relaxed) && alive.load(Ordering::Relaxed) {
                let frame_start = std::time::Instant::now();
                let (cx, cy, cw, ch) = pick_monitor(monitor_pref);
                let draw_cursor = config
                    .lock()
                    .map(|c| c.show_remote_cursor)
                    .unwrap_or(true);

                // Si cambió el monitor elegido, recrear DXGI
                if let Some(d) = dxgi.as_ref() {
                    if !d.matches_monitor(cx, cy) {
                        dxgi = crate::dxgi_capture::DxgiCapturer::new_for_monitor(cx, cy).ok();
                    }
                } else if dxgi_retry_at <= std::time::Instant::now() {
                    dxgi = crate::dxgi_capture::DxgiCapturer::new_for_monitor(cx, cy).ok();
                    dxgi_retry_at = std::time::Instant::now() + Duration::from_secs(5);
                }

                let captured: Option<(u32, u32, u64)> = if let Some(d) = dxgi.as_mut() {
                    match d.capture_into_bgra(4, out_w as u32, out_h as u32, draw_cursor, &mut bgra_buf) {
                        crate::dxgi_capture::DxgiFrameResult::Frame {
                            width,
                            height,
                            cursor_hash,
                        } => Some((width, height, cursor_hash)),
                        crate::dxgi_capture::DxgiFrameResult::Unchanged => None,
                        crate::dxgi_capture::DxgiFrameResult::Lost => {
                            log_event("DXGI acceso perdido, cambiando a respaldo GDI temporalmente");
                            dxgi = None;
                            dxgi_retry_at = std::time::Instant::now() + Duration::from_secs(3);
                            capturer.capture_bgra(cx, cy, cw, ch, out_w, out_h, draw_cursor, &mut bgra_buf)
                        }
                    }
                } else {
                    capturer.capture_bgra(cx, cy, cw, ch, out_w, out_h, draw_cursor, &mut bgra_buf)
                };

                if let Some((w, h, _cursor_hash)) = captured {
                    let cols = (w as usize + TILE_SZ - 1) / TILE_SZ;
                    let rows = (h as usize + TILE_SZ - 1) / TILE_SZ;
                    let total_tiles = cols * rows;

                    let need_keyframe = prev_dims != (w, h)
                        || prev_tile_hashes.len() != total_tiles
                        || last_full_at.elapsed() >= Duration::from_secs(10);

                    if need_keyframe {
                        prev_tile_hashes.resize(total_tiles, 0);
                        prev_dims = (w, h);
                        for ty in 0..rows {
                            for tx_i in 0..cols {
                                prev_tile_hashes[ty * cols + tx_i] =
                                    hash_bgra_tile(&bgra_buf, w as usize, h as usize, tx_i * TILE_SZ, ty * TILE_SZ);
                            }
                        }
                        if let Some(pkt) = encode_full_jpeg_packet(&bgra_buf, w, h, &mut rgb_buf, adaptive_q.clamp(58, 82)) {
                            last_full_at = std::time::Instant::now();
                            let _ = tx.try_send(pkt);
                        }
                    } else {
                        let mut dirty: Vec<(usize, usize, u64)> = Vec::new();
                        for ty in 0..rows {
                            for tx_i in 0..cols {
                                let idx = ty * cols + tx_i;
                                let hv = hash_bgra_tile(&bgra_buf, w as usize, h as usize, tx_i * TILE_SZ, ty * TILE_SZ);
                                if hv != prev_tile_hashes[idx] {
                                    dirty.push((tx_i, ty, hv));
                                }
                            }
                        }

                        if !dirty.is_empty() {
                            let dirty_pct = dirty.len() * 100 / total_tiles.max(1);
                            // Calidad adaptativa: baja suave a Q62 con vídeo/scroll y sube a Q85 en texto quieto
                            if dirty_pct > 35 {
                                adaptive_q = adaptive_q.saturating_sub(4).max(62);
                            } else if dirty_pct <= 12 {
                                adaptive_q = (adaptive_q + 2).min(85);
                            }

                            // Si cambió más del 55% de la pantalla, mandamos keyframe completo
                            if dirty_pct > 55 {
                                for &(tx_i, ty, hv) in &dirty {
                                    prev_tile_hashes[ty * cols + tx_i] = hv;
                                }
                                if let Some(pkt) = encode_full_jpeg_packet(&bgra_buf, w, h, &mut rgb_buf, adaptive_q.clamp(58, 78)) {
                                    last_full_at = std::time::Instant::now();
                                    let _ = tx.try_send(pkt);
                                }
                            } else {
                                // Delta por bloques con calidad adaptativa (Q62..Q85)
                                let mut pkt: Vec<u8> = Vec::with_capacity(dirty.len() * 4096 + 16);
                                pkt.push(FMT_TILE_JPEG);
                                pkt.extend_from_slice(&w.to_le_bytes());
                                pkt.extend_from_slice(&h.to_le_bytes());
                                pkt.extend_from_slice(&(dirty.len() as u16).to_le_bytes());

                                let mut ok = true;
                                for &(tx_i, ty, hv) in &dirty {
                                    prev_tile_hashes[ty * cols + tx_i] = hv;
                                    let x0 = tx_i * TILE_SZ;
                                    let y0 = ty * TILE_SZ;
                                    let tw = TILE_SZ.min(w as usize - x0);
                                    let th = TILE_SZ.min(h as usize - y0);

                                    tile_rgb.resize(tw * th * 3, 0);
                                    for row in 0..th {
                                        let s_off = ((y0 + row) * w as usize + x0) * 4;
                                        let d_off = row * tw * 3;
                                        for col in 0..tw {
                                            let si = s_off + col * 4;
                                            let di = d_off + col * 3;
                                            tile_rgb[di] = bgra_buf[si + 2];
                                            tile_rgb[di + 1] = bgra_buf[si + 1];
                                            tile_rgb[di + 2] = bgra_buf[si];
                                        }
                                    }

                                    tile_jpeg.clear();
                                    let mut enc = JpegEncoder::new_with_quality(&mut tile_jpeg, adaptive_q);
                                    if enc.encode(&tile_rgb, tw as u32, th as u32, ColorType::Rgb8.into()).is_err() {
                                        ok = false;
                                        break;
                                    }

                                    pkt.extend_from_slice(&(x0 as u16).to_le_bytes());
                                    pkt.extend_from_slice(&(y0 as u16).to_le_bytes());
                                    pkt.extend_from_slice(&(tw as u16).to_le_bytes());
                                    pkt.extend_from_slice(&(th as u16).to_le_bytes());
                                    pkt.extend_from_slice(&(tile_jpeg.len() as u32).to_le_bytes());
                                    pkt.extend_from_slice(&tile_jpeg);
                                }

                                if ok {
                                    let _ = tx.try_send(pkt);
                                }
                            }
                        }
                    }
                }
                let rem = frame_delay.saturating_sub(frame_start.elapsed());
                if !rem.is_zero() {
                    thread::sleep(rem);
                }
            }

            alive.store(false, Ordering::SeqCst);
            drop(tx);
            let _ = send_handle.join();
            restore_display_on_exit();
        })
        .ok();
}

fn hash_bgra_tile(bgra: &[u8], w: usize, h: usize, x0: usize, y0: usize) -> u64 {
    let tw = TILE_SZ.min(w.saturating_sub(x0));
    let th = TILE_SZ.min(h.saturating_sub(y0));
    let row_bytes = tw * 4;
    // Escaneo completo (100% de píxeles en bloques u64) para no dejar jamás restos de cursor
    let mut hv: u64 = 0xcbf29ce484222325;
    for y in 0..th {
        let start = ((y0 + y) * w + x0) * 4;
        let end = start + row_bytes;
        if end > bgra.len() {
            break;
        }
        let row = &bgra[start..end];
        let mut chunks = row.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            hv ^= v;
            hv = hv.wrapping_mul(0x100000001b3);
        }
        for &b in chunks.remainder() {
            hv ^= b as u64;
            hv = hv.wrapping_mul(0x100000001b3);
        }
    }
    hv
}

fn encode_full_jpeg_packet(
    bgra_buf: &[u8],
    w: u32,
    h: u32,
    rgb_buf: &mut Vec<u8>,
    quality: u8,
) -> Option<Vec<u8>> {
    let rgb_len = (w * h * 3) as usize;
    if rgb_buf.len() != rgb_len {
        rgb_buf.resize(rgb_len, 0);
    }
    for (dst, src) in rgb_buf.chunks_exact_mut(3).zip(bgra_buf.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    }
    let mut pkt = Vec::with_capacity(192 * 1024);
    pkt.push(FMT_JPEG);
    pkt.extend_from_slice(&w.to_le_bytes());
    pkt.extend_from_slice(&h.to_le_bytes());
    pkt.extend_from_slice(&0u32.to_le_bytes()); // placeholder len

    let mut enc = JpegEncoder::new_with_quality(&mut pkt, quality);
    enc.encode(rgb_buf, w, h, ColorType::Rgb8.into()).ok()?;
    let jpeg_len = (pkt.len() - 13) as u32;
    pkt[9..13].copy_from_slice(&jpeg_len.to_le_bytes());
    Some(pkt)
}

struct GdiCapturer {
    mem_dc: HDC,
    bmp: HBITMAP,
    cached_w: i32,
    cached_h: i32,
}

impl GdiCapturer {
    fn new() -> Self {
        Self {
            mem_dc: HDC::default(),
            bmp: HBITMAP::default(),
            cached_w: 0,
            cached_h: 0,
        }
    }

    fn capture_bgra(
        &mut self,
        x: i32,
        y: i32,
        src_w: i32,
        src_h: i32,
        dst_w: i32,
        dst_h: i32,
        draw_cursor: bool,
        bgra: &mut Vec<u8>,
    ) -> Option<(u32, u32, u64)> {
        unsafe {
            let src_w = src_w.max(1);
            let src_h = src_h.max(1);
            let w = dst_w.max(1).min(src_w);
            let h = dst_h.max(1).min(src_h);
            static LAST_CAP_LOG: Mutex<(i32, i32, i32, i32, i32, i32)> =
                Mutex::new((0, 0, 0, 0, 0, 0));
            if let Ok(mut prev) = LAST_CAP_LOG.lock() {
                if *prev != (x, y, src_w, src_h, w, h) {
                    *prev = (x, y, src_w, src_h, w, h);
                    log_event(format!(
                        "CAPTURA: origen=({x},{y}) real={src_w}x{src_h} salida={w}x{h}"
                    ));
                }
            }

            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }

            // Reutilizar mem_dc y bmp entre fotogramas (ahorra una llamada kernel por frame)
            if self.mem_dc.is_invalid() || self.cached_w != w || self.cached_h != h {
                if !self.bmp.is_invalid() {
                    let _ = DeleteObject(self.bmp);
                }
                if !self.mem_dc.is_invalid() {
                    let _ = DeleteDC(self.mem_dc);
                }
                self.mem_dc = CreateCompatibleDC(screen_dc);
                self.bmp = CreateCompatibleBitmap(screen_dc, w, h);
                SelectObject(self.mem_dc, self.bmp);
                let _ = SetStretchBltMode(self.mem_dc, COLORONCOLOR);
                self.cached_w = w;
                self.cached_h = h;
            }

            if w == src_w && h == src_h {
                let _ = BitBlt(self.mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY);
            } else {
                let _ = StretchBlt(
                    self.mem_dc, 0, 0, w, h, screen_dc, x, y, src_w, src_h, SRCCOPY,
                );
            }

            // Dibujar cursor real encima y meter su posición en el hash
            let mut cursor_hash: u64 = 0;
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if draw_cursor && GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
                cursor_hash = ((ci.ptScreenPos.x as u64) << 32) ^ (ci.ptScreenPos.y as u64);
                let mut ii = ICONINFO::default();
                if GetIconInfo(ci.hCursor, &mut ii).is_ok() {
                    let sx = w as f32 / src_w as f32;
                    let sy = h as f32 / src_h as f32;
                    let cx = ((ci.ptScreenPos.x - x - ii.xHotspot as i32) as f32 * sx) as i32;
                    let cy = ((ci.ptScreenPos.y - y - ii.yHotspot as i32) as f32 * sy) as i32;
                    if cx > -64 && cx < w + 64 && cy > -64 && cy < h + 64 {
                        let _ = DrawIconEx(
                            self.mem_dc, cx, cy, ci.hCursor, 0, 0, 0, None, DI_NORMAL,
                        );
                    }
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask);
                    }
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor);
                    }
                }
            }

            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let bgra_len = (w * h * 4) as usize;
            if bgra.len() != bgra_len {
                bgra.resize(bgra_len, 0);
            }
            let lines = GetDIBits(
                self.mem_dc,
                self.bmp,
                0,
                h as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bi,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, screen_dc);

            if lines == 0 {
                return None;
            }
            Some((w as u32, h as u32, cursor_hash))
        }
    }
}

impl Drop for GdiCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_invalid() {
                let _ = DeleteObject(self.bmp);
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

pub fn open_viewer_window() {
    if VIEWER_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }

    thread::Builder::new()
        .name("vscreen-rx".to_string())
        .spawn(|| {
            let listener = match TcpListener::bind(("0.0.0.0", VIRTUAL_SCREEN_PORT)) {
                Ok(l) => l,
                Err(e) => {
                    log_event(format!("ERROR abriendo puerto pantalla virtual {VIRTUAL_SCREEN_PORT}: {e}"));
                    return;
                }
            };
            for stream in listener.incoming().flatten() {
                if !VIEWER_OPEN.load(Ordering::Relaxed) {
                    break;
                }
                let _ = stream.set_nodelay(true);
                handle_viewer_stream(stream);
            }
        })
        .ok();

    thread::Builder::new()
        .name("vscreen-window".to_string())
        .spawn(|| unsafe {
            let class_name: Vec<u16> = OsStr::new("CompartirPCVirtualScreen")
                .encode_wide()
                .chain(Some(0))
                .collect();
            let title: Vec<u16> = OsStr::new("CompartirPC - Segunda Pantalla Virtual")
                .encode_wide()
                .chain(Some(0))
                .collect();
            let hinst = GetModuleHandleW(None).unwrap_or_default();

            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(viewer_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let hwnd = match CreateWindowExW(
                WS_EX_APPWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1280,
                720,
                None,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    VIEWER_OPEN.store(false, Ordering::SeqCst);
                    return;
                }
            };

            VIEWER_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            let _ = ShowWindow(hwnd, SW_SHOW);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            VIEWER_HWND.store(0, Ordering::SeqCst);
            VIEWER_OPEN.store(false, Ordering::SeqCst);
        })
        .ok();
}

fn handle_viewer_stream(mut stream: TcpStream) {
    if let Ok(addr) = stream.peer_addr() {
        if let Ok(mut g) = VIEWER_PEER_IP.lock() {
            *g = Some(addr.ip().to_string());
        }
    }
    let mut ping_tx = stream.try_clone().ok();
    let ping_origin = std::time::Instant::now();
    let mut last_rtt_ms: Option<f64> = None;
    let mut fmt_buf = [0u8; 1];
    let mut buf = Vec::with_capacity(192 * 1024);
    let mut rx_frames = 0u32;
    let mut rx_bytes = 0usize;
    let mut decode_us_sum = 0u64;
    let mut stat_tick = std::time::Instant::now();
    let mut last_mode;

    if let Some(ptx) = ping_tx.as_mut() {
        let ts = (ping_origin.elapsed().as_micros() as u64).max(1);
        let _ = ptx.write_all(&ts.to_le_bytes());
    }

    while VIEWER_OPEN.load(Ordering::Relaxed) {
        if stream.read_exact(&mut fmt_buf).is_err() {
            break;
        }
        let raw_fmt = fmt_buf[0];
        if raw_fmt == FMT_PONG {
            let mut pbuf = [0u8; 8];
            if stream.read_exact(&mut pbuf).is_err() {
                break;
            }
            let sent_us = u64::from_le_bytes(pbuf);
            let now_us = ping_origin.elapsed().as_micros() as u64;
            if now_us >= sent_us {
                last_rtt_ms = Some((now_us - sent_us) as f64 / 1000.0);
            }
            continue;
        }
        let t0 = std::time::Instant::now();
        let mut frame_bytes = 1usize;

        let dec_frame: Option<Vec<u8>> = if raw_fmt == FMT_ENCRYPTED {
            let mut lbuf = [0u8; 4];
            if stream.read_exact(&mut lbuf).is_err() {
                break;
            }
            let elen = u32::from_le_bytes(lbuf) as usize;
            if elen == 0 || elen > 16 * 1024 * 1024 {
                break;
            }
            buf.resize(elen, 0);
            if stream.read_exact(&mut buf).is_err() {
                break;
            }
            frame_bytes += 4 + elen;
            match crate::crypto::decrypt_bytes(&buf) {
                Some(d) if !d.is_empty() => Some(d),
                _ => continue,
            }
        } else if crate::crypto::is_encryption_enabled() {
            // Rechazar frames en texto plano cuando hay PIN LAN activo
            break;
        } else {
            None
        };

        let mut cursor_opt = dec_frame.as_deref().map(std::io::Cursor::new);
        let fmt = if let Some(ref d) = dec_frame {
            d[0]
        } else {
            raw_fmt
        };
        if let Some(ref mut c) = cursor_opt {
            c.set_position(1);
        }
        let reader: &mut dyn Read = match cursor_opt.as_mut() {
            Some(c) => c,
            None => &mut stream,
        };

        if fmt == FMT_JPEG {
            last_mode = "FULL";
            let mut hdr = [0u8; 12];
            if reader.read_exact(&mut hdr).is_err() {
                break;
            }
            let w = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let h = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
            let len = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
            if w == 0 || h == 0 || len == 0 || len > 16 * 1024 * 1024 {
                break;
            }
            buf.resize(len, 0);
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            frame_bytes += 12 + len;

            if let Ok(img) = image::load_from_memory_with_format(&buf, ImageFormat::Jpeg) {
                let rgb = img.to_rgb8();
                let need = (w * h * 4) as usize;
                if let Ok(mut guard) = LATEST_FRAME.lock() {
                    let fb = guard.get_or_insert_with(|| FrameBuffer {
                        width: w,
                        height: h,
                        bgra: vec![0u8; need],
                    });
                    if fb.width != w || fb.height != h || fb.bgra.len() != need {
                        fb.width = w;
                        fb.height = h;
                        fb.bgra.resize(need, 0);
                    }
                    for (dst, src) in fb.bgra.chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
                        dst[0] = src[2];
                        dst[1] = src[1];
                        dst[2] = src[0];
                        dst[3] = 255;
                    }
                }
            }
        } else if fmt == FMT_TILE_JPEG {
            last_mode = "TILE";
            let mut hdr = [0u8; 10];
            if reader.read_exact(&mut hdr).is_err() {
                break;
            }
            let w = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let h = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
            let count = u16::from_le_bytes([hdr[8], hdr[9]]) as usize;
            if w == 0 || h == 0 || count > 2048 {
                break;
            }

            let mut decoded_tiles: Vec<(usize, usize, usize, usize, Vec<u8>)> = Vec::with_capacity(count);
            for _ in 0..count {
                let mut thdr = [0u8; 12];
                if reader.read_exact(&mut thdr).is_err() {
                    return;
                }
                let x0 = u16::from_le_bytes([thdr[0], thdr[1]]) as usize;
                let y0 = u16::from_le_bytes([thdr[2], thdr[3]]) as usize;
                let tw = u16::from_le_bytes([thdr[4], thdr[5]]) as usize;
                let th = u16::from_le_bytes([thdr[6], thdr[7]]) as usize;
                let len = u32::from_le_bytes([thdr[8], thdr[9], thdr[10], thdr[11]]) as usize;
                if tw == 0 || th == 0 || len == 0 || len > 4 * 1024 * 1024 {
                    return;
                }
                buf.resize(len, 0);
                if reader.read_exact(&mut buf).is_err() {
                    return;
                }
                frame_bytes += 12 + len;

                if let Ok(img) = image::load_from_memory_with_format(&buf, ImageFormat::Jpeg) {
                    decoded_tiles.push((x0, y0, tw, th, img.to_rgb8().into_raw()));
                }
            }

            // Aplicar TODOS los bloques del frame de forma atómica bajo un solo lock (cero tearing/restos)
            if !decoded_tiles.is_empty() {
                if let Ok(mut guard) = LATEST_FRAME.lock() {
                    if let Some(fb) = guard.as_mut() {
                        if fb.width == w && fb.height == h {
                            let fw = w as usize;
                            let fh = h as usize;
                            for (x0, y0, tw, th, rgb) in decoded_tiles {
                                for row in 0..th.min(fh.saturating_sub(y0)) {
                                    let d_row = ((y0 + row) * fw + x0) * 4;
                                    let s_row = row * tw * 3;
                                    for col in 0..tw.min(fw.saturating_sub(x0)) {
                                        let di = d_row + col * 4;
                                        let si = s_row + col * 3;
                                        if di + 3 < fb.bgra.len() && si + 2 < rgb.len() {
                                            fb.bgra[di] = rgb[si + 2];
                                            fb.bgra[di + 1] = rgb[si + 1];
                                            fb.bgra[di + 2] = rgb[si];
                                            fb.bgra[di + 3] = 255;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            break;
        }

        rx_frames += 1;
        rx_bytes += frame_bytes;
        decode_us_sum += t0.elapsed().as_micros() as u64;

        let raw = VIEWER_HWND.load(Ordering::Relaxed);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
                if stat_tick.elapsed() >= Duration::from_secs(1) {
                    let fps = rx_frames as f32 / stat_tick.elapsed().as_secs_f32();
                    let kb = (rx_bytes / rx_frames.max(1) as usize) / 1024;
                    let dec_ms = (decode_us_sum as f64 / rx_frames.max(1) as f64) / 1000.0;
                    let rtt_str = match last_rtt_ms {
                        Some(r) => format!("{r:.1} ms"),
                        None => "-- ms".to_string(),
                    };
                    let title: Vec<u16> = OsStr::new(&format!(
                        "CompartirPC - Segunda Pantalla Virtual  |  {fps:.1} FPS · {kb} KB · dec {dec_ms:.1} ms · red {rtt_str} [{last_mode}]"
                    ))
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                    let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));
                    if let Some(ptx) = ping_tx.as_mut() {
                        let ts = (ping_origin.elapsed().as_micros() as u64).max(1);
                        let _ = ptx.write_all(&ts.to_le_bytes());
                    }
                    rx_frames = 0;
                    rx_bytes = 0;
                    decode_us_sum = 0;
                    stat_tick = std::time::Instant::now();
                }
            }
        }
    }
}

unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let dst_w = (rc.right - rc.left).max(1);
                let dst_h = (rc.bottom - rc.top).max(1);

                static LAST_LOGGED: Mutex<(i32, i32, u32, u32)> = Mutex::new((0, 0, 0, 0));

                let mut drew = false;
                if let Ok(guard) = LATEST_FRAME.lock() {
                    if let Some(fb) = guard.as_ref() {
                        if let Ok(mut prev) = LAST_LOGGED.lock() {
                            if *prev != (dst_w, dst_h, fb.width, fb.height) {
                                *prev = (dst_w, dst_h, fb.width, fb.height);
                                log_event(format!(
                                    "VISOR: ventana={dst_w}x{dst_h} frame={}x{}",
                                    fb.width, fb.height
                                ));
                            }
                        }
                        let bi = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: fb.width as i32,
                                biHeight: -(fb.height as i32),
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        if dst_w == fb.width as i32 && dst_h == fb.height as i32 {
                            let _ = SetDIBitsToDevice(
                                hdc,
                                0,
                                0,
                                fb.width,
                                fb.height,
                                0,
                                0,
                                0,
                                fb.height,
                                fb.bgra.as_ptr() as *const _,
                                &bi,
                                DIB_RGB_COLORS,
                            );
                        } else {
                            let _ = SetStretchBltMode(hdc, COLORONCOLOR);
                            let _ = StretchDIBits(
                                hdc,
                                0,
                                0,
                                dst_w,
                                dst_h,
                                0,
                                0,
                                fb.width as i32,
                                fb.height as i32,
                                Some(fb.bgra.as_ptr() as *const _),
                                &bi,
                                DIB_RGB_COLORS,
                                SRCCOPY,
                            );
                        }
                        drew = true;
                    }
                }

                if !drew {
                    let bg = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x0018_1818));
                    FillRect(hdc, &rc, bg);
                    let _ = DeleteObject(bg);
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, windows::Win32::Foundation::COLORREF(0x00A8_A29A));
                    let mut text: Vec<u16> = OsStr::new(
                        "Esperando señal del portátil (activa 'Transmitir pantalla' en el portátil)..."
                    )
                    .encode_wide()
                    .collect();
                    let mut trc = rc;
                    DrawTextW(hdc, &mut text, &mut trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }

                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            // F11 alterna pantalla completa sin bordes (y Esc sale si está en pantalla completa)
            const VK_F11: usize = 0x7A;
            const VK_ESCAPE: usize = 0x1B;
            static FS_STATE: Mutex<Option<(i32, RECT)>> = Mutex::new(None);
            let is_fs = FS_STATE.lock().ok().and_then(|g| g.as_ref().map(|_| ())).is_some();

            if wparam.0 == VK_F11 || (wparam.0 == VK_ESCAPE && is_fs) {
                if !is_fs {
                    let old_style = GetWindowLongW(hwnd, GWL_STYLE);
                    let mut old_rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut old_rc);
                    if let Ok(mut g) = FS_STATE.lock() {
                        *g = Some((old_style, old_rc));
                    }
                    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                        let r = mi.rcMonitor;
                        let _ = SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as i32);
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            SWP_FRAMECHANGED,
                        );
                    }
                } else if let Ok(mut g) = FS_STATE.lock() {
                    if let Some((old_style, old_rc)) = g.take() {
                        let _ = SetWindowLongW(hwnd, GWL_STYLE, old_style);
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            old_rc.left,
                            old_rc.top,
                            old_rc.right - old_rc.left,
                            old_rc.bottom - old_rc.top,
                            SWP_FRAMECHANGED,
                        );
                    }
                }
                let _ = InvalidateRect(hwnd, None, true);
                return LRESULT(0);
            }
            if VIEWER_INTERACTIVE.load(Ordering::Relaxed) {
                let vk = wparam.0 as u16;
                let scan = ((lparam.0 >> 16) & 0xFF) as u16;
                let ext = if (lparam.0 & (1 << 24)) != 0 { 0x01u32 } else { 0 };
                if let Some(ip) = VIEWER_PEER_IP.lock().ok().and_then(|g| g.clone()) {
                    crate::network::send_control_oneshot(
                        &ip,
                        crate::protocol::ControlMessage::KeyEvent { vk, scan, flags: ext },
                    );
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        0x0101 | 0x0104 | 0x0105 => {
            // WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP en modo interactivo
            if VIEWER_INTERACTIVE.load(Ordering::Relaxed) {
                let vk = wparam.0 as u16;
                let scan = ((lparam.0 >> 16) & 0xFF) as u16;
                let ext = if (lparam.0 & (1 << 24)) != 0 { 0x01u32 } else { 0 };
                let up = if msg == 0x0101 || msg == 0x0105 { 0x02u32 } else { 0 };
                if let Some(ip) = VIEWER_PEER_IP.lock().ok().and_then(|g| g.clone()) {
                    crate::network::send_control_oneshot(
                        &ip,
                        crate::protocol::ControlMessage::KeyEvent {
                            vk,
                            scan,
                            flags: ext | up,
                        },
                    );
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let _ = InvalidateRect(hwnd, None, true);
            LRESULT(0)
        }
        // Control interactivo opcional al clicar/mover directamente dentro de la ventana proyectada
        0x0200 | 0x0201 | 0x0202 | 0x0204 | 0x0205 | 0x020A => {
            if VIEWER_INTERACTIVE.load(Ordering::Relaxed) {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if msg == 0x0200 {
                    send_viewer_abs_mouse(x, y, w, h);
                } else if msg == 0x020A {
                    let delta = ((wparam.0 >> 16) as i16) as i32;
                    if let Some(ip) = VIEWER_PEER_IP.lock().ok().and_then(|g| g.clone()) {
                        crate::network::send_control_oneshot(&ip, crate::protocol::ControlMessage::MouseWheel { delta });
                    }
                } else {
                    send_viewer_abs_mouse(x, y, w, h);
                    let (button, down) = match msg {
                        0x0201 => (1, true),
                        0x0202 => (1, false),
                        0x0204 => (2, true),
                        0x0205 => (2, false),
                        _ => (0, false),
                    };
                    if button != 0 {
                        if let Some(ip) = VIEWER_PEER_IP.lock().ok().and_then(|g| g.clone()) {
                            crate::network::send_control_oneshot(&ip, crate::protocol::ControlMessage::MouseButton { button, down });
                        }
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            VIEWER_HWND.store(0, Ordering::SeqCst);
            VIEWER_OPEN.store(false, Ordering::SeqCst);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
