use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

pub const GRID_COLS: i32 = 5;
pub const GRID_ROWS: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenEdge {
    None,
    Left,
    Right,
    Top,
    Bottom,
}

impl ScreenEdge {
    pub fn opposite(&self) -> ScreenEdge {
        match self {
            ScreenEdge::Left => ScreenEdge::Right,
            ScreenEdge::Right => ScreenEdge::Left,
            ScreenEdge::Top => ScreenEdge::Bottom,
            ScreenEdge::Bottom => ScreenEdge::Top,
            ScreenEdge::None => ScreenEdge::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridNode {
    pub machine_name: String,
    pub alias: String,
    pub grid_x: i32,
    pub grid_y: i32,
    pub is_enabled: bool,
}

impl GridNode {
    pub fn display_name(&self) -> &str {
        if self.alias.trim().is_empty() {
            &self.machine_name
        } else {
            &self.alias
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileReceiveAction {
    Toast,
    OpenFolder,
    OpenFile,
    Silent,
}

impl Default for FileReceiveAction {
    fn default() -> Self {
        FileReceiveAction::Toast
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToastStyle {
    WarmCard,
    PillTop,
    GlassWin11,
    NativeSide,
}

impl Default for ToastStyle {
    fn default() -> Self {
        ToastStyle::PillTop
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub kvm_enabled: bool,
    pub file_edge_enabled: bool,
    pub clipboard_sync_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_copy_received_file: bool,
    pub peer_edge: ScreenEdge,
    pub virtual_screen_res: String,
    pub virtual_screen_fps: u32,
    pub auto_start: bool,
    #[serde(default = "default_edge_margin")]
    pub edge_margin_px: i32,
    #[serde(default = "default_cooldown_ms")]
    pub switch_cooldown_ms: u64,
    #[serde(default = "default_true")]
    pub theme_warm: bool,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default)]
    pub download_dir: Option<String>,
    #[serde(default)]
    pub on_file_received: FileReceiveAction,
    #[serde(default)]
    pub toast_style: ToastStyle,
    #[serde(default)]
    pub virtual_screen_monitor: u32,
    #[serde(default = "default_true")]
    pub show_remote_cursor: bool,
    #[serde(default)]
    pub viewer_interactive: bool,
    #[serde(default)]
    pub audio_send_enabled: bool,
    #[serde(default)]
    pub audio_receive_enabled: bool,
    #[serde(default)]
    pub audio_mute_local: bool,
    #[serde(default)]
    pub lan_pin: String,
    pub target_peer_ip: Option<String>,
    #[serde(default)]
    pub grid_nodes: Vec<GridNode>,
}

fn default_true() -> bool {
    true
}
fn default_edge_margin() -> i32 {
    2
}
fn default_cooldown_ms() -> u64 {
    350
}

pub fn local_machine_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ESTE-PC".to_string())
}

impl Default for AppConfig {
    fn default() -> Self {
        let local = local_machine_name();
        Self {
            kvm_enabled: false,
            file_edge_enabled: true,
            clipboard_sync_enabled: true,
            auto_copy_received_file: true,
            peer_edge: ScreenEdge::Right,
            virtual_screen_res: "1920x1080".to_string(),
            virtual_screen_fps: 60,
            auto_start: false,
            edge_margin_px: 2,
            switch_cooldown_ms: 350,
            theme_warm: true,
            auto_update: true,
            download_dir: None,
            on_file_received: FileReceiveAction::Toast,
            toast_style: ToastStyle::PillTop,
            virtual_screen_monitor: 0,
            show_remote_cursor: true,
            viewer_interactive: false,
            audio_send_enabled: false,
            audio_receive_enabled: false,
            audio_mute_local: false,
            lan_pin: String::new(),
            target_peer_ip: None,
            grid_nodes: vec![GridNode {
                machine_name: local,
                alias: "Este PC".to_string(),
                grid_x: 2,
                grid_y: 1,
                is_enabled: true,
            }],
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(base).join("CompartirPC-Rust").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let mut cfg = if let Ok(data) = fs::read_to_string(&path) {
            serde_json::from_str::<AppConfig>(&data).unwrap_or_default()
        } else {
            Self::default()
        };
        cfg.ensure_node(&local_machine_name(), Some("Este PC"));
        cfg.save();
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }

    /// Garantiza que un equipo exista en la cuadrícula 5x3 (buscando el hueco más cercano al centro).
    pub fn ensure_node(&mut self, machine_name: &str, default_alias: Option<&str>) {
        if self
            .grid_nodes
            .iter()
            .any(|n| n.machine_name.eq_ignore_ascii_case(machine_name))
        {
            return;
        }
        let preferred = [
            (2, 1),
            (3, 1),
            (1, 1),
            (4, 1),
            (0, 1),
            (2, 0),
            (2, 2),
            (3, 0),
            (1, 0),
            (3, 2),
            (1, 2),
            (4, 0),
            (0, 0),
            (4, 2),
            (0, 2),
        ];
        let (gx, gy) = preferred
            .iter()
            .copied()
            .find(|&(x, y)| !self.grid_nodes.iter().any(|n| n.grid_x == x && n.grid_y == y))
            .unwrap_or((0, 0));

        self.grid_nodes.push(GridNode {
            machine_name: machine_name.to_string(),
            alias: default_alias.unwrap_or("").to_string(),
            grid_x: gx,
            grid_y: gy,
            is_enabled: true,
        });
    }

    /// Mueve un equipo a (tx, ty). Si la celda está ocupada, intercambia posiciones.
    pub fn move_node(&mut self, machine_name: &str, tx: i32, ty: i32) {
        let tx = tx.clamp(0, GRID_COLS - 1);
        let ty = ty.clamp(0, GRID_ROWS - 1);

        let src_idx = self
            .grid_nodes
            .iter()
            .position(|n| n.machine_name.eq_ignore_ascii_case(machine_name));
        let Some(src_idx) = src_idx else {
            return;
        };

        let old_x = self.grid_nodes[src_idx].grid_x;
        let old_y = self.grid_nodes[src_idx].grid_y;
        if old_x == tx && old_y == ty {
            return;
        }

        if let Some(other_idx) = self
            .grid_nodes
            .iter()
            .position(|n| n.grid_x == tx && n.grid_y == ty)
        {
            self.grid_nodes[other_idx].grid_x = old_x;
            self.grid_nodes[other_idx].grid_y = old_y;
        }

        self.grid_nodes[src_idx].grid_x = tx;
        self.grid_nodes[src_idx].grid_y = ty;
    }

    /// Busca el siguiente equipo EN LÍNEA y habilitado en una dirección de la cuadrícula 5x3,
    /// saltándose automáticamente cualquier equipo apagado o desactivado que haya en medio.
    pub fn next_online_node_name(
        &self,
        direction: ScreenEdge,
        online_names: &HashSet<String>,
    ) -> Option<String> {
        let local = local_machine_name();
        let local_node = self
            .grid_nodes
            .iter()
            .find(|n| n.machine_name.eq_ignore_ascii_case(&local))?;

        let (dx, dy) = match direction {
            ScreenEdge::Right => (1, 0),
            ScreenEdge::Left => (-1, 0),
            ScreenEdge::Bottom => (0, 1),
            ScreenEdge::Top => (0, -1),
            ScreenEdge::None => return None,
        };

        for step in 1..=GRID_COLS {
            let tx = local_node.grid_x + dx * step;
            let ty = local_node.grid_y + dy * step;
            if tx < 0 || tx >= GRID_COLS || ty < 0 || ty >= GRID_ROWS {
                break;
            }
            if let Some(node) = self
                .grid_nodes
                .iter()
                .find(|n| n.grid_x == tx && n.grid_y == ty)
            {
                if !node.is_enabled {
                    continue; // Saltar desactivado
                }
                if online_names.contains(&node.machine_name.to_ascii_lowercase()) {
                    return Some(node.machine_name.clone());
                }
                // Apagado: seguimos buscando más allá (skip estilo Deskflow inteligente)
            }
        }
        None
    }
}

pub fn default_downloads_dir() -> PathBuf {
    let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
    let dir = PathBuf::from(profile).join("Downloads").join("CompartirPC");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn downloads_dir() -> PathBuf {
    let cfg = AppConfig::load();
    let dir = cfg
        .download_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_downloads_dir);
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn set_autostart(enabled: bool) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_WRITE, REG_SZ,
    };

    let subkey: Vec<u16> = OsStr::new("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let val_name: Vec<u16> = OsStr::new("CompartirPC-Rust")
        .encode_wide()
        .chain(Some(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }

        let ok = if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let exe_str = format!("\"{}\" --minimized", exe.display());
                let wide: Vec<u16> = OsStr::new(&exe_str).encode_wide().chain(Some(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            true
        };

        let _ = RegCloseKey(hkey);
        ok
    }
}
