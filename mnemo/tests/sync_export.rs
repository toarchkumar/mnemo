//! Integration tests for v0.22.0 step 2: `_mnemo.sync` cache state, hooks,
//! `group_key` leak checks across every public/CLI surface, `put_tombstone`
//! visibility inheritance, `MNSYNC1` envelope codec, copy-file guard,
//! `sync_clone`, `sync_new_replica`, `sync_rebind`, `sync_set_dir`, and
//! chunked `sync_export` (`RB-021.1..5`, `RB-021.7`, `REV-024.1..3`).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    open_envelope_bytes, read_envelope_bounded, visibility_of, CachePutOpts, Embedder,
    EmbedderIdentity, KdfParams, Memory, MemoryPatch, MemoryType, MergeOptions, MergeSecret, Mnemo,
    MnemoConfig, RecallRequest, SharedMnemo, SharedOptions, SyncCloneOptions, SyncExportOptions,
    SyncImportOptions, SyncInitOptions, SyncNewReplicaOptions, SyncOriginStatus, SyncSince,
    TaskSpec, ThreadTurn, TurnPolicy, Ulid, MNEMO_META_KEY, MNEMO_META_KIND,
    MNEMO_META_KIND_TOMBSTONE, MNEMO_META_TOMBSTONE_OF, MNEMO_META_TURN_ID, MNEMO_META_VISIBILITY,
    THREAD_TURN_CHUNK_BYTES,
};
use serde_json::Value;

const PASS: &str = "sync-test-passphrase";
const DIMS: usize = 8;

