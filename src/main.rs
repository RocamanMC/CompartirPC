#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod clipboard;
mod config;
mod crypto;
mod drop_edge;
mod dxgi_capture;
mod file_toast;
mod file_transfer;
mod input_hook;
mod input_injector;
mod logger;
mod network;
mod protocol;
mod ui;
mod updater;
mod virtual_screen;

use clipboard::start_clipboard_watcher;
use config::AppConfig;
use crossbeam_channel::bounded;
use drop_edge::start_drop_edge_window;
use eframe::egui;
use file_transfer::start_file_receiver;
use input_hook::{start_hook_thread, start_panic_kill_watcher};
use network::{start_discovery, start_event_router, start_kvm_receivers, NetworkState};
use std::sync::{Arc, Mutex};
use ui::{create_tray, make_window_icon, CompartirPCApp};
use updater::{cleanup_old_exe, start_update_server};
use virtual_screen::start_virtual_screen_sender;

fn kill_other_instances() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let my_pid = std::process::id();
    let filter = format!("PID ne {my_pid}");
    // Primero cierre suave (sin /F) para que la instancia anterior retire su icono del tray
    // y no provoque un crash de Taskbar.View.dll en Windows 11.
    let _ = std::process::Command::new("taskkill")
        .args(["/IM", "compartirpc.exe", "/FI", &filter])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    std::thread::sleep(std::time::Duration::from_millis(250));
    // Solo si alguna instancia sigue colgada, forzar cierre
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", "compartirpc.exe", "/FI", &filter])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    std::thread::sleep(std::time::Duration::from_millis(120));
}

fn main() -> eframe::Result<()> {
    // Cerrar cualquier instancia previa para que solo exista un compartirpc.exe activo
    kill_other_instances();

    // Inicializar COM en modo STA (APARTMENTTHREADED) desde el primer momento para que
    // ningún driver/crate pueda cambiar el hilo principal a MTA y hacer fallar OleInitialize en winit.
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // Per-Monitor DPI Awareness v2 para soportar portátiles con escalado 125%/150% sin franjas negras
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    cleanup_old_exe();
    let config = Arc::new(Mutex::new(AppConfig::load()));
    let initial_cfg = config.lock().unwrap().clone();
    crypto::set_lan_pin(&initial_cfg.lan_pin);
    let net_state = Arc::new(Mutex::new(NetworkState::new(initial_cfg.target_peer_ip.clone())));

    // Hilo de rescate independiente: Ctrl+Alt+Q mata el proceso al instante
    start_panic_kill_watcher();

    // Subsistemas en hilos dedicados (nunca bloquean la UI ni los hooks)
    let (hook_tx, hook_rx) = bounded(256);
    start_hook_thread(hook_tx);
    start_discovery(Arc::clone(&config), Arc::clone(&net_state));
    start_kvm_receivers(Arc::clone(&config));
    start_event_router(hook_rx, Arc::clone(&config), Arc::clone(&net_state));
    start_file_receiver();
    start_drop_edge_window(Arc::clone(&config), Arc::clone(&net_state));
    start_clipboard_watcher(Arc::clone(&config), Arc::clone(&net_state));
    virtual_screen::set_viewer_interactive(initial_cfg.viewer_interactive);
    start_virtual_screen_sender(Arc::clone(&config), Arc::clone(&net_state));
    audio::set_audio_mute_local(initial_cfg.audio_mute_local);
    audio::set_audio_send_active(initial_cfg.audio_send_enabled);
    audio::set_audio_recv_active(initial_cfg.audio_receive_enabled);
    audio::start_audio_sender(Arc::clone(&config), Arc::clone(&net_state));
    audio::start_audio_receiver(Arc::clone(&config));
    start_update_server();

    let tray = create_tray(&initial_cfg);

    let start_minimized = std::env::args().any(|a| a == "--minimized");

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("CompartirPC")
        .with_inner_size([780.0, 740.0])
        .with_min_inner_size([680.0, 620.0])
        .with_drag_and_drop(false)
        .with_visible(!start_minimized);
    if let Some(icon) = make_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "CompartirPC",
        options,
        Box::new(move |cc| Ok(Box::new(CompartirPCApp::new(cc, config, net_state, tray)))),
    )
}
