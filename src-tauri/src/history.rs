//! In-memory view of the history, kept in sync with the encrypted [`Store`].
//!
//! Everything is decrypted once at startup and held in RAM, so search never
//! touches the disk and never needs a plaintext index.

use memchr::memmem::Finder;
use serde::Serialize;

use crate::{
    error::{Error, Result},
    store::{Entry, Store},
};

const PREVIEW_CHARS: usize = 240;
/// When a match is further in than this, the preview starts near the match.
const PREVIEW_LEAD: usize = 60;
/// From this many entries, search splits the rows across threads. Below it,
/// starting threads costs more than they save.
const PARALLEL_FROM: usize = 10_000;
const MAX_THREADS: usize = 8;

/// What the popup list shows for one entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemView {
    pub id: i64,
    /// Empty for private items: the list shows them masked.
    pub preview: String,
    pub pinned: bool,
    pub private: bool,
    pub source: Option<String>,
    pub created_at: i64,
    pub last_used_at: i64,
    /// 0 for private items, whose length is not shown.
    pub chars: usize,
    pub lines: usize,
}

pub struct History {
    store: Store,
    /// Most recently used first.
    rows: Vec<Row>,
}

/// An entry plus its precomputed search key (lowercased, whitespace collapsed).
/// The key has the same number of chars as the collapsed text, so match
/// positions in it map directly onto the preview.
struct Row {
    entry: Entry,
    key: String,
}

impl Row {
    fn new(entry: Entry) -> Self {
        let key = lower(&collapse(&entry.text));
        Self { entry, key }
    }
}

impl History {
    pub fn new(store: Store) -> Result<Self> {
        let rows = store.load_all()?.into_iter().map(Row::new).collect();
        Ok(Self { store, rows })
    }

    pub fn get(&self, id: i64) -> Result<&Entry> {
        self.rows
            .iter()
            .find(|r| r.entry.id == id)
            .map(|r| &r.entry)
            .ok_or(Error::NotFound(id))
    }

    /// Records a copy; `private` when the copying app marked it so. A repeat
    /// of existing text moves that entry to the top, and a private repeat
    /// makes the entry private. Returns the entry id.
    pub fn capture(
        &mut self,
        text: &str,
        source: Option<&str>,
        private: bool,
        now: i64,
    ) -> Result<i64> {
        if let Some(id) = self.store.find_by_text(text)? {
            self.use_item(id, now)?;
            if private && !self.rows[0].entry.private {
                let e = &self.rows[0].entry;
                self.store
                    .update_text(id, &e.text, e.source.as_deref(), true)?;
                self.rows[0].entry.private = true;
            }
            return Ok(id);
        }
        let id = self.store.insert(text, source, private, now)?;
        self.rows.insert(
            0,
            Row::new(Entry {
                id,
                text: text.to_owned(),
                source: source.map(str::to_owned),
                pinned: false,
                private,
                created_at: now,
                last_used_at: now,
            }),
        );
        Ok(id)
    }

    /// Marks an entry as just used, moving it to the top.
    pub fn use_item(&mut self, id: i64, now: i64) -> Result<()> {
        let pos = self.position(id)?;
        self.store.touch(id, now)?;
        let mut r = self.rows.remove(pos);
        r.entry.last_used_at = now;
        self.rows.insert(0, r);
        Ok(())
    }

    pub fn set_pinned(&mut self, id: i64, pinned: bool) -> Result<()> {
        let pos = self.position(id)?;
        self.store.set_pinned(id, pinned)?;
        self.rows[pos].entry.pinned = pinned;
        Ok(())
    }

    pub fn delete(&mut self, id: i64) -> Result<()> {
        let pos = self.position(id)?;
        self.store.delete(id)?;
        self.rows.remove(pos);
        Ok(())
    }

