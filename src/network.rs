use crate::clipboard::{set_clipboard_dib, set_clipboard_text};
use crate::config::{local_machine_name, AppConfig, ScreenEdge};
use crate::input_hook::{reset_delta_accumulator, set_anchor, set_forwarding, take_accumulated_delta, HookEvent};
use crate::input_injector::{
    inject_key, inject_mouse_abs, inject_mouse_button, inject_mouse_delta, inject_mouse_wheel,
};
use crate::logger::log_event;
use crate::protocol::{
    read_frame, write_clipboard_dib, write_frame, ControlMessage, DiscoveryBeacon, IncomingFrame,
    UdpInputPacket, DISCOVERY_PORT, KVM_TCP_PORT, KVM_UDP_PORT,
};
use crossbeam_channel::Receiver;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

struct RemoteControlSession {
    sender_ip: String,
    return_edge: ScreenEdge,
    entered_at: Instant,
    last_activity: Instant,
}

static CONTROLLED_BY: Mutex<Option<RemoteControlSession>> = Mutex::new(None);
static VERIFIED_PEERS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub fn lan_pin_hash(pin: &str) -> u64 {
    let trimmed = pin.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in trimmed.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    if h == 0 { 1 } else { h }
}

pub fn is_peer_authorized(ip: &str, cfg_pin: &str) -> bool {
    if cfg_pin.trim().is_empty() {
        return true;
    }
    VERIFIED_PEERS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.contains(ip)))
        .unwrap_or(false)
}

pub fn send_control_oneshot(ip: &str, msg: ControlMessage) {
    let ip = ip.to_string();
    thread::spawn(move || {
        let Ok(addr) = format!("{ip}:{KVM_TCP_PORT}").parse::<SocketAddr>() else {
            return;
        };
        if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
            let _ = stream.set_nodelay(true);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = write_frame(&mut stream, &msg);
        }
    });
}
static LAST_EXIT_EDGE: Mutex<ScreenEdge> = Mutex::new(ScreenEdge::Right);
static LAST_SWITCH_GLOBAL: Mutex<Option<Instant>> = Mutex::new(None);

fn mark_switch_now() {
    if let Ok(mut g) = LAST_SWITCH_GLOBAL.lock() {
        *g = Some(Instant::now());
    }
}

fn switch_cooldown_elapsed(cooldown_ms: u64) -> bool {
    match LAST_SWITCH_GLOBAL.lock().ok().and_then(|g| *g) {
        Some(t) => t.elapsed() >= Duration::from_millis(cooldown_ms),
        None => true,
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPeer {
    pub name: String,
    pub ip: String,
    pub build_ts: u64,
    pub audio_listen: bool,
    pub last_seen: Instant,
}

impl DiscoveredPeer {
    pub fn is_online(&self) -> bool {
        self.last_seen.elapsed() < Duration::from_secs(10)
    }
}

pub struct NetworkState {
    pub active_peer_ip: Option<String>,
    pub discovered_peers: Vec<DiscoveredPeer>,
}

impl NetworkState {
    pub fn new(initial_ip: Option<String>) -> Self {
        Self {
            active_peer_ip: initial_ip,
            discovered_peers: Vec::new(),
        }
    }

    pub fn online_names(&self) -> HashSet<String> {
        self.discovered_peers
            .iter()
            .filter(|p| p.is_online())
            .map(|p| p.name.to_ascii_lowercase())
            .collect()
    }

    pub fn ip_for_name(&self, name: &str) -> Option<String> {
        self.discovered_peers
            .iter()
            .find(|p| p.is_online() && p.name.eq_ignore_ascii_case(name))
            .map(|p| p.ip.clone())
    }
}

/// Calcula direcciones de broadcast /24 probables para redes donde 255.255.255.255 se filtra.
fn directed_broadcasts() -> Vec<String> {
    let mut out = vec!["255.255.255.255".to_string()];
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                let oct = local.ip().octets();
                let bcast = format!("{}.{}.{}.255", oct[0], oct[1], oct[2]);
                if !out.contains(&bcast) {
                    out.push(bcast);
                }
            }
        }
    }
    out
}

