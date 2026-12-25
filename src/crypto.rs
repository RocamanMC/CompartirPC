use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::sync::RwLock;

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

static CURRENT_KEY: RwLock<Option<[u8; 32]>> = RwLock::new(None);

/// Deriva una clave de 256 bits a partir del PIN LAN usando SHA-256.
/// Si el PIN está vacío, desactiva el cifrado (modo abierto compatible).
pub fn set_lan_pin(pin: &str) {
    let trimmed = pin.trim();
    let new_key = if trimmed.is_empty() {
        None
    } else {
        let mut hasher = Sha256::new();
        hasher.update(b"CompartirPC-v1:");
        hasher.update(trimmed.as_bytes());
        let digest = hasher.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Some(key)
    };
    if let Ok(mut g) = CURRENT_KEY.write() {
        *g = new_key;
    }
}

pub fn is_encryption_enabled() -> bool {
    CURRENT_KEY
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|_| ()))
        .is_some()
}

/// Cifra `plaintext` con ChaCha20-Poly1305. Devuelve `[nonce(12)][ciphertext + tag(16)]`.
/// Si no hay PIN configurado devuelve `None`.
pub fn encrypt_bytes(plaintext: &[u8]) -> Option<Vec<u8>> {
    let key = *CURRENT_KEY.read().ok()?.as_ref()?;
    let cipher = ChaCha20Poly1305::new((&key).into());
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher.encrypt(nonce, plaintext).ok()?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Some(out)
}

/// Descifra un bloque `[nonce(12)][ciphertext + tag(16)]` con ChaCha20-Poly1305.
pub fn decrypt_bytes(blob: &[u8]) -> Option<Vec<u8>> {
    if blob.len() < NONCE_LEN + TAG_LEN {
        return None;
    }
    let key = *CURRENT_KEY.read().ok()?.as_ref()?;
    let cipher = ChaCha20Poly1305::new((&key).into());
    let nonce = Nonce::from_slice(&blob[..NONCE_LEN]);
    cipher.decrypt(nonce, &blob[NONCE_LEN..]).ok()
}
