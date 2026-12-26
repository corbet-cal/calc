//! Ids that survive a change of server: UUID version 8 from SHA-256 over family, kind, account and the
//! standard's own id. Nothing is stored.

use sha2::{Digest, Sha256};

pub fn uuid(kind: &str, account: &str, own: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in ["cal", kind, account].iter().chain(own) {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut b = [0u8; 16];
    b.copy_from_slice(&hash.finalize()[..16]);
    b[6] = b[6] & 0x0f | 0x80;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}
