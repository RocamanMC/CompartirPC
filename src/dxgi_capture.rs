use crate::logger::log_event;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
};

pub enum DxgiFrameResult {
    Frame {
        width: u32,
        height: u32,
        cursor_hash: u64,
    },
    Unchanged,
    Lost,
}

pub struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
}

impl DxgiCapturer {
    /// Intenta inicializar DXGI Desktop Duplication para el monitor que coincide con (target_x, target_y).
    pub fn new_for_monitor(target_x: i32, target_y: i32) -> Result<Self, String> {
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;

            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    output_idx += 1;
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    let r = desc.DesktopCoordinates;
                    let w = (r.right - r.left).max(1) as u32;
                    let h = (r.bottom - r.top).max(1) as u32;

                    // Comprobar si es el monitor solicitado
                    if r.left != target_x || r.top != target_y {
                        continue;
                    }

                    let adapter_ref: IDXGIAdapter1 = adapter.clone();
                    let mut device: Option<ID3D11Device> = None;
                    let mut context: Option<ID3D11DeviceContext> = None;
                    let levels = [D3D_FEATURE_LEVEL_11_0];
                    D3D11CreateDevice(
                        &adapter_ref,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        None,
                        Default::default(),
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .map_err(|e| format!("D3D11CreateDevice: {e}"))?;

                    let (Some(device), Some(context)) = (device, context) else {
                        return Err("D3D11CreateDevice devolvió None".to_string());
                    };

                    let output1: IDXGIOutput1 =
                        output.cast().map_err(|e| format!("cast IDXGIOutput1: {e}"))?;
                    let duplication = output1
                        .DuplicateOutput(&device)
                        .map_err(|e| format!("DuplicateOutput: {e}"))?;

                    log_event(format!(
                        "DXGI Desktop Duplication activo en monitor ({},{}) {w}x{h}",
                        r.left, r.top
                    ));

                    return Ok(Self {
                        device,
                        context,
                        duplication,
                        staging: None,
                        mon_x: r.left,
                        mon_y: r.top,
                        mon_w: w,
                        mon_h: h,
                    });
                }
            }

            Err(format!(
                "No se encontró salida DXGI para ({target_x},{target_y})"
            ))
        }
    }

    /// Captura el siguiente fotograma en GPU. Devuelve `Unchanged` si no cambió nada.
    pub fn capture_into_bgra(
        &mut self,
        timeout_ms: u32,
        dst_w: u32,
        dst_h: u32,
        draw_cursor: bool,
        out_bgra: &mut Vec<u8>,
    ) -> DxgiFrameResult {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;

            let hr = self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);
            if let Err(e) = hr {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return DxgiFrameResult::Unchanged;
                }
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    return DxgiFrameResult::Lost;
                }
                return DxgiFrameResult::Lost;
            }

            let result = (|| -> Option<(u32, u32, u64)> {
                let res = resource?;
                let tex: ID3D11Texture2D = res.cast().ok()?;

                let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut tex_desc);
                let src_w = tex_desc.Width;
                let src_h = tex_desc.Height;

                // Crear o recrear textura staging si cambió el tamaño
                let need_new = match &self.staging {
                    Some(st) => {
                        let mut sd = D3D11_TEXTURE2D_DESC::default();
                        st.GetDesc(&mut sd);
                        sd.Width != src_w || sd.Height != src_h
                    }
                    None => true,
                };
                if need_new {
                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Width: src_w,
                        Height: src_h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut st = None;
                    self.device
                        .CreateTexture2D(&staging_desc, None, Some(&mut st))
                        .ok()?;
                    self.staging = st;
                }

                let staging = self.staging.as_ref()?;
                let src_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: src_w,
                    bottom: src_h,
                    back: 1,
                };
                self.context
                    .CopySubresourceRegion(staging, 0, 0, 0, 0, &tex, 0, Some(&src_box));

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .ok()?;

                let ow = dst_w.max(1).min(src_w);
                let oh = dst_h.max(1).min(src_h);
                let out_len = (ow * oh * 4) as usize;
                if out_bgra.len() != out_len {
                    out_bgra.resize(out_len, 0);
                }

                let src_ptr = mapped.pData as *const u8;
                let row_pitch = mapped.RowPitch as usize;

                if ow == src_w && oh == src_h {
                    let row_bytes = (src_w * 4) as usize;
                    for y in 0..src_h as usize {
                        let s = src_ptr.add(y * row_pitch);
                        let d = out_bgra.as_mut_ptr().add(y * row_bytes);
                        std::ptr::copy_nonoverlapping(s, d, row_bytes);
                    }
                } else {
                    // Escalado rápido por muestreo de vecinos (sin alocaciones)
                    for y in 0..oh {
                        let sy = (y * src_h / oh) as usize;
                        let src_row = src_ptr.add(sy * row_pitch);
                        let dst_row = (y * ow * 4) as usize;
                        for x in 0..ow {
                            let sx = (x * src_w / ow) as usize * 4;
                            let di = dst_row + (x * 4) as usize;
                            out_bgra[di] = *src_row.add(sx);
                            out_bgra[di + 1] = *src_row.add(sx + 1);
                            out_bgra[di + 2] = *src_row.add(sx + 2);
                            out_bgra[di + 3] = 255;
                        }
                    }
                }

                self.context.Unmap(staging, 0);

                // Dibujar el cursor REAL de Windows (verde/grande/I-beam/etc.) con un mini-DIB de 64x64 (<0.05ms)
                let mut cursor_hash: u64 = 0;
                let mut ci = CURSORINFO {
                    cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                if GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
                    let lx = ci.ptScreenPos.x - self.mon_x;
                    let ly = ci.ptScreenPos.y - self.mon_y;
                    if lx >= 0 && lx < self.mon_w as i32 && ly >= 0 && ly < self.mon_h as i32 {
                        cursor_hash = ((lx as u64) << 32) ^ (ly as u64);
                        if draw_cursor {
                            let sx = ow as f32 / src_w as f32;
                            let sy = oh as f32 / src_h as f32;
                            draw_real_windows_cursor(
                                out_bgra,
                                ow as i32,
                                oh as i32,
                                (lx as f32 * sx) as i32,
                                (ly as f32 * sy) as i32,
                                ci.hCursor,
                            );
                        }
                    }
                }

                Some((ow, oh, cursor_hash))
            })();

            let _ = self.duplication.ReleaseFrame();

            match result {
                Some((width, height, cursor_hash)) => DxgiFrameResult::Frame {
                    width,
                    height,
                    cursor_hash,
                },
                None => DxgiFrameResult::Unchanged,
            }
        }
    }

    pub fn matches_monitor(&self, x: i32, y: i32) -> bool {
        self.mon_x == x && self.mon_y == y
    }
}

