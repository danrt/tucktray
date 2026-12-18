//! Protects the history key with the desktop keyring (Secret Service: GNOME
//! Keyring, KWallet, ...), the Linux counterpart of DPAPI.
//!
//! The keyring holds a random 256-bit wrapping key; `key.bin` holds the
//! history key material sealed with it (XChaCha20-Poly1305). Without the
//! keyring entry the history cannot be opened. With no keyring at all,
//! Tucktray refuses to start rather than store the key unprotected.

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use oo7::Keyring;

use crate::{
    crypto::{SecretProtector, random_bytes},
    error::{Error, Result},
};

const LABEL: &str = "Tucktray history key";
const APP_ID: &str = "dev.tucktray.app";
/// Format of `key.bin` on Linux: version byte, nonce, ciphertext.
const VERSION: u8 = 1;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
/// Binds the ciphertext to its purpose (like the DPAPI entropy on Windows).
const AAD: &[u8] = b"tucktray/v1/history-key";

pub struct SecretService {
    /// Keyring attribute that tells our items apart (tests use their own).
    purpose: &'static str,
}

impl SecretService {
    pub fn new() -> Self {
        Self {
            purpose: "history-key",
        }
    }

    fn attributes(&self) -> [(&'static str, &'static str); 2] {
        [("application", APP_ID), ("purpose", self.purpose)]
    }

    /// Fetches the wrapping key from the keyring, creating it if `create`
    /// is set and there is none yet.
    async fn wrapping_key(&self, create: bool) -> Result<[u8; KEY_LEN]> {
        let keyring = Keyring::new().await.map_err(|e| {
            Error::Crypto(format!(
                "no keyring is available ({e}). Tucktray needs a Secret Service keyring, \
                 such as GNOME Keyring or KWallet, to protect your history"
            ))
        })?;
        // Asks the user to unlock it if needed; a no-op when it is open.
        keyring
            .unlock()
            .await
            .map_err(|e| Error::Crypto(format!("the keyring stayed locked: {e}")))?;
        let attrs = self.attributes();
        let attrs: &[(&str, &str)] = &attrs;
        let items = keyring
            .search_items(&attrs)
            .await
            .map_err(|e| Error::Crypto(format!("cannot search the keyring: {e}")))?;
        if let Some(item) = items.first() {
            let secret = item
                .secret()
                .await
                .map_err(|e| Error::Crypto(format!("cannot read the keyring entry: {e}")))?;
            if let Ok(key) = <[u8; KEY_LEN]>::try_from(secret.as_bytes()) {
                return Ok(key);
            }
            if !create {
                return Err(Error::Crypto(
                    "the keyring entry for Tucktray is damaged".into(),
                ));
            }
        } else if !create {
            return Err(Error::Crypto(
                "the keyring has no entry for Tucktray, so the history cannot be opened. \
                 Was it deleted, or is this a different user account?"
                    .into(),
            ));
        }
        let mut key = [0u8; KEY_LEN];
        random_bytes(&mut key)?;
        keyring
            .create_item(LABEL, &attrs, key.to_vec(), true)
            .await
            .map_err(|e| Error::Crypto(format!("cannot save the key in the keyring: {e}")))?;
        Ok(key)
    }

    #[cfg(test)]
    async fn delete(&self) {
        let attrs = self.attributes();
        let attrs: &[(&str, &str)] = &attrs;
        if let Ok(keyring) = Keyring::new().await {
            let _ = keyring.delete(&attrs).await;
        }
    }
}

impl SecretProtector for SecretService {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let mut key = tauri::async_runtime::block_on(self.wrapping_key(true))?;
        let sealed = seal(&key, plain);
        key.fill(0);
        sealed
    }

    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let mut key = tauri::async_runtime::block_on(self.wrapping_key(false))?;
        let plain = open(&key, sealed);
        key.fill(0);
        plain
    }
}

fn cipher(key: &[u8; KEY_LEN]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(key.into())
}

fn seal(key: &[u8; KEY_LEN], plain: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    random_bytes(&mut nonce)?;
    let ct = cipher(key)
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plain,
                aad: AAD,
            },
        )
        .map_err(|_| Error::Crypto("sealing the history key failed".into()))?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
    out.push(VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn open(key: &[u8; KEY_LEN], sealed: &[u8]) -> Result<Vec<u8>> {
    let bad = || Error::Crypto("key.bin does not match the keyring entry".into());
    let (&version, rest) = sealed.split_first().ok_or_else(bad)?;
    if version != VERSION || rest.len() < NONCE_LEN {
        return Err(bad());
    }
    let (nonce, ct) = rest.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| bad())?;
    cipher(key)
        .decrypt(&XNonce::from(nonce), Payload { msg: ct, aad: AAD })
        .map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip() {
        let key = [3u8; KEY_LEN];
        let sealed = seal(&key, b"history key material").unwrap();
        assert_eq!(sealed[0], VERSION);
        assert_eq!(open(&key, &sealed).unwrap(), b"history key material");
    }

    #[test]
    fn open_rejects_wrong_key_and_tampering() {
        let key = [3u8; KEY_LEN];
        let mut sealed = seal(&key, b"material").unwrap();
        assert!(open(&[4u8; KEY_LEN], &sealed).is_err());
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(open(&key, &sealed).is_err());
        assert!(open(&key, &[]).is_err());
        assert!(open(&key, &[VERSION, 1, 2]).is_err());
    }

    /// Uses the real keyring with a test-only entry, removed afterwards:
    /// `cargo test -- --ignored live_keyring_roundtrip`.
    #[test]
    #[ignore]
    fn live_keyring_roundtrip() {
        let p = SecretService {
            purpose: "live-test",
        };
        tauri::async_runtime::block_on(p.delete());
        // No entry yet: opening must fail rather than invent a key.
        assert!(p.unprotect(&[VERSION; 64]).is_err());
        let sealed = p.protect(b"material").unwrap();
        assert_eq!(p.unprotect(&sealed).unwrap(), b"material");
        // A second protect reuses the same entry.
        let again = p.protect(b"other").unwrap();
        assert_eq!(p.unprotect(&sealed).unwrap(), b"material");
        assert_eq!(p.unprotect(&again).unwrap(), b"other");
        tauri::async_runtime::block_on(p.delete());
        assert!(p.unprotect(&sealed).is_err());
    }
}
