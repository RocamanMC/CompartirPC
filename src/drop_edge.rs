use crate::config::{AppConfig, ScreenEdge};
use crate::file_transfer::send_file_to_peer;
use crate::logger::log_event;
use crate::network::{resolve_target_for_edge, NetworkState};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetSystemMetrics,
    IsWindowVisible, PeekMessageW, RegisterClassW, SetLayeredWindowAttributes, SetWindowPos,
    ShowWindow, TranslateMessage, LWA_ALPHA, MSG, PM_REMOVE, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WM_DROPFILES, WNDCLASSW,
    WS_EX_ACCEPTFILES, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

struct EdgeContext {
    config: Arc<Mutex<AppConfig>>,
    net_state: Arc<Mutex<NetworkState>>,
}

static EDGE_CTX: OnceLock<EdgeContext> = OnceLock::new();
static EDGE_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn reposition_edge(edge: ScreenEdge) {
    let raw = EDGE_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let (x, y, w, h) = compute_edge_rect(edge);
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

pub fn set_edge_visible(visible: bool) {
    let raw = EDGE_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    // Al activar no la mostramos de golpe: solo se muestra cuando realmente arrastras al borde.
    // Al desactivar la ocultamos al instante.
    if !visible {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn resolve_drop_edge(ctx: &EdgeContext) -> (bool, ScreenEdge) {
    let enabled = ctx
        .config
        .lock()
        .map(|c| c.file_edge_enabled)
        .unwrap_or(false);
    if !enabled {
        return (false, ScreenEdge::None);
    }
    for dir in [ScreenEdge::Right, ScreenEdge::Left, ScreenEdge::Top, ScreenEdge::Bottom] {
        if resolve_target_for_edge(&ctx.config, &ctx.net_state, dir).is_some() {
            return (true, dir);
        }
    }
    // Si no hay ningún equipo conectado/online en ninguna dirección, no mostrar la franja azul
    (false, ScreenEdge::None)
}

fn is_cursor_near_edge(x: i32, y: i32, edge: ScreenEdge, dist: i32) -> bool {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(800);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(600);
        match edge {
            ScreenEdge::Left => x <= vx + dist,
            ScreenEdge::Right => x >= vx + vw - dist,
            ScreenEdge::Top => y <= vy + dist,
            ScreenEdge::Bottom => y >= vy + vh - dist,
            ScreenEdge::None => false,
        }
    }
}

pub fn compute_edge_rect(edge: ScreenEdge) -> (i32, i32, i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(800);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(600);
        let thick = 10;

        match edge {
            ScreenEdge::Left => (vx, vy + 30, thick, vh - 60),
            ScreenEdge::Top => (vx + 30, vy, vw - 60, thick),
            ScreenEdge::Bottom => (vx + 30, vy + vh - thick, vw - 60, thick),
            _ => (vx + vw - thick, vy + 30, thick, vh - 60),
        }
    }
}

pub fn start_drop_edge_window(config: Arc<Mutex<AppConfig>>, net_state: Arc<Mutex<NetworkState>>) {
    let _ = EDGE_CTX.set(EdgeContext { config, net_state });

    thread::Builder::new()
        .name("drop-edge-window".to_string())
        .spawn(|| unsafe {
            let class_name: Vec<u16> = OsStr::new("CompartirPCDropEdge")
                .encode_wide()
                .chain(Some(0))
                .collect();
            let hinst = GetModuleHandleW(None).unwrap_or_default();

            // Fondo azul sereno (#5E9CFF) para que se vea claramente al acercar un archivo al borde
            let brush = CreateSolidBrush(COLORREF(0x00FF_9C5E));

            let wc = WNDCLASSW {
                lpfnWndProc: Some(edge_wnd_proc),
                hInstance: hinst.into(),
                hbrBackground: brush,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let initial_edge = EDGE_CTX
                .get()
                .and_then(|c| c.config.lock().ok().map(|g| g.peer_edge))
                .unwrap_or(ScreenEdge::Right);
            let (x, y, w, h) = compute_edge_rect(initial_edge);

            let hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_ACCEPTFILES | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(_) => return,
            };

            DragAcceptFiles(hwnd, true);
            EDGE_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 190, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_HIDE);

            let mut visible = false;
            let mut msg = MSG::default();

            loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Solo mostrar la franja azul de 24px cuando se arrastra algo (clic izq) cerca del borde
                if let Some(ctx) = EDGE_CTX.get() {
                    let (enabled, edge) = resolve_drop_edge(ctx);

                    let should_show = if enabled && edge != ScreenEdge::None {
                        let lbtn = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                        if lbtn {
                            let mut pt = POINT::default();
                            // Solo aparecer si realmente toca el límite de la pantalla (4px)
                            // (histeresis a 16px si ya está visible para no parpadear al soltar el archivo)
                            let dist = if visible { 16 } else { 4 };
                            GetCursorPos(&mut pt).is_ok() && is_cursor_near_edge(pt.x, pt.y, edge, dist)
                        } else {
                            false
                        }
                    } else {
                        false
                    };

                    let actually_visible = IsWindowVisible(hwnd).as_bool();
                    if should_show != visible || (!should_show && actually_visible) {
                        visible = should_show;
                        if visible {
                            let (nx, ny, nw, nh) = compute_edge_rect(edge);
                            let _ = SetWindowPos(hwnd, None, nx, ny, nw, nh, SWP_NOACTIVATE | SWP_NOZORDER);
                            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 190, LWA_ALPHA);
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        } else {
                            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        }
                    }
                }

                thread::sleep(Duration::from_millis(25));
            }
        })
        .ok();
}

unsafe extern "system" fn edge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DROPFILES {
        let hdrop = HDROP(wparam.0 as *mut _);
        if let Some(ctx) = EDGE_CTX.get() {
            let (enabled, edge) = resolve_drop_edge(ctx);
            let peer_ip = resolve_target_for_edge(&ctx.config, &ctx.net_state, edge)
                .or_else(|| ctx.net_state.lock().ok().and_then(|s| s.active_peer_ip.clone()));

            if enabled {
                if let Some(ip) = peer_ip {
                    let count = DragQueryFileW(hdrop, 0xFFFFFFFF, None);
                    for i in 0..count {
                        let len = DragQueryFileW(hdrop, i, None) as usize;
                        let mut buf = vec![0u16; len + 1];
                        DragQueryFileW(hdrop, i, Some(&mut buf));
                        let path_str = String::from_utf16_lossy(&buf[..len]);
                        log_event(format!("DROP -> enviando {path_str} a {ip}"));
                        send_file_to_peer(ip.clone(), PathBuf::from(path_str));
                    }
                    // Ocultar inmediatamente tras soltar el archivo para que nunca se quede azul pegada
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else {
                    log_event("DROP ignorado: no hay ningún equipo destino en línea");
                }
            }
        }
        DragFinish(hdrop);
        return LRESULT(0);
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
