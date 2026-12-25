use crate::config::{AppConfig, ToastStyle};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FillRect, RoundRect, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_MEDIUM, FW_SEMIBOLD, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, RegisterClassW,
    SetWindowPos, ShowWindow, TranslateMessage, PeekMessageW, MSG, PM_REMOVE, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WM_LBUTTONDOWN,
    WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const SHOW_SECS: u64 = 6;

struct ToastState {
    path: PathBuf,
    file_name: String,
    size_label: String,
    style: ToastStyle,
    shown_at: Instant,
}

static TOAST_STATE: Mutex<Option<ToastState>> = Mutex::new(None);
static THREAD_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn layout_for(style: ToastStyle) -> (i32, i32, i32, RECT, RECT) {
    // (w, h, radius, btn_open, btn_folder)
    match style {
        ToastStyle::PillTop => (
            480,
            58,
            58,
            RECT { left: 282, top: 11, right: 368, bottom: 47 },
            RECT { left: 376, top: 11, right: 468, bottom: 47 },
        ),
        ToastStyle::WarmCard => (
            420,
            100,
            18,
            RECT { left: 68, top: 54, right: 164, bottom: 86 },
            RECT { left: 174, top: 54, right: 276, bottom: 86 },
        ),
        ToastStyle::GlassWin11 => (
            460,
            72,
            16,
            RECT { left: 270, top: 18, right: 354, bottom: 54 },
            RECT { left: 362, top: 18, right: 446, bottom: 54 },
        ),
        ToastStyle::NativeSide => (
            400,
            92,
            12,
            RECT { left: 18, top: 52, right: 108, bottom: 80 },
            RECT { left: 116, top: 52, right: 210, bottom: 80 },
        ),
    }
}

pub fn show_received_toast(path: PathBuf, file_name: String, size_bytes: u64) {
    let style = AppConfig::load().toast_style;
    show_toast_with_style(path, file_name, size_bytes, style);
}

pub fn show_test_toast(style: ToastStyle) {
    show_toast_with_style(
        crate::config::downloads_dir(),
        "ejemplo_archivo.png".to_string(),
        245_000,
        style,
    );
}

fn show_toast_with_style(path: PathBuf, file_name: String, size_bytes: u64, style: ToastStyle) {
    if let Ok(mut st) = TOAST_STATE.lock() {
        *st = Some(ToastState {
            path,
            file_name,
            size_label: format_size(size_bytes),
            style,
            shown_at: Instant::now(),
        });
    }

    if !THREAD_STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        thread::Builder::new()
            .name("file-toast".to_string())
            .spawn(run_toast_loop)
            .ok();
    }
}