    /// Replaces an entry's text. If the new text equals another entry, the two
    /// are merged: the edited entry stays, the other is removed (keeping its
    /// pin, and its private mark).
    pub fn update_text(&mut self, id: i64, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            return Err(Error::Invalid("an item cannot be empty".into()));
        }
        let pos = self.position(id)?;
        if self.rows[pos].entry.text == text {
            return Ok(());
        }
        let mut private = self.rows[pos].entry.private;
        if let Some(other) = self.store.find_by_text(text)? {
            let (other_pinned, other_private) = {
                let o = self.get(other)?;
                (o.pinned, o.private)
            };
            self.delete(other)?;
            if other_pinned {
                self.set_pinned(id, true)?;
            }
            private |= other_private;
        }
        let pos = self.position(id)?;
        let mut entry = self.rows[pos].entry.clone();
        self.store
            .update_text(id, text, entry.source.as_deref(), private)?;
        entry.private = private;
        entry.text = text.to_owned();
        self.rows[pos] = Row::new(entry);
        Ok(())
    }

    pub fn clear(&mut self, keep_pinned: bool) -> Result<()> {
        self.store.clear(keep_pinned)?;
        self.rows.retain(|r| keep_pinned && r.entry.pinned);
        Ok(())
    }

    /// Drops unpinned entries beyond `max_items` or older than `max_age_days`
    /// (by last use). Returns how many were removed.
    pub fn enforce_retention(
        &mut self,
        max_items: usize,
        max_age_days: u32,
        now: i64,
    ) -> Result<usize> {
        let cutoff = (max_age_days > 0).then(|| now - i64::from(max_age_days) * 86_400_000);
        let mut kept = 0usize;
        let mut doomed = Vec::new();
        for e in self.rows.iter().map(|r| &r.entry) {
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
            let doomed: std::collections::HashSet<i64> = doomed.iter().copied().collect();
            self.rows.retain(|r| !doomed.contains(&r.entry.id));
        }
        Ok(doomed.len())
    }

    /// Deletes unpinned private entries last used `keep_ms` or more before
    /// `now`. Returns how many were removed.
    pub fn expire_private(&mut self, keep_ms: i64, now: i64) -> Result<usize> {
        let doomed: Vec<i64> = self
            .rows
            .iter()
            .map(|r| &r.entry)
            .filter(|e| e.private && !e.pinned && e.last_used_at + keep_ms <= now)
            .map(|e| e.id)
            .collect();
        if !doomed.is_empty() {
            self.store.delete_many(&doomed)?;
            self.rows
                .retain(|r| !(r.entry.private && doomed.contains(&r.entry.id)));
        }
        Ok(doomed.len())
    }

    /// When the next unpinned private entry is due to be deleted.
    pub fn next_private_expiry(&self, keep_ms: i64) -> Option<i64> {
        self.rows
            .iter()
            .map(|r| &r.entry)
            .filter(|e| e.private && !e.pinned)
            .map(|e| e.last_used_at + keep_ms)
            .min()
    }

    /// Pinned matches first, then the rest by recency. Every whitespace-separated
    /// word of `query` must appear (case-insensitive) somewhere in the text.
    /// Private entries never match a query: watching the list while typing
    /// would reveal what they contain. They are listed when it is empty.
    pub fn search(&self, query: &str, limit: usize) -> Vec<ItemView> {
        let threads = if self.rows.len() < PARALLEL_FROM {
            1
        } else {
            std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS))
        };
        self.search_with(query, limit, threads)
    }

    fn search_with(&self, query: &str, limit: usize, threads: usize) -> Vec<ItemView> {
        let tokens: Vec<String> = query.split_whitespace().map(lower).collect();
        let finders: Vec<Finder> = tokens.iter().map(|t| Finder::new(t.as_bytes())).collect();
        let hits: Vec<Hit> = if threads <= 1 || self.rows.is_empty() {
            scan(&self.rows, 0, &finders, limit)
        } else {
            let chunk = self.rows.len().div_ceil(threads);
            std::thread::scope(|s| {
                let finders = &finders;
                let handles: Vec<_> = self
                    .rows
                    .chunks(chunk)
                    .enumerate()
                    .map(|(i, rows)| s.spawn(move || scan(rows, i * chunk, finders, limit)))
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("search thread panicked"))
                    .collect()
            })
        };
        // Previews only for what is returned: building one flattens the whole text.
        let mut pinned = Vec::new();
        let mut rest = Vec::new();
        for hit in hits {
            let r = &self.rows[hit.index];
            if r.entry.pinned {
                pinned.push(view(r, hit.first));
            } else if rest.len() < limit {
                rest.push(view(r, hit.first));
            }
        }
        pinned.extend(rest);
        pinned
    }

    // Public only to the benchmarks, which have no use for `is_empty`.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    fn position(&self, id: i64) -> Result<usize> {
        self.rows
            .iter()
            .position(|r| r.entry.id == id)
            .ok_or(Error::NotFound(id))
    }
}

/// One-to-one lowercase mapping, so char positions line up with the original.
fn lower(s: &str) -> String {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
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

/// A matching row, by its position in `rows`.
struct Hit {
    index: usize,
    /// Byte offset in the search key of the earliest matching word.
    first: Option<usize>,
}

/// The matching rows of a slice in order: every pinned one, and the first
/// `limit` others. `offset` is the slice's position in the whole history.
fn scan(rows: &[Row], offset: usize, finders: &[Finder], limit: usize) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut unpinned = 0;
    for (i, r) in rows.iter().enumerate() {
        if unpinned >= limit && !r.entry.pinned {
            continue;
        }
        if r.entry.private && !finders.is_empty() {
            continue;
        }
        let Some(first) = first_match(&r.key, finders) else {
            continue;
        };
        if !r.entry.pinned {
            unpinned += 1;
        }
        hits.push(Hit {
            index: offset + i,
            first,
        });
    }
    hits
}

