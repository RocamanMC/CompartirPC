use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOGS: usize = 300;

static LOG_BUF: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn debug_log_path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    let dir = PathBuf::from(base).join("CompartirPC-Rust");
    let _ = fs::create_dir_all(&dir);
    dir.join("debug.log")
}

pub fn log_event(msg: impl Into<String>) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() % 86400;
    let ms = now.subsec_millis();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let line = format!("[{h:02}:{m:02}:{s:02}.{ms:03}] {}", msg.into());

    if let Ok(mut buf) = LOG_BUF.lock() {
        if buf.len() >= MAX_LOGS {
            buf.pop_front();
        }
        buf.push_back(line.clone());
    }

    // Guardar también en disco para poder ver qué pasó tras Ctrl+Alt+Q o reinicio
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(debug_log_path()) {
        let _ = writeln!(f, "{line}");
    }
}

pub fn get_logs() -> Vec<String> {
    LOG_BUF
        .lock()
        .map(|b| b.iter().cloned().collect())
        .unwrap_or_default()
}

pub fn clear_logs() {
    if let Ok(mut buf) = LOG_BUF.lock() {
        buf.clear();
    }
}
