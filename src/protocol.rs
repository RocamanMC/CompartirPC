use crate::config::{GridNode, ScreenEdge};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const DISCOVERY_PORT: u16 = 45890;
pub const KVM_UDP_PORT: u16 = 45891;
pub const KVM_TCP_PORT: u16 = 45892;
pub const FILE_TCP_PORT: u16 = 45895;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub machine_name: String,
    pub kvm_tcp_port: u16,
    pub kvm_udp_port: u16,
    pub file_port: u16,
    #[serde(default)]
    pub build_ts: u64,
    #[serde(default)]
    pub pin_hash: u64,
    #[serde(default)]
    pub audio_listen: bool,
}

#[derive(Debug, Clone)]
pub enum UdpInputPacket {
    MouseMoveDelta { dx: i16, dy: i16 },
    MouseMoveAbs { nx: u16, ny: u16 },
}

impl UdpInputPacket {
    pub fn to_bytes(&self) -> [u8; 5] {
        match *self {
            UdpInputPacket::MouseMoveDelta { dx, dy } => {
                let bx = dx.to_le_bytes();
                let by = dy.to_le_bytes();
                [1, bx[0], bx[1], by[0], by[1]]
            }
            UdpInputPacket::MouseMoveAbs { nx, ny } => {
                let bx = nx.to_le_bytes();
                let by = ny.to_le_bytes();
                [2, bx[0], bx[1], by[0], by[1]]
            }
        }
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < 5 {
            return None;
        }
        match buf[0] {
            1 => Some(UdpInputPacket::MouseMoveDelta {
                dx: i16::from_le_bytes([buf[1], buf[2]]),
                dy: i16::from_le_bytes([buf[3], buf[4]]),
            }),
            2 => Some(UdpInputPacket::MouseMoveAbs {
                nx: u16::from_le_bytes([buf[1], buf[2]]),
                ny: u16::from_le_bytes([buf[3], buf[4]]),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello { name: String },
    EnterScreen { edge: ScreenEdge, pos_norm: u16 },
    LeaveScreen { pos_norm: u16 },
    MouseButton { button: u8, down: bool },
    MouseWheel { delta: i32 },
    KeyEvent { vk: u16, scan: u16, flags: u32 },
    ClipboardText { text: String },
    GridSync { nodes: Vec<GridNode> },
}

pub const TAG_JSON: u8 = 0x00;
pub const TAG_CLIP_DIB: u8 = 0x01;
pub const TAG_ENCRYPTED: u8 = 0xFE;

pub enum IncomingFrame {
    Control(ControlMessage),
    ClipboardDib(Vec<u8>),
}

fn write_tagged<W: Write>(writer: &mut W, inner_tag: u8, payload: &[u8]) -> io::Result<()> {
    if crate::crypto::is_encryption_enabled() {
        let mut inner = Vec::with_capacity(1 + payload.len());
        inner.push(inner_tag);
        inner.extend_from_slice(payload);
        let enc = crate::crypto::encrypt_bytes(&inner)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "Error cifrando trama"))?;
        let len = (enc.len() + 1) as u32;
        writer.write_all(&len.to_le_bytes())?;
        writer.write_all(&[TAG_ENCRYPTED])?;
        writer.write_all(&enc)?;
        return writer.flush();
    }
    let len = (payload.len() + 1) as u32;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&[inner_tag])?;
    writer.write_all(payload)?;
    writer.flush()
}

pub fn write_frame<W: Write>(writer: &mut W, msg: &ControlMessage) -> io::Result<()> {
    let payload = serde_json::to_vec(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_tagged(writer, TAG_JSON, &payload)
}

pub fn write_clipboard_dib<W: Write>(writer: &mut W, dib: &[u8]) -> io::Result<()> {
    write_tagged(writer, TAG_CLIP_DIB, dib)
}

pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<IncomingFrame> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > 48 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Mensaje inválido o demasiado grande"));
    }
    let mut tag = [0u8; 1];
    reader.read_exact(&mut tag)?;
    let mut payload = vec![0u8; len - 1];
    reader.read_exact(&mut payload)?;

    let (eff_tag, eff_payload) = if tag[0] == TAG_ENCRYPTED {
        let dec = crate::crypto::decrypt_bytes(&payload)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Fallo al descifrar trama (PIN distinto)"))?;
        if dec.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Trama cifrada vacía"));
        }
        (dec[0], dec[1..].to_vec())
    } else if crate::crypto::is_encryption_enabled() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Trama sin cifrar rechazada (PIN LAN activo)",
        ));
    } else {
        (tag[0], payload)
    };

    match eff_tag {
        TAG_JSON => {
            let msg = serde_json::from_slice(&eff_payload)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(IncomingFrame::Control(msg))
        }
        TAG_CLIP_DIB => Ok(IncomingFrame::ClipboardDib(eff_payload)),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "Tag de protocolo desconocido")),
    }
}
