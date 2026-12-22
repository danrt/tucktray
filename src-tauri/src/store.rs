//! Persistent, encrypted storage for clipboard entries (SQLite).
//!
//! Only timestamps, the pinned flag and a keyed fingerprint are stored in the
//! clear; text and source application are sealed by the [`Vault`].

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    crypto::Vault,
    error::{Error, Result},
};

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub text: String,
    pub source: Option<String>,
    pub pinned: bool,
    /// The copying app marked it private (a password, usually). Kept inside
    /// the sealed payload, so the database doesn't show which rows are.
    pub private: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds; recency order is by this field.
    pub last_used_at: i64,
}

/// The sealed part of a row.
#[derive(Serialize, Deserialize)]
struct Payload {
    text: String,
    source: Option<String>,
    /// Absent in rows written before 0.3.6.
    #[serde(default)]
    private: bool,
}

pub struct Store {
    conn: Connection,
    vault: Vault,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    id           INTEGER PRIMARY KEY,
    fingerprint  BLOB NOT NULL UNIQUE,
    payload      BLOB NOT NULL,
    pinned       INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS entries_recent ON entries(last_used_at DESC);
";

impl Store {
    pub fn open(path: &Path, vault: Vault) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn, vault)
    }

    #[cfg(test)]
    pub fn open_in_memory(vault: Vault) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, vault)
    }

    fn init(conn: Connection, vault: Vault) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Deleted rows are overwritten instead of lingering in free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn, vault })
    }

    fn seal(&self, text: &str, source: Option<&str>, private: bool) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(&Payload {
            text: text.to_owned(),
            source: source.map(str::to_owned),
            private,
        })
        .map_err(|e| Error::Invalid(e.to_string()))?;
        self.vault.seal(&json)
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Payload> {
        let json = self.vault.open(sealed)?;
        serde_json::from_slice(&json).map_err(|e| Error::Crypto(format!("bad payload: {e}")))
    }

    /// Loads every entry, newest first. Undecryptable rows are skipped.
    pub fn load_all(&self) -> Result<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, payload, pinned, created_at, last_used_at
             FROM entries ORDER BY last_used_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, sealed, pinned, created_at, last_used_at) = row?;
            match self.unseal(&sealed) {
                Ok(p) => out.push(Entry {
                    id,
                    text: p.text,
                    source: p.source,
                    pinned,
                    private: p.private,
                    created_at,
                    last_used_at,
                }),
                Err(e) => log::warn!("skipping entry {id}: {e}"),
            }
        }
        Ok(out)
    }

    pub fn find_by_text(&self, text: &str) -> Result<Option<i64>> {
        let fp = self.vault.fingerprint(text);
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM entries WHERE fingerprint = ?1",
                [&fp[..]],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn insert(&self, text: &str, source: Option<&str>, private: bool, now: i64) -> Result<i64> {
        let fp = self.vault.fingerprint(text);
        let payload = self.seal(text, source, private)?;
        self.conn.execute(
            "INSERT INTO entries (fingerprint, payload, pinned, created_at, last_used_at)
             VALUES (?1, ?2, 0, ?3, ?3)",
            params![&fp[..], payload, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn touch(&self, id: i64, now: i64) -> Result<()> {
        self.expect_one(
            id,
            self.conn.execute(
                "UPDATE entries SET last_used_at = ?2 WHERE id = ?1",
                params![id, now],
            )?,
        )
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.expect_one(
            id,
            self.conn.execute(
                "UPDATE entries SET pinned = ?2 WHERE id = ?1",
                params![id, pinned],
            )?,
        )
    }

    /// Rewrites an entry's sealed part: its text, source and private flag.
    pub fn update_text(
        &self,
        id: i64,
        text: &str,
        source: Option<&str>,
        private: bool,
    ) -> Result<()> {
        let fp = self.vault.fingerprint(text);
        let payload = self.seal(text, source, private)?;
        self.expect_one(
            id,
            self.conn.execute(
                "UPDATE entries SET fingerprint = ?2, payload = ?3 WHERE id = ?1",
                params![id, &fp[..], payload],
            )?,
        )?;
        self.scrub_wal()
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM entries WHERE id = ?1", [id])?;
        self.scrub_wal()
    }

    pub fn delete_many(&self, ids: &[i64]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare("DELETE FROM entries WHERE id = ?1")?;
            for id in ids {
                stmt.execute([id])?;
            }
        }
        tx.commit()?;
        self.scrub_wal()
    }

    /// Moves the WAL into the main file (where `secure_delete` has zeroed
    /// the old content) and truncates it, so removed or replaced ciphertext
    /// does not linger in old WAL frames.
    fn scrub_wal(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    /// Deletes everything (or everything unpinned) and compacts the file so
    /// no ciphertext remains in free pages.
    pub fn clear(&self, keep_pinned: bool) -> Result<()> {
        if keep_pinned {
            self.conn
                .execute("DELETE FROM entries WHERE pinned = 0", [])?;
        } else {
            self.conn.execute("DELETE FROM entries", [])?;
        }
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    fn expect_one(&self, id: i64, changed: usize) -> Result<()> {
        if changed == 0 {
            Err(Error::NotFound(id))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> Vault {
        Vault::from_material(&[3u8; 64]).unwrap()
    }

    #[test]
    fn insert_load_and_find() {
        let s = Store::open_in_memory(vault()).unwrap();
        let id = s
            .insert("secret text", Some("notepad.exe"), false, 10)
            .unwrap();
        assert_eq!(s.find_by_text("secret text").unwrap(), Some(id));
        assert_eq!(s.find_by_text("other").unwrap(), None);
        let all = s.load_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].text, "secret text");
        assert_eq!(all[0].source.as_deref(), Some("notepad.exe"));
    }

    #[test]
    fn plaintext_never_reaches_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        {
            let s = Store::open(&path, vault()).unwrap();
            s.insert("hunter2-very-unique-marker", None, false, 1)
                .unwrap();
            s.conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
        }
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            let needle = b"hunter2-very-unique-marker";
            assert!(!bytes.windows(needle.len()).any(|w| w == needle));
        }
    }

    #[test]
    fn delete_and_edit_leave_no_wal_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        let wal = dir.path().join("h.db-wal");
        let s = Store::open(&path, vault()).unwrap();
        let a = s.insert("a", None, false, 1).unwrap();
        let b = s.insert("b", None, false, 2).unwrap();
        s.update_text(a, "a2", None, false).unwrap();
        assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);
        s.insert("c", None, false, 3).unwrap();
        s.delete(b).unwrap();
        assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);
    }

    #[test]
    fn wrong_key_rows_are_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        Store::open(&path, vault())
            .unwrap()
            .insert("a", None, false, 1)
            .unwrap();
        let other = Vault::from_material(&[9u8; 64]).unwrap();
        assert!(
            Store::open(&path, other)
                .unwrap()
                .load_all()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn private_flag_round_trips_and_defaults_off() {
        let s = Store::open_in_memory(vault()).unwrap();
        let a = s.insert("pw", None, true, 1).unwrap();
        // A row written before the flag existed.
        let old = s.vault.seal(br#"{"text":"old","source":null}"#).unwrap();
        s.conn
            .execute(
                "INSERT INTO entries (fingerprint, payload, created_at, last_used_at)
                 VALUES (x'00', ?1, 2, 2)",
                [old],
            )
            .unwrap();
        let all = s.load_all().unwrap();
        assert!(!all.iter().find(|e| e.text == "old").unwrap().private);
        assert!(all.iter().find(|e| e.id == a).unwrap().private);
        s.update_text(a, "pw2", None, false).unwrap();
        assert!(!s.load_all().unwrap().iter().any(|e| e.private));
    }

    #[test]
    fn update_pin_touch_delete_clear() {
        let s = Store::open_in_memory(vault()).unwrap();
        let a = s.insert("a", None, false, 1).unwrap();
        let b = s.insert("b", None, false, 2).unwrap();
        s.set_pinned(a, true).unwrap();
        s.touch(a, 5).unwrap();
        s.update_text(b, "b2", None, false).unwrap();
        let all = s.load_all().unwrap();
        assert_eq!(all[0].id, a);
        assert!(all[0].pinned);
        assert_eq!(all[1].text, "b2");
        assert!(matches!(s.touch(999, 1), Err(Error::NotFound(999))));
        s.clear(true).unwrap();
        assert_eq!(s.load_all().unwrap().len(), 1);
        s.delete(a).unwrap();
        assert!(s.load_all().unwrap().is_empty());
    }
}
