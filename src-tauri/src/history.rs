//! In-memory view of the history, kept in sync with the encrypted [`Store`].
//!
//! Everything is decrypted once at startup and held in RAM, so search never
//! touches the disk and never needs a plaintext index.

use serde::Serialize;

use crate::{
    error::{Error, Result},
    store::{Entry, Store},
};

const PREVIEW_CHARS: usize = 240;
/// When a match is further in than this, the preview starts near the match.
const PREVIEW_LEAD: usize = 60;

/// What the popup list shows for one entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemView {
    pub id: i64,
    pub preview: String,
    pub pinned: bool,
    pub source: Option<String>,
    pub created_at: i64,
    pub last_used_at: i64,
    pub chars: usize,
    pub lines: usize,
}

pub struct History {
    store: Store,
    /// Most recently used first.
    entries: Vec<Entry>,
}

impl History {
    pub fn new(store: Store) -> Result<Self> {
        let entries = store.load_all()?;
        Ok(Self { store, entries })
    }

    pub fn get(&self, id: i64) -> Result<&Entry> {
        self.entries.iter().find(|e| e.id == id).ok_or(Error::NotFound(id))
    }

    /// Records a copy. A repeat of existing text moves that entry to the top.
    /// Returns the entry id.
    pub fn capture(&mut self, text: &str, source: Option<&str>, now: i64) -> Result<i64> {
        if let Some(id) = self.store.find_by_text(text)? {
            self.use_item(id, now)?;
            return Ok(id);
        }
        let id = self.store.insert(text, source, now)?;
        self.entries.insert(
            0,
            Entry {
                id,
                text: text.to_owned(),
                source: source.map(str::to_owned),
                pinned: false,
                created_at: now,
                last_used_at: now,
            },
        );
        Ok(id)
    }

    /// Marks an entry as just used, moving it to the top.
    pub fn use_item(&mut self, id: i64, now: i64) -> Result<()> {
        let pos = self.position(id)?;
        self.store.touch(id, now)?;
        let mut e = self.entries.remove(pos);
        e.last_used_at = now;
        self.entries.insert(0, e);
        Ok(())
    }

    pub fn set_pinned(&mut self, id: i64, pinned: bool) -> Result<()> {
        let pos = self.position(id)?;
        self.store.set_pinned(id, pinned)?;
        self.entries[pos].pinned = pinned;
        Ok(())
    }

    pub fn delete(&mut self, id: i64) -> Result<()> {
        let pos = self.position(id)?;
        self.store.delete(id)?;
        self.entries.remove(pos);
        Ok(())
    }

    /// Replaces an entry's text. If the new text equals another entry, the two
    /// are merged: the edited entry stays, the other is removed (keeping its pin).
    pub fn update_text(&mut self, id: i64, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            return Err(Error::Invalid("an item cannot be empty".into()));
        }
        let pos = self.position(id)?;
        if self.entries[pos].text == text {
            return Ok(());
        }
        if let Some(other) = self.store.find_by_text(text)? {
            let other_pinned = self.get(other)?.pinned;
            self.delete(other)?;
            if other_pinned {
                self.set_pinned(id, true)?;
            }
        }
        let pos = self.position(id)?;
        let source = self.entries[pos].source.clone();
        self.store.update_text(id, text, source.as_deref())?;
        self.entries[pos].text = text.to_owned();
        Ok(())
    }

    pub fn clear(&mut self, keep_pinned: bool) -> Result<()> {
        self.store.clear(keep_pinned)?;
        self.entries.retain(|e| keep_pinned && e.pinned);
        Ok(())
    }

    /// Drops unpinned entries beyond `max_items` or older than `max_age_days`
    /// (by last use). Returns how many were removed.
    pub fn enforce_retention(&mut self, max_items: usize, max_age_days: u32, now: i64) -> Result<usize> {
        let cutoff = (max_age_days > 0).then(|| now - i64::from(max_age_days) * 86_400_000);
        let mut kept = 0usize;
        let mut doomed = Vec::new();
        for e in &self.entries {
            if e.pinned {
                continue;
            }
            let too_old = cutoff.is_some_and(|c| e.last_used_at < c);
            if too_old || kept >= max_items {
                doomed.push(e.id);
            } else {
                kept += 1;
            }
        }
        if !doomed.is_empty() {
            self.store.delete_many(&doomed)?;
            self.entries.retain(|e| !doomed.contains(&e.id));
        }
        Ok(doomed.len())
    }

    /// Pinned matches first, then the rest by recency. Every whitespace-separated
    /// word of `query` must appear (case-insensitive) somewhere in the text.
    pub fn search(&self, query: &str, limit: usize) -> Vec<ItemView> {
        let tokens: Vec<String> = query.split_whitespace().map(lower).collect();
        let mut pinned = Vec::new();
        let mut rest = Vec::new();
        for e in &self.entries {
            if rest.len() >= limit && !e.pinned {
                continue;
            }
            let Some(view) = view_if_match(e, &tokens) else { continue };
            if e.pinned { pinned.push(view) } else { rest.push(view) }
        }
        pinned.extend(rest);
        pinned
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn position(&self, id: i64) -> Result<usize> {
        self.entries.iter().position(|e| e.id == id).ok_or(Error::NotFound(id))
    }
}

