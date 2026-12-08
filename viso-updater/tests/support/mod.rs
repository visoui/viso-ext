//! A feed and its packages as `viso package` signs them, for the tests.

#![allow(dead_code)]

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

/// The project's key in the tests.
pub fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

/// Standard, padded Base64.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The project's public key, as `[package.update]` has it.
pub fn public() -> String {
    base64(key().verifying_key().as_bytes())
}

/// A feed of `version` offering `package` for `target` at `url`, signed
/// with `key`.
pub fn feed(version: &str, target: &str, url: &str, package: &[u8], key: &SigningKey) -> String {
    let sha256: String = Sha256::digest(package)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let size = package.len();
    let message = format!("viso-update 1\n{version}\n{target}\n{size}\n{sha256}\n");
    let signature = base64(&key.sign(message.as_bytes()).to_bytes());
    format!(
        r#"{{"format":"viso-update","version":"{version}","notes":"Faster sync","packages":[{{"target":"{target}","url":"{url}","size":{size},"sha256":"{sha256}","signature":"{signature}"}}]}}"#
    )
}
