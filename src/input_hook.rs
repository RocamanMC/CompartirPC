use crossbeam_channel::Sender;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    RegisterClassW, SetCursor, SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, HHOOK, HWND_TOPMOST,
    KBDLLHOOKSTRUCT, LWA_ALPHA, MSG, MSLLHOOKSTRUCT, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const LLKHF_INJECTED: u32 = 0x10;
const LLMHF_INJECTED: u32 = 0x01;

#[derive(Debug, Clone)]
pub enum HookEvent {
    LocalMouseMove { x: i32, y: i32 },
    ForwardedMouseButton { button: u8, down: bool },
    ForwardedMouseWheel { delta: i32 },
    ForwardedKey { vk: u16, scan: u16, flags: u32 },
    EmergencyRelease,
}

static EVENT_TX: OnceLock<Sender<HookEvent>> = OnceLock::new();
static IS_FORWARDING: AtomicBool = AtomicBool::new(false);
static SKIP_NEXT_MOVE: AtomicBool = AtomicBool::new(false);
static ANCHOR_X: AtomicI32 = AtomicI32::new(0);
static ANCHOR_Y: AtomicI32 = AtomicI32::new(0);
static ACC_DX: AtomicI32 = AtomicI32::new(0);
static ACC_DY: AtomicI32 = AtomicI32::new(0);
static MOUSE_HOOK: OnceLock<isize> = OnceLock::new();
static KEY_HOOK: OnceLock<isize> = OnceLock::new();
static HIDER_HWND: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn hider_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SETCURSOR {
        // Esconder el cursor local mientras controlamos el otro PC (100% seguro: no toca cursores del sistema)
        SetCursor(None);
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn update_cursor_hider(visible: bool) {
    let raw = HIDER_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    unsafe {
        if visible {
            let ax = ANCHOR_X.load(Ordering::Relaxed);
            let ay = ANCHOR_Y.load(Ordering::Relaxed);
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, ax - 30, ay - 30, 60, 60, SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        } else {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Drena de forma atómica y sin bloqueos los deltas acumulados (patrón Deskflow/Synergy).
/// Nunca satura el canal ni descarta movimientos rápidos.
pub fn take_accumulated_delta() -> (i32, i32) {
    (
        ACC_DX.swap(0, Ordering::Relaxed),
        ACC_DY.swap(0, Ordering::Relaxed),
    )
}

pub fn reset_delta_accumulator() {
    ACC_DX.store(0, Ordering::Relaxed);
    ACC_DY.store(0, Ordering::Relaxed);
    SKIP_NEXT_MOVE.store(true, Ordering::SeqCst);
}

pub fn force_unhook_and_exit() -> ! {
    IS_FORWARDING.store(false, Ordering::SeqCst);
    update_cursor_hider(false);
    crate::audio::restore_on_exit();
    crate::virtual_screen::restore_display_on_exit();
    unsafe {
        if let Some(&mh) = MOUSE_HOOK.get() {
            if mh != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(mh as _));
            }
        }
        if let Some(&kh) = KEY_HOOK.get() {
            if kh != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(kh as _));
            }
        }
    }
    std::process::exit(0);
}

/// Hilo independiente de rescate: Ctrl+Alt+Q MATA el proceso inmediatamente,
/// aunque los hooks o la UI estuvieran congelados.
pub fn start_panic_kill_watcher() {
    thread::Builder::new()
        .name("panic-kill-watcher".to_string())
        .spawn(|| loop {
            thread::sleep(std::time::Duration::from_millis(25));
            unsafe {
                let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let q = (GetAsyncKeyState('Q' as i32) as u16 & 0x8000) != 0;
                if ctrl && alt && q {
                    force_unhook_and_exit();
                }
            }
        })
        .ok();
}

pub fn set_forwarding(forwarding: bool) {
    IS_FORWARDING.store(forwarding, Ordering::SeqCst);
    update_cursor_hider(forwarding);
    if forwarding {
        reset_delta_accumulator();
    } else {
        ACC_DX.store(0, Ordering::Relaxed);
        ACC_DY.store(0, Ordering::Relaxed);
    }
}

#[allow(dead_code)]
pub fn is_forwarding() -> bool {
    IS_FORWARDING.load(Ordering::Relaxed)
}

pub fn set_anchor(x: i32, y: i32) {
    ANCHOR_X.store(x, Ordering::Relaxed);
    ANCHOR_Y.store(y, Ordering::Relaxed);
}