/// Envía una baliza UDP inmediata (por ejemplo al activar/desactivar audio compartido)
/// para que el otro equipo reaccione en menos de medio segundo sin esperar al ciclo de 2s.
pub fn broadcast_beacon_now(config: &Arc<Mutex<AppConfig>>, audio_listen_override: Option<bool>) {
    let (pin_h, audio_listen) = config
        .lock()
        .map(|c| {
            (
                lan_pin_hash(&c.lan_pin),
                audio_listen_override.unwrap_or(c.audio_receive_enabled),
            )
        })
        .unwrap_or((0, false));
    let beacon = DiscoveryBeacon {
        machine_name: local_machine_name(),
        kvm_tcp_port: KVM_TCP_PORT,
        kvm_udp_port: KVM_UDP_PORT,
        file_port: crate::protocol::FILE_TCP_PORT,
        build_ts: crate::updater::local_build_ts(),
        pin_hash: pin_h,
        audio_listen,
    };
    if let (Ok(payload), Ok(sock)) = (serde_json::to_vec(&beacon), UdpSocket::bind("0.0.0.0:0")) {
        let _ = sock.set_broadcast(true);
        for bcast in directed_broadcasts() {
            let _ = sock.send_to(&payload, (bcast.as_str(), DISCOVERY_PORT));
        }
    }
}

pub fn start_discovery(config: Arc<Mutex<AppConfig>>, state: Arc<Mutex<NetworkState>>) {
    let machine_name = local_machine_name();

    // Emisor de balizas UDP (broadcast global + broadcast de subred)
    let name_clone = machine_name.clone();
    let cfg_beacon = Arc::clone(&config);
    thread::Builder::new()
        .name("udp-beacon".to_string())
        .spawn(move || {
            let sock = match UdpSocket::bind("0.0.0.0:0") {
                Ok(s) => s,
                Err(_) => return,
            };
            let _ = sock.set_broadcast(true);

            loop {
                let (pin_h, audio_listen) = cfg_beacon
                    .lock()
                    .map(|c| (lan_pin_hash(&c.lan_pin), c.audio_receive_enabled))
                    .unwrap_or((0, false));
                let beacon = DiscoveryBeacon {
                    machine_name: name_clone.clone(),
                    kvm_tcp_port: KVM_TCP_PORT,
                    kvm_udp_port: KVM_UDP_PORT,
                    file_port: crate::protocol::FILE_TCP_PORT,
                    build_ts: crate::updater::local_build_ts(),
                    pin_hash: pin_h,
                    audio_listen,
                };
                if let Ok(payload) = serde_json::to_vec(&beacon) {
                    for bcast in directed_broadcasts() {
                        let _ = sock.send_to(&payload, (bcast.as_str(), DISCOVERY_PORT));
                    }
                }
                thread::sleep(Duration::from_secs(2));
            }
        })
        .ok();

    // Receptor de balizas UDP
    thread::Builder::new()
        .name("udp-listener".to_string())
        .spawn(move || {
            let sock = match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut buf = [0u8; 1024];
            while let Ok((n, src)) = sock.recv_from(&mut buf) {
                if let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(&buf[..n]) {
                    if beacon.machine_name.eq_ignore_ascii_case(&machine_name) {
                        continue;
                    }
                    let ip = match src.ip() {
                        IpAddr::V4(v4) => v4.to_string(),
                        IpAddr::V6(v6) => v6.to_string(),
                    };

                    // Verificación de PIN LAN opcional (si está configurado)
                    let local_pin_h = config
                        .lock()
                        .map(|c| lan_pin_hash(&c.lan_pin))
                        .unwrap_or(0);
                    if local_pin_h != 0 {
                        if let Ok(mut vp) = VERIFIED_PEERS.lock() {
                            let set = vp.get_or_insert_with(HashSet::new);
                            if beacon.pin_hash == local_pin_h {
                                set.insert(ip.clone());
                            } else {
                                set.remove(&ip);
                                continue;
                            }
                        }
                    }

                    if let Ok(mut st) = state.lock() {
                        if let Some(existing) = st
                            .discovered_peers
                            .iter_mut()
                            .find(|p| p.name.eq_ignore_ascii_case(&beacon.machine_name) || p.ip == ip)
                        {
                            existing.name = beacon.machine_name.clone();
                            existing.ip = ip.clone();
                            existing.build_ts = beacon.build_ts;
                            existing.audio_listen = beacon.audio_listen;
                            existing.last_seen = Instant::now();
                        } else {
                            log_event(format!(
                                "Equipo detectado: {} ({ip}) build={}",
                                beacon.machine_name, beacon.build_ts
                            ));
                            st.discovered_peers.push(DiscoveredPeer {
                                name: beacon.machine_name.clone(),
                                ip: ip.clone(),
                                build_ts: beacon.build_ts,
                                audio_listen: beacon.audio_listen,
                                last_seen: Instant::now(),
                            });
                        }
                        if st.active_peer_ip.is_none() {
                            st.active_peer_ip = Some(ip);
                        }
                    }

                    // Añadir automáticamente al equipo descubierto a la cuadrícula 5x3
                    let auto_update = if let Ok(mut cfg) = config.lock() {
                        let before = cfg.grid_nodes.len();
                        cfg.ensure_node(&beacon.machine_name, None);
                        if cfg.grid_nodes.len() != before {
                            cfg.save();
                        }
                        cfg.auto_update
                    } else {
                        false
                    };

                    // Si el otro equipo tiene una compilación más nueva, se auto-actualiza por LAN
                    if auto_update && beacon.build_ts > 0 {
                        if let Some(peer_ip) = state.lock().ok().and_then(|s| s.ip_for_name(&beacon.machine_name)) {
                            crate::updater::maybe_auto_update(peer_ip, beacon.build_ts);
                        }
                    }
                }
            }
        })
        .ok();
}

