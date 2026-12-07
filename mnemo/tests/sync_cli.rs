//! v0.22.0 step 4 (`REV-024.1..3`, `RB-021.7`): CLI integration tests for
//! `mnemo sync` (`init`, `clone`, `new-replica`, `rebind`, `set-dir`, `export`,
//! `import`, `import --dry-run`, `sync`, `status`) in both `text` and `json`
//! formats, plus zero `group_key` leakage across every CLI output.

use std::path::Path;
use std::process::{Command, Output};

use mnemo_engine::{
    KdfParams, Memory, MemoryPatch, MemoryType, Mnemo, MnemoConfig, MNEMO_META_AUTHOR,
    MNEMO_META_MERGE_CONFLICT,
};
use serde_json::Value;

const PASS: &str = "sync-cli-test-passphrase";

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn run_mnemo(args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .output()
        .expect("spawn mnemo binary")
}

fn run_ok(args: &[&str]) -> String {
    let out = run_mnemo(args);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "mnemo {:?} failed ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        args,
        out.status.code()
    );
    assert!(
        !stdout.contains("group_key") && !stderr.contains("group_key"),
        "group_key leaked in CLI output for {:?}!\nstdout:\n{stdout}\nstderr:\n{stderr}",
        args
    );
    stdout
}

fn run_json(args: &[&str]) -> Value {
    let stdout = run_ok(args);
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON from {:?}: {e}\nstdout:\n{stdout}", args);
    })
}

fn vec4(seed: u32) -> Vec<f32> {
    let x = seed as f32;
    vec![1.0 + (x * 0.21).sin(), (x * 0.37).cos(), 0.5, 0.25]
}

