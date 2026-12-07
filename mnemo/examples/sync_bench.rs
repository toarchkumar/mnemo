//! v0.22.0 (v0220-4): 100K-record 384-dim brain setup for timing
//! `mnemo sync export` and `mnemo sync import` (incremental 500-record delta
//! and full 100K catch-up) plus peak RSS via `/usr/bin/time -l`.
//!
//! ```text
//! cargo run --manifest-path mnemo/Cargo.toml --locked --release --example sync_bench -- /tmp/sync-bench 100000 500
//! MNEMO_PASSPHRASE=sync-bench /usr/bin/time -l mnemo/target/release/mnemo sync --brain /tmp/sync-bench/b.mnemo export /tmp/sync-bench/dir-delta
//! MNEMO_PASSPHRASE=sync-bench /usr/bin/time -l mnemo/target/release/mnemo sync --brain /tmp/sync-bench/a.mnemo import /tmp/sync-bench/dir-delta
//! MNEMO_PASSPHRASE=sync-bench /usr/bin/time -l mnemo/target/release/mnemo sync --brain /tmp/sync-bench/a.mnemo export /tmp/sync-bench/dir-full --since all
//! MNEMO_PASSPHRASE=sync-bench /usr/bin/time -l mnemo/target/release/mnemo sync --brain /tmp/sync-bench/empty.mnemo import /tmp/sync-bench/dir-full
//! ```

use std::path::Path;
use std::time::Instant;

use mnemo_engine::{
    KdfParams, Memory, MemoryPatch, MemoryType, Mnemo, MnemoConfig, SyncCloneOptions,
    SyncExportOptions, SyncInitOptions, Ulid,
};

const PW: &str = "sync-bench";
const DIM: usize = 384;

fn vector(seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..DIM)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32) - 0.5
        })
        .collect()
}

fn fact(text: String, seed: u64) -> Memory {
    Memory::new(text, MemoryType::Semantic, vector(seed))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(
        args.get(1)
            .expect("usage: sync_bench <dir> <records> <delta>"),
    );
    let n: usize = args
        .get(2)
        .expect("usage: sync_bench <dir> <records> <delta>")
        .parse()
        .expect("records count");
    let delta: usize = args
        .get(3)
        .map(|s| s.parse().expect("delta count"))
        .unwrap_or(500);

    std::fs::create_dir_all(dir).unwrap();
    let a_path = dir.join("a.mnemo");
    let b_path = dir.join("b.mnemo");
    let empty_path = dir.join("empty.mnemo");

    let cfg = MnemoConfig {
        dimensions: DIM,
        kdf: KdfParams::fast(),
        ..Default::default()
    };

    // Create empty replica first, init sync, clone to `empty.mnemo` (for 100K full catch-up).
    let t = Instant::now();
    let mut a = Mnemo::create(&a_path, PW, cfg).unwrap();
    a.remember(Memory::scaffold_manifest(DIM)).unwrap();
    a.flush().unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("node-a".into()),
        default_dir: None,
        allow_git_repo: false,
    })
    .unwrap();
    a.sync_clone(
        &empty_path,
        &SyncCloneOptions {
            device_label: Some("node-empty".into()),
        },
    )
    .unwrap();

    // Populate `n` 384-dim facts (1/5 keyed) on A.
    let keyed = n / 5;
    let mut plain: Vec<Ulid> = Vec::with_capacity(n - keyed);
    let mut keys: Vec<Ulid> = Vec::with_capacity(keyed);
    for i in 0..n {
        let text = format!("fact {i}: a base record of the sync benchmark brain");
        if i < keyed {
            let (id, _) = a
                .remember_keyed(fact(text, i as u64 + 1), &format!("bench.key-{i}"))
                .unwrap();
            keys.push(id);
        } else {
            plain.push(a.remember(fact(text, i as u64 + 1)).unwrap());
        }
        if (i + 1) % 25_000 == 0 {
            a.flush().unwrap();
        }
    }
    a.flush().unwrap();
    eprintln!(
        "seeded A with {n} records in {:.2}s",
        t.elapsed().as_secs_f64()
    );

    // Initial base export so A's `exported` table tracks the 100K base records,
    // and `sync_clone` seeds B's `imported` table so B only exports its delta.
    let te = Instant::now();
    let base_dir = dir.join("dir-base");
    let exp = a
        .sync_export(Some(&base_dir), &SyncExportOptions::default())
        .unwrap();
    eprintln!(
        "initial base export: {} records in {} envelope(s) in {:.2}s",
        exp.records_exported,
        exp.envelopes.len(),
        te.elapsed().as_secs_f64()
    );

    // Clone A -> B (B starts with all n records synced cleanly).
    let tc = Instant::now();
    a.sync_clone(
        &b_path,
        &SyncCloneOptions {
            device_label: Some("node-b".into()),
        },
    )
    .unwrap();
    eprintln!("sync_clone A -> B in {:.2}s", tc.elapsed().as_secs_f64());

    // Small concurrent change on A (20 conflicts with B).
    for (j, id) in plain.iter().enumerate().take(20) {
        a.update(
            id,
            MemoryPatch {
                content: Some(format!("concurrent edit on A #{j}")),
                vector: Some(vector(9_000_000 + j as u64)),
                ..Default::default()
            },
        )
        .unwrap();
    }
    a.flush().unwrap();
    a.close().unwrap();

    // Write `delta` changes on B: ~40% new facts, ~25% plain edits (20 conflicting),
    // ~20% keyed rewrites, ~15% deletes.
    let tb = Instant::now();
    let mut b = Mnemo::open(&b_path, PW).unwrap();
    let n_edits = (delta / 4).min(plain.len());
    let n_rewrites = (delta / 5).min(keyed);
    let n_deletes = (delta * 3 / 20).min(keys.len().saturating_sub(n_rewrites));
    let n_new = delta.saturating_sub(n_edits + n_rewrites + n_deletes);

    for (j, id) in plain.iter().enumerate().take(n_edits) {
        b.update(
            id,
            MemoryPatch {
                content: Some(format!("delta edit on B #{j}")),
                vector: Some(vector(2_000_000 + j as u64)),
                ..Default::default()
            },
        )
        .unwrap();
    }
    for j in 0..n_rewrites {
        b.remember_keyed(
            fact(format!("delta key rewrite on B #{j}"), 3_000_000 + j as u64),
            &format!("bench.key-{j}"),
        )
        .unwrap();
    }
    for j in 0..n_deletes {
        b.delete(&keys[n_rewrites + j]).unwrap();
    }
    for j in 0..n_new {
        b.remember(fact(
            format!("delta new fact on B #{j}"),
            4_000_000 + j as u64,
        ))
        .unwrap();
    }
    b.flush().unwrap();
    b.close().unwrap();
    eprintln!(
        "wrote {delta}-record delta on B ({n_new} new, {n_edits} edits, {n_rewrites} key rewrites, {n_deletes} deletes) in {:.2}s",
        tb.elapsed().as_secs_f64()
    );
}