pub fn start_kvm_receivers(config: Arc<Mutex<AppConfig>>) {
    let cfg_udp = Arc::clone(&config);
    thread::Builder::new()
        .name("kvm-udp-rx".to_string())
        .spawn(move || {
            let sock = match UdpSocket::bind(("0.0.0.0", KVM_UDP_PORT)) {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut buf = [0u8; 128];
            while let Ok((n, src)) = sock.recv_from(&mut buf) {
                let (enabled, pin) = cfg_udp
                    .lock()
                    .map(|c| (c.kvm_enabled, c.lan_pin.clone()))
                    .unwrap_or((false, String::new()));
                if !enabled {
                    continue;
                }
                let src_ip = match src.ip() {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => v6.to_string(),
                };
                if !is_peer_authorized(&src_ip, &pin) {
                    continue;
                }
                let plain_buf = if n > 0 && buf[0] == 0xFE {
                    match crate::crypto::decrypt_bytes(&buf[1..n]) {
                        Some(d) => d,
                        None => continue,
                    }
                } else if crate::crypto::is_encryption_enabled() {
                    continue;
                } else {
                    buf[..n].to_vec()
                };
                if let Some(pkt) = UdpInputPacket::from_bytes(&plain_buf) {
                    if let Ok(mut guard) = CONTROLLED_BY.lock() {
                        if let Some(sess) = guard.as_mut() {
                            sess.last_activity = Instant::now();
                        }
                    }
                    match pkt {
                        UdpInputPacket::MouseMoveDelta { dx, dy } => {
                            inject_mouse_delta(dx as i32, dy as i32);
                        }
                        UdpInputPacket::MouseMoveAbs { nx, ny } => {
                            inject_mouse_abs(nx, ny);
                        }
                    }
                }
            }
        })
        .ok();

    thread::Builder::new()
        .name("kvm-tcp-rx".to_string())
        .spawn(move || {
            let listener = match TcpListener::bind(("0.0.0.0", KVM_TCP_PORT)) {
                Ok(l) => l,
                Err(_) => return,
            };
            for stream in listener.incoming().flatten() {
                let _ = stream.set_nodelay(true);
                let peer_ip = stream
                    .peer_addr()
                    .ok()
                    .map(|a| a.ip().to_string())
                    .unwrap_or_default();
                let cfg_conn = Arc::clone(&config);
                thread::spawn(move || handle_tcp_client(stream, peer_ip, cfg_conn));
            }
        })
        .ok();

    // Monitor en el receptor: si el cursor del portátil vuelve al borde de salida,
    // devuelve automáticamente el control al PC principal con LeaveScreen.
    thread::Builder::new()
        .name("kvm-return-watch".to_string())
        .spawn(move || loop {
            thread::sleep(Duration::from_millis(16));
            let maybe_return = {
                if crate::input_hook::is_forwarding() {
                    None
                } else {
                    let mut stale_cleared = false;
                    let res = if let Ok(mut guard) = CONTROLLED_BY.lock() {
                        if let Some(sess) = guard.as_ref() {
                            if sess.last_activity.elapsed() > Duration::from_secs(3) {
                                stale_cleared = true;
                                *guard = None;
                                None
                            } else if sess.entered_at.elapsed() >= Duration::from_millis(450) {
                                let mut pt = POINT::default();
                                if unsafe { GetCursorPos(&mut pt).is_ok() } {
                                    edge_hit_norm(pt.x, pt.y, sess.return_edge, 2)
                                        .map(|pos_norm| (sess.sender_ip.clone(), sess.return_edge, pt.x, pt.y, pos_norm))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if stale_cleared {
                        log_event("AUTO-LIBERACIÓN: CONTROLLED_BY caducado (>3s sin señal remota)");
                    }
                    res
                }
            };

            if let Some((sender_ip, edge, px, py, pos_norm)) = maybe_return {
                mark_switch_now();
                if let Ok(mut guard) = CONTROLLED_BY.lock() {
                    *guard = None;
                }
                log_event(format!(
                    "RETORNO -> enviando LeaveScreen a {sender_ip} (cursor=({px},{py}) borde={edge:?})"
                ));
                let mut conn = None;
                let _ = send_control(
                    &mut conn,
                    &sender_ip,
                    &ControlMessage::LeaveScreen { pos_norm },
                );
            }
        })
        .ok();
}

fn edge_hit_norm(x: i32, y: i32, edge: ScreenEdge, margin: i32) -> Option<u16> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        match edge {
            ScreenEdge::Left if x <= vx + margin => {
                Some((((y - vy) as f32 / vh as f32).clamp(0.0, 1.0) * 65535.0) as u16)
            }
            ScreenEdge::Right if x >= vx + vw - 1 - margin => {
                Some((((y - vy) as f32 / vh as f32).clamp(0.0, 1.0) * 65535.0) as u16)
            }
            ScreenEdge::Top if y <= vy + margin => {
                Some((((x - vx) as f32 / vw as f32).clamp(0.0, 1.0) * 65535.0) as u16)
            }
            ScreenEdge::Bottom if y >= vy + vh - 1 - margin => {
                Some((((x - vx) as f32 / vw as f32).clamp(0.0, 1.0) * 65535.0) as u16)
            }
            _ => None,
        }
    }
}

fn warp_to_edge(edge: ScreenEdge, pos_norm: u16) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let t = (pos_norm as f32 / 65535.0).clamp(0.05, 0.95);
        let inset = 60;
        let (x, y) = match edge {
            ScreenEdge::Left => (vx + inset, vy + (t * vh as f32) as i32),
            ScreenEdge::Right => (vx + vw - inset, vy + (t * vh as f32) as i32),
            ScreenEdge::Top => (vx + (t * vw as f32) as i32, vy + inset),
            ScreenEdge::Bottom => (vx + (t * vw as f32) as i32, vy + vh - inset),
            ScreenEdge::None => (vx + vw / 2, vy + vh / 2),
        };
        let _ = SetCursorPos(x, y);
    }
}

fn handle_tcp_client(mut stream: TcpStream, peer_ip: String, config: Arc<Mutex<AppConfig>>) {
    while let Ok(frame) = read_frame(&mut stream) {
        let (kvm_on, clip_on, lan_pin) = config
            .lock()
            .map(|c| (c.kvm_enabled, c.clipboard_sync_enabled, c.lan_pin.clone()))
            .unwrap_or((false, false, String::new()));
        if !is_peer_authorized(&peer_ip, &lan_pin) {
            log_event(format!("PIN LAN inválido: bloqueada conexión de {peer_ip}"));
            break;
        }

        let msg = match frame {
            IncomingFrame::Control(m) => m,
            IncomingFrame::ClipboardDib(dib) => {
                if clip_on {
                    let kb = dib.len() / 1024;
                    if set_clipboard_dib(&dib) {
                        log_event(format!("Portapapeles <- imagen recibida ({kb} KB) de {peer_ip}"));
                    }
                }
                continue;
            }
        };

        match msg {
            ControlMessage::Hello { .. } => {}
            ControlMessage::EnterScreen { edge, pos_norm } => {
                if kvm_on {
                    set_forwarding(false);
                    mark_switch_now();
                    warp_to_edge(edge, pos_norm);
                    log_event(format!("ENTRADA <- {peer_ip} borde={edge:?} pos={pos_norm}"));
                    if let Ok(mut guard) = CONTROLLED_BY.lock() {
                        *guard = Some(RemoteControlSession {
                            sender_ip: peer_ip.clone(),
                            return_edge: edge,
                            entered_at: Instant::now(),
                            last_activity: Instant::now(),
                        });
                    }
                }
            }
            ControlMessage::LeaveScreen { pos_norm } => {
                if !crate::input_hook::is_forwarding() {
                    // Ignorar LeaveScreen tardíos/duplicados si ya no estamos reenviando
                    log_event(format!("RETORNO ignorado de {peer_ip} (ya en modo local)"));
                    continue;
                }
                set_forwarding(false);
                mark_switch_now();
                if let Ok(mut guard) = CONTROLLED_BY.lock() {
                    *guard = None;
                }
                // Volver exactamente al borde del que salió (teniendo en cuenta ambas pantallas)
                let exit_edge = LAST_EXIT_EDGE.lock().map(|g| *g).unwrap_or(ScreenEdge::Right);
                warp_to_edge(exit_edge, pos_norm);
                log_event(format!("RETORNO <- {peer_ip} borde={exit_edge:?} pos={pos_norm}"));
            }
            ControlMessage::MouseButton { button, down } => {
                if let Ok(mut guard) = CONTROLLED_BY.lock() {
                    if let Some(sess) = guard.as_mut() {
                        sess.last_activity = Instant::now();
                    }
                }
                if kvm_on {
                    inject_mouse_button(button, down);
                }
            }
            ControlMessage::MouseWheel { delta } => {
                if let Ok(mut guard) = CONTROLLED_BY.lock() {
                    if let Some(sess) = guard.as_mut() {
                        sess.last_activity = Instant::now();
                    }
                }
                if kvm_on {
                    inject_mouse_wheel(delta);
                }
            }
            ControlMessage::KeyEvent { vk, scan, flags } => {
                if let Ok(mut guard) = CONTROLLED_BY.lock() {
                    if let Some(sess) = guard.as_mut() {
                        sess.last_activity = Instant::now();
                    }
                }
                if kvm_on {
                    inject_key(vk, scan, flags);
                }
            }
            ControlMessage::ClipboardText { text } => {
                if clip_on {
                    let len = text.len();
                    if set_clipboard_text(&text) {
                        log_event(format!("Portapapeles <- texto recibido ({len} bytes) de {peer_ip}"));
                    }
                }
            }
            ControlMessage::GridSync { nodes } => {
                let count = nodes.len();
                if let Ok(mut cfg) = config.lock() {
                    cfg.grid_nodes = nodes;
                    cfg.ensure_node(&local_machine_name(), Some("Este PC"));
                    cfg.save();
                }
                log_event(format!("GridSync recibido de {peer_ip} ({count} equipos)"));
            }
        }
    }
}

/// Sincroniza la cuadrícula 5x3 actual con todos los equipos en línea para que ambos PCs
/// tengan exactamente la misma disposición física. Devuelve a cuántos equipos se envió.
pub fn broadcast_grid_sync(config: &Arc<Mutex<AppConfig>>, net_state: &Arc<Mutex<NetworkState>>) -> usize {
    let nodes = match config.lock() {
        Ok(c) => c.grid_nodes.clone(),
        Err(_) => return 0,
    };
    let ips: Vec<String> = match net_state.lock() {
        Ok(st) => st
            .discovered_peers
            .iter()
            .filter(|p| p.is_online())
            .map(|p| p.ip.clone())
            .collect(),
        Err(_) => return 0,
    };
    let count = ips.len();
    log_event(format!("GridSync enviado a {count} equipo(s) ({} nodos)", nodes.len()));
    for ip in ips {
        let nodes_clone = nodes.clone();
        thread::spawn(move || {
            let mut conn = None;
            let _ = send_control(&mut conn, &ip, &ControlMessage::GridSync { nodes: nodes_clone });
        });
    }
    count
}

/// Resuelve la IP del siguiente equipo EN LÍNEA en la dirección dada usando la cuadrícula 5x3,
/// saltándose cualquier equipo apagado o desactivado intermedio.
pub fn resolve_target_for_edge(
    config: &Arc<Mutex<AppConfig>>,
    net_state: &Arc<Mutex<NetworkState>>,
    edge: ScreenEdge,
) -> Option<String> {
    let online_names = net_state.lock().ok()?.online_names();
    let target_name = config.lock().ok()?.next_online_node_name(edge, &online_names)?;
    net_state.lock().ok()?.ip_for_name(&target_name)
}

pub fn start_event_router(
    rx: Receiver<HookEvent>,
    config: Arc<Mutex<AppConfig>>,
    net_state: Arc<Mutex<NetworkState>>,
) {
    thread::Builder::new()
        .name("kvm-event-router".to_string())
        .spawn(move || {
            unsafe {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                log_event(format!(
                    "Escritorio virtual detectado: origen=({vx},{vy}) tam={vw}x{vh}"
                ));
            }
            let udp = UdpSocket::bind("0.0.0.0:0").ok();
            let mut tcp_stream: Option<(String, TcpStream)> = None;
            let mut active_target_ip: Option<String> = None;
            let mut udp_sent_count = 0u32;
            let mut udp_log_tick = Instant::now();
            let mut last_udp_flush = Instant::now();

            loop {
                let evt_opt = match rx.recv_timeout(Duration::from_millis(6)) {
                    Ok(e) => Some(e),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                };

                // Flush atómico estilo Deskflow cada ~8 ms (máx ~125 Hz, NUNCA descarta movimientos rápidos)
                // + heartbeat UDP (0,0) cada 1s mientras controlamos el otro PC para que no caduque si lees quieto
                if last_udp_flush.elapsed() >= Duration::from_millis(8) {
                    if crate::input_hook::is_forwarding() {
                        let (dx, dy) = take_accumulated_delta();
                        let need_hb = udp_log_tick.elapsed() >= Duration::from_secs(1);
                        if dx != 0 || dy != 0 || need_hb {
                            if let (Some(sock), Some(ip)) = (&udp, active_target_ip.as_deref()) {
                                if let Ok(addr) = format!("{ip}:{KVM_UDP_PORT}").parse::<SocketAddr>() {
                                    let pkt = UdpInputPacket::MouseMoveDelta {
                                        dx: dx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                                        dy: dy.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                                    };
                                    let raw = pkt.to_bytes();
                                    if let Some(enc) = crate::crypto::encrypt_bytes(&raw) {
                                        let mut out = Vec::with_capacity(1 + enc.len());
                                        out.push(0xFE);
                                        out.extend_from_slice(&enc);
                                        let _ = sock.send_to(&out, addr);
                                    } else {
                                        let _ = sock.send_to(&raw, addr);
                                    }
                                    if dx != 0 || dy != 0 {
                                        udp_sent_count += 1;
                                    }
                                    if need_hb {
                                        if udp_sent_count > 0 {
                                            log_event(format!("UDP -> {udp_sent_count} paq/s enviados a {ip}"));
                                        }
                                        udp_sent_count = 0;
                                        udp_log_tick = Instant::now();
                                    }
                                }
                            }
                        }
                    }
                    last_udp_flush = Instant::now();
                }

                let Some(evt) = evt_opt else {
                    continue;
                };

                let (kvm_on, edge_margin, cooldown_ms) = config
                    .lock()
                    .map(|c| (c.kvm_enabled, c.edge_margin_px.max(1), c.switch_cooldown_ms.max(100)))
                    .unwrap_or((false, 2, 350));
                if !kvm_on {
                    set_forwarding(false);
                    active_target_ip = None;
                    continue;
                }

                match evt {
                    HookEvent::LocalMouseMove { x, y } => {
                        if !switch_cooldown_elapsed(cooldown_ms.max(450)) {
                            continue;
                        }
                        // Si el otro PC nos está controlando ahora mismo, no disparar SALIDA a la vez
                        if CONTROLLED_BY.lock().ok().and_then(|g| g.as_ref().map(|_| ())).is_some() {
                            continue;
                        }
                        // Opción 2 (Drag & Drop): si el botón izquierdo está pulsado, NO saltar de pantalla.
                        // Así no te llevas ventanas/pestañas ni rompes el arrastre de archivos al borde.
                        let lbutton_down = unsafe {
                            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
                            (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                        };
                        if lbutton_down {
                            continue;
                        }
                        if let Some((edge, pos_norm)) = detect_any_edge_hit(x, y, edge_margin) {
                            // Buscar siguiente equipo ONLINE en la cuadrícula 5x3 (saltando apagados)
                            let target_ip = resolve_target_for_edge(&config, &net_state, edge)
                                .or_else(|| {
                                    // Fallback al peer manual SOLO si sigue en línea
                                    let cfg_edge = config.lock().ok().map(|c| c.peer_edge);
                                    if cfg_edge == Some(edge) {
                                        net_state.lock().ok().and_then(|s| {
                                            let ip = s.active_peer_ip.as_ref()?;
                                            s.discovered_peers
                                                .iter()
                                                .find(|p| &p.ip == ip && p.is_online())
                                                .map(|p| p.ip.clone())
                                        })
                                    } else {
                                        None
                                    }
                                });

                            if let Some(ip) = target_ip {
                                // Enviar EnterScreen ANTES de mover el cursor al centro:
                                // si el otro PC no responde, el ratón ni se inmuta del borde.
                                if !send_control(
                                    &mut tcp_stream,
                                    &ip,
                                    &ControlMessage::EnterScreen {
                                        edge: edge.opposite(),
                                        pos_norm,
                                    },
                                ) {
                                    log_event(format!("SALIDA cancelada: {ip} no responde, ratón mantenido en el borde"));
                                    continue;
                                }
                                let (ax, ay) = virtual_center();
                                set_anchor(ax, ay);
                                unsafe {
                                    let _ = SetCursorPos(ax, ay);
                                }
                                if let Ok(mut ex) = LAST_EXIT_EDGE.lock() {
                                    *ex = edge;
                                }
                                if let Ok(mut g) = CONTROLLED_BY.lock() {
                                    *g = None;
                                }
                                mark_switch_now();
                                set_forwarding(true);
                                reset_delta_accumulator();
                                active_target_ip = Some(ip.clone());
                                log_event(format!("SALIDA -> {ip} borde={edge:?} pos={pos_norm}"));
                            }
                        }
                    }
                    HookEvent::ForwardedMouseButton { button, down } => {
                        if let Some(ip) = active_target_ip.clone() {
                            if !send_control(&mut tcp_stream, &ip, &ControlMessage::MouseButton { button, down }) {
                                set_forwarding(false);
                                active_target_ip = None;
                            }
                        }
                    }
                    HookEvent::ForwardedMouseWheel { delta } => {
                        if let Some(ip) = active_target_ip.clone() {
                            if !send_control(&mut tcp_stream, &ip, &ControlMessage::MouseWheel { delta }) {
                                set_forwarding(false);
                                active_target_ip = None;
                            }
                        }
                    }
                    HookEvent::ForwardedKey { vk, scan, flags } => {
                        if let Some(ip) = active_target_ip.clone() {
                            if !send_control(&mut tcp_stream, &ip, &ControlMessage::KeyEvent { vk, scan, flags }) {
                                set_forwarding(false);
                                active_target_ip = None;
                            }
                        }
                    }
                    HookEvent::EmergencyRelease => {
                        reset_delta_accumulator();
                        mark_switch_now();
                        set_forwarding(false);
                        log_event("PANICO: control liberado manualmente (Ctrl+Alt+Q / Scroll Lock / Pause)");
                        if let Some(ip) = active_target_ip.take() {
                            let _ = send_control(
                                &mut tcp_stream,
                                &ip,
                                &ControlMessage::LeaveScreen { pos_norm: 32767 },
                            );
                        }
                    }
                }
            }
        })
        .ok();
}

fn virtual_center() -> (i32, i32) {
    // Usar el centro del monitor PRINCIPAL (no vx+vw/2), porque en 2 pantallas
    // simétricas (p.ej. -1920..0 y 0..1920) la mitad cae justo en la costura x=0.
    unsafe {
        let pw = GetSystemMetrics(SM_CXSCREEN).max(1);
        let ph = GetSystemMetrics(SM_CYSCREEN).max(1);
        (pw / 2, ph / 2)
    }
}

fn detect_any_edge_hit(x: i32, y: i32, margin: i32) -> Option<(ScreenEdge, u16)> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        if x <= vx + margin {
            let norm = (((y - vy) as f32 / vh as f32).clamp(0.0, 1.0) * 65535.0) as u16;
            Some((ScreenEdge::Left, norm))
        } else if x >= vx + vw - 1 - margin {
            let norm = (((y - vy) as f32 / vh as f32).clamp(0.0, 1.0) * 65535.0) as u16;
            Some((ScreenEdge::Right, norm))
        } else if y <= vy + margin {
            let norm = (((x - vx) as f32 / vw as f32).clamp(0.0, 1.0) * 65535.0) as u16;
            Some((ScreenEdge::Top, norm))
        } else if y >= vy + vh - 1 - margin {
            let norm = (((x - vx) as f32 / vw as f32).clamp(0.0, 1.0) * 65535.0) as u16;
            Some((ScreenEdge::Bottom, norm))
        } else {
            None
        }
    }
}

