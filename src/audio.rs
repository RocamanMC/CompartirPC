use crate::config::AppConfig;
use crate::logger::log_event;
use crate::network::{is_peer_authorized, NetworkState};
use std::collections::VecDeque;
use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eMultimedia, eRender, Endpoints::IAudioEndpointVolume,
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_values(
    0x870a_f99c,
    0x171d,
    0x4f9e,
    [0xaf, 0x0d, 0xe6, 0x3d, 0xf4, 0x0c, 0x2b, 0xc9],
);
const IID_IPOLICY_CONFIG: GUID = GUID::from_values(
    0xf867_9f50,
    0x850a,
    0x41cf,
    [0x9c, 0x72, 0x43, 0x0f, 0x29, 0x02, 0x90, 0xc8],
);

static PREV_AUDIO_DEVICE_ID: Mutex<Option<String>> = Mutex::new(None);
static VIRTUAL_AUDIO_INSTALLED_CACHE: AtomicBool = AtomicBool::new(false);
static VIRTUAL_AUDIO_CHECKED_AT: Mutex<Option<Instant>> = Mutex::new(None);

pub const AUDIO_UDP_PORT: u16 = 45898;
const AUDIO_MAGIC: [u8; 4] = [b'A', b'U', b'D', 1];
const HEADER_LEN: usize = 12; // magic(4) + sample_rate(4) + channels(2) + seq(2)
const MAX_FRAMES_PER_PKT: usize = 300; // 300 stereo i16 frames = 1200 bytes (cabe en MTU 1500)

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: {00000003-0000-0010-8000-00aa00389b71}
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_values(
    0x0000_0003,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);

static AUDIO_SEND_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUDIO_RECV_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUDIO_MUTE_LOCAL: AtomicBool = AtomicBool::new(false);
static MUTED_BY_US: AtomicBool = AtomicBool::new(false);

pub fn set_audio_send_active(active: bool) {
    AUDIO_SEND_ACTIVE.store(active, Ordering::SeqCst);
    if !active {
        restore_default_audio_if_needed();
        restore_mute_if_needed();
    } else if AUDIO_MUTE_LOCAL.load(Ordering::Relaxed) {
        apply_local_mute(true);
    }
}

pub fn restore_on_exit() {
    let _ = thread::spawn(|| {
        let prev = PREV_AUDIO_DEVICE_ID.lock().ok().and_then(|mut g| g.take());
        if let Some(id) = prev {
            if set_default_render_endpoint(&id) {
                log_event("AUDIO -> salida restaurada a altavoces originales del equipo");
            }
        }
        if MUTED_BY_US.swap(false, Ordering::SeqCst) {
            apply_local_mute_sync(false);
        }
    })
    .join();
}

/// Comprueba (con caché de 5s) si existe el dispositivo de audio virtual (MTT o VB-Cable).
/// Siempre se ejecuta en un hilo propio para no contaminar el COM STA de la UI/winit.
pub fn is_virtual_audio_installed() -> bool {
    if let Ok(g) = VIRTUAL_AUDIO_CHECKED_AT.lock() {
        if let Some(t) = *g {
            if t.elapsed() < Duration::from_secs(5) {
                return VIRTUAL_AUDIO_INSTALLED_CACHE.load(Ordering::Relaxed);
            }
        }
    }
    let found = thread::spawn(|| find_virtual_render_endpoint_id().is_some())
        .join()
        .unwrap_or(false);
    VIRTUAL_AUDIO_INSTALLED_CACHE.store(found, Ordering::Relaxed);
    if let Ok(mut g) = VIRTUAL_AUDIO_CHECKED_AT.lock() {
        *g = Some(Instant::now());
    }
    found
}

