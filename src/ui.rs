use crate::clipboard::set_clipboard_text;
use crate::config::{
    downloads_dir, local_machine_name, set_autostart, AppConfig, GridNode, ScreenEdge, GRID_COLS,
    GRID_ROWS,
};
use crate::drop_edge::{reposition_edge, set_edge_visible};
use crate::input_hook::set_forwarding;
use crate::logger::{clear_logs, get_logs};
use crate::network::{broadcast_grid_sync, NetworkState};
use crate::virtual_screen::{is_sender_active, open_viewer_window, set_sender_active};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Rounding, Sense, Stroke, Vec2};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

const LOGO_BYTES: &[u8] = include_bytes!("../assets/logo.png");

#[derive(Clone, Copy)]
struct Palette {
    canvas: Color32,
    surface: Color32,
    surface_alt: Color32,
    slot_empty: Color32,
    border: Color32,
    accent: Color32,
    accent_soft: Color32,
    online_dot: Color32,
    skip_line: Color32,
    text: Color32,
    muted: Color32,
    dim: Color32,
    danger_soft: Color32,
    danger_bg: Color32,
}

fn palette(warm: bool) -> Palette {
    if warm {
        // Carbón cálido, suave y tranquilo (nada robótico ni verde chillón)
        Palette {
            canvas: Color32::from_rgb(20, 19, 18),        // #141312
            surface: Color32::from_rgb(28, 27, 25),       // #1C1B19
            surface_alt: Color32::from_rgb(38, 36, 33),   // #262421
            slot_empty: Color32::from_rgb(23, 22, 20),    // #171614
            border: Color32::from_rgb(56, 52, 48),        // #383430
            accent: Color32::from_rgb(122, 162, 247),     // #7AA2F7 azul sereno
            accent_soft: Color32::from_rgb(36, 44, 62),
            online_dot: Color32::from_rgb(134, 189, 255), // azul hielo discreto
            skip_line: Color32::from_rgb(187, 154, 247),  // lavanda suave
            text: Color32::from_rgb(236, 233, 228),       // crema suave
            muted: Color32::from_rgb(168, 162, 154),
            dim: Color32::from_rgb(115, 110, 104),
            danger_soft: Color32::from_rgb(240, 140, 140),
            danger_bg: Color32::from_rgb(46, 30, 30),
        }
    } else {
        // Grafito neutro sobrio
        Palette {
            canvas: Color32::from_rgb(12, 13, 16),        // #0C0D10
            surface: Color32::from_rgb(19, 21, 26),       // #13151A
            surface_alt: Color32::from_rgb(27, 30, 38),   // #1B1E26
            slot_empty: Color32::from_rgb(15, 17, 22),    // #0F1116
            border: Color32::from_rgb(42, 46, 58),        // #2A2E3A
            accent: Color32::from_rgb(94, 156, 255),      // #5E9CFF
            accent_soft: Color32::from_rgb(28, 41, 66),
            online_dot: Color32::from_rgb(125, 211, 252), // #7DD3FC
            skip_line: Color32::from_rgb(167, 139, 250),  // #A78BFA
            text: Color32::from_rgb(241, 243, 247),
            muted: Color32::from_rgb(156, 163, 175),
            dim: Color32::from_rgb(107, 114, 128),
            danger_soft: Color32::from_rgb(248, 130, 130),
            danger_bg: Color32::from_rgb(44, 25, 28),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Home,
    Screen,
    Logs,
    Settings,
}

fn decode_logo_rgba(target_size: u32) -> (Vec<u8>, u32, u32) {
    if let Ok(img) = image::load_from_memory(LOGO_BYTES) {
        let resized = img.resize_exact(target_size, target_size, image::imageops::FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        return (rgba.into_raw(), target_size, target_size);
    }
    let w = target_size;
    let h = target_size;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        rgba.extend_from_slice(&[122, 162, 247, 255]);
    }
    (rgba, w, h)
}

pub fn make_window_icon() -> Option<egui::IconData> {
    let (rgba, width, height) = decode_logo_rgba(64);
    Some(egui::IconData { rgba, width, height })
}

pub struct TrayHandles {
    pub _tray: TrayIcon,
    pub item_open: MenuItem,
    pub item_kvm: CheckMenuItem,
    pub item_files: CheckMenuItem,
    pub item_clip: CheckMenuItem,
    pub item_autostart: CheckMenuItem,
    pub edge_left: CheckMenuItem,
    pub edge_right: CheckMenuItem,
    pub edge_top: CheckMenuItem,
    pub edge_bottom: CheckMenuItem,
    pub item_open_viewer: MenuItem,
    pub item_send_screen: CheckMenuItem,
    pub res_1080_60: CheckMenuItem,
    pub res_720_60: CheckMenuItem,
    pub res_720_30: CheckMenuItem,
    pub item_open_downloads: MenuItem,
    pub item_quit: MenuItem,
}

pub fn create_tray(cfg: &AppConfig) -> TrayHandles {
    let (rgba, w, h) = decode_logo_rgba(32);
    let icon = Icon::from_rgba(rgba, w, h).expect("icono válido");

    let menu = Menu::new();
    let item_open = MenuItem::new("Abrir panel", true, None);
    let item_kvm = CheckMenuItem::new("KVM activo (ratón y teclado)", true, cfg.kvm_enabled, None);
    let item_files = CheckMenuItem::new("Borde de archivos (Drag & Drop)", true, cfg.file_edge_enabled, None);
    let item_clip = CheckMenuItem::new("Sincronizar portapapeles", true, cfg.clipboard_sync_enabled, None);
    let item_autostart = CheckMenuItem::new("Iniciar con Windows", true, cfg.auto_start, None);

    let edge_menu = Submenu::new("Lado por defecto", true);
    let edge_left = CheckMenuItem::new("Izquierda", true, cfg.peer_edge == ScreenEdge::Left, None);
    let edge_right = CheckMenuItem::new("Derecha", true, cfg.peer_edge == ScreenEdge::Right, None);
    let edge_top = CheckMenuItem::new("Arriba", true, cfg.peer_edge == ScreenEdge::Top, None);
    let edge_bottom = CheckMenuItem::new("Abajo", true, cfg.peer_edge == ScreenEdge::Bottom, None);
    let _ = edge_menu.append_items(&[&edge_left, &edge_right, &edge_top, &edge_bottom]);

    let vscreen_menu = Submenu::new("Segunda pantalla", true);
    let item_open_viewer = MenuItem::new("Abrir ventana del portátil", true, None);
    let item_send_screen = CheckMenuItem::new("Transmitir este equipo", true, false, None);
    let res_1080_60 = CheckMenuItem::new(
        "1920x1080 @ 60Hz",
        true,
        cfg.virtual_screen_res == "1920x1080" && cfg.virtual_screen_fps == 60,
        None,
    );
    let res_720_60 = CheckMenuItem::new(
        "1280x720 @ 60Hz",
        true,
        cfg.virtual_screen_res == "1280x720" && cfg.virtual_screen_fps == 60,
        None,
    );
    let res_720_30 = CheckMenuItem::new(
        "1280x720 @ 30Hz (bajo consumo)",
        true,
        cfg.virtual_screen_res == "1280x720" && cfg.virtual_screen_fps == 30,
        None,
    );
    let _ = vscreen_menu.append_items(&[
        &item_open_viewer,
        &item_send_screen,
        &PredefinedMenuItem::separator(),
        &res_1080_60,
        &res_720_60,
        &res_720_30,
    ]);

    let item_open_downloads = MenuItem::new("Abrir Descargas\\CompartirPC", true, None);
    let item_quit = MenuItem::new("Salir", true, None);

    let _ = menu.append_items(&[
        &item_open,
        &PredefinedMenuItem::separator(),
        &item_kvm,
        &item_files,
        &item_clip,
        &PredefinedMenuItem::separator(),
        &edge_menu,
        &vscreen_menu,
        &item_open_downloads,
        &PredefinedMenuItem::separator(),
        &item_autostart,
        &item_quit,
    ]);

    let tray = TrayIconBuilder::new()
        .with_tooltip("CompartirPC - En segundo plano")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .build()
        .expect("crear tray icon");

    TrayHandles {
        _tray: tray,
        item_open,
        item_kvm,
        item_files,
        item_clip,
        item_autostart,
        edge_left,
        edge_right,
        edge_top,
        edge_bottom,
        item_open_viewer,
        item_send_screen,
        res_1080_60,
        res_720_60,
        res_720_30,
        item_open_downloads,
        item_quit,
    }
}

pub struct CompartirPCApp {
    config: Arc<Mutex<AppConfig>>,
    net_state: Arc<Mutex<NetworkState>>,
    tray: TrayHandles,
    logo_tex: egui::TextureHandle,
    active_tab: ActiveTab,
    manual_ip: String,
    download_dir_input: String,
    new_device_name: String,
    show_add_device: bool,
    dragging_node: Option<String>,
    selected_node: Option<String>,
    sync_feedback: Option<(String, std::time::Instant)>,
    vdd_installed: bool,
    allow_real_close: bool,
}

impl CompartirPCApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: Arc<Mutex<AppConfig>>,
        net_state: Arc<Mutex<NetworkState>>,
        tray: TrayHandles,
    ) -> Self {
        let warm = config.lock().map(|c| c.theme_warm).unwrap_or(true);
        install_crisp_fonts(&cc.egui_ctx);
        apply_egui_visuals(&cc.egui_ctx, palette(warm));

        let (rgba, w, h) = decode_logo_rgba(128);
        let color_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        let logo_tex = cc.egui_ctx.load_texture("app_logo", color_img, egui::TextureOptions::LINEAR);

        let manual_ip = config
            .lock()
            .ok()
            .and_then(|c| c.target_peer_ip.clone())
            .unwrap_or_default();
        let download_dir_input = downloads_dir().to_string_lossy().to_string();

        Self {
            config,
            net_state,
            tray,
            logo_tex,
            active_tab: ActiveTab::Home,
            manual_ip,
            download_dir_input,
            new_device_name: String::new(),
            show_add_device: false,
            dragging_node: None,
            selected_node: None,
            sync_feedback: None,
            vdd_installed: crate::virtual_screen::is_vdd_installed(),
            allow_real_close: false,
        }
    }

    fn show_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_to_tray(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn sync_tray_checks(&self, cfg: &AppConfig) {
        self.tray.item_kvm.set_checked(cfg.kvm_enabled);
        self.tray.item_files.set_checked(cfg.file_edge_enabled);
        self.tray.item_clip.set_checked(cfg.clipboard_sync_enabled);
        self.tray.item_autostart.set_checked(cfg.auto_start);
        self.tray.edge_left.set_checked(cfg.peer_edge == ScreenEdge::Left);
        self.tray.edge_right.set_checked(cfg.peer_edge == ScreenEdge::Right);
        self.tray.edge_top.set_checked(cfg.peer_edge == ScreenEdge::Top);
        self.tray.edge_bottom.set_checked(cfg.peer_edge == ScreenEdge::Bottom);
        self.tray.item_send_screen.set_checked(is_sender_active());
        self.tray
            .res_1080_60
            .set_checked(cfg.virtual_screen_res == "1920x1080" && cfg.virtual_screen_fps == 60);
        self.tray
            .res_720_60
            .set_checked(cfg.virtual_screen_res == "1280x720" && cfg.virtual_screen_fps == 60);
        self.tray
            .res_720_30
            .set_checked(cfg.virtual_screen_res == "1280x720" && cfg.virtual_screen_fps == 30);
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        while let Ok(evt) = TrayIconEvent::receiver().try_recv() {
            if matches!(evt, TrayIconEvent::Click { .. } | TrayIconEvent::DoubleClick { .. }) {
                self.show_window(ctx);
            }
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id;
            if id == self.tray.item_open.id() {
                self.show_window(ctx);
            } else if id == self.tray.item_kvm.id() {
                let on = self.tray.item_kvm.is_checked();
                if let Ok(mut c) = self.config.lock() {
                    c.kvm_enabled = on;
                    c.save();
                }
                if !on {
                    set_forwarding(false);
                }
            } else if id == self.tray.item_files.id() {
                let on = self.tray.item_files.is_checked();
                set_edge_visible(on);
                if let Ok(mut c) = self.config.lock() {
                    c.file_edge_enabled = on;
                    c.save();
                }
            } else if id == self.tray.item_clip.id() {
                let on = self.tray.item_clip.is_checked();
                if let Ok(mut c) = self.config.lock() {
                    c.clipboard_sync_enabled = on;
                    c.save();
                }
            } else if id == self.tray.item_autostart.id() {
                let on = self.tray.item_autostart.is_checked();
                let _ = set_autostart(on);
                if let Ok(mut c) = self.config.lock() {
                    c.auto_start = on;
                    c.save();
                }
            } else if id == self.tray.edge_left.id() {
                self.set_edge(ScreenEdge::Left);
            } else if id == self.tray.edge_right.id() {
                self.set_edge(ScreenEdge::Right);
            } else if id == self.tray.edge_top.id() {
                self.set_edge(ScreenEdge::Top);
            } else if id == self.tray.edge_bottom.id() {
                self.set_edge(ScreenEdge::Bottom);
            } else if id == self.tray.item_open_viewer.id() {
                open_viewer_window();
            } else if id == self.tray.item_send_screen.id() {
                set_sender_active(self.tray.item_send_screen.is_checked());
            } else if id == self.tray.res_1080_60.id() {
                self.set_res("1920x1080", 60);
            } else if id == self.tray.res_720_60.id() {
                self.set_res("1280x720", 60);
            } else if id == self.tray.res_720_30.id() {
                self.set_res("1280x720", 30);
            } else if id == self.tray.item_open_downloads.id() {
                let dir = downloads_dir();
                let _ = std::process::Command::new("explorer").arg(dir).spawn();
            } else if id == self.tray.item_quit.id() {
                set_sender_active(false);
                set_forwarding(false);
                self.allow_real_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn set_edge(&mut self, edge: ScreenEdge) {
        reposition_edge(edge);
        if let Ok(mut c) = self.config.lock() {
            c.peer_edge = edge;
            c.save();
            self.sync_tray_checks(&c);
        }
    }

    fn set_res(&mut self, res: &str, fps: u32) {
        if let Ok(mut c) = self.config.lock() {
            c.virtual_screen_res = res.to_string();
            c.virtual_screen_fps = fps;
            c.save();
            self.sync_tray_checks(&c);
        }
    }

    fn draw_deskflow_grid(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        cfg: &mut AppConfig,
        online_names: &HashSet<String>,
        cfg_changed: &mut bool,
    ) {
        let local_name = local_machine_name();
        let avail_w = ui.available_width();
        let gap = 10.0_f32;
        let cell_w = ((avail_w - gap * (GRID_COLS - 1) as f32) / GRID_COLS as f32).max(96.0);
        let cell_h = 84.0_f32;
        let total_h = cell_h * GRID_ROWS as f32 + gap * (GRID_ROWS - 1) as f32;

        let (grid_rect, _resp) = ui.allocate_exact_size(Vec2::new(avail_w, total_h), Sense::hover());
        let painter = ui.painter_at(grid_rect);

        let cell_rect = |cx: i32, cy: i32| -> Rect {
            let x = grid_rect.left() + cx as f32 * (cell_w + gap);
            let y = grid_rect.top() + cy as f32 * (cell_h + gap);
            Rect::from_min_size(Pos2::new(x, y), Vec2::new(cell_w, cell_h))
        };

        // 1. Ranuras vacías suaves
        let pointer_pos = ui.input(|i| i.pointer.hover_pos());
        for gy in 0..GRID_ROWS {
            for gx in 0..GRID_COLS {
                let r = cell_rect(gx, gy);
                let is_drop_hover = self.dragging_node.is_some()
                    && pointer_pos.map(|pt| r.contains(pt)).unwrap_or(false);
                let fill = if is_drop_hover { p.accent_soft } else { p.slot_empty };
                let stroke_col = if is_drop_hover { p.accent } else { p.border };
                painter.rect(r, Rounding::same(12.0), fill, Stroke::new(1.0_f32, stroke_col));
            }
        }

        // 2. Conexiones suaves desde "Este PC" (saltando apagados)
        if let Some(local_node) = cfg
            .grid_nodes
            .iter()
            .find(|n| n.machine_name.eq_ignore_ascii_case(&local_name))
        {
            let lc = cell_rect(local_node.grid_x, local_node.grid_y).center();
            for dir in [ScreenEdge::Left, ScreenEdge::Right, ScreenEdge::Top, ScreenEdge::Bottom] {
                if let Some(target_name) = cfg.next_online_node_name(dir, online_names) {
                    if let Some(target_node) = cfg
                        .grid_nodes
                        .iter()
                        .find(|n| n.machine_name.eq_ignore_ascii_case(&target_name))
                    {
                        let tc = cell_rect(target_node.grid_x, target_node.grid_y).center();
                        let dist = (target_node.grid_x - local_node.grid_x).abs()
                            + (target_node.grid_y - local_node.grid_y).abs();
                        let line_col = if dist > 1 { p.skip_line } else { p.accent };
                        painter.line_segment([lc, tc], Stroke::new(2.0_f32, line_col));
                        if dist > 1 {
                            let mid = Pos2::new((lc.x + tc.x) * 0.5, (lc.y + tc.y) * 0.5 - 12.0);
                            painter.text(
                                mid,
                                Align2::CENTER_CENTER,
                                "salta apagado",
                                FontId::proportional(9.5),
                                p.skip_line,
                            );
                        }
                    }
                }
            }
        }

        // 3. Tarjetas de equipos (arrastrables, diseño suave)
        let nodes_snapshot: Vec<GridNode> = cfg.grid_nodes.clone();
        let mut drop_move: Option<(String, i32, i32)> = None;

        for node in &nodes_snapshot {
            let r = cell_rect(node.grid_x, node.grid_y);
            let is_local = node.machine_name.eq_ignore_ascii_case(&local_name);
            let is_online = is_local || online_names.contains(&node.machine_name.to_ascii_lowercase());
            let is_selected = self.selected_node.as_deref() == Some(node.machine_name.as_str());
            let is_dragging_this = self.dragging_node.as_deref() == Some(node.machine_name.as_str());

            let resp = ui.interact(
                r,
                ui.id().with(("node", &node.machine_name)),
                Sense::click_and_drag(),
            );

            if resp.drag_started() {
                self.dragging_node = Some(node.machine_name.clone());
            }
            if resp.clicked() && !is_local {
                self.selected_node = if is_selected {
                    None
                } else {
                    Some(node.machine_name.clone())
                };
            }
            if is_dragging_this && resp.drag_stopped() {
                if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                    for gy in 0..GRID_ROWS {
                        for gx in 0..GRID_COLS {
                            if cell_rect(gx, gy).contains(pos) {
                                drop_move = Some((node.machine_name.clone(), gx, gy));
                            }
                        }
                    }
                }
                self.dragging_node = None;
            }

            let draw_rect = if is_dragging_this {
                if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                    Rect::from_center_size(pos, Vec2::new(cell_w, cell_h))
                } else {
                    r
                }
            } else {
                r
            };

            let (bg, border, dot_col, status_txt) = if !node.is_enabled {
                (p.slot_empty, p.border, p.dim, "Pausado")
            } else if is_local {
                (p.accent_soft, p.accent, p.accent, "Este PC")
            } else if is_online {
                (p.surface_alt, p.online_dot, p.online_dot, "Conectado")
            } else {
                (p.surface, p.border, p.dim, "Apagado")
            };

            let stroke_w = if is_selected || is_local || is_dragging_this { 1.8_f32 } else { 1.0_f32 };
            let stroke_col = if is_selected { p.skip_line } else { border };
            painter.rect(draw_rect, Rounding::same(12.0), bg, Stroke::new(stroke_w, stroke_col));

            // Icono minimalista vectorial (monitor o portátil según nombre)
            let is_laptop = node.display_name().to_ascii_lowercase().contains("lap")
                || node.display_name().to_ascii_lowercase().contains("port");
            let icon_center = Pos2::new(draw_rect.center().x, draw_rect.top() + 26.0);
            let screen_rect = Rect::from_center_size(icon_center, Vec2::new(28.0, 18.0));
            painter.rect(
                screen_rect,
                Rounding::same(3.5),
                p.canvas,
                Stroke::new(1.5_f32, dot_col),
            );
            if is_laptop {
                painter.line_segment(
                    [
                        Pos2::new(screen_rect.left() - 4.0, screen_rect.bottom() + 3.0),
                        Pos2::new(screen_rect.right() + 4.0, screen_rect.bottom() + 3.0),
                    ],
                    Stroke::new(1.8_f32, dot_col),
                );
            } else {
                painter.line_segment(
                    [
                        Pos2::new(icon_center.x - 6.0, screen_rect.bottom() + 4.0),
                        Pos2::new(icon_center.x + 6.0, screen_rect.bottom() + 4.0),
                    ],
                    Stroke::new(1.6_f32, dot_col),
                );
            }

            // Nombre y estado centrados con mucho aire
            painter.text(
                Pos2::new(draw_rect.center().x, draw_rect.bottom() - 26.0),
                Align2::CENTER_CENTER,
                truncate_label(node.display_name(), 13),
                FontId::proportional(12.0),
                if node.is_enabled { p.text } else { p.dim },
            );
            painter.text(
                Pos2::new(draw_rect.center().x, draw_rect.bottom() - 12.0),
                Align2::CENTER_CENTER,
                status_txt,
                FontId::proportional(10.0),
                p.muted,
            );

            // Pequeño punto de estado arriba a la derecha
            if is_online || is_local {
                painter.circle_filled(
                    Pos2::new(draw_rect.right() - 10.0, draw_rect.top() + 10.0),
                    3.2,
                    dot_col,
                );
            }

            if resp.hovered() && !is_dragging_this {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }

        if let Some((name, gx, gy)) = drop_move {
            cfg.move_node(&name, gx, gy);
            *cfg_changed = true;
        }
    }
}

fn install_crisp_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(segoe) = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
        fonts
            .font_data
            .insert("segoe_ui".to_owned(), egui::FontData::from_owned(segoe));
        if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            fam.insert(0, "segoe_ui".to_owned());
        }
    }
    if let Ok(sym) = std::fs::read("C:\\Windows\\Fonts\\seguisym.ttf") {
        fonts
            .font_data
            .insert("segoe_sym".to_owned(), egui::FontData::from_owned(sym));
        if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            let pos = fam.len().min(1);
            fam.insert(pos, "segoe_sym".to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

fn apply_egui_visuals(ctx: &egui::Context, p: Palette) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = p.canvas;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.slot_empty;
    visuals.widgets.noninteractive.bg_fill = p.surface;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.bg_fill = p.surface_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.rounding = Rounding::same(9.0);
    visuals.widgets.hovered.bg_fill = p.border;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.hovered.rounding = Rounding::same(9.0);
    visuals.widgets.active.bg_fill = p.accent_soft;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.active.rounding = Rounding::same(9.0);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.canvas);
    visuals.slider_trailing_fill = true;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.button_padding = Vec2::new(14.0, 8.0);
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    // Mantener interact_size.y en 18 px para que los deslizadores tengan pomos finos y elegantes
    style.spacing.interact_size.y = 18.0;
    style.spacing.slider_rail_height = 6.0;
    style.spacing.slider_width = 240.0;
    ctx.set_style(style);
}

fn value_badge(ui: &mut egui::Ui, text: &str, p: Palette) {
    let desired = Vec2::new(62.0, 28.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    ui.painter().rect(
        rect,
        Rounding::same(8.0),
        p.slot_empty,
        Stroke::new(1.0_f32, p.border),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(12.0),
        p.accent,
    );
}

fn tile_toggle(
    ui: &mut egui::Ui,
    width: f32,
    p: Palette,
    value: &mut bool,
    title: &str,
    subtitle: &str,
) -> bool {
    let desired = Vec2::new(width.max(120.0), 60.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut changed = false;
    if resp.clicked() {
        *value = !*value;
        changed = true;
    }

    let bg = if *value {
        p.accent
    } else if resp.hovered() {
        p.border
    } else {
        p.surface_alt
    };
    let border = if *value {
        Stroke::NONE
    } else if resp.hovered() {
        Stroke::new(1.0_f32, p.accent)
    } else {
        Stroke::new(1.0_f32, p.border)
    };
    ui.painter().rect(rect, Rounding::same(12.0), bg, border);

    let title_col = if *value { p.canvas } else { p.text };
    let sub_col = if *value {
        p.canvas.linear_multiply(0.75)
    } else {
        p.muted
    };
    let state_txt = if *value { "ACTIVO" } else { "Off" };
    let state_col = if *value { p.canvas } else { p.dim };

    let inner = rect.shrink2(Vec2::new(14.0, 10.0));
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 8.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(13.0),
        title_col,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.bottom() - 8.0),
        egui::Align2::LEFT_CENTER,
        subtitle,
        egui::FontId::proportional(11.0),
        sub_col,
    );
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 8.0),
        egui::Align2::RIGHT_CENTER,
        state_txt,
        egui::FontId::proportional(10.5),
        state_col,
    );
    changed
}

