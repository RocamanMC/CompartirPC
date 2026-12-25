use crate::config::AppConfig;
use crate::logger::log_event;
use crate::network::{send_clipboard_image_to_peer, send_clipboard_to_peer, NetworkState};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::DROPFILES;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

static LAST_OWN_SEQ: AtomicU32 = AtomicU32::new(0);

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes.iter().step_by((bytes.len() / 4096).max(1)) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^ (bytes.len() as u64)
}

pub fn set_clipboard_text(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let wide: Vec<u16> = OsStr::new(text).encode_wide().chain(Some(0)).collect();
    let byte_len = wide.len() * 2;

    unsafe {
        if !open_clipboard_retry() {
            return false;
        }
        let _ = EmptyClipboard();

        let hmem = match GlobalAlloc(GMEM_MOVEABLE, byte_len) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return false;
            }
        };

        let ptr = GlobalLock(hmem) as *mut u16;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            let _ = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0));
        }

        let _ = CloseClipboard();
        LAST_OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
        true
    }
}

pub fn set_clipboard_dib(dib: &[u8]) -> bool {
    if dib.is_empty() {
        return false;
    }
    unsafe {
        if !open_clipboard_retry() {
            return false;
        }
        let _ = EmptyClipboard();

        let hmem = match GlobalAlloc(GMEM_MOVEABLE, dib.len()) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return false;
            }
        };

        let ptr = GlobalLock(hmem) as *mut u8;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr, dib.len());
            let _ = GlobalUnlock(hmem);
            let _ = SetClipboardData(CF_DIB, HANDLE(hmem.0));
        }

        let _ = CloseClipboard();
        LAST_OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
        true
    }
}

/// Coloca un archivo en el portapapeles de Windows (CF_HDROP) para poder hacer Ctrl+V directamente.
pub fn set_clipboard_file(path: &Path) -> bool {
    let mut wide_list: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide_list.push(0); // Terminador del archivo
    wide_list.push(0); // Doble nulo al final de CF_HDROP

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide_list.len() * 2;

    unsafe {
        if !open_clipboard_retry() {
            return false;
        }
        let _ = EmptyClipboard();

        let hmem = match GlobalAlloc(GMEM_MOVEABLE, total_bytes) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return false;
            }
        };

        let ptr = GlobalLock(hmem) as *mut u8;
        if !ptr.is_null() {
            let df = ptr as *mut DROPFILES;
            (*df).pFiles = header_size as u32;
            (*df).pt.x = 0;
            (*df).pt.y = 0;
            (*df).fNC = false.into();
            (*df).fWide = true.into();

            let dst = ptr.add(header_size) as *mut u16;
            std::ptr::copy_nonoverlapping(wide_list.as_ptr(), dst, wide_list.len());

            let _ = GlobalUnlock(hmem);
            let _ = SetClipboardData(CF_HDROP, HANDLE(hmem.0));
        }

        let _ = CloseClipboard();
        LAST_OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
        true
    }
}

unsafe fn open_clipboard_retry() -> bool {
    for _ in 0..6 {
        if OpenClipboard(None).is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        if !open_clipboard_retry() {
            return None;
        }
        let handle = match GetClipboardData(CF_UNICODETEXT) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return None;
            }
        };
        let hmem = HGLOBAL(handle.0);
        let ptr = GlobalLock(hmem) as *const u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 8_000_000 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hmem);
        let _ = CloseClipboard();
        Some(text)
    }
}

pub fn get_clipboard_dib() -> Option<Vec<u8>> {
    unsafe {
        if IsClipboardFormatAvailable(CF_DIB).is_err() {
            return None;
        }
        if !open_clipboard_retry() {
            return None;
        }
        let handle = match GetClipboardData(CF_DIB) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return None;
            }
        };
        let hmem = HGLOBAL(handle.0);
        let size = GlobalSize(hmem);
        if size == 0 || size > 40 * 1024 * 1024 {
            let _ = CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(hmem) as *const u8;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size);
        let data = slice.to_vec();
        let _ = GlobalUnlock(hmem);
        let _ = CloseClipboard();
        Some(data)
    }
}

pub fn start_clipboard_watcher(config: Arc<Mutex<AppConfig>>, net_state: Arc<Mutex<NetworkState>>) {
    thread::Builder::new()
        .name("clipboard-watcher".to_string())
        .spawn(move || {
            let mut last_seq = unsafe { GetClipboardSequenceNumber() };
            let mut last_text = String::new();
            let mut last_dib_hash: u64 = 0;

            loop {
                thread::sleep(Duration::from_millis(300));
                let cur_seq = unsafe { GetClipboardSequenceNumber() };
                if cur_seq == last_seq {
                    continue;
                }

                if cur_seq == LAST_OWN_SEQ.load(Ordering::SeqCst) {
                    last_seq = cur_seq;
                    // Al recibir contenido del otro PC, limpiamos la caché local para que
                    // si vuelves a copiar lo mismo después, SÍ se envíe de nuevo.
                    last_text.clear();
                    last_dib_hash = 0;
                    continue;
                }

                let enabled = config
                    .lock()
                    .map(|c| c.clipboard_sync_enabled)
                    .unwrap_or(false);
                if !enabled {
                    last_seq = cur_seq;
                    continue;
                }

                // Enviar a TODOS los equipos en línea (no depender solo de active_peer_ip)
                let target_ips: Vec<String> = net_state
                    .lock()
                    .ok()
                    .map(|s| {
                        let mut ips: Vec<String> = s
                            .discovered_peers
                            .iter()
                            .filter(|p| p.is_online())
                            .map(|p| p.ip.clone())
                            .collect();
                        if ips.is_empty() {
                            if let Some(ip) = &s.active_peer_ip {
                                ips.push(ip.clone());
                            }
                        }
                        ips
                    })
                    .unwrap_or_default();
                if target_ips.is_empty() {
                    last_seq = cur_seq;
                    continue;
                }

                // Prioridad: si es captura de pantalla / imagen (CF_DIB), enviamos la imagen
                if unsafe { IsClipboardFormatAvailable(CF_DIB).is_ok() } {
                    if let Some(dib) = get_clipboard_dib() {
                        last_seq = cur_seq;
                        let h = fnv1a(&dib);
                        if h != last_dib_hash {
                            last_dib_hash = h;
                            last_text.clear();
                            let kb = dib.len() / 1024;
                            for ip in &target_ips {
                                log_event(format!("Portapapeles -> enviando imagen ({kb} KB) a {ip}"));
                                send_clipboard_image_to_peer(ip, dib.clone());
                            }
                        }
                    }
                    // Si OpenClipboard falló temporalmente, no avanzamos last_seq para reintentar
                    continue;
                }

                if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() } {
                    if let Some(text) = get_clipboard_text() {
                        last_seq = cur_seq;
                        if !text.is_empty() && text != last_text {
                            last_text = text.clone();
                            last_dib_hash = 0;
                            for ip in &target_ips {
                                log_event(format!("Portapapeles -> enviando texto ({} bytes) a {ip}", text.len()));
                                send_clipboard_to_peer(ip, text.clone());
                            }
                        }
                    }
                    continue;
                }

                last_seq = cur_seq;
            }
        })
        .ok();
}