pub fn send_clipboard_to_peer(ip: &str, text: String) {
    let ip = ip.to_string();
    thread::spawn(move || {
        let Ok(addr) = format!("{ip}:{KVM_TCP_PORT}").parse::<SocketAddr>() else {
            return;
        };
        match TcpStream::connect_timeout(&addr, Duration::from_millis(1500)) {
            Ok(mut stream) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                if let Err(e) = write_frame(&mut stream, &ControlMessage::ClipboardText { text }) {
                    log_event(format!("ERROR enviando texto de portapapeles a {ip}: {e}"));
                }
            }
            Err(e) => {
                log_event(format!("ERROR conectando para texto a {ip}: {e}"));
            }
        }
    });
}

pub fn send_clipboard_image_to_peer(ip: &str, dib: Vec<u8>) {
    let ip = ip.to_string();
    thread::spawn(move || {
        let Ok(addr) = format!("{ip}:{KVM_TCP_PORT}").parse::<SocketAddr>() else {
            return;
        };
        match TcpStream::connect_timeout(&addr, Duration::from_millis(1500)) {
            Ok(mut stream) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                if let Err(e) = write_clipboard_dib(&mut stream, &dib) {
                    log_event(format!("ERROR enviando imagen de portapapeles a {ip}: {e}"));
                }
            }
            Err(e) => {
                log_event(format!("ERROR conectando para imagen a {ip}: {e}"));
            }
        }
    });
}