/// Descarga el paquete oficial firmado de VB-Cable desde `download.vb-audio.com`,
/// lo descomprime en `%TEMP%\VBCable` y abre el instalador oficial `VBCABLE_Setup_x64.exe`.
/// Sin webs, sin `.zip` a mano y sin incrustar `.sys` dentro de `compartirpc.exe`.
pub fn open_virtual_audio_download() {
    let ps_cmd = "$ErrorActionPreference='Stop'; \
        $d=\"$env:TEMP\\VBCable\"; \
        New-Item -ItemType Directory -Force -Path $d | Out-Null; \
        $z=\"$d\\vbcable.zip\"; \
        Write-Host 'Descargando VB-Cable oficial (VB-Audio)...' -ForegroundColor Cyan; \
        Invoke-WebRequest -Uri 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip' -OutFile $z -UseBasicParsing; \
        Write-Host 'Descomprimiendo...' -ForegroundColor Cyan; \
        Expand-Archive -Path $z -DestinationPath $d -Force; \
        $setup = Get-ChildItem -Path $d -Filter 'VBCABLE_Setup_x64.exe' -Recurse | Select-Object -First 1; \
        if ($setup) { \
            Write-Host 'Abriendo instalador oficial (pulsa Install Driver)...' -ForegroundColor Green; \
            Start-Process -FilePath $setup.FullName -Verb RunAs -Wait; \
        } else { \
            Write-Host 'No se encontro VBCABLE_Setup_x64.exe' -ForegroundColor Red; \
        }; \
        Write-Host 'Listo. Si reinicias el audio o pulsas de nuevo, ya detectara VB-Cable.'; \
        Start-Sleep -Seconds 3";
    let _ = std::process::Command::new("cmd")
        .args([
            "/c",
            "start",
            "Instalar VB-Cable oficial",
            "powershell",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            ps_cmd,
        ])
        .spawn();
    if let Ok(mut g) = VIRTUAL_AUDIO_CHECKED_AT.lock() {
        *g = None;
    }
    log_event("Descargando e iniciando instalador oficial de VB-Cable (Pack46)");
}

fn read_endpoint_name_from_registry(endpoint_id: &str) -> Option<String> {
    let guid_pos = endpoint_id.rfind(".{")?;
    let guid = &endpoint_id[guid_pos + 1..]; // "{XXXX-...}"
    let subkey = format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\Render\\{guid}\\Properties"
    );
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val_names = [
        "{b3f8fa53-0004-438e-9003-51a46e139bfc},6",
        "{a45c254e-df1c-4efd-8020-67d146a850e0},2",
    ];
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut found = None;
        for name in val_names {
            let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let mut buf = [0u8; 512];
            let mut len = buf.len() as u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
            .is_ok()
                && len >= 2
            {
                let u16s: Vec<u16> = buf[..len as usize]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&c| c != 0)
                    .collect();
                let s = String::from_utf16_lossy(&u16s);
                if !s.is_empty() {
                    found = Some(s);
                    break;
                }
            }
        }
        let _ = RegCloseKey(hkey);
        found
    }
}

fn is_virtual_device_name(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("virtual audio driver")
        || low.contains("cable input")
        || low.contains("vb-audio")
        || low.contains("mtt")
}

fn find_virtual_render_endpoint_id() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let col = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = col.GetCount().ok()?;
        for i in 0..count {
            let Ok(dev) = col.Item(i) else { continue };
            let Ok(pw) = dev.GetId() else { continue };
            let id = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0 as *const _));
            if let Some(name) = read_endpoint_name_from_registry(&id) {
                if is_virtual_device_name(&name) {
                    return Some(id);
                }
            }
        }
        None
    }
}

fn find_real_render_endpoint_id() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let col = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = col.GetCount().ok()?;
        for i in 0..count {
            let Ok(dev) = col.Item(i) else { continue };
            let Ok(pw) = dev.GetId() else { continue };
            let id = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0 as *const _));
            if let Some(name) = read_endpoint_name_from_registry(&id) {
                if !is_virtual_device_name(&name) {
                    return Some(id);
                }
            }
        }
        None
    }
}

fn get_default_render_endpoint_id() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()?;
        let pw = dev.GetId().ok()?;
        let id = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.0 as *const _));
        if id.is_empty() { None } else { Some(id) }
    }
}

