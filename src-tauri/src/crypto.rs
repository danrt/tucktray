//! Encryption at rest for clipboard entries.
//!
//! Every entry is sealed with XChaCha20-Poly1305 under a random 256-bit key.
//! Duplicate detection uses a *keyed* BLAKE3 hash, so the database never
//! contains plaintext or an unkeyed fingerprint of plaintext.
//!
//! The 64 bytes of key material (encryption key + hash key) are protected by a
//! platform [`SecretProtector`] (DPAPI on Windows) before touching disk.

use std::{fs, path::Path};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::Aead,
};

use crate::error::{Error, Result};

const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

/// Wraps key material with an OS-provided secret store.
pub trait SecretProtector: Send + Sync {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>>;
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>>;
}

pub struct Vault {
    cipher: XChaCha20Poly1305,
    hash_key: [u8; KEY_LEN],
}

impl Vault {
    pub fn from_material(material: &[u8]) -> Result<Self> {
        if material.len() != KEY_LEN * 2 {
            return Err(Error::Crypto("key material has the wrong length".into()));
        }
        let cipher = XChaCha20Poly1305::new_from_slice(&material[..KEY_LEN])
            .map_err(|_| Error::Crypto("invalid key".into()))?;
        let mut hash_key = [0u8; KEY_LEN];
        hash_key.copy_from_slice(&material[KEY_LEN..]);
        Ok(Self { cipher, hash_key })
    }

    /// Loads the key file, or creates one with fresh random keys.
    pub fn load_or_create(path: &Path, protector: &dyn SecretProtector) -> Result<Self> {
        if path.exists() {
            let sealed = fs::read(path)?;
            let material = protector.unprotect(&sealed)?;
            return Self::from_material(&material);
        }
        let mut material = [0u8; KEY_LEN * 2];
        random_bytes(&mut material)?;
        let sealed = protector.protect(&material)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Write to a temp file then rename, so a crash never leaves a half key.
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, &sealed)?;
        fs::rename(&tmp, path)?;
        Self::from_material(&material)
    }

    /// Returns `nonce || ciphertext`.
    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        random_bytes(&mut nonce)?;
        let ct = self
            .cipher
            .encrypt(&XNonce::from(nonce), plain)
            .map_err(|_| Error::Crypto("encryption failed".into()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN {
            return Err(Error::Crypto("ciphertext too short".into()));
        }
        let (nonce, ct) = sealed.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().expect("length checked");
        self.cipher
            .decrypt(&XNonce::from(nonce), ct)
            .map_err(|_| Error::Crypto("decryption failed (wrong key or corrupted data)".into()))
    }

    /// Keyed fingerprint used for de-duplication.
    pub fn fingerprint(&self, text: &str) -> [u8; 32] {
        *blake3::keyed_hash(&self.hash_key, text.as_bytes()).as_bytes()
    }
}

fn random_bytes(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|e| Error::Crypto(format!("OS random source failed: {e}")))
}

/// Pass-through protector for tests only.
#[cfg(test)]
pub struct NoopProtector;

#[cfg(test)]
impl SecretProtector for NoopProtector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        Ok(sealed.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> Vault {
        Vault::from_material(&[7u8; 64]).unwrap()
    }

    #[test]
    fn seal_roundtrip_and_nonce_is_random() {
        let v = vault();
        let a = v.seal(b"hello").unwrap();
        let b = v.seal(b"hello").unwrap();
        assert_ne!(a, b, "same plaintext must not produce the same ciphertext");
        assert_eq!(v.open(&a).unwrap(), b"hello");
    }

    #[test]
    fn tampering_is_detected() {
        let v = vault();
        let mut s = v.seal(b"hello").unwrap();
        let last = s.len() - 1;
        s[last] ^= 1;
        assert!(v.open(&s).is_err());
    }

    #[test]
    fn key_file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key.bin");
        let v1 = Vault::load_or_create(&path, &NoopProtector).unwrap();
        let sealed = v1.seal(b"x").unwrap();
        let v2 = Vault::load_or_create(&path, &NoopProtector).unwrap();
        assert_eq!(v2.open(&sealed).unwrap(), b"x");
        assert_eq!(v1.fingerprint("a"), v2.fingerprint("a"));
    }
}