fn primary_btn(label: &str, p: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(12.5).strong().color(p.canvas))
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(10.0))
        .min_size(Vec2::new(0.0, 36.0))
}

fn secondary_btn(label: &str, p: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(12.0).color(p.text))
        .fill(p.surface_alt)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(10.0))
        .min_size(Vec2::new(0.0, 36.0))
}

fn pill_btn(label: &str, active: bool, p: Palette) -> egui::Button<'_> {
    let text = if active {
        RichText::new(label).size(12.0).strong().color(p.canvas)
    } else {
        RichText::new(label).size(12.0).color(p.text)
    };
    egui::Button::new(text)
        .fill(if active { p.accent } else { p.surface_alt })
        .stroke(if active {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, p.border)
        })
        .rounding(Rounding::same(10.0))
        .min_size(Vec2::new(0.0, 36.0))
}

fn compact_btn(label: &str, p: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(11.5).color(p.text))
        .fill(p.surface_alt)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(0.0, 28.0))
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn toggle_row(
    ui: &mut egui::Ui,
    p: Palette,
    value: &mut bool,
    title: &str,
    subtitle: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.5;
            ui.label(RichText::new(title).size(12.5).color(p.text));
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(11.0).color(p.muted));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let desired = Vec2::new(38.0, 21.0);
            let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
            if resp.clicked() {
                *value = !*value;
                changed = true;
            }
            let bg = if *value { p.accent } else { p.border };
            ui.painter().rect_filled(rect, Rounding::same(11.0), bg);
            let knob_x = if *value {
                rect.right() - 10.5
            } else {
                rect.left() + 10.5
            };
            ui.painter()
                .circle_filled(Pos2::new(knob_x, rect.center().y), 7.5, Color32::WHITE);
        });
    });
    changed
}