/// Cambia la salida de sonido predeterminada de Windows usando IPolicyConfig COM (vtable index 13).
fn set_default_render_endpoint(device_id: &str) -> bool {
    #[link(name = "ole32")]
    extern "system" {
        fn CoCreateInstance(
            rclsid: *const GUID,
            punk_outer: *mut std::ffi::c_void,
            cls_context: u32,
            riid: *const GUID,
            ppv: *mut *mut std::ffi::c_void,
        ) -> HRESULT;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_POLICY_CONFIG_CLIENT,
            std::ptr::null_mut(),
            CLSCTX_ALL.0,
            &IID_IPOLICY_CONFIG,
            &mut raw,
        );
        if hr.is_err() || raw.is_null() {
            return false;
        }
        let vtable = *(raw as *const *const usize);
        let set_default: extern "system" fn(*mut std::ffi::c_void, PCWSTR, i32) -> HRESULT =
            std::mem::transmute(*vtable.add(13));
        let release: extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));

        let id_w: Vec<u16> = device_id.encode_utf16().chain(Some(0)).collect();
        let r1 = set_default(raw, PCWSTR(id_w.as_ptr()), eConsole.0);
        let _ = set_default(raw, PCWSTR(id_w.as_ptr()), eMultimedia.0);
        let _ = set_default(raw, PCWSTR(id_w.as_ptr()), eCommunications.0);
        release(raw);
        r1.is_ok()
    }
}

fn switch_to_virtual_audio_if_available() -> bool {
    let Some(vad_id) = find_virtual_render_endpoint_id() else {
        return false;
    };
    let cur_id = get_default_render_endpoint_id();
    if cur_id.as_deref() == Some(vad_id.as_str()) {
        return true;
    }
    if let Some(cur) = cur_id {
        if let Ok(mut prev) = PREV_AUDIO_DEVICE_ID.lock() {
            if prev.is_none() {
                *prev = Some(cur);
            }
        }
    }
    if set_default_render_endpoint(&vad_id) {
        log_event("AUDIO -> salida cambiada automáticamente a audio virtual (solo cascos)");
        true
    } else {
        false
    }
}

pub fn restore_default_audio_if_needed() {
    let prev = PREV_AUDIO_DEVICE_ID.lock().ok().and_then(|mut g| g.take());
    thread::spawn(move || {
        if let Some(id) = prev {
            if set_default_render_endpoint(&id) {
                log_event("AUDIO -> salida restaurada a altavoces originales del equipo");
            }
            return;
        }
        // Fallback de seguridad: si el equipo arrancó/quedó atascado en VB-Cable sin recordar el previo,
        // volver automáticamente al primer dispositivo de salida real (no virtual).
        if let Some(cur_id) = get_default_render_endpoint_id() {
            if let Some(cur_name) = read_endpoint_name_from_registry(&cur_id) {
                if is_virtual_device_name(&cur_name) {
                    if let Some(real_id) = find_real_render_endpoint_id() {
                        if set_default_render_endpoint(&real_id) {
                            log_event("AUDIO -> recuperado de audio virtual a altavoces reales del equipo");
                        }
                    }
                }
            }
        }
    });
}

pub fn set_audio_recv_active(active: bool) {
    AUDIO_RECV_ACTIVE.store(active, Ordering::SeqCst);
}

pub fn set_audio_mute_local(mute: bool) {
    AUDIO_MUTE_LOCAL.store(mute, Ordering::SeqCst);
    if mute && AUDIO_SEND_ACTIVE.load(Ordering::Relaxed) {
        apply_local_mute(true);
    } else if !mute {
        restore_mute_if_needed();
    }
}

fn apply_local_mute(mute: bool) {
    // Ejecutar siempre en hilo propio para no llamar CoInitializeEx(MTA) en el hilo principal (winit/STA)
    thread::spawn(move || apply_local_mute_sync(mute));
}

fn apply_local_mute_sync(mute: bool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return;
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return;
        };
        let Ok(vol): Result<IAudioEndpointVolume, _> = device.Activate(CLSCTX_ALL, None) else {
            return;
        };
        if mute {
            let already_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            if !already_muted && vol.SetMute(true, std::ptr::null()).is_ok() {
                MUTED_BY_US.store(true, Ordering::SeqCst);
                log_event("AUDIO -> altavoces locales silenciados (loopback activo)");
            }
        } else if vol.SetMute(false, std::ptr::null()).is_ok() {
            log_event("AUDIO -> altavoces locales restaurados");
        }
    }
}