fn cfg() -> MnemoConfig {
    MnemoConfig {
        dimensions: DIMS,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn vec_for(seed: u32) -> Vec<f32> {
    let mut v: Vec<f32> = (0..DIMS)
        .map(|i| ((seed as f32 + 1.0) * (i as f32 + 1.0) * 0.13).sin())
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    for x in &mut v {
        *x /= norm;
    }
    v
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn base64_std(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = bytes.get(i + 1).copied().unwrap_or(0) as u32;
        let b2 = bytes.get(i + 2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if i + 1 < bytes.len() {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if i + 2 < bytes.len() {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}

fn assert_no_key_leak(surface: &str, bytes: &[u8], group_key: &[u8; 32]) {
    assert!(
        !bytes.windows(group_key.len()).any(|w| w == group_key),
        "raw group_key bytes leaked in {surface}"
    );
    let text = String::from_utf8_lossy(bytes);
    let h_lo = hex_lower(group_key);
    let h_hi = hex_upper(group_key);
    let b64 = base64_std(group_key);
    assert!(
        !text.contains(&h_lo),
        "lowercase hex group_key leaked in {surface}"
    );
    assert!(
        !text.contains(&h_hi),
        "uppercase hex group_key leaked in {surface}"
    );
    assert!(!text.contains(&b64), "base64 group_key leaked in {surface}");
    assert!(
        !text.contains("_mnemo.sync"),
        "reserved _mnemo.sync namespace leaked in {surface}"
    );
    assert!(
        !text.contains("group_key"),
        "group_key field name leaked in {surface}"
    );
}

fn run_cli(args: &[&str]) -> Vec<u8> {
    let bin = env!("CARGO_BIN_EXE_mnemo");
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .env("MNEMO_PASSPHRASE", PASS)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("TERM", "xterm-256color")
        .output()
        .expect("run mnemo CLI");
    assert!(
        out.status.success(),
        "mnemo {:?} failed ({}):\nstdout: {}\nstderr: {}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut combined = out.stdout;
    combined.extend_from_slice(&out.stderr);
    combined
}

/// Spawn `mnemo inspect`, fetch `/api/about`, `/api/memories`, and `/api/keys`,
/// verify no `group_key` leak, and terminate the local server cleanly.
fn assert_inspect_web_has_no_key_leak(brain: &Path, group_key: &[u8; 32]) {
    let bin = env!("CARGO_BIN_EXE_mnemo");
    let mut child = Command::new(bin)
        .args(["inspect", "--idle-timeout", "15s", brain.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("MNEMO_PASSPHRASE", PASS)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .spawn()
        .expect("spawn mnemo inspect");

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut url = None;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 {
        if let Some(pos) = line.find("http://127.0.0.1:") {
            url = Some(line[pos..].trim().to_string());
            break;
        }
        line.clear();
    }
    let url = url.expect("mnemo inspect did not print a localhost URL");
    // Format: http://127.0.0.1:<port>/#c=<code> (or ?c=<code>)
    let after_scheme = url.strip_prefix("http://").unwrap();
    let (host_port, rest) = after_scheme.split_once('/').unwrap();
    let code = rest
        .split("c=")
        .nth(1)
        .map(|s| s.split(['&', '#', ' ']).next().unwrap_or(""))
        .expect("inspect URL should carry one-time code c=");

    let http_get = |path: &str| -> Vec<u8> {
        let mut stream = TcpStream::connect(host_port).expect("connect inspect");
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).unwrap();
        resp
    };

    // Exchange one-time code for session token via GET /api/session?c=<code>.
    let sess = http_get(&format!("/api/session?c={code}"));
    let sess_str = String::from_utf8_lossy(&sess);
    assert!(
        sess_str.starts_with("HTTP/1.1 200"),
        "inspect /api/session failed: {sess_str}"
    );
    let sess_body = sess_str.split("\r\n\r\n").nth(1).unwrap();
    let sess_json: Value = serde_json::from_str(sess_body).unwrap();
    let tok = sess_json["token"].as_str().unwrap();

    let about_resp = http_get(&format!("/api/about?t={tok}"));
    assert!(String::from_utf8_lossy(&about_resp).starts_with("HTTP/1.1 200"));
    assert_no_key_leak("mnemo inspect GET /api/about", &about_resp, group_key);

    let mems_resp = http_get(&format!("/api/memories?t={tok}&visibility=all"));
    let mems_str = String::from_utf8_lossy(&mems_resp);
    assert!(mems_str.starts_with("HTTP/1.1 200"));
    assert!(
        mems_str.contains("public fact") && mems_str.contains("private fact"),
        "inspect /api/memories should return real memories"
    );
    assert_no_key_leak("mnemo inspect GET /api/memories", &mems_resp, group_key);

    let keys_resp = http_get(&format!("/api/keys?t={tok}"));
    assert!(String::from_utf8_lossy(&keys_resp).starts_with("HTTP/1.1 200"));
    assert_no_key_leak("mnemo inspect GET /api/keys", &keys_resp, group_key);

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn group_key_never_leaks_across_any_public_or_cli_surface() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("brain.mnemo");
    let sync_dir = tmp.path().join("sync");
    let compacted = tmp.path().join("compacted.mnemo");
    let rekeyed = tmp.path().join("rekeyed.mnemo");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.remember_keyed(
        Memory::new("public fact", MemoryType::Semantic, vec_for(1)).with_visibility("public"),
        "fact.public",
    )
    .unwrap();
    db.remember_keyed(
        Memory::new("team fact", MemoryType::Semantic, vec_for(2)),
        "fact.team",
    )
    .unwrap();
    db.remember_keyed(
        Memory::new("private fact", MemoryType::Semantic, vec_for(3)).with_visibility("private"),
        "fact.private",
    )
    .unwrap();
    db.flush().unwrap();

    let init = db
        .sync_init(&SyncInitOptions {
            device_label: Some("macbook-pro".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();
    assert_eq!(init.state.key_epoch, 1);
    assert_eq!(init.state.origin_status, SyncOriginStatus::Bound);

    let (gid, group_key, epoch, sync_key) = db.__sync_keys_for_testing().unwrap().unwrap();
    assert_eq!(epoch, 1);

    let exp = db.sync_export(None, &SyncExportOptions::default()).unwrap();
    assert_eq!(exp.envelopes.len(), 3); // public, team, private

    // 1. Engine Rust APIs never expose `_mnemo.sync` or `group_key`.
    let mems = db.memories().unwrap();
    assert_eq!(mems.len(), 3, "_mnemo.sync must never be a catalog Memory");
    assert_eq!(db.len(), 3);
    assert_eq!(db.kind_counts().unwrap().facts, 3);
    assert_no_key_leak(
        "Mnemo::memories JSON",
        &serde_json::to_vec(&mems).unwrap(),
        &group_key,
    );

    let hits = db
        .recall(&RecallRequest::new(vec_for(1)).top_k(10))
        .unwrap();
    assert_no_key_leak(
        "Mnemo::recall Debug",
        format!("{hits:?}").as_bytes(),
        &group_key,
    );

    let stats = db.stats();
    assert_no_key_leak(
        "Mnemo::stats Debug",
        format!("{stats:?}").as_bytes(),
        &group_key,
    );

    let info = db.sync_state_info().unwrap().unwrap();
    assert_no_key_leak(
        "SyncStateInfo JSON",
        &serde_json::to_vec(&info).unwrap(),
        &group_key,
    );
    assert_no_key_leak(
        "SyncStateInfo Debug",
        format!("{info:?}").as_bytes(),
        &group_key,
    );

    // Public cache API refuses `_mnemo.sync`, hides it from stats, and keeps it on purge.
    assert!(db.cache_get("_mnemo.sync", "state").is_err());
    assert!(db
        .cache_put("_mnemo.sync", "state", b"x", CachePutOpts::default())
        .is_err());
    assert!(db.cache_purge(Some("_mnemo.sync"), false).is_err());
    let cstats = db.cache_stats(None);
    assert_eq!(cstats.entries, 0);
    assert_eq!(cstats.bytes, 0);
    assert_eq!(db.cache_purge(None, false).unwrap(), 0);
    assert!(db.sync_state_info().unwrap().is_some());

    // verify_report passes cleanly with `_mnemo.sync` present.
    assert_eq!(db.verify_report().unwrap().records, 3);

    // compact_file & export_rekeyed preserve `_mnemo.sync` and `group_key` (RB-021.1/2).
    db.export_rekeyed(&rekeyed, "different-pass", KdfParams::fast())
        .unwrap();
    db.close().unwrap();

    std::fs::copy(&brain, &compacted).unwrap();
    Mnemo::compact_file(compacted.to_str().unwrap(), PASS).unwrap();
    let mut cdb = Mnemo::open(&compacted, PASS).unwrap();
    let cinfo = cdb.sync_state_info().unwrap().unwrap();
    assert_eq!(cinfo.group_id, init.state.group_id);
    assert_eq!(cinfo.mailbox_id, init.state.mailbox_id);
    let (cgid, cgk, _, csk) = cdb.__sync_keys_for_testing().unwrap().unwrap();
    assert_eq!(cgid, gid);
    assert_eq!(cgk, group_key);
    assert_eq!(csk, sync_key);
    cdb.close().unwrap();

    let mut rdb = Mnemo::open(&rekeyed, "different-pass").unwrap();
    let (rgid, rgk, _, rsk) = rdb.__sync_keys_for_testing().unwrap().unwrap();
    assert_eq!(rgid, gid);
    assert_eq!(rgk, group_key);
    assert_eq!(rsk, sync_key);
    rdb.close().unwrap();

    // 2. CLI surfaces (human + JSON + export --git + export --visibility all + live inspect).
    let bstr = brain.to_str().unwrap();
    for args in [
        vec!["export", "--git", bstr],
        vec!["export", "--visibility", "all", bstr],
        vec!["export", "--format", "jsonl", "--visibility", "all", bstr],
        vec!["about", bstr],
        vec!["about", "--format", "json", bstr],
        vec!["boot", bstr],
        vec!["boot", "--format", "json", bstr],
        vec!["list", "--visibility", "all", bstr],
        vec!["list", "--visibility", "all", "--format", "json", bstr],
        vec!["stats", bstr],
        vec!["stats", "--format", "json", bstr],
        vec!["info", bstr],
    ] {
        let out = run_cli(&args);
        assert_no_key_leak(&format!("CLI {args:?}"), &out, &group_key);
    }
    assert_inspect_web_has_no_key_leak(&brain, &group_key);
}

#[test]
fn put_tombstone_inherits_visibility_and_isolates_envelopes() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("vis.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.sync_init(&SyncInitOptions::default()).unwrap();

    let pub_id = db
        .remember_keyed(
            Memory::new("pub secret", MemoryType::Semantic, vec_for(1)).with_visibility("public"),
            "k.pub",
        )
        .unwrap()
        .0;
    let team_id = db
        .remember_keyed(
            Memory::new("team secret", MemoryType::Semantic, vec_for(2)),
            "k.team",
        )
        .unwrap()
        .0;
    let priv_id = db
        .remember_keyed(
            Memory::new("private secret", MemoryType::Semantic, vec_for(3))
                .with_visibility("private"),
            "k.priv",
        )
        .unwrap()
        .0;
    db.flush().unwrap();

    db.delete(&pub_id).unwrap();
    db.delete(&team_id).unwrap();
    db.delete(&priv_id).unwrap();
    db.flush().unwrap();

    let tombs: Vec<Memory> = db
        .memories()
        .unwrap()
        .into_iter()
        .filter(|m| {
            m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str)
                == Some(MNEMO_META_KIND_TOMBSTONE)
        })
        .collect();
    assert_eq!(tombs.len(), 3);
    let vis_by_target: HashMap<String, String> = tombs
        .iter()
        .map(|t| {
            (
                t.metadata[MNEMO_META_TOMBSTONE_OF]
                    .as_str()
                    .unwrap()
                    .to_string(),
                visibility_of(t).to_string(),
            )
        })
        .collect();
    assert_eq!(vis_by_target[&pub_id.to_string()], "public");
    assert_eq!(vis_by_target[&team_id.to_string()], "team");
    assert_eq!(vis_by_target[&priv_id.to_string()], "private");

    let (gid, _, epoch, sync_key) = db.__sync_keys_for_testing().unwrap().unwrap();
    let report = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(report.envelopes.len(), 3);
    for env in &report.envelopes {
        let bytes = read_envelope_bounded(std::fs::File::open(&env.path).unwrap()).unwrap();
        let opened = open_envelope_bytes(&bytes, &gid, epoch, &sync_key).unwrap();
        assert_eq!(opened.payload.visibility, env.visibility);
        assert_eq!(opened.memories.len(), 1);
        assert_eq!(visibility_of(&opened.memories[0]), env.visibility);
        // Ensure private tombstone key never appears in a team envelope.
        if env.visibility == "team" {
            let s = serde_json::to_string(&opened.memories).unwrap();
            assert!(!s.contains("k.priv"));
            assert!(!s.contains("k.pub"));
        }
    }
}

#[test]
fn apply_snapshot_resets_export_cursor_and_keeps_local_seq_monotonic() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("pitr.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.sync_init(&SyncInitOptions::default()).unwrap();

    let id_a = db
        .remember(Memory::new("fact A", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    db.flush().unwrap();
    let snap_with_a = db.snapshots().last().unwrap().txn_id;

    let exp1 = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp1.local_seq, 1);

    let id_b = db
        .remember(Memory::new("fact B", MemoryType::Semantic, vec_for(2)))
        .unwrap();
    db.delete(&id_a).unwrap();
    db.flush().unwrap();
    let exp2 = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp2.local_seq, 2);

    // Restore back to snapshot with fact A (before B and before A was deleted).
    db.restore_to(snap_with_a).unwrap();
    let info = db.sync_state_info().unwrap().unwrap();
    assert_eq!(info.local_seq, 2, "restore_to must never rewind local_seq");
    assert_eq!(info.export_cursor, 0, "restore_to must reset export_cursor");
    assert!(db.get(&id_a).is_ok());
    assert!(db.get(&id_b).is_err());

    // Next export must advance to seq 3 and re-export restored fact A.
    let (gid, _, epoch, sync_key) = db.__sync_keys_for_testing().unwrap().unwrap();
    let exp3 = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp3.local_seq, 3);
    assert_eq!(exp3.envelopes.len(), 1);
    assert_eq!(exp3.envelopes[0].seq, 3);
    let bytes =
        read_envelope_bounded(std::fs::File::open(&exp3.envelopes[0].path).unwrap()).unwrap();
    let opened = open_envelope_bytes(&bytes, &gid, epoch, &sync_key).unwrap();
    assert!(opened.memories.iter().any(|m| m.id == id_a));
}

#[test]
fn merge_files_refuses_mismatched_group_and_mints_fresh_replica_on_match() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("base.mnemo");
    let copy_mismatch = tmp.path().join("mismatch.mnemo");
    let merged_bad = tmp.path().join("merged_bad.mnemo");
    let clone_b = tmp.path().join("clone_b.mnemo");
    let merged_ok = tmp.path().join("merged_ok.mnemo");
    let copy_uninit = tmp.path().join("uninit.mnemo");
    let merged_one_sided = tmp.path().join("merged_one_sided.mnemo");
    let sync_dir = tmp.path().join("sync");

    // Create base brain and copy BEFORE sync_init so salts match.
    let mut db = Mnemo::create(&base, PASS, cfg()).unwrap();
    db.remember(Memory::new("shared root", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    std::fs::copy(&base, &copy_mismatch).unwrap();
    std::fs::copy(&base, &copy_uninit).unwrap();

    // Initialize separate groups on base and copy_mismatch.
    let mut da = Mnemo::open(&base, PASS).unwrap();
    let init_a = da
        .sync_init(&SyncInitOptions {
            device_label: Some("host-a".into()),
            default_dir: None,
            allow_git_repo: false,
        })
        .unwrap();
    da.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    da.remember(Memory::new("a2", MemoryType::Semantic, vec_for(2)))
        .unwrap();
    da.flush().unwrap();
    da.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(da.sync_state_info().unwrap().unwrap().local_seq, 2);

    // Clone A -> B (matching group_id), write on B, export seq 1 on B.
    let clone_rep = da
        .sync_clone(
            &clone_b,
            &SyncCloneOptions {
                device_label: Some("host-b".into()),
            },
        )
        .unwrap();
    da.close().unwrap();

    let mut dm = Mnemo::open(&copy_mismatch, PASS).unwrap();
    dm.sync_init(&SyncInitOptions::default()).unwrap();
    dm.close().unwrap();

    // 1. Mismatched group_id is refused.
    let err = Mnemo::merge_files(
        &base,
        MergeSecret::Passphrase(PASS),
        &copy_mismatch,
        MergeSecret::Passphrase(PASS),
        &merged_bad,
        &MergeOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("different sync groups"),
        "expected mismatched group_id refusal, got: {err}"
    );

    // 2. Matching group_id merges cleanly with fresh replica_id and elementwise-max version_vector.
    let mut db_b = Mnemo::open(&clone_b, PASS).unwrap();
    db_b.remember(Memory::new("b1", MemoryType::Semantic, vec_for(3)))
        .unwrap();
    db_b.flush().unwrap();
    db_b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    db_b.close().unwrap();

    Mnemo::merge_files(
        &base,
        MergeSecret::Passphrase(PASS),
        &clone_b,
        MergeSecret::Passphrase(PASS),
        &merged_ok,
        &MergeOptions::default(),
    )
    .unwrap();
    let mut mo = Mnemo::open(&merged_ok, PASS).unwrap();
    let minfo = mo.sync_state_info().unwrap().unwrap();
    assert_eq!(minfo.group_id, init_a.state.group_id);
    assert_ne!(minfo.replica_id, init_a.state.replica_id);
    assert_ne!(minfo.replica_id, clone_rep.state.replica_id);
    assert_eq!(minfo.local_seq, 0);
    assert_eq!(minfo.export_cursor, 0);
    assert_eq!(minfo.origin_status, SyncOriginStatus::Unbound);
    assert_eq!(minfo.default_dir, None);
    assert_eq!(minfo.version_vector.get(&init_a.state.replica_id), Some(&2));
    assert_eq!(
        minfo.version_vector.get(&clone_rep.state.replica_id),
        Some(&1)
    );
    mo.close().unwrap();

    // 3. One-sided sync state also mints a fresh replica_id (never copies A's replica_id/local_seq).
    Mnemo::merge_files(
        &base,
        MergeSecret::Passphrase(PASS),
        &copy_uninit,
        MergeSecret::Passphrase(PASS),
        &merged_one_sided,
        &MergeOptions::default(),
    )
    .unwrap();
    let mut m1 = Mnemo::open(&merged_one_sided, PASS).unwrap();
    let m1info = m1.sync_state_info().unwrap().unwrap();
    assert_eq!(m1info.group_id, init_a.state.group_id);
    assert_ne!(m1info.replica_id, init_a.state.replica_id);
    assert_eq!(m1info.local_seq, 0);
    assert_eq!(
        m1info.version_vector.get(&init_a.state.replica_id),
        Some(&2)
    );
    m1.close().unwrap();
}

#[test]
fn sync_clone_binds_cleanly_and_avoids_reexport_ping_pong() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    let init = a
        .sync_init(&SyncInitOptions {
            device_label: Some("laptop-a".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();
    for i in 0..5u32 {
        a.remember(Memory::new(
            format!("fact {i}"),
            MemoryType::Semantic,
            vec_for(i),
        ))
        .unwrap();
    }
    a.flush().unwrap();

    let exp1 = a.sync_export(None, &SyncExportOptions::default()).unwrap();
    assert_eq!(exp1.envelopes.len(), 1);
    assert_eq!(exp1.records_exported, 5);

    // Second export with no local changes writes 0 envelopes.
    let exp2 = a.sync_export(None, &SyncExportOptions::default()).unwrap();
    assert!(exp2.envelopes.is_empty());
    assert_eq!(exp2.local_seq, 1);

    // Clone A -> B.
    let cloned = a
        .sync_clone(
            &b_path,
            &SyncCloneOptions {
                device_label: Some("desktop-b".into()),
            },
        )
        .unwrap();
    assert_eq!(cloned.records, 5);
    assert_ne!(cloned.state.replica_id, init.state.replica_id);
    assert_eq!(cloned.state.local_seq, 0);
    assert_eq!(cloned.state.origin_status, SyncOriginStatus::Unbound);
    assert_eq!(cloned.state.default_dir, None);
    assert_eq!(
        cloned.state.version_vector.get(&init.state.replica_id),
        Some(&1)
    );
    assert_eq!(
        cloned
            .state
            .peer_labels
            .get(&init.state.replica_id)
            .and_then(|p| p.label.as_deref()),
        Some("laptop-a")
    );
    a.close().unwrap();

    // Open B: binds cleanly on first export without copy-guard error, and does
    // NOT re-export A's 5 already-exported records!
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    assert_eq!(
        b.sync_state_info().unwrap().unwrap().origin_status,
        SyncOriginStatus::Unbound
    );
    let bexp0 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert!(bexp0.bound_on_export);
    assert!(bexp0.envelopes.is_empty());
    assert_eq!(
        b.sync_state_info().unwrap().unwrap().origin_status,
        SyncOriginStatus::Bound
    );

    // Write 1 new fact on B and export: only that 1 record exports as seq 1.
    b.remember(Memory::new(
        "from desktop B",
        MemoryType::Semantic,
        vec_for(99),
    ))
    .unwrap();
    b.flush().unwrap();
    let bexp1 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert!(!bexp1.bound_on_export);
    assert_eq!(bexp1.envelopes.len(), 1);
    assert_eq!(bexp1.records_exported, 1);
    assert_eq!(bexp1.envelopes[0].seq, 1);
    assert!(bexp1.envelopes[0]
        .path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .ends_with("-00000001.mnsync"));
}

#[test]
fn copy_guard_refuses_raw_copy_until_new_replica_or_rebind() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let raw_copy = tmp.path().join("raw_copy.mnemo");
    let moved_a = tmp.path().join("moved_a.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    let init = a
        .sync_init(&SyncInitOptions {
            device_label: Some("box-a".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();
    a.remember(Memory::new("initial", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    a.flush().unwrap();
    a.sync_export(None, &SyncExportOptions::default()).unwrap();
    a.close().unwrap();

    // Raw filesystem copy trips bound_origin_hash BEFORE touching sync_dir.
    std::fs::copy(&a_path, &raw_copy).unwrap();
    let mut b = Mnemo::open(&raw_copy, PASS).unwrap();
    assert_eq!(
        b.sync_state_info().unwrap().unwrap().origin_status,
        SyncOriginStatus::Mismatch
    );
    let err = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("new-replica"), "must name new-replica: {msg}");
    assert!(msg.contains("rebind"), "must name rebind: {msg}");

    // Running new-replica seeds version_vector[R_old], clears default_dir, and binds origin.
    let rep = b
        .sync_new_replica(&SyncNewReplicaOptions {
            device_label: Some("box-b".into()),
        })
        .unwrap();
    assert_eq!(rep.previous_replica_id, init.state.replica_id);
    assert_ne!(rep.state.replica_id, init.state.replica_id);
    assert_eq!(rep.state.local_seq, 0);
    assert_eq!(rep.state.default_dir, None);
    assert_eq!(rep.state.origin_status, SyncOriginStatus::Bound);
    assert_eq!(
        rep.state.version_vector.get(&init.state.replica_id),
        Some(&1)
    );
    b.remember(Memory::new("b-only", MemoryType::Semantic, vec_for(2)))
        .unwrap();
    b.flush().unwrap();
    let bexp = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(bexp.envelopes.len(), 1);
    assert_eq!(bexp.records_exported, 1);
    b.close().unwrap();

    // Moving the original file also trips origin guard; rebind keeps replica_id/local_seq and clears default_dir.
    std::fs::rename(&a_path, &moved_a).unwrap();
    let mut m = Mnemo::open(&moved_a, PASS).unwrap();
    assert_eq!(
        m.sync_state_info().unwrap().unwrap().origin_status,
        SyncOriginStatus::Mismatch
    );
    assert!(m
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .is_err());

    let rebind = m.sync_rebind().unwrap();
    assert_eq!(rebind.state.replica_id, init.state.replica_id);
    assert_eq!(rebind.state.local_seq, 1);
    assert_eq!(rebind.state.default_dir, None);
    assert_eq!(rebind.state.origin_status, SyncOriginStatus::Bound);

    m.remember(Memory::new("after move", MemoryType::Semantic, vec_for(3)))
        .unwrap();
    m.flush().unwrap();
    let mexp = m
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(mexp.local_seq, 2);
    assert_eq!(mexp.envelopes[0].seq, 2);
}

#[test]
fn place_new_never_overwrites_existing_envelope() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("no_overwrite.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    let init = db.sync_init(&SyncInitOptions::default()).unwrap();
    db.remember(Memory::new("hello", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    db.flush().unwrap();

    // Pre-create the exact target path for seq 1.
    let group_dir = sync_dir.join(&init.state.group_prefix);
    std::fs::create_dir_all(&group_dir).unwrap();
    let target = group_dir.join(format!("{}-00000001.mnsync", init.state.replica_id));
    std::fs::write(&target, b"immutable-sentinel").unwrap();

    let err = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(std::fs::read(&target).unwrap(), b"immutable-sentinel");
    assert_eq!(db.sync_state_info().unwrap().unwrap().local_seq, 0);
}

#[test]
fn git_worktree_refusal_opt_in_and_dot_git_unconditional_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("gitcheck.mnemo");
    let repo = tmp.path().join("repo");
    let dot_git = repo.join(".git");
    std::fs::create_dir_all(&dot_git).unwrap();
    let worktree_sync = repo.join("sync-out");
    let inside_dot_git = dot_git.join("sync-out");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.sync_init(&SyncInitOptions::default()).unwrap();
    db.remember(Memory::new("fact", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    db.flush().unwrap();

    // Default refuses git working tree and hints --allow-git-repo.
    let err = db
        .sync_export(Some(&worktree_sync), &SyncExportOptions::default())
        .unwrap_err();
    assert!(
        err.to_string().contains("git working tree")
            && err.to_string().contains("--allow-git-repo"),
        "{err}"
    );
    assert!(db.sync_set_dir(Some(&worktree_sync), false).is_err());

    // `.git/` internals are ALWAYS refused even with allow_git_repo = true.
    let err_git = db
        .sync_export(
            Some(&inside_dot_git),
            &SyncExportOptions {
                allow_git_repo: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err_git.to_string().contains(".git"), "{err_git}");
    assert!(db.sync_set_dir(Some(&inside_dot_git), true).is_err());

    // Dedicated git sync repo opt-in succeeds for worktree path outside .git/.
    let saved = db.sync_set_dir(Some(&worktree_sync), true).unwrap();
    assert!(saved.is_some());
    let exp = db
        .sync_export(
            None,
            &SyncExportOptions {
                allow_git_repo: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(exp.envelopes.len(), 1);
}

#[test]
fn markerless_deleted_catalog_rows_materialized_on_init_and_export() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("older.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.__write_as_older_build_for_testing(true);
    let id1 = db
        .remember(Memory::new("old 1", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    let id2 = db
        .remember(Memory::new("old 2", MemoryType::Semantic, vec_for(2)))
        .unwrap();
    // Keep >8 live records so deleting 1 stays under compact_tombstones' 25% threshold.
    for i in 3..12u32 {
        db.remember(Memory::new(
            format!("old {i}"),
            MemoryType::Semantic,
            vec_for(i),
        ))
        .unwrap();
    }
    db.flush().unwrap();

    // Older-build markerless delete of id1 before sync_init.
    db.delete(&id1).unwrap();
    db.flush().unwrap();
    db.__write_as_older_build_for_testing(false);

    let init = db.sync_init(&SyncInitOptions::default()).unwrap();
    assert_eq!(init.markerless_tombstones_added, 1);

    let (gid, _, epoch, sync_key) = db.__sync_keys_for_testing().unwrap().unwrap();
    let exp1 = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp1.envelopes.len(), 1);
    let bytes1 =
        read_envelope_bounded(std::fs::File::open(&exp1.envelopes[0].path).unwrap()).unwrap();
    let opened1 = open_envelope_bytes(&bytes1, &gid, epoch, &sync_key).unwrap();
    assert!(
        opened1.memories.iter().any(|m| {
            m.metadata
                .get(MNEMO_META_TOMBSTONE_OF)
                .and_then(Value::as_str)
                == Some(id1.to_string().as_str())
        }),
        "materialized tombstone for id1 must export"
    );

    // Older-build markerless delete of id2 AFTER sync_init: materialized on sync_export.
    db.__write_as_older_build_for_testing(true);
    db.delete(&id2).unwrap();
    db.flush().unwrap();
    db.__write_as_older_build_for_testing(false);

    let exp2 = db
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp2.markerless_tombstones_added, 1);
    assert_eq!(exp2.envelopes.len(), 1);
    let bytes2 =
        read_envelope_bounded(std::fs::File::open(&exp2.envelopes[0].path).unwrap()).unwrap();
    let opened2 = open_envelope_bytes(&bytes2, &gid, epoch, &sync_key).unwrap();
    assert!(
        opened2.memories.iter().any(|m| {
            m.metadata
                .get(MNEMO_META_TOMBSTONE_OF)
                .and_then(Value::as_str)
                == Some(id2.to_string().as_str())
        }),
        "materialized tombstone for id2 must export even without gen bump"
    );
}

#[test]
fn chunked_export_keeps_visibility_turn_parts_and_key_slots_atomic() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("chunked.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.sync_init(&SyncInitOptions {
        device_label: Some("chunk-host".into()),
        default_dir: None,
        allow_git_repo: false,
    })
    .unwrap();

    // 1. Multi-part thread turn (3 genuine parts via ingest_thread_with_vectors).
    let long_turn = "t".repeat(THREAD_TURN_CHUNK_BYTES * 2 + 2048);
    let turns = vec![ThreadTurn {
        turn_id: "turn-42".into(),
        role: "assistant".into(),
        content: long_turn,
        timestamp: Some(1_700_000_000),
    }];
    let texts = db.ingest_thread_texts("thread-alpha", &turns).unwrap();
    assert_eq!(texts.len(), 3, "turn should split into 3 parts");
    let vecs: Vec<Vec<f32>> = (0..texts.len()).map(|i| vec_for(10 + i as u32)).collect();
    db.ingest_thread_with_vectors("thread-alpha", &turns, &vecs)
        .unwrap();

    // 2. Multi-version key slot (3 versions of the same key).
    let big_val = "k".repeat(1200);
    for v in 0..3u32 {
        db.remember_keyed(
            Memory::new(
                format!("v{v}-{big_val}"),
                MemoryType::Semantic,
                vec_for(20 + v),
            )
            .with_agent("agent-a"),
            "slot.atomic",
        )
        .unwrap();
    }

    // 3. Extra unkeyed facts across public, team, and private to force multiple chunks.
    let filler = "f".repeat(1400);
    for i in 0..4u32 {
        db.remember(Memory::new(
            format!("team-{i}-{filler}"),
            MemoryType::Semantic,
            vec_for(30 + i),
        ))
        .unwrap();
    }
    for i in 0..3u32 {
        db.remember(
            Memory::new(
                format!("pub-{i}-{filler}"),
                MemoryType::Semantic,
                vec_for(40 + i),
            )
            .with_visibility("public"),
        )
        .unwrap();
    }
    for i in 0..2u32 {
        db.remember(
            Memory::new(
                format!("priv-{i}-{filler}"),
                MemoryType::Semantic,
                vec_for(50 + i),
            )
            .with_visibility("private"),
        )
        .unwrap();
    }

    // 4. Tasks sync, while messages & claims must NOT sync (sync.md sec 3).
    db.set_author(Some("worker-a".into()));
    let mut tspec = TaskSpec::new("should sync");
    tspec.slug = Some("sync-task-1".into());
    tspec.body = "body".into();
    tspec.role = Some("worker".into());
    db.task_add(&tspec).unwrap();
    db.post(
        "worker-a",
        "local msg",
        "body",
        &[],
        None,
        Some("planner-a"),
        Some("planner"),
    )
    .unwrap();
    db.claim("local-claim", Some(60)).unwrap();
    db.flush().unwrap();

    let (gid, _, epoch, sync_key) = db.__sync_keys_for_testing().unwrap().unwrap();
    let report = db
        .sync_export(
            Some(&sync_dir),
            &SyncExportOptions {
                since: SyncSince::Auto,
                allow_git_repo: false,
                max_chunk_bytes: Some(2048),
            },
        )
        .unwrap();
    assert!(
        report.envelopes.len() >= 5,
        "expected multi-chunk export across scopes, got {} envelopes",
        report.envelopes.len()
    );

    let self_tags = db.__sync_self_tags_for_testing().unwrap().unwrap();
    assert_eq!(self_tags.len(), report.envelopes.len());

    let mut turn_part_envelopes = Vec::new();
    let mut slot_envelopes = Vec::new();
    let mut saw_task = false;

    for (idx, env) in report.envelopes.iter().enumerate() {
        assert_eq!(env.seq, (idx + 1) as u64);
        assert!(env.sealed_bytes.is_power_of_two());
        let bytes = read_envelope_bounded(std::fs::File::open(&env.path).unwrap()).unwrap();
        let opened = open_envelope_bytes(&bytes, &gid, epoch, &sync_key).unwrap();
        assert_eq!(opened.header.seq, env.seq);
        assert_eq!(self_tags.get(&env.seq), Some(&opened.tag));
        assert_eq!(opened.payload.visibility, env.visibility);

        for m in &opened.memories {
            assert_eq!(visibility_of(m), env.visibility);
            let kind = m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str);
            assert_ne!(kind, Some("message"), "messages must not sync");
            assert_ne!(kind, Some("claim"), "claims must not sync");
            assert_ne!(kind, Some("presence"), "presence must not sync");
            if kind == Some("task") {
                saw_task = true;
            }
            if kind == Some("turn")
                && m.metadata.get(MNEMO_META_TURN_ID).and_then(Value::as_str) == Some("turn-42")
            {
                turn_part_envelopes.push(env.seq);
            }
            if m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) == Some("slot.atomic") {
                slot_envelopes.push(env.seq);
            }
        }
    }

    assert!(saw_task, "tasks must sync");
    assert_eq!(turn_part_envelopes.len(), 3, "all 3 turn parts must export");
    assert!(
        turn_part_envelopes
            .iter()
            .all(|&s| s == turn_part_envelopes[0]),
        "disjoint turn parts must never be split across envelopes: {turn_part_envelopes:?}"
    );
    assert_eq!(
        slot_envelopes.len(),
        3,
        "all 3 key slot versions must export"
    );
    assert!(
        slot_envelopes.iter().all(|&s| s == slot_envelopes[0]),
        "key slot versions must never be split across envelopes: {slot_envelopes:?}"
    );

    // SyncSince::All re-exports everything under fresh monotonic seq numbers.
    let full = db
        .sync_export(
            Some(&sync_dir),
            &SyncExportOptions {
                since: SyncSince::All,
                allow_git_repo: false,
                max_chunk_bytes: None,
            },
        )
        .unwrap();
    assert_eq!(full.envelopes.len(), 3); // one per visibility scope under default 8 MiB
    assert_eq!(full.records_exported, report.records_exported);

    // SyncSince::Vector with a stale peer vector also exports all; with up-to-date vector exports 0.
    let stale_vec = BTreeMap::new();
    let v_stale = db
        .sync_export(
            Some(&sync_dir),
            &SyncExportOptions {
                since: SyncSince::Vector(stale_vec),
                allow_git_repo: false,
                max_chunk_bytes: None,
            },
        )
        .unwrap();
    assert_eq!(v_stale.records_exported, report.records_exported);

    let fresh_vec = BTreeMap::from([(report.replica_id.clone(), v_stale.local_seq)]);
    let v_fresh = db
        .sync_export(
            Some(&sync_dir),
            &SyncExportOptions {
                since: SyncSince::Vector(fresh_vec),
                allow_git_repo: false,
                max_chunk_bytes: None,
            },
        )
        .unwrap();
    assert!(v_fresh.envelopes.is_empty());
}

#[test]
fn shared_mnemo_sync_wrappers_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("shared.mnemo");
    let clone_path = tmp.path().join("shared_clone.mnemo");
    let sync_dir = tmp.path().join("sync");

    let db = Mnemo::create(&brain, PASS, cfg()).unwrap();
    db.close().unwrap();

    let mut sh = Mnemo::open_shared(&brain, PASS, SharedOptions::default()).unwrap();
    assert!(sh.sync_state_info().unwrap().is_none());

    let init = sh
        .sync_init(&SyncInitOptions {
            device_label: Some("shared-a".into()),
            default_dir: None,
            allow_git_repo: false,
        })
        .unwrap();
    assert_eq!(init.state.origin_status, SyncOriginStatus::Bound);

    sh.sync_set_dir(Some(&sync_dir), false).unwrap();
    sh.write(|db| {
        db.remember(Memory::new("shared fact", MemoryType::Semantic, vec_for(7)))?;
        Ok(())
    })
    .unwrap();

    let exp = sh.sync_export(None, &SyncExportOptions::default()).unwrap();
    assert_eq!(exp.envelopes.len(), 1);
    assert_eq!(exp.local_seq, 1);

    let cloned = sh
        .sync_clone(
            &clone_path,
            &SyncCloneOptions {
                device_label: Some("shared-b".into()),
            },
        )
        .unwrap();
    assert_eq!(cloned.state.origin_status, SyncOriginStatus::Unbound);
    assert_eq!(cloned.records, 1);

    let reb = sh.sync_rebind().unwrap();
    assert_eq!(reb.state.replica_id, init.state.replica_id);
    assert_eq!(reb.state.default_dir, None);

    let nr = sh
        .sync_new_replica(&SyncNewReplicaOptions {
            device_label: Some("shared-a2".into()),
        })
        .unwrap();
    assert_ne!(nr.state.replica_id, init.state.replica_id);
    assert_eq!(nr.state.local_seq, 0);
    assert_eq!(
        nr.state.version_vector.get(&init.state.replica_id),
        Some(&1)
    );
    sh.close().unwrap();
}

#[test]
fn fuzz_sync_envelope_entries_never_panic_on_adversarial_inputs() {
    let inputs: &[&[u8]] = &[
        b"",
        b"MNSYNC1",
        &[0u8; 65],
        &[0xffu8; 4096],
        &[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x01, 0x02],
        &[4, 0, 0, 0, 0x28, 0xB5, 0x2F, 0xFD, 0, 0, 0, 0],
    ];
    for &inp in inputs {
        let _ = mnemo_engine::__fuzz::decode_sync_envelope_outer(inp);
        let _ = mnemo_engine::__fuzz::decode_sync_envelope_inner(inp);
    }
    // Also exercise SharedMnemo type import & Path/Ulid/TurnPolicy unused checks cleanly.
    let _: Option<(&Path, &SharedMnemo, Ulid, TurnPolicy)> = None;
}

/// RB-022.2: `compact_file` creates a fresh file whose `wal_seq` restarts at 1;
/// resetting `export_cursor = 0` (while keeping `exported`/`imported`) ensures
/// unchanged records are not re-exported AND subsequent in-place `update` /
/// `task_update` calls are neither hidden from `sync_status` nor skipped by
/// `sync_export`.
#[test]
fn rb022_2_compact_file_then_inplace_update_and_task_update_still_export() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("mac-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();

    let fact_id = a
        .remember(Memory::new(
            "initial fact",
            MemoryType::Semantic,
            vec_for(1),
        ))
        .unwrap();
    let mut tspec = TaskSpec::new("Compact test task");
    tspec.slug = Some("t-compact".into());
    tspec.body = "Initial body".into();
    tspec.role = Some("worker".into());
    a.task_add(&tspec).unwrap();
    a.flush().unwrap();

    // Advance wal_seq well past 1 (so pre-compaction export_cursor >> post-compact wal_seq).
    for i in 0..10u32 {
        let tmp_id = a
            .remember(Memory::new(
                format!("churn {i}"),
                MemoryType::Semantic,
                vec_for(10 + i),
            ))
            .unwrap();
        a.flush().unwrap();
        a.delete(&tmp_id).unwrap();
        a.flush().unwrap();
    }

    let exp0 = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert!(!exp0.envelopes.is_empty());
    let pre_compact_cursor = a.sync_state_info().unwrap().unwrap().export_cursor;
    assert!(
        pre_compact_cursor >= 20,
        "expected high pre-compaction export_cursor, got {pre_compact_cursor}"
    );
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();
    a.close().unwrap();

    // Compact brain A (restarts wal_seq at 1).
    Mnemo::compact_file(a_path.to_str().unwrap(), PASS).unwrap();

    let mut a = Mnemo::open(&a_path, PASS).unwrap();
    a.set_author(Some("planner-a".into()));
    let info_after = a.sync_state_info().unwrap().unwrap();
    assert_eq!(
        info_after.export_cursor, 0,
        "compact_file must reset export_cursor to 0"
    );
    // Unchanged records stay tracked in exported/imported: zero pending changes!
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        0
    );

    // Perform in-place updates whose new generations in the freshly compacted
    // file are far smaller than `pre_compact_cursor`.
    a.update(
        &fact_id,
        MemoryPatch {
            content: Some("updated after compact".into()),
            vector: Some(vec_for(50)),
            ..Default::default()
        },
    )
    .unwrap();
    let claim = a.task_take("t-compact", Some("worker")).unwrap();
    a.task_update(
        "t-compact",
        Some("ready"),
        Some("completed after compact"),
        Some(&claim.token),
    )
    .unwrap();
    a.flush().unwrap();

    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        2,
        "both in-place updates after compact_file must be visible in sync_status"
    );

    let exp1 = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp1.envelopes.len(), 1);
    assert_eq!(exp1.records_exported, 2);
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        0
    );

    // Peer B imports the envelope and receives both in-place updates.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    let imp = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp.envelopes_applied, 1);
    assert_eq!(b.get(&fact_id).unwrap().content, "updated after compact");
    let tasks = b.tasks(None, None).unwrap();
    let task = tasks.iter().find(|t| t.slug == "t-compact").unwrap();
    assert_eq!(task.status, "ready");
}

struct ReembedTestEmbedder {
    seed: u32,
}

impl Embedder for ReembedTestEmbedder {
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: format!("test-reembed-{}", self.seed),
            dimensions: DIMS,
            normalize: true,
            query_convention: String::new(),
        }
    }

    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .enumerate()
            .map(|(i, _)| vec_for(self.seed + i as u32))
            .collect())
    }
}

/// RB-022.2: `reembed_file` changes vectors without changing `version_hash` and
/// creates a fresh `wal_seq == 1` file, so it must reset `export_cursor = 0`
/// AND clear `exported`/`imported` so re-embedded vectors export.
#[test]
fn rb022_2_reembed_file_resets_cursor_and_exports_reembedded_vectors() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("reembed.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("mac-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();
    let id = a
        .remember(Memory::new(
            "reembed target",
            MemoryType::Semantic,
            vec_for(1),
        ))
        .unwrap();
    a.flush().unwrap();
    let exp0 = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp0.records_exported, 1);
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        0
    );
    let old_vec = a.get(&id).unwrap().vector;
    a.close().unwrap();

    let emb = ReembedTestEmbedder { seed: 77 };
    Mnemo::reembed_file(a_path.to_str().unwrap(), PASS, &emb).unwrap();

    let mut a = Mnemo::open(&a_path, PASS).unwrap();
    let info = a.sync_state_info().unwrap().unwrap();
    assert_eq!(info.export_cursor, 0);
    assert!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes >= 1,
        "re-embedded record must be pending export"
    );
    let new_vec = a.get(&id).unwrap().vector;
    assert_ne!(old_vec, new_vec);

    let exp1 = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp1.envelopes.len(), 1);
    assert!(exp1.records_exported >= 1);
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        0
    );
}

/// RB-022.2: if a multi-visibility `sync_export` writes envelope 1 (`public`)
/// and fails on envelope 2 (`team`), `export_cursor` must NOT have been
/// advanced during envelope 1's flush, so retrying `sync_export` exports the
/// unexported in-place update in envelope 2 cleanly.
#[test]
fn rb022_2_multi_visibility_mid_export_failure_does_not_skip_on_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("partial.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    let init = a
        .sync_init(&SyncInitOptions {
            device_label: Some("mac-a".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();

    let mut pub_m = Memory::new("pub v1", MemoryType::Semantic, vec_for(1));
    pub_m
        .metadata
        .insert(MNEMO_META_VISIBILITY.into(), Value::String("public".into()));
    let pub_id = a.remember(pub_m).unwrap();

    let mut team_m = Memory::new("team v1", MemoryType::Semantic, vec_for(2));
    team_m
        .metadata
        .insert(MNEMO_META_VISIBILITY.into(), Value::String("team".into()));
    let team_id = a.remember(team_m).unwrap();
    a.flush().unwrap();

    // Baseline export: seq 1 (public), seq 2 (team).
    let exp0 = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(exp0.envelopes.len(), 2);
    assert_eq!(exp0.local_seq, 2);
    let cursor_before = a.sync_state_info().unwrap().unwrap().export_cursor;
    assert!(cursor_before > 0);

    // Update BOTH records in place so both have e.gen > cursor_before.
    a.update(
        &pub_id,
        MemoryPatch {
            content: Some("pub v2".into()),
            vector: Some(vec_for(51)),
            ..Default::default()
        },
    )
    .unwrap();
    a.update(
        &team_id,
        MemoryPatch {
            content: Some("team v2".into()),
            vector: Some(vec_for(52)),
            ..Default::default()
        },
    )
    .unwrap();
    a.flush().unwrap();

    // Block seq 4 (the 2nd envelope, `team`) so seq 3 (`public`) succeeds and
    // seq 4 fails mid-export.
    let group_dir = sync_dir.join(&init.state.group_prefix);
    let seq4_blocker = group_dir.join(format!("{}-00000004.mnsync", init.state.replica_id));
    std::fs::write(&seq4_blocker, b"blocker").unwrap();

    let err = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap_err();
    assert!(
        err.to_string().contains("already exists"),
        "expected blocker collision error, got: {err}"
    );

    // Envelope 3 (`public`) succeeded and persisted local_seq = 3, but
    // export_cursor MUST still be `cursor_before` (NOT advanced!).
    let mid_info = a.sync_state_info().unwrap().unwrap();
    assert_eq!(mid_info.local_seq, 3);
    assert_eq!(
        mid_info.export_cursor, cursor_before,
        "export_cursor must not advance on intermediate envelope flush"
    );
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        1,
        "unexported in-place team update must remain pending after mid-export failure"
    );

    // Remove blocker and retry: envelope 4 (`team`) exports cleanly and advances cursor.
    std::fs::remove_file(&seq4_blocker).unwrap();
    let retry = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(retry.envelopes.len(), 1);
    assert_eq!(retry.envelopes[0].seq, 4);
    assert_eq!(retry.envelopes[0].visibility, "team");
    assert_eq!(retry.records_exported, 1);
    assert!(
        a.sync_state_info().unwrap().unwrap().export_cursor > cursor_before,
        "export_cursor must advance after full export succeeds"
    );
    assert_eq!(
        a.sync_status(None, false).unwrap().unwrap().pending_changes,
        0
    );
}
