use crate::clipboard::set_clipboard_file;
use crate::config::downloads_dir;
use crate::logger::log_event;
use crate::protocol::FILE_TCP_PORT;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;

pub fn start_file_receiver() {
    thread::Builder::new()
        .name("file-receiver".to_string())
        .spawn(|| {
            let listener = match TcpListener::bind(("0.0.0.0", FILE_TCP_PORT)) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("Error abriendo puerto de archivos {FILE_TCP_PORT}: {e}");
                    return;
                }
            };

            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    if let Err(e) = handle_incoming_file(stream) {
                        eprintln!("Error recibiendo archivo: {e}");
                    }
                });
            }
        })
        .ok();
}

fn read_encrypted_chunk(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut lb = [0u8; 4];
    stream.read_exact(&mut lb)?;
    let len = u32::from_le_bytes(lb) as usize;
    if len == 0 || len > 16 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Bloque cifrado inválido"));
    }
    let mut blob = vec![0u8; len];
    stream.read_exact(&mut blob)?;
    crate::crypto::decrypt_bytes(&blob)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Error descifrando archivo (PIN distinto)"))
}

fn write_encrypted_chunk(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    let enc = crate::crypto::encrypt_bytes(data)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "Error cifrando archivo"))?;
    stream.write_all(&(enc.len() as u32).to_le_bytes())?;
    stream.write_all(&enc)
}

fn handle_incoming_file(mut stream: TcpStream) -> io::Result<PathBuf> {
    let mut name_len_buf = [0u8; 4];
    stream.read_exact(&mut name_len_buf)?;
    let encrypted = name_len_buf == [0xFE, 0xFE, 0xFE, 0xFE];
    if !encrypted && crate::crypto::is_encryption_enabled() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Transferencia sin cifrar rechazada (PIN LAN activo)",
        ));
    }

    let name_buf = if encrypted {
        read_encrypted_chunk(&mut stream)?
    } else {
        let name_len = u32::from_le_bytes(name_len_buf) as usize;
        if name_len == 0 || name_len > 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Nombre de archivo inválido"));
        }
        let mut nb = vec![0u8; name_len];
        stream.read_exact(&mut nb)?;
        nb
    };
    let raw_name = String::from_utf8_lossy(&name_buf);
    let file_name = Path::new(raw_name.as_ref())
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "archivo_recibido".to_string());

    let mut size_buf = [0u8; 8];
    if encrypted {
        let sb = read_encrypted_chunk(&mut stream)?;
        if sb.len() != 8 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Tamaño de archivo inválido"));
        }
        size_buf.copy_from_slice(&sb);
    } else {
        stream.read_exact(&mut size_buf)?;
    }
    let file_size = u64::from_le_bytes(size_buf);

    let dest = unique_dest_path(&downloads_dir(), &file_name);
    let mut out = File::create(&dest)?;

    let mut remaining = file_size;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        if encrypted {
            let chunk = read_encrypted_chunk(&mut stream)?;
            if chunk.is_empty() {
                break;
            }
            out.write_all(&chunk)?;
            remaining = remaining.saturating_sub(chunk.len() as u64);
        } else {
            let to_read = (remaining as usize).min(buf.len());
            let n = stream.read(&mut buf[..to_read])?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            remaining -= n as u64;
        }
    }
    out.flush()?;

    // Guardar en la carpeta elegida, copiar al portapapeles (CF_HDROP) y ejecutar acción configurada
    let cfg = crate::config::AppConfig::load();
    if cfg.auto_copy_received_file {
        let _ = set_clipboard_file(&dest);
    }
    match cfg.on_file_received {
        crate::config::FileReceiveAction::Toast => {
            crate::file_toast::show_received_toast(dest.clone(), file_name.clone(), file_size);
        }
        crate::config::FileReceiveAction::OpenFolder => {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", dest.display()))
                .spawn();
        }
        crate::config::FileReceiveAction::OpenFile => {
            let _ = std::process::Command::new("explorer").arg(&dest).spawn();
        }
        crate::config::FileReceiveAction::Silent => {}
    }
    log_event(format!("ARCHIVO <- recibido {} ({} KB) en {}", file_name, file_size / 1024, dest.display()));
    Ok(dest)
}

fn unique_dest_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("archivo");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..1000 {
        let name = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    candidate
}

pub fn send_file_to_peer(peer_ip: String, file_path: PathBuf) {
    thread::spawn(move || {
        match send_file_blocking(&peer_ip, &file_path) {
            Ok(()) => log_event(format!("ARCHIVO -> enviado {} a {peer_ip}", file_path.display())),
            Err(e) => log_event(format!("ERROR enviando {} a {peer_ip}: {e}", file_path.display())),
        }
    });
}

fn send_file_blocking(peer_ip: &str, file_path: &Path) -> io::Result<()> {
    let mut file = File::open(file_path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(());
    }

    let file_name = file_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "archivo".to_string());
    let name_bytes = file_name.as_bytes();

    let mut stream = TcpStream::connect((peer_ip, FILE_TCP_PORT))?;
    let _ = stream.set_nodelay(true);

    let encrypt = crate::crypto::is_encryption_enabled();
    if encrypt {
        stream.write_all(&[0xFE, 0xFE, 0xFE, 0xFE])?;
        write_encrypted_chunk(&mut stream, name_bytes)?;
        write_encrypted_chunk(&mut stream, &meta.len().to_le_bytes())?;
    } else {
        stream.write_all(&(name_bytes.len() as u32).to_le_bytes())?;
        stream.write_all(name_bytes)?;
        stream.write_all(&meta.len().to_le_bytes())?;
    }

    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if encrypt {
            write_encrypted_chunk(&mut stream, &buf[..n])?;
        } else {
            stream.write_all(&buf[..n])?;
        }
    }
    stream.flush()
}