pub fn restore_mute_if_needed() {
    if MUTED_BY_US.swap(false, Ordering::SeqCst) {
        apply_local_mute(false);
    }
}

#[derive(Clone, Copy, Debug)]
struct AudioFormat {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    is_float: bool,
}

unsafe fn parse_wave_format(ptr: *const WAVEFORMATEX) -> Option<AudioFormat> {
    if ptr.is_null() {
        return None;
    }
    let wf = std::ptr::read_unaligned(ptr);
    let sample_rate = wf.nSamplesPerSec;
    let channels = wf.nChannels;
    let bits_per_sample = wf.wBitsPerSample;
    let is_float = match wf.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT => true,
        WAVE_FORMAT_PCM => false,
        WAVE_FORMAT_EXTENSIBLE => {
            let ext = std::ptr::read_unaligned(ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = std::ptr::addr_of!(ext.SubFormat).read_unaligned();
            sub == SUBTYPE_IEEE_FLOAT
        }
        _ => return None,
    };
    if sample_rate == 0 || channels == 0 {
        return None;
    }
    Some(AudioFormat {
        sample_rate,
        channels,
        bits_per_sample,
        is_float,
    })
}

fn read_sample_as_f32(bytes: &[u8], fmt: AudioFormat) -> f32 {
    if fmt.is_float && fmt.bits_per_sample == 32 && bytes.len() >= 4 {
        f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).clamp(-1.0, 1.0)
    } else if !fmt.is_float && fmt.bits_per_sample == 16 && bytes.len() >= 2 {
        i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0
    } else {
        0.0
    }
}

fn write_f32_sample(dst: &mut [u8], val: f32, fmt: AudioFormat) {
    let v = val.clamp(-1.0, 1.0);
    if fmt.is_float && fmt.bits_per_sample == 32 && dst.len() >= 4 {
        dst[..4].copy_from_slice(&v.to_le_bytes());
    } else if !fmt.is_float && fmt.bits_per_sample == 16 && dst.len() >= 2 {
        let s = (v * 32767.0) as i16;
        dst[..2].copy_from_slice(&s.to_le_bytes());
    }
}

pub fn start_audio_sender(config: Arc<Mutex<AppConfig>>, net_state: Arc<Mutex<NetworkState>>) {
    thread::Builder::new()
        .name("audio-sender".to_string())
        .spawn(move || {
            let mut last_restore_check = Instant::now() - Duration::from_secs(10);
            loop {
                if !AUDIO_SEND_ACTIVE.load(Ordering::Relaxed) {
                    if last_restore_check.elapsed() >= Duration::from_secs(5) {
                        last_restore_check = Instant::now();
                        restore_default_audio_if_needed();
                    }
                    thread::sleep(Duration::from_millis(300));
                    continue;
                }

            let target_ips: Vec<String> = net_state
                .lock()
                .ok()
                .map(|s| {
                    s.discovered_peers
                        .iter()
                        .filter(|p| p.is_online() && p.audio_listen)
                        .map(|p| p.ip.clone())
                        .collect()
                })
                .unwrap_or_default();

            if target_ips.is_empty() {
                restore_default_audio_if_needed();
                thread::sleep(Duration::from_millis(120));
                continue;
            }

            if let Err(e) = run_loopback_session(&config, &net_state) {
                restore_default_audio_if_needed();
                log_event(format!("AUDIO sender detenido: {e}"));
                thread::sleep(Duration::from_millis(1200));
            }
            }
        })
        .ok();
}