/// One-to-one lowercase mapping, so char positions line up with the original.
fn lower(s: &str) -> String {
    s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// Collapses all whitespace runs into single spaces.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(4096));
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn view_if_match(e: &Entry, tokens: &[String]) -> Option<ItemView> {
    let flat = collapse(&e.text);
    let mut start_char = 0;
    if !tokens.is_empty() {
        let hay = lower(&flat);
        let mut first: Option<usize> = None;
        for t in tokens {
            let byte = hay.find(t.as_str())?;
            first = Some(first.map_or(byte, |f| f.min(byte)));
        }
        let first_char = hay[..first.unwrap_or(0)].chars().count();
        if first_char > PREVIEW_LEAD {
            start_char = first_char - PREVIEW_LEAD / 2;
        }
    }
    let mut preview: String = flat.chars().skip(start_char).take(PREVIEW_CHARS).collect();
    if start_char > 0 {
        preview.insert(0, '…');
    }
    Some(ItemView {
        id: e.id,
        preview,
        pinned: e.pinned,
        source: e.source.clone(),
        created_at: e.created_at,
        last_used_at: e.last_used_at,
        chars: e.text.chars().count(),
        lines: e.text.lines().count().max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Vault;

    fn history() -> History {
        History::new(Store::open_in_memory(Vault::from_material(&[1u8; 64]).unwrap()).unwrap())
            .unwrap()
    }

    fn ids(v: &[ItemView]) -> Vec<i64> {
        v.iter().map(|i| i.id).collect()
    }

    #[test]
    fn duplicate_copy_moves_to_top() {
        let mut h = history();
        let a = h.capture("alpha", None, 1).unwrap();
        let b = h.capture("beta", None, 2).unwrap();
        assert_eq!(ids(&h.search("", 10)), vec![b, a]);
        assert_eq!(h.capture("alpha", None, 3).unwrap(), a);
        assert_eq!(ids(&h.search("", 10)), vec![a, b]);
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn search_all_words_case_insensitive_pinned_first() {
        let mut h = history();
        let a = h.capture("Hello World", None, 1).unwrap();
        let b = h.capture("hello there", None, 2).unwrap();
        let _c = h.capture("unrelated", None, 3).unwrap();
        h.set_pinned(a, true).unwrap();
        assert_eq!(ids(&h.search("HELLO", 10)), vec![a, b]);
        assert_eq!(ids(&h.search("hello wor", 10)), vec![a]);
        assert!(h.search("nothing", 10).is_empty());
    }

    #[test]
    fn preview_is_flattened_and_centred_on_match() {
        let mut h = history();
        let text = format!("{}\n\nneedle here", "x ".repeat(200));
        h.capture(&text, None, 1).unwrap();
        let v = &h.search("", 1)[0];
        assert!(!v.preview.contains('\n'));
        assert_eq!(v.lines, 3);
        let v = &h.search("needle", 1)[0];
        assert!(v.preview.starts_with('…'));
        assert!(v.preview.contains("needle"));
    }

    #[test]
    fn retention_keeps_pinned_and_newest() {
        let mut h = history();
        let old_pinned = h.capture("p", None, 1).unwrap();
        h.set_pinned(old_pinned, true).unwrap();
        for i in 0..5 {
            h.capture(&format!("item {i}"), None, 10 + i).unwrap();
        }
        assert_eq!(h.enforce_retention(3, 0, 100).unwrap(), 2);
        let texts: Vec<_> = h.search("", 10).into_iter().map(|v| v.preview).collect();
        assert_eq!(texts, vec!["p", "item 4", "item 3", "item 2"]);

        let day = 86_400_000;
        assert_eq!(h.enforce_retention(100, 1, 14 + day + 1).unwrap(), 3);
        assert_eq!(h.len(), 1, "pinned entry survives age limit");
    }

    #[test]
    fn edit_merges_into_existing_duplicate() {
        let mut h = history();
        let a = h.capture("one", None, 1).unwrap();
        let b = h.capture("two", None, 2).unwrap();
        h.set_pinned(b, true).unwrap();
        h.update_text(a, "two").unwrap();
        assert_eq!(h.len(), 1);
        let e = h.get(a).unwrap();
        assert_eq!(e.text, "two");
        assert!(e.pinned);
        assert!(h.update_text(a, "  ").is_err());
    }

    #[test]
    fn clear_keeps_pinned_when_asked() {
        let mut h = history();
        let a = h.capture("a", None, 1).unwrap();
        h.capture("b", None, 2).unwrap();
        h.set_pinned(a, true).unwrap();
        h.clear(true).unwrap();
        assert_eq!(ids(&h.search("", 10)), vec![a]);
        h.clear(false).unwrap();
        assert_eq!(h.len(), 0);
    }
}
