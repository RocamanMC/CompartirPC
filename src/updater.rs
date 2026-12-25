use crate::logger::log_event;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

pub const UPDATE_TCP_PORT: u16 = 45897;

static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static LAST_FAIL: Mutex<Option<Instant>> = Mutex::new(None);

pub fn local_build_ts() -> u64 {
    env!("COMPARTIRPC_BUILD_TS").parse::<u64>().unwrap_or(0)
}

fn log_update(msg: impl Into<String>) {
    let s = msg.into();
    log_event(format!("UPDATE: {s}"));
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    let log_dir = PathBuf::from(base).join("CompartirPC-Rust");
    let _ = fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("updater.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "[build={}] {s}", local_build_ts());
    }
}

/// Elimina binarios antiguos (.old) si venimos de una auto-actualización.
pub fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.starts_with("compartirpc") && (name.ends_with(".old") || name.ends_with(".new")) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

/// Sirve nuestro propio ejecutable a cualquier equipo de la LAN que tenga una versión más antigua.
pub fn start_update_server() {
    thread::Builder::new()
        .name("lan-update-server".to_string())
        .spawn(|| {
            let listener = match TcpListener::bind(("0.0.0.0", UPDATE_TCP_PORT)) {
                Ok(l) => l,
                Err(e) => {
                    log_update(format!("No se pudo abrir puerto {UPDATE_TCP_PORT}: {e}"));
                    return;
                }
            };
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let _ = serve_exe(stream);
                });
            }
        })
        .ok();
}

fn serve_exe(mut stream: TcpStream) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let exe_path = std::env::current_exe()?;
    let bytes = fs::read(&exe_path)?;
    stream.write_all(&(bytes.len() as u64).to_le_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()
}

/// Si el peer tiene un build_ts más reciente, descarga el nuevo .exe por LAN y se reinicia solo.
pub fn maybe_auto_update(peer_ip: String, peer_build_ts: u64) {
    let my_ts = local_build_ts();
    if peer_build_ts <= my_ts || my_ts == 0 {
        return;
    }
    if let Ok(guard) = LAST_FAIL.lock() {
        if let Some(t) = *guard {
            if t.elapsed() < Duration::from_secs(15) {
                return;
            }
        }
    }
    if UPDATE_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return;
    }

    log_update(format!(
        "Nueva versión detectada en {peer_ip}: {peer_build_ts} > {my_ts}"
    ));

    thread::Builder::new()
        .name("lan-auto-updater".to_string())
        .spawn(move || {
            if let Err(e) = download_and_swap(&peer_ip, my_ts) {
                log_update(format!("Error actualizando desde {peer_ip}: {e}"));
                if let Ok(mut guard) = LAST_FAIL.lock() {
                    *guard = Some(Instant::now());
                }
                UPDATE_IN_PROGRESS.store(false, Ordering::SeqCst);
            }
        })
        .ok();
}

fn download_and_swap(peer_ip: &str, my_ts: u64) -> io::Result<()> {
    let mut stream = TcpStream::connect((peer_ip, UPDATE_TCP_PORT))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));

    let mut len_buf = [0u8; 8];
    stream.read_exact(&mut len_buf)?;
    let expected_len = u64::from_le_bytes(len_buf) as usize;

    if expected_len < 100_000 || expected_len > 80 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Tamaño inválido"));
    }

    let mut data = vec![0u8; expected_len];
    stream.read_exact(&mut data)?;
    if data.len() < 2 || data[0] != b'M' || data[1] != b'Z' {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Cabecera PE inválida"));
    }

    let exe = std::env::current_exe()?;
    let tmp = exe.with_file_name(format!("compartirpc.{my_ts}.new"));
    let old = exe.with_file_name(format!("compartirpc.{my_ts}.old"));

    {
        let mut f = File::create(&tmp)?;
        f.write_all(&data)?;
        f.sync_all()?;
    }

    // Reintentar brevemente por si Windows Defender escanea el archivo recién escrito
    let mut renamed_old = false;
    for attempt in 0..5 {
        match fs::rename(&exe, &old) {
            Ok(_) => {
                renamed_old = true;
                break;
            }
            Err(e) if attempt == 4 => return Err(e),
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    }
    if !renamed_old {
        return Err(io::Error::new(io::ErrorKind::Other, "No se pudo renombrar ejecutable actual"));
    }

    for attempt in 0..5 {
        match fs::rename(&tmp, &exe) {
            Ok(_) => break,
            Err(e) if attempt == 4 => {
                let _ = fs::rename(&old, &exe);
                return Err(e);
            }
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    }

    log_update("Actualización completada, relanzando...");
    let _ = Command::new(&exe).spawn();
    std::process::exit(0);
}