fn send_control(conn: &mut Option<(String, TcpStream)>, ip: &str, msg: &ControlMessage) -> bool {
    let needs_reconnect = match conn {
        Some((cur_ip, _)) => cur_ip != ip,
        None => true,
    };

    if needs_reconnect {
        let Ok(addr) = format!("{ip}:{KVM_TCP_PORT}").parse::<SocketAddr>() else {
            log_event(format!("ERROR TCP: IP inválida {ip}"));
            return false;
        };
        let t0 = Instant::now();
        match TcpStream::connect_timeout(&addr, Duration::from_millis(800)) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
                log_event(format!(
                    "TCP conectado a {ip}:{KVM_TCP_PORT} en {} ms",
                    t0.elapsed().as_millis()
                ));
                *conn = Some((ip.to_string(), stream));
            }
            Err(e) => {
                log_event(format!(
                    "ERROR TCP connect_timeout a {ip}:{KVM_TCP_PORT} ({} ms): {e}",
                    t0.elapsed().as_millis()
                ));
                *conn = None;
                return false;
            }
        }
    }

    if let Some((_, stream)) = conn {
        let t0 = Instant::now();
        if let Err(e) = write_frame(stream, msg) {
            log_event(format!(
                "ERROR TCP write_frame a {ip} ({} ms): {e} — reintentando una vez...",
                t0.elapsed().as_millis()
            ));
            *conn = None;
            // Reintento rápido único si la conexión anterior estaba cerrada por el peer (10054)
            if let Ok(addr) = format!("{ip}:{KVM_TCP_PORT}").parse::<SocketAddr>() {
                if let Ok(mut new_stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) {
                    let _ = new_stream.set_nodelay(true);
                    let _ = new_stream.set_write_timeout(Some(Duration::from_millis(800)));
                    if write_frame(&mut new_stream, msg).is_ok() {
                        *conn = Some((ip.to_string(), new_stream));
                        return true;
                    }
                }
            }
            return false;
        }
        return true;
    }
    false
}