/// `None` if a word is missing, else where the earliest one starts (also
/// `None` inside when there are no words). A match of valid UTF-8 starts on a
/// char boundary, so the offset can be used to slice the key.
fn first_match(key: &str, finders: &[Finder]) -> Option<Option<usize>> {
    let mut first: Option<usize> = None;
    for f in finders {
        let byte = f.find(key.as_bytes())?;
        first = Some(first.map_or(byte, |b| b.min(byte)));
    }
    Some(first)
}

fn view(r: &Row, first: Option<usize>) -> ItemView {
    let e = &r.entry;
    if e.private {
        return ItemView {
            id: e.id,
            preview: String::new(),
            pinned: e.pinned,
            private: true,
            source: e.source.clone(),
            created_at: e.created_at,
            last_used_at: e.last_used_at,
            chars: 0,
            lines: 1,
        };
    }
    let mut start_char = 0;
    if let Some(byte) = first {
        let first_char = r.key[..byte].chars().count();
        if first_char > PREVIEW_LEAD {
            start_char = first_char - PREVIEW_LEAD / 2;
        }
    }
    let flat = collapse(&e.text);
    let mut preview: String = flat.chars().skip(start_char).take(PREVIEW_CHARS).collect();
    if start_char > 0 {
        preview.insert(0, '…');
    }
    ItemView {
        id: e.id,
        preview,
        pinned: e.pinned,
        private: false,
        source: e.source.clone(),
        created_at: e.created_at,
        last_used_at: e.last_used_at,
        chars: e.text.chars().count(),
        lines: e.text.lines().count().max(1),
    }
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
        let a = h.capture("alpha", None, false, 1).unwrap();
        let b = h.capture("beta", None, false, 2).unwrap();
        assert_eq!(ids(&h.search("", 10)), vec![b, a]);
        assert_eq!(h.capture("alpha", None, false, 3).unwrap(), a);
        assert_eq!(ids(&h.search("", 10)), vec![a, b]);
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn search_all_words_case_insensitive_pinned_first() {
        let mut h = history();
        let a = h.capture("Hello World", None, false, 1).unwrap();
        let b = h.capture("hello there", None, false, 2).unwrap();
        let _c = h.capture("unrelated", None, false, 3).unwrap();
        h.set_pinned(a, true).unwrap();
        assert_eq!(ids(&h.search("HELLO", 10)), vec![a, b]);
        assert_eq!(ids(&h.search("hello wor", 10)), vec![a]);
        assert!(h.search("nothing", 10).is_empty());
    }

    #[test]
    fn parallel_search_matches_single_threaded() {
        let mut h = history();
        for i in 0..200 {
            let word = if i % 3 == 0 { "fizz" } else { "buzz" };
            let id = h
                .capture(&format!("item {i} {word}"), None, false, i)
                .unwrap();
            if i % 17 == 0 {
                h.set_pinned(id, true).unwrap();
            }
        }
        for query in ["", "fizz", "BUZZ", "item 1", "1 fizz", "nothing"] {
            for limit in [0, 1, 5, 50, 500] {
                let one = h.search_with(query, limit, 1);
                for threads in [2, 3, 7, 300] {
                    let many = h.search_with(query, limit, threads);
                    assert_eq!(ids(&one), ids(&many), "{query:?} limit {limit} x{threads}");
                    let previews =
                        |v: &[ItemView]| v.iter().map(|i| i.preview.clone()).collect::<Vec<_>>();
                    assert_eq!(previews(&one), previews(&many));
                }
            }
        }
    }

    #[test]
    fn preview_is_flattened_and_centred_on_match() {
        let mut h = history();
        let text = format!("{}\n\nneedle here", "x ".repeat(200));
        h.capture(&text, None, false, 1).unwrap();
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
        let old_pinned = h.capture("p", None, false, 1).unwrap();
        h.set_pinned(old_pinned, true).unwrap();
        for i in 0..5 {
            h.capture(&format!("item {i}"), None, false, 10 + i)
                .unwrap();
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
        let a = h.capture("one", None, false, 1).unwrap();
        let b = h.capture("two", None, false, 2).unwrap();
        h.set_pinned(b, true).unwrap();
        h.update_text(a, "two").unwrap();
        assert_eq!(h.len(), 1);
        let e = h.get(a).unwrap();
        assert_eq!(e.text, "two");
        assert!(e.pinned);
        assert!(h.update_text(a, "  ").is_err());
    }

    /// Timing check at scale. Run with:
    /// `cargo test --release -- --ignored --nocapture scale`
    #[test]
    #[ignore]
    fn scale_10k_items() {
        use std::time::Instant;
        const N: usize = 10_000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        let material = [5u8; 64];
        {
            let store = Store::open(&path, Vault::from_material(&material).unwrap()).unwrap();
            let mut h = History::new(store).unwrap();
            let t = Instant::now();
            for i in 0..N {
                let text = format!(
                    "item {i}: the quick brown fox jumps over the lazy dog {} {}",
                    "lorem ipsum dolor sit amet ".repeat(i % 20),
                    if i % 97 == 0 { "needle" } else { "" }
                );
                h.capture(&text, Some("bench.exe"), false, i as i64)
                    .unwrap();
            }
            println!("capture {N}:         {:?} total", t.elapsed());
        }
        let t = Instant::now();
        let h = History::new(Store::open(&path, Vault::from_material(&material).unwrap()).unwrap())
            .unwrap();
        println!("startup load+decrypt: {:?}", t.elapsed());
        assert_eq!(h.len(), N);
        for q in ["", "fox", "needle", "item 9999", "no such text anywhere"] {
            let t = Instant::now();
            let n = h.search(q, 300).len();
            println!("search {q:<22} {:>4} rows in {:?}", n, t.elapsed());
        }
    }

    /// Fills a real (DPAPI-keyed) data folder for manual testing:
    /// `TUCKTRAY_SEED_DIR=<dir> cargo test --release -- --ignored seed_data_dir`
    /// then run the app with `TUCKTRAY_DATA_DIR=<dir>`.
    #[test]
    #[ignore]
    fn seed_data_dir() {
        let Some(dir) = std::env::var_os("TUCKTRAY_SEED_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let vault =
            Vault::load_or_create(&dir.join("key.bin"), crate::platform::protector().as_ref())
                .unwrap();
        let mut h = History::new(Store::open(&dir.join("history.db"), vault).unwrap()).unwrap();
        let n: i64 = std::env::var("TUCKTRAY_SEED_COUNT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10_000);
        let now = crate::now_ms();
        for i in 0..n {
            let text = format!(
                "seed item {i}: {}",
                "sample clipboard text ".repeat((i % 15) as usize + 1)
            );
            // Every 7th is a private one, as a password manager would copy.
            let private = i % 7 == 3;
            h.capture(&text, Some("seed.exe"), private, now - (n - i) * 1000)
                .unwrap();
        }
        println!("seeded {} items into {}", h.len(), dir.display());
    }

    #[test]
    fn private_items_expire_unless_pinned() {
        let mut h = history();
        let pw = h.capture("hunter2", None, true, 1_000).unwrap();
        let kept = h.capture("pinned pw", None, true, 1_000).unwrap();
        h.set_pinned(kept, true).unwrap();
        let plain = h.capture("plain", None, false, 1_000).unwrap();
        assert_eq!(h.next_private_expiry(500), Some(1_500));
        assert_eq!(h.expire_private(500, 1_499).unwrap(), 0);
        // Using it again restarts the countdown.
        h.use_item(pw, 1_200).unwrap();
        assert_eq!(h.expire_private(500, 1_500).unwrap(), 0);
        assert_eq!(h.expire_private(500, 1_700).unwrap(), 1);
        assert!(h.get(pw).is_err());
        assert!(h.get(kept).is_ok() && h.get(plain).is_ok());
        assert_eq!(h.next_private_expiry(500), None);
    }

    #[test]
    fn private_items_are_masked_and_never_match_a_search() {
        let mut h = history();
        let pw = h.capture("hunter2", Some("KeePassXC"), true, 1).unwrap();
        let v = &h.search("", 10)[0];
        assert_eq!(v.id, pw);
        assert!(v.private && v.preview.is_empty() && v.chars == 0);
        assert!(h.search("hunter", 10).is_empty());
        // Copying the same text again, marked private, makes an entry private.
        let note = h.capture("open sesame", None, false, 2).unwrap();
        assert_eq!(h.capture("open sesame", None, true, 3).unwrap(), note);
        assert!(h.get(note).unwrap().private);
        // An edit keeps the mark.
        h.update_text(note, "open sesame 2").unwrap();
        assert!(h.get(note).unwrap().private);
    }

    #[test]
    fn clear_keeps_pinned_when_asked() {
        let mut h = history();
        let a = h.capture("a", None, false, 1).unwrap();
        h.capture("b", None, false, 2).unwrap();
        h.set_pinned(a, true).unwrap();
        h.clear(true).unwrap();
        assert_eq!(ids(&h.search("", 10)), vec![a]);
        h.clear(false).unwrap();
        assert_eq!(h.len(), 0);
    }
}