fn run_toast_loop() {
    unsafe {
        let class_name: Vec<u16> = OsStr::new("CompartirPCFileToast")
            .encode_wide()
            .chain(Some(0))
            .collect();
        let hinst = GetModuleHandleW(None).unwrap_or_default();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_POPUP,
            0,
            0,
            480,
            58,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let mut visible = false;
        let mut last_shown_at: Option<Instant> = None;
        let mut msg = MSG::default();

        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let maybe = if let Ok(st) = TOAST_STATE.lock() {
                if let Some(s) = st.as_ref() {
                    if s.shown_at.elapsed() < Duration::from_secs(SHOW_SECS) {
                        Some((s.shown_at, s.style))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((cur_ts, style)) = maybe {
                if !visible || Some(cur_ts) != last_shown_at {
                    visible = true;
                    last_shown_at = Some(cur_ts);
                    let (w, h, r, _, _) = layout_for(style);
                    let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
                    let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
                    let (x, y) = match style {
                        ToastStyle::PillTop => ((sw - w) / 2, 20),
                        _ => (sw - w - 22, sh - h - 64),
                    };
                    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
                    SetWindowRgn(hwnd, rgn, true);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, true);
                }
            } else if visible {
                visible = false;
                let _ = ShowWindow(hwnd, SW_HIDE);
            }

            thread::sleep(Duration::from_millis(60));
        }
    }
}

fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().collect()
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

unsafe fn make_font(size_px: i32, weight: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    let name = to_wide_nul("Segoe UI");
    CreateFontW(
        -size_px,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        0,
        CLEARTYPE_QUALITY.0 as u32,
        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
        PCWSTR(name.as_ptr()),
    )
}

unsafe fn draw_pill_btn(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rc: RECT,
    fill: COLORREF,
    border: COLORREF,
    text_col: COLORREF,
    label: &str,
    radius: i32,
) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(hdc, br);
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);

    SetTextColor(hdc, text_col);
    let mut r = rc;
    let mut w = to_wide(label);
    DrawTextW(hdc, &mut w, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

unsafe extern "system" fn toast_wnd_proc(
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
                let (style, file_name, size_label) = TOAST_STATE
                    .lock()
                    .ok()
                    .and_then(|s| s.as_ref().map(|t| (t.style, t.file_name.clone(), t.size_label.clone())))
                    .unwrap_or((ToastStyle::PillTop, "Archivo".to_string(), "".to_string()));

                let (w, h, r, btn_open, btn_folder) = layout_for(style);

                let (bg_col, border_col, accent_col, text_col, sub_col) = match style {
                    ToastStyle::PillTop => (
                        COLORREF(0x001B_1818),
                        COLORREF(0x003A_3636),
                        COLORREF(0x00F7_A27A),
                        COLORREF(0x00F5_F4F4),
                        COLORREF(0x00A8_A29A),
                    ),
                    ToastStyle::WarmCard => (
                        COLORREF(0x0019_1B1C),
                        COLORREF(0x0034_3638),
                        COLORREF(0x00F7_A27A),
                        COLORREF(0x00E4_E9EC),
                        COLORREF(0x009A_A2A8),
                    ),
                    ToastStyle::GlassWin11 => (
                        COLORREF(0x002B_2826),
                        COLORREF(0x004E_4A48),
                        COLORREF(0x00FF_FFFF),
                        COLORREF(0x00FF_FFFF),
                        COLORREF(0x00B8_B8BC),
                    ),
                    ToastStyle::NativeSide => (
                        COLORREF(0x001F_1F1F),
                        COLORREF(0x0036_3636),
                        COLORREF(0x00F7_A27A),
                        COLORREF(0x00F5_F5F5),
                        COLORREF(0x009E_9E9E),
                    ),
                };

                let bg_br = CreateSolidBrush(bg_col);
                let full = RECT { left: 0, top: 0, right: w, bottom: h };
                FillRect(hdc, &full, bg_br);

                let pen = CreatePen(PS_SOLID, 1, border_col);
                let ob = SelectObject(hdc, bg_br);
                let op = SelectObject(hdc, pen);
                let _ = RoundRect(hdc, 0, 0, w, h, r, r);
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                let _ = DeleteObject(bg_br);
                let _ = DeleteObject(pen);

                SetBkMode(hdc, TRANSPARENT);
                let f_title = make_font(15, FW_SEMIBOLD.0 as i32);
                let f_sub = make_font(12, FW_MEDIUM.0 as i32);
                let f_btn = make_font(13, FW_SEMIBOLD.0 as i32);
                let old_f = SelectObject(hdc, f_title);

                match style {
                    ToastStyle::PillTop => {
                        let dbr = CreateSolidBrush(accent_col);
                        let dpn = CreatePen(PS_SOLID, 1, accent_col);
                        let od = SelectObject(hdc, dbr);
                        let odp = SelectObject(hdc, dpn);
                        let _ = Ellipse(hdc, 20, 23, 32, 35);
                        SelectObject(hdc, od);
                        SelectObject(hdc, odp);
                        let _ = DeleteObject(dbr);
                        let _ = DeleteObject(dpn);

                        SetTextColor(hdc, text_col);
                        let mut trc = RECT { left: 42, top: 0, right: 272, bottom: h };
                        let mut tw = to_wide(&file_name);
                        DrawTextW(hdc, &mut tw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                        SelectObject(hdc, f_btn);
                        draw_pill_btn(hdc, btn_open, COLORREF(0x00F5_F4F4), COLORREF(0x00F5_F4F4), COLORREF(0x001B_1818), "Abrir", 34);
                        draw_pill_btn(hdc, btn_folder, COLORREF(0x002C_2929), COLORREF(0x0046_4242), COLORREF(0x00EC_E9E4), "Carpeta", 34);
                    }
                    ToastStyle::WarmCard => {
                        let ibr = CreateSolidBrush(COLORREF(0x003E_2C24));
                        let ipn = CreatePen(PS_SOLID, 1, accent_col);
                        let oi = SelectObject(hdc, ibr);
                        let oip = SelectObject(hdc, ipn);
                        let _ = RoundRect(hdc, 18, 22, 56, 60, 10, 10);
                        SelectObject(hdc, oi);
                        SelectObject(hdc, oip);
                        let _ = DeleteObject(ibr);
                        let _ = DeleteObject(ipn);

                        SetTextColor(hdc, text_col);
                        let mut trc = RECT { left: 68, top: 14, right: 400, bottom: 36 };
                        let mut tw = to_wide(&file_name);
                        DrawTextW(hdc, &mut tw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                        SelectObject(hdc, f_sub);
                        SetTextColor(hdc, sub_col);
                        let mut src = RECT { left: 68, top: 32, right: 400, bottom: 50 };
                        let mut sw = to_wide(&format!("{size_label} · listo para Ctrl+V"));
                        DrawTextW(hdc, &mut sw, &mut src, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        SelectObject(hdc, f_btn);
                        draw_pill_btn(hdc, btn_open, accent_col, accent_col, COLORREF(0x0014_1312), "Abrir", 10);
                        draw_pill_btn(hdc, btn_folder, COLORREF(0x0026_2421), border_col, text_col, "Carpeta", 10);
                    }
                    ToastStyle::GlassWin11 => {
                        SetTextColor(hdc, text_col);
                        let mut trc = RECT { left: 20, top: 14, right: 260, bottom: 38 };
                        let mut tw = to_wide(&file_name);
                        DrawTextW(hdc, &mut tw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                        SelectObject(hdc, f_sub);
                        SetTextColor(hdc, sub_col);
                        let mut src = RECT { left: 20, top: 38, right: 260, bottom: 58 };
                        let mut sw = to_wide(&format!("{size_label} · Recibido"));
                        DrawTextW(hdc, &mut sw, &mut src, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        SelectObject(hdc, f_btn);
                        draw_pill_btn(hdc, btn_open, COLORREF(0x00FF_FFFF), COLORREF(0x00FF_FFFF), COLORREF(0x0014_1414), "Abrir", 10);
                        draw_pill_btn(hdc, btn_folder, COLORREF(0x003D_3936), COLORREF(0x005C_5854), text_col, "Carpeta", 10);
                    }
                    ToastStyle::NativeSide => {
                        let bar = CreateSolidBrush(accent_col);
                        let brc = RECT { left: 0, top: 0, right: 5, bottom: h };
                        FillRect(hdc, &brc, bar);
                        let _ = DeleteObject(bar);

                        SetTextColor(hdc, text_col);
                        let mut trc = RECT { left: 18, top: 12, right: 382, bottom: 34 };
                        let mut tw = to_wide(&format!("{file_name} ({size_label})"));
                        DrawTextW(hdc, &mut tw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                        SelectObject(hdc, f_sub);
                        SetTextColor(hdc, sub_col);
                        let mut src = RECT { left: 18, top: 32, right: 382, bottom: 48 };
                        let mut sw = to_wide("Guardado · Ctrl+V listo");
                        DrawTextW(hdc, &mut sw, &mut src, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                        SelectObject(hdc, f_btn);
                        draw_pill_btn(hdc, btn_open, accent_col, accent_col, COLORREF(0x0014_1312), "Abrir", 8);
                        draw_pill_btn(hdc, btn_folder, COLORREF(0x002D_2D2D), border_col, text_col, "Carpeta", 8);
                    }
                }

                SelectObject(hdc, old_f);
                let _ = DeleteObject(f_title);
                let _ = DeleteObject(f_sub);
                let _ = DeleteObject(f_btn);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

            let maybe = TOAST_STATE
                .lock()
                .ok()
                .and_then(|s| s.as_ref().map(|t| (t.path.clone(), t.style)));
            if let Some((path, style)) = maybe {
                let (_, _, _, btn_open, btn_folder) = layout_for(style);
                if pt_in_rect(&btn_open, x, y) {
                    let _ = std::process::Command::new("explorer").arg(path).spawn();
                    if let Ok(mut st) = TOAST_STATE.lock() {
                        *st = None;
                    }
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else if pt_in_rect(&btn_folder, x, y) {
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("explorer")
                        .raw_arg(format!("/select,\"{}\"", path.display()))
                        .spawn();
                    if let Ok(mut st) = TOAST_STATE.lock() {
                        *st = None;
                    }
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