fn create_brain(path: &Path) -> Mnemo {
    Mnemo::create(
        path,
        PASS,
        MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn cli_full_sync_lifecycle_text_and_json_and_zero_group_key_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.mnemo");
    let b = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("folder");
    let a_str = a.to_str().unwrap();
    let b_str = b.to_str().unwrap();
    let dir_str = sync_dir.to_str().unwrap();

    // Seed brain A with 1 fact.
    let shared_id = {
        let mut db = create_brain(&a);
        let id = db
            .remember(Memory::new("initial fact", MemoryType::Semantic, vec4(1)))
            .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        id
    };

    // Uninitialized status (text + json).
    let uninit_txt = run_ok(&["sync", "--brain", a_str, "status"]);
    assert!(uninit_txt.contains("not initialized"), "{uninit_txt}");
    let uninit_json = run_json(&["sync", "--brain", a_str, "--format", "json", "status"]);
    assert_eq!(uninit_json["enabled"], Value::Bool(false));

    // init with --label and --dir (JSON).
    let init_j = run_json(&[
        "sync", "--brain", a_str, "--format", "json", "init", "--label", "mac-a", "--dir", dir_str,
    ]);
    let group_id = init_j["state"]["group_id"].as_str().unwrap().to_string();
    let rep_a = init_j["state"]["replica_id"].as_str().unwrap().to_string();
    assert_eq!(group_id.len(), 32);
    assert_eq!(rep_a.len(), 32);
    assert_eq!(init_j["state"]["device_label"].as_str(), Some("mac-a"));
    assert!(init_j.get("group_key").is_none());
    assert!(init_j["state"].get("group_key").is_none());

    // clone A -> B with --label (text + check JSON on a second clone path later).
    let clone_txt = run_ok(&[
        "sync", "--brain", a_str, "clone", b_str, "--label", "linux-b",
    ]);
    assert!(clone_txt.contains("Cloned replica"), "{clone_txt}");
    assert!(clone_txt.contains("linux-b"), "{clone_txt}");
    assert!(clone_txt.contains(&group_id[..8]), "{clone_txt}");

    // set-dir on B (text) + verify clear and re-set (JSON).
    let set_txt = run_ok(&["sync", "--brain", b_str, "set-dir", dir_str]);
    assert!(set_txt.contains("Default sync dir set"), "{set_txt}");
    let clr_j = run_json(&[
        "sync", "--brain", b_str, "--format", "json", "set-dir", "--clear",
    ]);
    assert!(clr_j["default_dir"].is_null());
    let set_j = run_json(&[
        "sync", "--brain", b_str, "--format", "json", "set-dir", dir_str,
    ]);
    assert!(set_j["default_dir"].as_str().is_some());

    // Concurrent edits on A and B to trigger a real merge conflict + distinct new facts.
    {
        let mut dba = Mnemo::open(&a, PASS).unwrap();
        dba.update(
            &shared_id,
            MemoryPatch {
                content: Some("edited on A".into()),
                vector: Some(vec4(10)),
                ..Default::default()
            },
        )
        .unwrap();
        dba.remember(Memory::new("only from A", MemoryType::Semantic, vec4(2)))
            .unwrap();
        dba.flush().unwrap();
        dba.close().unwrap();

        let mut dbb = Mnemo::open(&b, PASS).unwrap();
        dbb.update(
            &shared_id,
            MemoryPatch {
                content: Some("edited on B".into()),
                vector: Some(vec4(11)),
                ..Default::default()
            },
        )
        .unwrap();
        dbb.remember(Memory::new("only from B", MemoryType::Semantic, vec4(3)))
            .unwrap();
        dbb.flush().unwrap();
        dbb.close().unwrap();
    }

    // Export from A using sticky default_dir (JSON).
    let exp_a = run_json(&["sync", "--brain", a_str, "--format", "json", "export"]);
    assert_eq!(exp_a["envelopes"].as_array().unwrap().len(), 1);
    assert!(exp_a["records_exported"].as_u64().unwrap() >= 2);

    // Dry-run import on B strictly read-only: check file bytes are byte-for-byte unchanged!
    let b_bytes_before = std::fs::read(&b).unwrap();
    let dry_j = run_json(&[
        "sync",
        "--brain",
        b_str,
        "--format",
        "json",
        "import",
        "--dry-run",
    ]);
    assert_eq!(dry_j["dry_run"], Value::Bool(true));
    assert_eq!(dry_j["envelopes_applied"], 1);
    assert_eq!(dry_j["conflicts_detected"], 1);
    let b_bytes_after = std::fs::read(&b).unwrap();
    assert_eq!(
        b_bytes_before, b_bytes_after,
        "--dry-run must be strictly read-only and leave the .mnemo file byte-identical"
    );

    // Full `mnemo sync sync` on B (exports B's changes and imports A's).
    let sync_b_txt = run_ok(&["sync", "--brain", b_str, "sync"]);
    assert!(sync_b_txt.contains("Exported"), "{sync_b_txt}");
    assert!(
        sync_b_txt.contains("Import: 1 envelope(s) applied"),
        "{sync_b_txt}"
    );
    assert!(sync_b_txt.contains("mnemo inspect"), "{sync_b_txt}");

    // Full `mnemo sync sync` on A (imports B's changes, 0 re-export ping-pong).
    let sync_a_j = run_json(&["sync", "--brain", a_str, "--format", "json", "sync"]);
    assert_eq!(sync_a_j["export"]["envelopes"].as_array().unwrap().len(), 0);
    assert_eq!(sync_a_j["import"]["envelopes_applied"], 1);
    assert_eq!(sync_a_j["import"]["conflicts_detected"], 1);

    // Status on A (text): shows peer label `linux-b` + 8-char hex prefix,
    // unresolved conflict count + `mnemo inspect` pointer, NEVER full 32-char hex in table.
    let status_txt = run_ok(&["sync", "--brain", a_str, "status"]);
    assert!(status_txt.contains("linux-b"), "{status_txt}");
    assert!(
        status_txt.contains("Unresolved conflicts: 1"),
        "{status_txt}"
    );
    assert!(status_txt.contains("mnemo inspect"), "{status_txt}");

    // Status on A (JSON): full 32-char hex keys, conflict_count == 1, pending_changes == 0.
    let status_j = run_json(&["sync", "--brain", a_str, "--format", "json", "status"]);
    assert_eq!(status_j["enabled"], Value::Bool(true));
    assert_eq!(status_j["conflict_count"], 1);
    assert_eq!(status_j["pending_changes"], 0);
    assert_eq!(status_j["group_id"].as_str().unwrap().len(), 32);
    let vv = status_j["version_vector"].as_object().unwrap();
    assert_eq!(vv.len(), 1);
    for k in vv.keys() {
        assert_eq!(
            k.len(),
            32,
            "JSON version_vector keys must be full 32-char hex"
        );
    }

    // `mnemo about` (table and JSON) shows sync summary and NEVER leaks group_key.
    let about_txt = run_ok(&["about", a_str]);
    assert!(about_txt.contains("# Sync: enabled"), "{about_txt}");
    assert!(about_txt.contains("mac-a"), "{about_txt}");
    assert!(about_txt.contains("1 peer"), "{about_txt}");
    assert!(about_txt.contains("1 conflict"), "{about_txt}");
    let about_j = run_json(&["about", a_str, "--format", "json"]);
    assert_eq!(about_j["sync"]["enabled"], Value::Bool(true));
    assert_eq!(about_j["sync"]["group_id"].as_str(), Some(&group_id[..8]));
    assert_eq!(about_j["sync"]["replica_id"].as_str(), Some(&rep_a[..8]));
    assert_eq!(about_j["sync"]["device_label"].as_str(), Some("mac-a"));
    assert_eq!(about_j["sync"]["peers"], 1);
    assert_eq!(about_j["sync"]["conflicts"], 1);

    // Export --since all and --since <rep>=0 work cleanly.
    let exp_all = run_json(&[
        "sync", "--brain", a_str, "--format", "json", "export", "--since", "all",
    ]);
    assert_eq!(exp_all["envelopes"].as_array().unwrap().len(), 1);
    let vec_arg = format!("{rep_a}=0");
    let exp_vec = run_json(&[
        "sync", "--brain", a_str, "--format", "json", "export", "--since", &vec_arg,
    ]);
    assert_eq!(exp_vec["envelopes"].as_array().unwrap().len(), 1);
}

#[test]
fn cli_copy_guard_rebind_new_replica_bucket_notices_and_git_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.mnemo");
    let raw_copy = tmp.path().join("raw_copy.mnemo");
    let moved = tmp.path().join("moved.mnemo");
    let sync_dir = tmp.path().join("sync");
    let a_str = a.to_str().unwrap();
    let copy_str = raw_copy.to_str().unwrap();
    let moved_str = moved.to_str().unwrap();
    let dir_str = sync_dir.to_str().unwrap();

    create_brain(&a).close().unwrap();
    run_ok(&[
        "sync", "--brain", a_str, "init", "--label", "orig", "--dir", dir_str,
    ]);

    // Raw OS file copy triggers proactive banner in `status` and refuses `export`.
    std::fs::copy(&a, &raw_copy).unwrap();
    let st_copy = run_ok(&["sync", "--brain", copy_str, "status"]);
    assert!(st_copy.contains("WARNING:"), "{st_copy}");
    assert!(st_copy.contains("new-replica"), "{st_copy}");
    assert!(st_copy.contains("rebind"), "{st_copy}");

    let exp_refused = run_mnemo(&["sync", "--brain", copy_str, "export", dir_str]);
    assert!(!exp_refused.status.success(), "raw copy export must fail");

    // `new-replica` mints fresh ID and unblocks export.
    let nr_j = run_json(&[
        "sync",
        "--brain",
        copy_str,
        "--format",
        "json",
        "new-replica",
        "--label",
        "copied-mac",
    ]);
    assert_ne!(
        nr_j["previous_replica_id"].as_str(),
        nr_j["state"]["replica_id"].as_str()
    );
    assert_eq!(nr_j["state"]["device_label"].as_str(), Some("copied-mac"));

    // Moving the original brain + `rebind` keeps replica ID and clears banner.
    std::fs::rename(&a, &moved).unwrap();
    let st_moved = run_ok(&["sync", "--brain", moved_str, "status"]);
    assert!(st_moved.contains("WARNING:"), "{st_moved}");
    let rb_txt = run_ok(&["sync", "--brain", moved_str, "rebind"]);
    assert!(rb_txt.contains("Rebound origin"), "{rb_txt}");
    let st_after_rb = run_ok(&["sync", "--brain", moved_str, "status"]);
    assert!(!st_after_rb.contains("WARNING:"), "{st_after_rb}");

    // Seed Bucket A (OS metadata), Bucket B (.icloud), Bucket C (Dropbox conflicted copy) in group dir.
    let st_j = run_json(&["sync", "--brain", moved_str, "--format", "json", "status"]);
    let gprefix = st_j["group_prefix"].as_str().unwrap();
    let gdir = sync_dir.join(gprefix);
    std::fs::create_dir_all(&gdir).unwrap();
    std::fs::write(gdir.join(".DS_Store"), b"os").unwrap();
    std::fs::write(
        gdir.join(".0123456789abcdef0123456789abcdef-00000001.mnsync.icloud"),
        b"stub",
    )
    .unwrap();
    std::fs::write(
        gdir.join("0123456789abcdef0123456789abcdef-00000001 (Mac's conflicted copy).mnsync"),
        b"dup",
    )
    .unwrap();

    let scan_txt = run_ok(&["sync", "--brain", moved_str, "status", dir_str]);
    assert!(scan_txt.contains("pending/in-flight"), "{scan_txt}");
    assert!(scan_txt.contains("conflict copy"), "{scan_txt}");
    assert!(!scan_txt.contains(".DS_Store"), "{scan_txt}");

    // Git worktree refusal by default, --allow-git-repo opt-in, unconditional .git/ refusal.
    let git_repo = tmp.path().join("repo");
    let dot_git = git_repo.join(".git");
    let inside_repo = git_repo.join("envelopes");
    std::fs::create_dir_all(&dot_git).unwrap();
    std::fs::create_dir_all(&inside_repo).unwrap();
    let repo_refused = run_mnemo(&[
        "sync",
        "--brain",
        moved_str,
        "export",
        inside_repo.to_str().unwrap(),
    ]);
    assert!(
        !repo_refused.status.success(),
        "git worktree must be refused by default"
    );
    run_ok(&[
        "sync",
        "--brain",
        moved_str,
        "export",
        inside_repo.to_str().unwrap(),
        "--allow-git-repo",
    ]);
    let dot_git_refused = run_mnemo(&[
        "sync",
        "--brain",
        moved_str,
        "export",
        dot_git.to_str().unwrap(),
        "--allow-git-repo",
    ]);
    assert!(
        !dot_git_refused.status.success(),
        ".git/ must be unconditionally refused even with --allow-git-repo"
    );
}