fn card(ui: &mut egui::Ui, p: Palette, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(14.0))
        .inner_margin(egui::Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

impl eframe::App for CompartirPCApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_real_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(ctx);
            return;
        }

        let (online_names, online_count, peers) = self
            .net_state
            .lock()
            .map(|s| {
                let on = s.online_names();
                let count = on.len();
                (on, count, s.discovered_peers.clone())
            })
            .unwrap_or_default();

        let mut cfg = self.config.lock().map(|c| c.clone()).unwrap_or_default();
        let mut cfg_changed = false;
        let p = palette(cfg.theme_warm);

        // Cabecera fija arriba
        egui::TopBottomPanel::top("header_bar")
            .frame(egui::Frame::none().fill(p.canvas).inner_margin(egui::Margin {
                left: 20.0,
                right: 20.0,
                top: 16.0,
                bottom: 8.0,
            }))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.image((self.logo_tex.id(), Vec2::new(36.0, 36.0)));
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let my_ver = crate::updater::local_build_ts() % 1_000_000;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(RichText::new("CompartirPC").size(18.0).strong().color(p.text));
                            ui.label(
                                RichText::new(format!("v{my_ver:06}"))
                                    .font(FontId::monospace(10.5))
                                    .color(p.dim),
                            );
                        });
                        let mismatch = peers.iter().any(|peer| {
                            peer.is_online()
                                && peer.build_ts > 0
                                && peer.build_ts != crate::updater::local_build_ts()
                        });
                        let (sub, sub_col) = if mismatch {
                            ("⚠ Versión distinta detectada en red".to_string(), p.skip_line)
                        } else if online_count > 0 {
                            (format!("{online_count} equipo(s) conectado(s) · misma versión"), p.muted)
                        } else {
                            ("En segundo plano · buscando".to_string(), p.muted)
                        };
                        ui.label(RichText::new(sub).size(11.0).color(sub_col));
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::Frame::none()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::same(3.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    for (tab, label) in [
                                        (ActiveTab::Settings, "Ajustes"),
                                        (ActiveTab::Logs, "Logs"),
                                        (ActiveTab::Screen, "Pantalla"),
                                        (ActiveTab::Home, "Inicio"),
                                    ] {
                                        let active = self.active_tab == tab;
                                        let btn = egui::Button::new(
                                            RichText::new(label)
                                                .size(12.0)
                                                .color(if active { p.canvas } else { p.muted }),
                                        )
                                        .fill(if active { p.accent } else { Color32::TRANSPARENT })
                                        .rounding(Rounding::same(7.0))
                                        .min_size(Vec2::new(72.0, 26.0));
                                        if ui.add(btn).clicked() {
                                            self.active_tab = tab;
                                        }
                                    }
                                });
                            });
                    });
                });
            });

        // Barra inferior SIEMPRE visible (nunca queda cortada fuera de la ventana)
        egui::TopBottomPanel::bottom("footer_bar")
            .frame(egui::Frame::none().fill(p.surface).stroke(Stroke::new(1.0_f32, p.border)).inner_margin(egui::Margin {
                left: 20.0,
                right: 20.0,
                top: 10.0,
                bottom: 10.0,
            }))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Al cerrar con la X sigue activo en la bandeja")
                            .size(11.0)
                            .color(p.dim),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let quit_btn = egui::Button::new(RichText::new("Salir").size(12.0).color(p.danger_soft))
                            .fill(p.danger_bg)
                            .rounding(Rounding::same(8.0));
                        if ui.add_sized([72.0, 30.0], quit_btn).clicked() {
                            set_sender_active(false);
                            set_forwarding(false);
                            self.allow_real_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }

                        let hide_btn = egui::Button::new(RichText::new("Ocultar").size(12.0).color(p.text))
                            .fill(p.surface_alt)
                            .rounding(Rounding::same(8.0));
                        if ui.add_sized([86.0, 30.0], hide_btn).clicked() {
                            self.hide_to_tray(ctx);
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.canvas).inner_margin(egui::Margin {
                left: 20.0,
                right: 20.0,
                top: 8.0,
                bottom: 12.0,
            }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.active_tab {
                        ActiveTab::Home => {
                            // Cuadrícula 5x3 protagonista
                            card(ui, p, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.label(
                                            RichText::new("Tus pantallas")
                                                .size(14.0)
                                                .strong()
                                                .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new("Arrastra cada equipo para ordenarlos. Los apagados se saltan solos.")
                                                .size(11.5)
                                                .color(p.muted),
                                        );
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let add_btn = egui::Button::new(
                                            RichText::new("+ Añadir").size(11.5).color(p.text),
                                        )
                                        .fill(p.surface_alt)
                                        .stroke(Stroke::new(1.0_f32, p.border))
                                        .rounding(Rounding::same(8.0));
                                        if ui.add(add_btn).clicked() {
                                            self.show_add_device = !self.show_add_device;
                                        }

                                        let sync_label = match &self.sync_feedback {
                                            Some((txt, at)) if at.elapsed() < Duration::from_secs(3) => txt.as_str(),
                                            _ => "Sincronizar",
                                        };
                                        let sync_btn = egui::Button::new(
                                            RichText::new(sync_label).size(11.5).color(p.canvas),
                                        )
                                        .fill(p.accent)
                                        .rounding(Rounding::same(8.0));
                                        if ui.add(sync_btn).clicked() {
                                            let n = broadcast_grid_sync(&self.config, &self.net_state);
                                            let msg = if n > 0 {
                                                format!("Sincronizado ({n})")
                                            } else {
                                                "Sin equipos".to_string()
                                            };
                                            self.sync_feedback = Some((msg, std::time::Instant::now()));
                                        }
                                    });
                                });

                                if self.show_add_device {
                                    ui.add_space(8.0);
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.new_device_name)
                                                .hint_text("Nombre (ej: Laptop o Hermana)")
                                                .desired_width(220.0),
                                        );
                                        if ui.button("Agregar").clicked() {
                                            let name = self.new_device_name.trim().to_string();
                                            if !name.is_empty() {
                                                cfg.ensure_node(&name, None);
                                                self.new_device_name.clear();
                                                self.show_add_device = false;
                                                cfg_changed = true;
                                            }
                                        }
                                    });
                                }

                                ui.add_space(12.0);
                                self.draw_deskflow_grid(ui, p, &mut cfg, &online_names, &mut cfg_changed);

                                if let Some(sel) = self.selected_node.clone() {
                                    if let Some(idx) = cfg.grid_nodes.iter().position(|n| n.machine_name == sel) {
                                        ui.add_space(10.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!("Equipo: {}", cfg.grid_nodes[idx].display_name()))
                                                    .size(11.5)
                                                    .color(p.skip_line),
                                            );
                                            let label = if cfg.grid_nodes[idx].is_enabled {
                                                "Pausar"
                                            } else {
                                                "Reactivar"
                                            };
                                            if ui.add(compact_btn(label, p)).clicked() {
                                                cfg.grid_nodes[idx].is_enabled = !cfg.grid_nodes[idx].is_enabled;
                                                cfg_changed = true;
                                            }
                                            if ui.add(compact_btn("Quitar", p)).clicked() {
                                                cfg.grid_nodes.remove(idx);
                                                self.selected_node = None;
                                                cfg_changed = true;
                                            }
                                        });
                                    }
                                }
                            });

                            ui.add_space(12.0);

                            // Controles esenciales en calma
                            card(ui, p, |ui| {
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.kvm_enabled,
                                    "Compartir ratón y teclado",
                                    "Ctrl+Alt+Q cierra la app de emergencia · Scroll Lock solo suelta el cursor",
                                ) {
                                    cfg_changed = true;
                                    if !cfg.kvm_enabled {
                                        set_forwarding(false);
                                    }
                                }
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(6.0);
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.file_edge_enabled,
                                    "Envío de archivos por borde",
                                    "Arrastra un archivo al borde para enviarlo al otro equipo",
                                ) {
                                    set_edge_visible(cfg.file_edge_enabled);
                                    cfg_changed = true;
                                }
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(6.0);
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.clipboard_sync_enabled,
                                    "Sincronizar portapapeles",
                                    "Copia texto en un PC y pégalo directamente en el otro",
                                ) {
                                    cfg_changed = true;
                                }
                            });
                        }

                        ActiveTab::Screen => {
                            card(ui, p, |ui| {
                                ui.label(
                                    RichText::new("Segunda pantalla virtual")
                                        .size(15.0)
                                        .strong()
                                        .color(p.text),
                                );
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new("Usa una ventana de este PC como segundo monitor del portátil.")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                                ui.add_space(12.0);

                                let open_btn = egui::Button::new(
                                    RichText::new("Abrir ventana del portátil")
                                        .size(14.0)
                                        .strong()
                                        .color(p.canvas),
                                )
                                .fill(p.accent)
                                .stroke(Stroke::NONE)
                                .rounding(Rounding::same(12.0));
                                if ui.add_sized([ui.available_width(), 44.0], open_btn).clicked() {
                                    open_viewer_window();
                                }

                                ui.add_space(14.0);
                                let gap = 10.0;
                                let tile_w = (ui.available_width() - gap) / 2.0;

                                // Fila 1: Pantalla
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    let mut sending = is_sender_active();
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut sending,
                                        "Transmitir pantalla",
                                        "Envía la imagen de este equipo",
                                    ) {
                                        set_sender_active(sending);
                                        self.tray.item_send_screen.set_checked(sending);
                                    }
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut cfg.show_remote_cursor,
                                        "Mostrar cursor",
                                        "Cursor real en el stream",
                                    ) {
                                        cfg_changed = true;
                                    }
                                });

                                ui.add_space(8.0);

                                // Fila 2: Interacción y envío de audio
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut cfg.viewer_interactive,
                                        "Control desde visor",
                                        "Clic, scroll y teclado directo",
                                    ) {
                                        crate::virtual_screen::set_viewer_interactive(cfg.viewer_interactive);
                                        cfg_changed = true;
                                    }
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut cfg.audio_send_enabled,
                                        "Enviar audio",
                                        "Loopback hacia el otro PC",
                                    ) {
                                        crate::audio::set_audio_send_active(cfg.audio_send_enabled);
                                        cfg_changed = true;
                                    }
                                });

                                ui.add_space(8.0);

                                // Fila 3: Recepción y silencio local
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut cfg.audio_receive_enabled,
                                        "Escuchar audio",
                                        "En tus cascos o altavoces",
                                    ) {
                                        crate::audio::set_audio_recv_active(cfg.audio_receive_enabled);
                                        crate::network::broadcast_beacon_now(
                                            &self.config,
                                            Some(cfg.audio_receive_enabled),
                                        );
                                        cfg_changed = true;
                                    }
                                    if tile_toggle(
                                        ui,
                                        tile_w,
                                        p,
                                        &mut cfg.audio_mute_local,
                                        "Silenciar altavoces",
                                        "Solo si no usas VB-Cable",
                                    ) {
                                        crate::audio::set_audio_mute_local(cfg.audio_mute_local);
                                        cfg_changed = true;
                                    }
                                });

                                ui.add_space(16.0);
                                ui.label(RichText::new("Monitor a transmitir").size(12.0).color(p.muted));
                                ui.add_space(6.0);
                                let monitors = crate::virtual_screen::list_monitors();
                                ui.horizontal_wrapped(|ui| {
                                    let auto_active = cfg.virtual_screen_monitor == 0;
                                    if ui.add(pill_btn("Auto (secundario)", auto_active, p)).clicked() {
                                        cfg.virtual_screen_monitor = 0;
                                        cfg_changed = true;
                                    }
                                    for m in &monitors {
                                        let pref = (m.index + 1) as u32;
                                        let active = cfg.virtual_screen_monitor == pref;
                                        if ui.add(pill_btn(&m.label(), active, p)).clicked() {
                                            cfg.virtual_screen_monitor = pref;
                                            cfg_changed = true;
                                        }
                                    }
                                });

                                ui.add_space(14.0);
                                ui.label(RichText::new("Resolución y fluidez").size(12.0).color(p.muted));
                                ui.add_space(6.0);
                                let total_w = ui.available_width();
                                let sgap = 8.0;
                                let seg_w = ((total_w - sgap * 2.0) / 3.0).max(120.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = sgap;
                                    for (res, fps, label) in [
                                        ("1920x1080", 60, "1080p · 60 Hz"),
                                        ("1280x720", 60, "720p · 60 Hz"),
                                        ("1280x720", 30, "720p · 30 Hz (ligero)"),
                                    ] {
                                        let active = cfg.virtual_screen_res == res && cfg.virtual_screen_fps == fps;
                                        if ui.add_sized([seg_w, 38.0], pill_btn(label, active, p)).clicked() {
                                            cfg.virtual_screen_res = res.to_string();
                                            cfg.virtual_screen_fps = fps;
                                            cfg_changed = true;
                                        }
                                    }
                                });
                            });

                            ui.add_space(10.0);

                            card(ui, p, |ui| {
                                ui.label(
                                    RichText::new("Drivers y utilidades")
                                        .size(13.5)
                                        .strong()
                                        .color(p.text),
                                );
                                ui.add_space(10.0);

                                // Fila MttVDD
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Pantalla virtual (MttVDD)").size(12.5).color(p.text));
                                    let (lbl, col) = if self.vdd_installed {
                                        ("Listo", p.online_dot)
                                    } else {
                                        ("No instalado", p.dim)
                                    };
                                    ui.label(RichText::new(lbl).size(11.5).strong().color(col));
                                });
                                ui.add_space(6.0);
                                let drv_w = ui.available_width();
                                let drv_gap = 8.0;
                                let side_w = ((drv_w - drv_gap * 2.0) * 0.28).max(115.0);
                                let main_w = (drv_w - drv_gap * 2.0 - side_w * 2.0).max(170.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = drv_gap;
                                    if ui
                                        .add_sized(
                                            [main_w, 36.0],
                                            primary_btn("Instalar pantalla (1 clic)", p),
                                        )
                                        .clicked()
                                    {
                                        crate::virtual_screen::install_embedded_vdd();
                                    }
                                    if ui
                                        .add_sized([side_w, 36.0], secondary_btn("Comprobar", p))
                                        .clicked()
                                    {
                                        self.vdd_installed = crate::virtual_screen::is_vdd_installed();
                                    }
                                    if ui
                                        .add_sized([side_w, 36.0], secondary_btn("Extender (Win+P)", p))
                                        .clicked()
                                    {
                                        let _ = std::process::Command::new("DisplaySwitch.exe")
                                            .arg("/extend")
                                            .spawn();
                                    }
                                });

                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(10.0);

                                // Fila VB-Cable
                                let vad_ok = crate::audio::is_virtual_audio_installed();
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.label(RichText::new("Audio virtual (VB-Cable)").size(12.5).color(p.text));
                                        let (txt, col) = if vad_ok {
                                            ("Listo (cambia solo entre cascos y altavoces)", p.online_dot)
                                        } else {
                                            ("No instalado (descarga oficial directa)", p.muted)
                                        };
                                        ui.label(RichText::new(txt).size(11.0).color(col));
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui
                                            .add_sized([185.0, 36.0], secondary_btn("Instalar VB-Cable", p))
                                            .clicked()
                                        {
                                            crate::audio::open_virtual_audio_download();
                                        }
                                    });
                                });
                            });
                        }

                        ActiveTab::Logs => {
                            card(ui, p, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.label(
                                            RichText::new("Registro de eventos")
                                                .size(14.0)
                                                .strong()
                                                .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "Build actual: {} · Útil para ver saltos, GridSync y actualizaciones.",
                                                crate::updater::local_build_ts()
                                            ))
                                            .size(11.5)
                                            .color(p.muted),
                                        );
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.add(compact_btn("Limpiar", p)).clicked() {
                                            clear_logs();
                                        }
                                        if ui.add(compact_btn("Copiar", p)).clicked() {
                                            let text = get_logs().join("\n");
                                            if !text.is_empty() {
                                                set_clipboard_text(&text);
                                            }
                                        }
                                    });
                                });
                                ui.add_space(10.0);
                                let logs = get_logs();
                                egui::Frame::none()
                                    .fill(p.canvas)
                                    .stroke(Stroke::new(1.0_f32, p.border))
                                    .rounding(Rounding::same(10.0))
                                    .inner_margin(egui::Margin::same(10.0))
                                    .show(ui, |ui| {
                                        ui.set_min_height(320.0);
                                        ui.set_width(ui.available_width());
                                        if logs.is_empty() {
                                            ui.label(
                                                RichText::new("Todavía no hay eventos registrados.")
                                                    .size(11.5)
                                                    .color(p.dim),
                                            );
                                        } else {
                                            for line in logs.iter().rev() {
                                                ui.label(
                                                    RichText::new(line)
                                                        .font(FontId::monospace(11.0))
                                                        .color(p.muted),
                                                );
                                            }
                                        }
                                    });
                            });
                        }

                        ActiveTab::Settings => {
                            // Apariencia
                            card(ui, p, |ui| {
                                ui.label(RichText::new("Apariencia").size(13.5).strong().color(p.text));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    for (warm, label) in [
                                        (true, "Carbón cálido"),
                                        (false, "Grafito frío"),
                                    ] {
                                        let active = cfg.theme_warm == warm;
                                        if ui.add_sized([165.0, 36.0], pill_btn(label, active, p)).clicked() {
                                            cfg.theme_warm = warm;
                                            apply_egui_visuals(ctx, palette(warm));
                                            cfg_changed = true;
                                        }
                                    }
                                });
                            });

                            ui.add_space(10.0);

                            // Red y equipos
                            card(ui, p, |ui| {
                                ui.label(RichText::new("Red y conexión").size(13.5).strong().color(p.text));
                                ui.add_space(6.0);
                                if peers.is_empty() {
                                    ui.label(
                                        RichText::new("No se han detectado equipos todavía en la LAN.")
                                            .size(11.5)
                                            .color(p.muted),
                                    );
                                } else {
                                    let my_ts = crate::updater::local_build_ts();
                                    for peer in &peers {
                                        let st = if peer.is_online() { "en línea" } else { "sin señal" };
                                        let pver = peer.build_ts % 1_000_000;
                                        let ver_note = if peer.build_ts == my_ts {
                                            "✓ misma versión"
                                        } else {
                                            "⚠ versión distinta"
                                        };
                                        ui.label(
                                            RichText::new(format!(
                                                "• {} — {} ({st} · v{pver:06} {ver_note})",
                                                peer.name, peer.ip
                                            ))
                                            .size(12.0)
                                            .color(if !peer.is_online() {
                                                p.dim
                                            } else if peer.build_ts != my_ts {
                                                p.skip_line
                                            } else {
                                                p.online_dot
                                            }),
                                        );
                                    }
                                }
                                ui.add_space(10.0);
                                ui.label(RichText::new("IP directa (opcional)").size(11.5).color(p.muted));
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.manual_ip)
                                            .hint_text("192.168.1.x")
                                            .margin(Vec2::new(12.0, 8.0))
                                            .desired_width(220.0),
                                    );
                                    if ui.add(primary_btn("Guardar IP", p)).clicked() {
                                        let ip = self.manual_ip.trim().to_string();
                                        if !ip.is_empty() {
                                            if let Ok(mut st) = self.net_state.lock() {
                                                st.active_peer_ip = Some(ip.clone());
                                            }
                                            cfg.target_peer_ip = Some(ip);
                                            cfg_changed = true;
                                        }
                                    }
                                });
                            });

                            ui.add_space(10.0);

                            // Comportamiento de salto de borde
                            card(ui, p, |ui| {
                                ui.label(RichText::new("Sensibilidad del borde").size(13.5).strong().color(p.text));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [160.0, 28.0],
                                        egui::Label::new(
                                            RichText::new("Margen de borde").size(12.5).color(p.text),
                                        ),
                                    );
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut cfg.edge_margin_px, 1..=12)
                                                .show_value(false),
                                        )
                                        .changed()
                                    {
                                        cfg_changed = true;
                                    }
                                    ui.add_space(6.0);
                                    value_badge(ui, &format!("{} px", cfg.edge_margin_px), p);
                                });
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [160.0, 28.0],
                                        egui::Label::new(
                                            RichText::new("Espera entre saltos").size(12.5).color(p.text),
                                        ),
                                    );
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut cfg.switch_cooldown_ms, 100..=1000)
                                                .show_value(false),
                                        )
                                        .changed()
                                    {
                                        cfg_changed = true;
                                    }
                                    ui.add_space(6.0);
                                    value_badge(ui, &format!("{} ms", cfg.switch_cooldown_ms), p);
                                });
                            });

                            ui.add_space(10.0);

                            // Archivos y sistema
                            card(ui, p, |ui| {
                                ui.label(RichText::new("Archivos y sistema").size(13.5).strong().color(p.text));
                                ui.add_space(8.0);
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.auto_copy_received_file,
                                    "Copiar archivos recibidos al portapapeles",
                                    "Permite hacer Ctrl+V nada más llegar el archivo",
                                ) {
                                    cfg_changed = true;
                                }
                                ui.add_space(8.0);
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.auto_start,
                                    "Iniciar con Windows",
                                    "Arranca silenciosamente en la bandeja del sistema",
                                ) {
                                    let _ = set_autostart(cfg.auto_start);
                                    cfg_changed = true;
                                }
                                ui.add_space(8.0);
                                if toggle_row(
                                    ui,
                                    p,
                                    &mut cfg.auto_update,
                                    "Auto-actualizar por LAN",
                                    "Actualiza automáticamente los demás PCs al detectar una versión más nueva",
                                ) {
                                    cfg_changed = true;
                                }
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("PIN de seguridad LAN (opcional)")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut cfg.lan_pin)
                                            .password(true)
                                            .hint_text("Vacío = red abierta")
                                            .margin(Vec2::new(12.0, 8.0))
                                            .desired_width(220.0),
                                    );
                                    if resp.changed() {
                                        crate::crypto::set_lan_pin(&cfg.lan_pin);
                                        cfg_changed = true;
                                    }
                                    if !cfg.lan_pin.is_empty() && ui.add(secondary_btn("Quitar PIN", p)).clicked() {
                                        cfg.lan_pin.clear();
                                        crate::crypto::set_lan_pin("");
                                        cfg_changed = true;
                                    }
                                    let (status, scol) = if cfg.lan_pin.trim().is_empty() {
                                        ("● Abierto en LAN", p.muted)
                                    } else {
                                        ("● Cifrado (ChaCha20-Poly1305)", p.online_dot)
                                    };
                                    ui.label(RichText::new(status).size(11.5).color(scol));
                                });
                                ui.add_space(10.0);
                                ui.label(RichText::new("Al recibir un archivo").size(12.0).color(p.muted));
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    for (act, label) in [
                                        (crate::config::FileReceiveAction::Toast, "Burbuja"),
                                        (crate::config::FileReceiveAction::OpenFolder, "Abrir carpeta"),
                                        (crate::config::FileReceiveAction::OpenFile, "Abrir archivo"),
                                        (crate::config::FileReceiveAction::Silent, "Silencioso"),
                                    ] {
                                        let active = cfg.on_file_received == act;
                                        if ui.add(pill_btn(label, active, p)).clicked() {
                                            cfg.on_file_received = act;
                                            cfg_changed = true;
                                        }
                                    }
                                });
                                ui.add_space(10.0);
                                ui.label(RichText::new("Estilo de la burbuja").size(12.0).color(p.muted));
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    for (st, label) in [
                                        (crate::config::ToastStyle::WarmCard, "1 · Cálida"),
                                        (crate::config::ToastStyle::PillTop, "2 · Píldora arriba"),
                                        (crate::config::ToastStyle::GlassWin11, "3 · Cristal"),
                                        (crate::config::ToastStyle::NativeSide, "4 · Lateral"),
                                    ] {
                                        let active = cfg.toast_style == st;
                                        if ui.add(pill_btn(label, active, p)).clicked() {
                                            cfg.toast_style = st;
                                            cfg_changed = true;
                                        }
                                    }
                                    if ui.add(secondary_btn("Probar burbuja", p)).clicked() {
                                        crate::file_toast::show_test_toast(cfg.toast_style);
                                    }
                                });
                                ui.add_space(12.0);
                                ui.label(RichText::new("Carpeta donde se guardan los archivos recibidos").size(12.0).color(p.muted));
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.download_dir_input)
                                            .margin(Vec2::new(12.0, 8.0))
                                            .desired_width(340.0),
                                    );
                                    if ui.add(secondary_btn("Elegir…", p)).clicked() {
                                        if let Some(picked) = pick_folder_dialog() {
                                            self.download_dir_input = picked.clone();
                                            cfg.download_dir = Some(picked);
                                            cfg_changed = true;
                                        }
                                    }
                                    if ui.add(primary_btn("Guardar", p)).clicked() {
                                        let trimmed = self.download_dir_input.trim().to_string();
                                        if !trimmed.is_empty() {
                                            let _ = std::fs::create_dir_all(&trimmed);
                                            cfg.download_dir = Some(trimmed);
                                            cfg_changed = true;
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.add(compact_btn("Abrir carpeta", p)).clicked() {
                                        let _ = std::process::Command::new("explorer").arg(downloads_dir()).spawn();
                                    }
                                    if ui.add(compact_btn("Usar predeterminada", p)).clicked() {
                                        let def = crate::config::default_downloads_dir();
                                        self.download_dir_input = def.to_string_lossy().to_string();
                                        cfg.download_dir = None;
                                        cfg_changed = true;
                                    }
                                });
                            });
                        }
                    }
                });
            });

        if cfg_changed {
            let nodes_changed = self
                .config
                .lock()
                .map(|old| {
                    old.grid_nodes.len() != cfg.grid_nodes.len()
                        || old.grid_nodes.iter().zip(cfg.grid_nodes.iter()).any(|(a, b)| {
                            a.machine_name != b.machine_name
                                || a.grid_x != b.grid_x
                                || a.grid_y != b.grid_y
                                || a.is_enabled != b.is_enabled
                        })
                })
                .unwrap_or(false);

            if let Ok(mut c) = self.config.lock() {
                *c = cfg.clone();
                c.save();
            }
            if nodes_changed {
                broadcast_grid_sync(&self.config, &self.net_state);
            }
            self.sync_tray_checks(&cfg);
        }

        ctx.request_repaint_after(Duration::from_millis(80));
    }
}

fn pick_folder_dialog() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let script = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.FolderBrowserDialog; $f.Description = 'Elige la carpeta para archivos recibidos'; if ($f.ShowDialog() -eq 'OK') { Write-Output $f.SelectedPath }";
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}