pub fn start_hook_thread(tx: Sender<HookEvent>) {
    let _ = EVENT_TX.set(tx);

    thread::Builder::new()
        .name("kvm-input-hook".to_string())
        .spawn(|| unsafe {
            let hmod = GetModuleHandleW(None).unwrap_or_default();
            let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0)
                .unwrap_or_default();
            let kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hmod, 0)
                .unwrap_or_default();

            let _ = MOUSE_HOOK.set(mh.0 as isize);
            let _ = KEY_HOOK.set(kh.0 as isize);

            // Ventana fantasma 60x60 (alfa 1/255) centrada en el ancla para ocultar el cursor local
            // sin modificar los cursores globales del sistema.
            let cls: Vec<u16> = OsStr::new("CompartirPCCursorHider")
                .encode_wide()
                .chain(Some(0))
                .collect();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(hider_wnd_proc),
                hInstance: hmod.into(),
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
            if let Ok(hhwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                60,
                60,
                None,
                None,
                hmod,
                None,
            ) {
                let _ = SetLayeredWindowAttributes(hhwnd, COLORREF(0), 1, LWA_ALPHA);
                HIDER_HWND.store(hhwnd.0 as isize, Ordering::SeqCst);
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !mh.is_invalid() {
                let _ = UnhookWindowsHookEx(mh);
            }
            if !kh.is_invalid() {
                let _ = UnhookWindowsHookEx(kh);
            }
        })
        .ok();
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if (info.flags & LLMHF_INJECTED) != 0 {
            let hh = HHOOK(*MOUSE_HOOK.get().unwrap_or(&0) as _);
            return CallNextHookEx(hh, code, wparam, lparam);
        }

        let msg = wparam.0 as u32;
        if !IS_FORWARDING.load(Ordering::Relaxed) {
            if msg == WM_MOUSEMOVE {
                if let Some(tx) = EVENT_TX.get() {
                    let _ = tx.try_send(HookEvent::LocalMouseMove {
                        x: info.pt.x,
                        y: info.pt.y,
                    });
                }
            }
            let hh = HHOOK(*MOUSE_HOOK.get().unwrap_or(&0) as _);
            return CallNextHookEx(hh, code, wparam, lparam);
        }

        if let Some(tx) = EVENT_TX.get() {
            match msg {
                WM_MOUSEMOVE => {
                    let ax = ANCHOR_X.load(Ordering::Relaxed);
                    let ay = ANCHOR_Y.load(Ordering::Relaxed);
                    // Descartar únicamente el primer evento tras SetCursorPos
                    if SKIP_NEXT_MOVE.swap(false, Ordering::SeqCst) {
                        return LRESULT(1);
                    }
                    let dx = info.pt.x - ax;
                    let dy = info.pt.y - ay;
                    // Si Windows todavía no había terminado SetCursorPos(ax, ay),
                    // un delta >350px en un solo tick es el salto desde el borde (no un movimiento real).
                    if dx.abs() > 350 || dy.abs() > 350 {
                        let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(ax, ay);
                        return LRESULT(1);
                    }
                    if dx != 0 || dy != 0 {
                        ACC_DX.fetch_add(dx, Ordering::Relaxed);
                        ACC_DY.fetch_add(dy, Ordering::Relaxed);
                    }
                    return LRESULT(1);
                }
                WM_LBUTTONDOWN => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 1, down: true });
                    return LRESULT(1);
                }
                WM_LBUTTONUP => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 1, down: false });
                    return LRESULT(1);
                }
                WM_RBUTTONDOWN => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 2, down: true });
                    return LRESULT(1);
                }
                WM_RBUTTONUP => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 2, down: false });
                    return LRESULT(1);
                }
                WM_MBUTTONDOWN => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 3, down: true });
                    return LRESULT(1);
                }
                WM_MBUTTONUP => {
                    let _ = tx.try_send(HookEvent::ForwardedMouseButton { button: 3, down: false });
                    return LRESULT(1);
                }
                WM_MOUSEWHEEL => {
                    let delta = ((info.mouseData >> 16) as i16) as i32;
                    let _ = tx.try_send(HookEvent::ForwardedMouseWheel { delta });
                    return LRESULT(1);
                }
                _ => {}
            }
        }
    }

    let hh = HHOOK(*MOUSE_HOOK.get().unwrap_or(&0) as _);
    CallNextHookEx(hh, code, wparam, lparam)
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if (info.flags.0 & LLKHF_INJECTED) != 0 {
            let hh = HHOOK(*KEY_HOOK.get().unwrap_or(&0) as _);
            return CallNextHookEx(hh, code, wparam, lparam);
        }

        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;

        // Atajo de pánico: Ctrl+Alt+Q mata el proceso inmediatamente
        let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
        let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
        let is_ctrl_alt_q = ctrl_down && alt_down && info.vkCode == ('Q' as u32);
        if is_down && is_ctrl_alt_q {
            force_unhook_and_exit();
        }

        // Scroll Lock o Pause solo liberan el control sin cerrar la app
        let is_release_key = info.vkCode == 0x91 || info.vkCode == 0x13;
        if is_down && is_release_key && IS_FORWARDING.load(Ordering::Relaxed) {
            IS_FORWARDING.store(false, Ordering::SeqCst);
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.try_send(HookEvent::EmergencyRelease);
            }
            return LRESULT(1);
        }

        if IS_FORWARDING.load(Ordering::Relaxed) {
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let mut flags = info.flags.0 & 0x01; // EXTENDEDKEY
            // En teclados españoles, AltGr (VK_RMENU = 0xA5) requiere EXTENDEDKEY
            if info.vkCode == 0xA5 {
                flags |= 0x01;
            }
            if is_up {
                flags |= 0x02; // KEYEVENTF_KEYUP
            }
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.try_send(HookEvent::ForwardedKey {
                    vk: info.vkCode as u16,
                    scan: info.scanCode as u16,
                    flags,
                });
            }
            return LRESULT(1);
        }
    }

    let hh = HHOOK(*KEY_HOOK.get().unwrap_or(&0) as _);
    CallNextHookEx(hh, code, wparam, lparam)
}