fn run_loopback_session(
    _config: &Arc<Mutex<AppConfig>>,
    net_state: &Arc<Mutex<NetworkState>>,
) -> Result<(), String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("bind UDP: {e}"))?;
    let mut seq: u16 = 0;

    // Si existe audio virtual instalado, cambiamos automáticamente la salida del portátil
    // antes de abrir el loopback, así suena 100% en tus cascos y 0% en el portátil.
    let using_virtual = switch_to_virtual_audio_if_available();
    if using_virtual {
        thread::sleep(Duration::from_millis(80));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient: {e}"))?;
        let mix_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat: {e}"))?;
        let fmt = parse_wave_format(mix_ptr).ok_or_else(|| {
            CoTaskMemFree(Some(mix_ptr as *const _));
            "Formato de audio no soportado".to_string()
        })?;

        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            500_000, // 50 ms
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const _));
        init_res.map_err(|e| format!("Initialize loopback: {e}"))?;

        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| format!("GetService IAudioCaptureClient: {e}"))?;
        client.Start().map_err(|e| format!("Start loopback: {e}"))?;

        log_event(format!(
            "AUDIO -> capturando loopback {} Hz · {} ch · {} bit",
            fmt.sample_rate, fmt.channels, fmt.bits_per_sample
        ));

        if !using_virtual && AUDIO_MUTE_LOCAL.load(Ordering::Relaxed) {
            apply_local_mute(true);
        }

        let bps = (fmt.bits_per_sample / 8) as usize;
        let frame_bytes = bps * fmt.channels as usize;
        let mut stereo_buf: Vec<i16> = Vec::with_capacity(MAX_FRAMES_PER_PKT * 2);
        let mut pkt: Vec<u8> = Vec::with_capacity(HEADER_LEN + MAX_FRAMES_PER_PKT * 4);
        let mut last_ip_refresh = Instant::now();
        let mut cached_ips: Vec<String> = Vec::new();

        while AUDIO_SEND_ACTIVE.load(Ordering::Relaxed) {
            if last_ip_refresh.elapsed() >= Duration::from_millis(150) || cached_ips.is_empty() {
                cached_ips = net_state
                    .lock()
                    .ok()
                    .map(|s| {
                        s.discovered_peers
                            .iter()
                            .filter(|p| p.is_online() && p.audio_listen)
                            .map(|p| p.ip.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                last_ip_refresh = Instant::now();
                if cached_ips.is_empty() {
                    log_event("AUDIO -> ningún equipo escuchando audio, restaurando altavoces del portátil");
                    break;
                }
            }

            let mut packet_len = capture.GetNextPacketSize().unwrap_or(0);
            if packet_len == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }

            while packet_len > 0 && AUDIO_SEND_ACTIVE.load(Ordering::Relaxed) {
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let frames = num_frames as usize;
                let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();

                stereo_buf.clear();
                if is_silent {
                    // No inundar la red cuando hay silencio total
                } else {
                    let raw = std::slice::from_raw_parts(data_ptr, frames * frame_bytes);
                    for f in 0..frames {
                        let base = f * frame_bytes;
                        let l = read_sample_as_f32(&raw[base..base + bps], fmt);
                        let r = if fmt.channels >= 2 {
                            read_sample_as_f32(&raw[base + bps..base + bps * 2], fmt)
                        } else {
                            l
                        };
                        stereo_buf.push((l * 32767.0) as i16);
                        stereo_buf.push((r * 32767.0) as i16);
                    }
                }

                let _ = capture.ReleaseBuffer(num_frames);

                // Enviar en paquetes UDP <= 1200 bytes de payload PCM
                if !stereo_buf.is_empty() && !cached_ips.is_empty() {
                    let chunk_samples = MAX_FRAMES_PER_PKT * 2;
                    for chunk in stereo_buf.chunks(chunk_samples) {
                        pkt.clear();
                        pkt.extend_from_slice(&AUDIO_MAGIC);
                        pkt.extend_from_slice(&fmt.sample_rate.to_le_bytes());
                        pkt.extend_from_slice(&2u16.to_le_bytes());
                        pkt.extend_from_slice(&seq.to_le_bytes());
                        seq = seq.wrapping_add(1);
                        for &s in chunk {
                            pkt.extend_from_slice(&s.to_le_bytes());
                        }
                        let out_pkt = if let Some(enc) = crate::crypto::encrypt_bytes(&pkt) {
                            let mut out = Vec::with_capacity(1 + enc.len());
                            out.push(0xFE);
                            out.extend_from_slice(&enc);
                            out
                        } else {
                            pkt.clone()
                        };
                        for ip in &cached_ips {
                            let _ = sock.send_to(&out_pkt, (ip.as_str(), AUDIO_UDP_PORT));
                        }
                    }
                }

                packet_len = capture.GetNextPacketSize().unwrap_or(0);
            }
        }

        let _ = client.Stop();
        restore_default_audio_if_needed();
        restore_mute_if_needed();
    }
    Ok(())
}