/// RB-022.1: CLI `mnemo sync` with `MNEMO_AGENT` active in the environment
/// must never stamp the importer's author onto imported author-less records or
/// pristine conflict copies; both replicas must converge to identical metadata
/// with `pending_changes == 0` and zero ping-pong.
#[test]
fn cli_sync_with_mnemo_agent_env_preserves_metadata_and_zero_ping_pong() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.mnemo");
    let b = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("folder");
    let a_str = a.to_str().unwrap();
    let b_str = b.to_str().unwrap();
    let dir_str = sync_dir.to_str().unwrap();

    let run_as = |agent: &str, args: &[&str]| -> Value {
        let out = Command::new(bin())
            .args(args)
            .env("MNEMO_PASSPHRASE", PASS)
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .env("MNEMO_AGENT", agent)
            .output()
            .expect("spawn mnemo binary");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(
            out.status.success(),
            "mnemo {:?} (MNEMO_AGENT={agent}) failed\nstdout:\n{stdout}\nstderr:\n{stderr}",
            args
        );
        serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!("invalid JSON from {:?}: {e}\nstdout:\n{stdout}", args);
        })
    };

    // Seed shared baseline fact with no author set.
    let shared_id = {
        let mut db = create_brain(&a);
        let id = db
            .remember(Memory::new("shared base", MemoryType::Semantic, vec4(1)))
            .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        id
    };

    run_as(
        "worker-a",
        &[
            "sync", "--brain", a_str, "--format", "json", "init", "--label", "mac-a", "--dir",
            dir_str,
        ],
    );
    run_as(
        "worker-a",
        &["sync", "--brain", a_str, "--format", "json", "export"],
    );
    run_as(
        "worker-a",
        &[
            "sync", "--brain", a_str, "--format", "json", "clone", b_str, "--label", "linux-b",
        ],
    );
    run_as(
        "worker-b",
        &[
            "sync", "--brain", b_str, "--format", "json", "set-dir", dir_str,
        ],
    );

    // Concurrent edits to `shared_id` + an author-less record on B.
    {
        let mut da = Mnemo::open(&a, PASS).unwrap();
        da.update(
            &shared_id,
            MemoryPatch {
                content: Some("cli edit A".into()),
                vector: Some(vec4(11)),
                ..Default::default()
            },
        )
        .unwrap();
        da.flush().unwrap();
        da.close().unwrap();
    }
    let b_authorless_id = {
        let mut db = Mnemo::open(&b, PASS).unwrap();
        db.update(
            &shared_id,
            MemoryPatch {
                content: Some("cli edit B".into()),
                vector: Some(vec4(12)),
                ..Default::default()
            },
        )
        .unwrap();
        let id = db
            .remember(Memory::new(
                "authorless peer fact",
                MemoryType::Semantic,
                vec4(2),
            ))
            .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        id
    };

    // Bidirectional CLI sync with distinct `MNEMO_AGENT` values active.
    run_as(
        "worker-a",
        &["sync", "--brain", a_str, "--format", "json", "sync"],
    );
    run_as(
        "worker-b",
        &["sync", "--brain", b_str, "--format", "json", "sync"],
    );
    run_as(
        "worker-a",
        &["sync", "--brain", a_str, "--format", "json", "sync"],
    );

    // Both replicas report pending_changes == 0 and export 0 envelopes on follow-up sync.
    let st_a = run_as(
        "worker-a",
        &["sync", "--brain", a_str, "--format", "json", "status"],
    );
    let st_b = run_as(
        "worker-b",
        &["sync", "--brain", b_str, "--format", "json", "status"],
    );
    assert_eq!(st_a["pending_changes"], 0);
    assert_eq!(st_b["pending_changes"], 0);

    let ping_a = run_as(
        "worker-a",
        &["sync", "--brain", a_str, "--format", "json", "sync"],
    );
    let ping_b = run_as(
        "worker-b",
        &["sync", "--brain", b_str, "--format", "json", "sync"],
    );
    assert_eq!(ping_a["export"]["envelopes"].as_array().unwrap().len(), 0);
    assert_eq!(ping_b["export"]["envelopes"].as_array().unwrap().len(), 0);

    // Verify exact metadata equality and no spurious `_mnemo.author` stamping.
    let mut da = Mnemo::open(&a, PASS).unwrap();
    let mut db = Mnemo::open(&b, PASS).unwrap();
    let mut a_mems = da.memories().unwrap();
    let mut b_mems = db.memories().unwrap();
    a_mems.sort_by_key(|m| m.id);
    b_mems.sort_by_key(|m| m.id);
    assert_eq!(a_mems.len(), b_mems.len());
    for (ma, mb) in a_mems.iter().zip(b_mems.iter()) {
        assert_eq!(ma.id, mb.id);
        assert_eq!(ma.content, mb.content);
        assert_eq!(ma.metadata, mb.metadata);
    }
    assert!(!da
        .get(&b_authorless_id)
        .unwrap()
        .metadata
        .contains_key(MNEMO_META_AUTHOR));
    let conflict_copy = a_mems
        .iter()
        .find(|m| {
            m.id != shared_id
                && m.metadata
                    .get(MNEMO_META_MERGE_CONFLICT)
                    .and_then(Value::as_bool)
                    == Some(true)
        })
        .expect("conflict copy must exist");
    assert!(!conflict_copy.metadata.contains_key(MNEMO_META_AUTHOR));
}