/// Dibuja el cursor REAL de Windows (respeta cursores personalizados como tu cursor verde grande,
/// tamaño, mano, I-beam, etc.) en un mini-DIB de 64x64 y lo mezcla sobre el buffer BGRA.
unsafe fn draw_real_windows_cursor(
    out_bgra: &mut [u8],
    frame_w: i32,
    frame_h: i32,
    screen_x: i32,
    screen_y: i32,
    hcursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR,
) {
    let mut ii = ICONINFO::default();
    if GetIconInfo(hcursor, &mut ii).is_err() {
        return;
    }
    let hot_x = ii.xHotspot as i32;
    let hot_y = ii.yHotspot as i32;
    if !ii.hbmMask.is_invalid() {
        let _ = DeleteObject(ii.hbmMask);
    }
    if !ii.hbmColor.is_invalid() {
        let _ = DeleteObject(ii.hbmColor);
    }

    const SZ: i32 = 96;
    let hdc: HDC = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return;
    }
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SZ,
            biHeight: -SZ,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp: HBITMAP = match CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(b) => b,
        Err(_) => {
            let _ = DeleteDC(hdc);
            return;
        }
    };
    if bits.is_null() {
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        return;
    }

    let old = SelectObject(hdc, hbmp);
    // Fondo transparente (alpha = 0)
    std::ptr::write_bytes(bits as *mut u8, 0, (SZ * SZ * 4) as usize);
    let _ = DrawIconEx(hdc, 0, 0, hcursor, 0, 0, 0, None, DI_NORMAL);

    let src = std::slice::from_raw_parts(bits as *const u8, (SZ * SZ * 4) as usize);
    let dst_x0 = screen_x - hot_x;
    let dst_y0 = screen_y - hot_y;

    for sy in 0..SZ {
        let py = dst_y0 + sy;
        if py < 0 || py >= frame_h {
            continue;
        }
        for sx in 0..SZ {
            let px = dst_x0 + sx;
            if px < 0 || px >= frame_w {
                continue;
            }
            let si = ((sy * SZ + sx) * 4) as usize;
            let b = src[si];
            let g = src[si + 1];
            let r = src[si + 2];
            let a = src[si + 3];
            if a == 0 && b == 0 && g == 0 && r == 0 {
                continue;
            }
            let di = ((py * frame_w + px) * 4) as usize;
            if di + 3 < out_bgra.len() {
                if a == 255 || a == 0 {
                    // Cursor sólido o con máscara GDI opaca
                    out_bgra[di] = b;
                    out_bgra[di + 1] = g;
                    out_bgra[di + 2] = r;
                    out_bgra[di + 3] = 255;
                } else {
                    let af = a as u32;
                    let inv = 255 - af;
                    out_bgra[di] = ((b as u32 * af + out_bgra[di] as u32 * inv) / 255) as u8;
                    out_bgra[di + 1] = ((g as u32 * af + out_bgra[di + 1] as u32 * inv) / 255) as u8;
                    out_bgra[di + 2] = ((r as u32 * af + out_bgra[di + 2] as u32 * inv) / 255) as u8;
                    out_bgra[di + 3] = 255;
                }
            }
        }
    }

    SelectObject(hdc, old);
    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);
}