pub fn start_audio_receiver(config: Arc<Mutex<AppConfig>>) {
    let ring: Arc<Mutex<(u32, VecDeque<i16>)>> =
        Arc::new(Mutex::new((48_000, VecDeque::with_capacity(24_000))));
    let last_pkt_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

    // Hilo 1: Receptor UDP de audio -> jitter ring buffer (~120 ms máx)
    let ring_rx = Arc::clone(&ring);
    let last_rx = Arc::clone(&last_pkt_at);
    let cfg_rx = Arc::clone(&config);
    thread::Builder::new()
        .name("audio-udp-rx".to_string())
        .spawn(move || {
            let sock = match UdpSocket::bind(("0.0.0.0", AUDIO_UDP_PORT)) {
                Ok(s) => s,
                Err(e) => {
                    log_event(format!("ERROR abriendo puerto audio UDP {AUDIO_UDP_PORT}: {e}"));
                    return;
                }
            };
            let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 2048];
            let mut logged_rx = false;
            loop {
                let (n, src) = match sock.recv_from(&mut buf) {
                    Ok(v) => v,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => {
                        log_event(format!("ERROR recibiendo audio UDP: {e}"));
                        break;
                    }
                };
                if !AUDIO_RECV_ACTIVE.load(Ordering::Relaxed) {
                    continue;
                }
                let pin = cfg_rx.lock().map(|c| c.lan_pin.clone()).unwrap_or_default();
                let src_ip = match src.ip() {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => v6.to_string(),
                };
                if !is_peer_authorized(&src_ip, &pin) {
                    continue;
                }

                let plain_owned;
                let data: &[u8] = if n > 0 && buf[0] == 0xFE {
                    match crate::crypto::decrypt_bytes(&buf[1..n]) {
                        Some(d) => {
                            plain_owned = d;
                            &plain_owned
                        }
                        None => continue,
                    }
                } else if crate::crypto::is_encryption_enabled() {
                    continue;
                } else {
                    &buf[..n]
                };

                if data.len() < HEADER_LEN + 4 || data[0..4] != AUDIO_MAGIC {
                    continue;
                }

                let sr = u32::from_le_bytes([data[4], data[5], data[6], data[7]]).clamp(8000, 192000);
                let ch = u16::from_le_bytes([data[8], data[9]]);
                if ch != 2 {
                    continue;
                }
                if !logged_rx {
                    logged_rx = true;
                    log_event(format!("AUDIO <- recibiendo señal de {src_ip} ({sr} Hz)"));
                }

                let pcm = &data[HEADER_LEN..];
                let sample_count = pcm.len() / 2;
                if let Ok(mut guard) = ring_rx.lock() {
                    guard.0 = sr;
                    let max_samples = (sr as usize * 2 * 120) / 1000; // máx 120 ms buffer
                    for pair in pcm[..sample_count * 2].chunks_exact(2) {
                        guard.1.push_back(i16::from_le_bytes([pair[0], pair[1]]));
                    }
                    if guard.1.len() > max_samples {
                        let drop_n = guard.1.len() - (max_samples / 2);
                        guard.1.drain(0..drop_n);
                    }
                }
                if let Ok(mut t) = last_rx.lock() {
                    *t = Some(Instant::now());
                }
            }
        })
        .ok();

    // Hilo 2: Reproductor WASAPI hacia tus cascos / salida predeterminada
    thread::Builder::new()
        .name("audio-render".to_string())
        .spawn(move || loop {
            if !AUDIO_RECV_ACTIVE.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            let active_recent = last_pkt_at
                .lock()
                .ok()
                .and_then(|g| g.map(|t| t.elapsed() < Duration::from_secs(2)))
                .unwrap_or(false);
            if !active_recent {
                thread::sleep(Duration::from_millis(100));
                continue;
            }

            if let Err(e) = run_render_session(&ring, &last_pkt_at) {
                log_event(format!("AUDIO render detenido: {e}"));
                thread::sleep(Duration::from_millis(1000));
            }
        })
        .ok();
}

