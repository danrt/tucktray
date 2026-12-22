//! Benchmarks for the paths a user waits on: loading the history at startup,
//! searching it per keystroke, and changing it on a copy, edit or delete.
//!
//! Run with `cargo bench --features bench` (add a filter such as `search` to
//! run one group). Results and the targets they are judged against are kept
//! in `docs/nfr.md`.
//!
//! The history is synthetic but shaped like a heavy user's: mostly short
//! snippets, some paragraphs, a few large blocks of code or logs. It is
//! stored in a real SQLite file (WAL, `secure_delete`) in a temp folder.

use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use tucktray_lib::bench_api::{History, Store, Vault};

/// The popup asks for this many items (`LIST_LIMIT` in `commands.rs`).
const LIST_LIMIT: usize = 300;
/// The default and the largest `max_items` the settings allow.
const SIZES: [usize; 2] = [1_000, 100_000];
/// Appears in about 1 in 100 entries.
const RARE_WORD: &str = "kumquat";

/// Small deterministic generator, so every run benchmarks the same history.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn vocabulary() -> Vec<String> {
    const SYLLABLES: [&str; 16] = [
        "ka", "lo", "mi", "ne", "ru", "sa", "te", "vo", "pri", "dan", "tor", "el", "us", "an",
        "qi", "bo",
    ];
    let mut rng = Rng(0x5eed);
    (0..2_000)
        .map(|_| {
            (0..2 + rng.below(3))
                .map(|_| SYLLABLES[rng.below(SYLLABLES.len())])
                .collect()
        })
        .collect()
}

/// Roughly Zipf-distributed words: a few are everywhere, most are rare.
fn words(rng: &mut Rng, vocab: &[String], count: usize, line_every: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        let r = rng.below(1 << 16) as f64 / f64::from(1 << 16);
        let word = &vocab[(r * r * r * vocab.len() as f64) as usize];
        if i > 0 {
            out.push(if line_every > 0 && i % line_every == 0 {
                '\n'
            } else {
                ' '
            });
        }
        out.push_str(word);
    }
    out
}

/// One entry. 70% short snippets (a few words, a URL), 25% paragraphs,
/// 5% large blocks (5-20 KB). Averages about 0.8 KB.
fn entry(i: usize, rng: &mut Rng, vocab: &[String]) -> String {
    let (count, line_every) = match rng.below(100) {
        0..70 => (2 + rng.below(10), 0),
        70..95 => (40 + rng.below(140), 0),
        _ => (900 + rng.below(2_600), 8),
    };
    let body = if count < 12 && rng.below(4) == 0 {
        format!("https://example.com/{}/{i}", words(rng, vocab, 2, 0))
    } else {
        words(rng, vocab, count, line_every)
    };
    let rare = if rng.below(100) == 0 { RARE_WORD } else { "" };
    // The id keeps every entry unique, so none are merged as duplicates.
    format!("{body} {rare} #{i}")
}

fn open(path: &Path) -> History {
    let vault = Vault::from_material(&[7u8; 64]).unwrap();
    History::new(Store::open(path, vault).unwrap()).unwrap()
}

/// A temp folder holding a history database with `n` entries.
fn fixture(n: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut history = open(&dir.path().join("history.db"));
    let vocab = vocabulary();
    let mut rng = Rng(0xc0ffee ^ n as u64);
    for i in 0..n {
        history
            .capture(&entry(i, &mut rng, &vocab), None, false, i as i64)
            .unwrap();
    }
    dir
}

fn bench_history(c: &mut Criterion) {
    for n in SIZES {
        let dir = fixture(n);
        let db = dir.path().join("history.db");

        // Startup: read every row, decrypt it, build the search keys.
        let mut load = c.benchmark_group("load");
        load.sample_size(10);
        load.bench_function(BenchmarkId::from_parameter(n), |b| {
            b.iter(|| black_box(open(&db)))
        });
        load.finish();

        let mut history = open(&db);

        // One keystroke in the popup's search box, as `commands::search` runs it.
        let mut search = c.benchmark_group(format!("search/{n}"));
        for (name, query) in [
            ("empty", ""),
            ("common", "ka"),
            ("rare", RARE_WORD),
            ("two_words", "lo mi"),
            ("no_match", "zzqx"),
        ] {
            search.bench_function(name, |b| {
                b.iter(|| black_box(history.search(black_box(query), LIST_LIMIT)))
            });
        }
        // What the popup gets when it opens, including turning it into JSON
        // for the web view.
        search.bench_function("empty+json", |b| {
            b.iter(|| serde_json::to_vec(&history.search("", LIST_LIMIT)).unwrap())
        });
        search.finish();

        // Changes, each written through to the database.
        let next = AtomicU64::new(1 << 40);
        let fresh = || {
            let i = next.fetch_add(1, Ordering::Relaxed);
            format!("a new copy number {i}")
        };
        let mut write = c.benchmark_group(format!("write/{n}"));
        // A new copy into a full history, so retention drops the oldest one.
        write.bench_function("capture_new", |b| {
            b.iter(|| {
                let now = next.load(Ordering::Relaxed) as i64;
                history.capture(&fresh(), None, false, now).unwrap();
                history.enforce_retention(n, 0, now).unwrap();
            })
        });
        // Copying something already in the history moves it to the top.
        let repeat = fresh();
        history.capture(&repeat, None, false, 0).unwrap();
        write.bench_function("capture_repeat", |b| {
            b.iter(|| history.capture(&repeat, None, false, 1).unwrap())
        });
        write.bench_function("edit", |b| {
            let id = history.capture(&fresh(), None, false, 1).unwrap();
            b.iter(|| history.update_text(id, &fresh()).unwrap())
        });
        // Only the delete is timed, not the capture that makes something to delete.
        write.bench_function("delete", |b| {
            b.iter_custom(|iters| {
                let mut timed = Duration::ZERO;
                for _ in 0..iters {
                    let id = history.capture(&fresh(), None, false, 1).unwrap();
                    let start = Instant::now();
                    history.delete(id).unwrap();
                    timed += start.elapsed();
                }
                timed
            })
        });
        write.finish();
    }
}

criterion_group!(benches, bench_history);
criterion_main!(benches);