fn run_render_session(
    ring: &Arc<Mutex<(u32, VecDeque<i16>)>>,
    last_pkt_at: &Arc<Mutex<Option<Instant>>>,
) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient: {e}"))?;
        let mix_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat: {e}"))?;
        let fmt = parse_wave_format(mix_ptr).ok_or_else(|| {
            CoTaskMemFree(Some(mix_ptr as *const _));
            "Formato de salida de audio no soportado".to_string()
        })?;

        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            0,
            600_000, // 60 ms
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const _));
        init_res.map_err(|e| format!("Initialize render: {e}"))?;

        let buffer_frames = client
            .GetBufferSize()
            .map_err(|e| format!("GetBufferSize: {e}"))?;
        let render: IAudioRenderClient = client
            .GetService()
            .map_err(|e| format!("GetService IAudioRenderClient: {e}"))?;
        client.Start().map_err(|e| format!("Start render: {e}"))?;

        log_event(format!(
            "AUDIO <- reproduciendo en cascos {} Hz · {} ch · {} bit",
            fmt.sample_rate, fmt.channels, fmt.bits_per_sample
        ));

        let bps = (fmt.bits_per_sample / 8) as usize;
        let frame_bytes = bps * fmt.channels as usize;
        let mut src_pos: f64 = 0.0;
        let mut last_l: f32 = 0.0;
        let mut last_r: f32 = 0.0;

        while AUDIO_RECV_ACTIVE.load(Ordering::Relaxed) {
            let still_receiving = last_pkt_at
                .lock()
                .ok()
                .and_then(|g| g.map(|t| t.elapsed() < Duration::from_secs(2)))
                .unwrap_or(false);
            if !still_receiving {
                break;
            }

            let padding = client.GetCurrentPadding().unwrap_or(0);
            let avail = buffer_frames.saturating_sub(padding);
            if avail == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }

            let Ok(ptr) = render.GetBuffer(avail) else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let out = std::slice::from_raw_parts_mut(ptr, avail as usize * frame_bytes);

            if let Ok(mut guard) = ring.lock() {
                let src_sr = guard.0.max(8000) as f64;
                let step = src_sr / fmt.sample_rate.max(8000) as f64;
                let q = &mut guard.1;

                for f in 0..avail as usize {
                    while src_pos >= 1.0 && q.len() >= 2 {
                        last_l = q.pop_front().unwrap_or(0) as f32 / 32768.0;
                        last_r = q.pop_front().unwrap_or(0) as f32 / 32768.0;
                        src_pos -= 1.0;
                    }
                    let (l, r) = if q.len() < 2 {
                        // Silencio suave si falta paquete
                        last_l *= 0.9;
                        last_r *= 0.9;
                        (last_l, last_r)
                    } else {
                        src_pos += step;
                        (last_l, last_r)
                    };

                    let base = f * frame_bytes;
                    write_f32_sample(&mut out[base..base + bps], l, fmt);
                    if fmt.channels >= 2 {
                        write_f32_sample(&mut out[base + bps..base + bps * 2], r, fmt);
                        for ch in 2..fmt.channels as usize {
                            let off = base + ch * bps;
                            out[off..off + bps].fill(0);
                        }
                    }
                }
            }

            let _ = render.ReleaseBuffer(avail, 0);
            thread::sleep(Duration::from_millis(5));
        }

        let _ = client.Stop();
        restore_default_audio_if_needed();
        restore_mute_if_needed();
    }
    Ok(())
}
