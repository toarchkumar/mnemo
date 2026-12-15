//! v0.30.0 PR 1 (`v0300-1`, `REV-041.2`, `REV-042.1`): integration tests for
//! zero-homework Day-1 auto-bootstrap (`mnemo import --from git`, `mnemo absorb`,
//! worktree-aware Claude auto-memory + ADR discovery, and `mnemo onboard`
//! `--bootstrap` / `--no-bootstrap` + instant `Try it now: mnemo why <file>`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use mnemo_engine::{
    KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, PolicyMode, PrivacyPolicy,
    MNEMO_META_CONFIRMED_AT, MNEMO_META_EPISTEMIC, MNEMO_META_REFS,
};
use serde_json::Value;

const PASS: &str = "v0300-day1-bootstrap-passphrase";

const FAKE_EMBED_PY: &str = r#"
import sys, json
DIMS = 384
for line in sys.stdin:
    s = json.loads(line)
    axis = sum(bytearray(s.encode("utf-8"))) % DIMS
    v = [0.0] * DIMS
    v[axis] = 1.0
    print(json.dumps(v), flush=True)
"#;

fn python_cmd() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn write_fake_embedder(dir: &Path) -> String {
    let script = dir.join("fake_embed_384.py");
    std::fs::write(&script, FAKE_EMBED_PY).unwrap();
    let script_str = script.to_string_lossy().replace('\\', "/");
    format!("{} \"{script_str}\"", python_cmd())
}

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn create_brain(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let cfg = MnemoConfig {
        dimensions: 384,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(path, PASS, cfg).unwrap();
    db.remember(Memory::scaffold_manifest(384)).unwrap();
    db.flush().unwrap();
    db.close().unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test Dev",
            "-c",
            "user.email=dev@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
}

fn encode_project_dir(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut raw = canon.to_string_lossy().into_owned();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        raw = stripped.to_string();
    }
    while raw.len() > 1 && (raw.ends_with('/') || raw.ends_with('\\')) {
        raw.pop();
    }
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn run_mnemo(cwd: &Path, home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(mnemo_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("MNEMO_ATTACH")
        .env_remove("MNEMO_PERSONAL_BRAIN")
        .env_remove("MNEMO_DEV_HOOK_EMBED_CMD")
        .env_remove("MNEMO_DEV_HOOK_EMBED_NAME")
        .env_remove("MNEMO_DEV_ONBOARD_TTY");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn mnemo")
}

#[test]
fn unborn_head_and_shallow_clone_are_handled_gracefully() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // 1. Unborn HEAD (fresh `git init` with 0 commits): zero error, zero WAL mutation.
    let empty_repo = tmp.path().join("empty_repo");
    init_git_repo(&empty_repo);
    let empty_brain = empty_repo.join(".git/mnemo/project.mnemo");
    create_brain(&empty_brain);
    let before_bytes = std::fs::read(&empty_brain).unwrap();

    let out = run_mnemo(
        &empty_repo,
        &home,
        &["import", "--from", "git", "--json"],
        &[],
    );
    assert!(
        out.status.success(),
        "unborn HEAD import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["added"], 0);
    assert_eq!(rep["updated"], 0);
    assert_eq!(rep["unchanged"], 0);
    assert_eq!(rep["sources"]["scanned_commits"], 0);
    assert_eq!(
        std::fs::read(&empty_brain).unwrap(),
        before_bytes,
        "zero-item cold path must not mutate the brain file"
    );

    // 2. Shallow clone (`git clone --depth 1`): succeeds and reports shallow_note.
    let origin = tmp.path().join("origin_repo");
    init_git_repo(&origin);
    std::fs::write(origin.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(&origin, &["add", "a.rs"]);
    git(
        &origin,
        &[
            "commit",
            "-q",
            "-m",
            "Initial architecture setup\n\nWe separate storage and query layers so read paths never acquire exclusive locks during concurrent recall.",
        ],
    );
    std::fs::write(origin.join("b.rs"), "pub fn b() {}\n").unwrap();
    git(&origin, &["add", "b.rs"]);
    git(
        &origin,
        &[
            "commit",
            "-q",
            "-m",
            "Revert \"Switch WAL flush to async background thread\"\n\nReverting because crash-recovery tests saw torn tail frames under sudden SIGKILL on macOS APFS.",
        ],
    );

    let shallow = tmp.path().join("shallow_repo");
    let canon_origin = std::fs::canonicalize(&origin).unwrap();
    let origin_str = canon_origin.to_string_lossy();
    let origin_plain = origin_str.strip_prefix(r"\\?\").unwrap_or(&origin_str);
    let origin_slashes = origin_plain.replace('\\', "/");
    let origin_url = if origin_slashes.starts_with('/') {
        format!("file://{origin_slashes}")
    } else {
        format!("file:///{origin_slashes}")
    };
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &origin_url,
            shallow.to_str().unwrap(),
        ],
    );
    let shallow_brain = shallow.join(".git/mnemo/project.mnemo");
    create_brain(&shallow_brain);

    let out = run_mnemo(
        &shallow,
        &home,
        &["import", "--from", "git", "--dry-run", "--json"],
        &[],
    );
    assert!(
        out.status.success(),
        "shallow clone import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    let note = rep["shallow_note"].as_str().unwrap_or("");
    assert!(
        note.contains("shallow clone: scanned 1 available commit(s)"),
        "expected shallow clone note, got: {rep}"
    );
    assert_eq!(rep["added"], 1);
    assert_eq!(rep["sources"]["git_reverts"], 1);
}

#[test]
fn git_miner_classifies_reverts_rationale_filters_noise_caps_bulk_refs_and_preserves_confirmed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("bulk")).unwrap();

    // Commit 1: noisy one-liner -> MUST be skipped.
    std::fs::write(repo.join("src/typo.rs"), "pub const X: usize = 1;\n").unwrap();
    git(&repo, &["add", "src/typo.rs"]);
    git(&repo, &["commit", "-q", "-m", "fix typo"]);

    // Commit 2: automated dependency bump -> MUST be skipped.
    std::fs::write(repo.join("Cargo.lock"), "# bump\n").unwrap();
    git(&repo, &["add", "Cargo.lock"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Bump serde from 1.0.1 to 1.0.2\n\nBumps serde from 1.0.1 to 1.0.2 with an automated dependabot changelog table that is very long and repetitive.",
        ],
    );

    // Commit 3: high-signal multi-line rationale commit touching `src/auth.rs`.
    std::fs::write(
        repo.join("src/auth.rs"),
        "pub fn verify_token() -> bool { true }\n",
    )
    .unwrap();
    git(&repo, &["add", "src/auth.rs"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Use Argon2id for local key derivation\n\nChosen over PBKDF2 to resist GPU cracking on exported backup files while staying under 80ms on laptop CPUs.\n\nSigned-off-by: Test Dev <dev@example.com>",
        ],
    );
    let rationale_sha = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // Commit 4: monorepo bulk-churn commit touching 25 files (>20) with long rationale.
    for i in 0..25 {
        std::fs::write(
            repo.join(format!("bulk/file_{i:02}.rs")),
            format!("pub const N_{i}: usize = {i};\n"),
        )
        .unwrap();
    }
    git(&repo, &["add", "bulk"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Architecture: migrate error types across workspace modules\n\nConsolidated 25 modules onto a single typed error enum so callers can match lock-timeout errors deterministically across all crates.",
        ],
    );
    let bulk_sha = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // Commit 5: revert commit touching `src/auth.rs`.
    std::fs::write(
        repo.join("src/auth.rs"),
        "pub fn verify_token() -> bool { false }\n",
    )
    .unwrap();
    git(&repo, &["add", "src/auth.rs"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Revert \"Cache decrypted session tokens in /tmp\"\n\nReverting because shared temp directories broke multi-user isolation on CI runners.",
        ],
    );
    let revert_sha = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // Commit 6: bare merge commit without custom rationale -> MUST be skipped.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    std::fs::write(repo.join("src/side.rs"), "pub fn side() {}\n").unwrap();
    git(&repo, &["add", "src/side.rs"]);
    git(&repo, &["commit", "-q", "-m", "chore: side helper"]);
    let default_branch = git(&repo, &["branch", "--list", "main", "master"]);
    let main_branch = default_branch
        .lines()
        .map(|l| l.trim().trim_start_matches('*').trim())
        .find(|l| !l.is_empty())
        .unwrap_or("master")
        .to_string();
    git(&repo, &["checkout", "-q", &main_branch]);
    git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "side",
            "-m",
            "Merge branch 'side'",
        ],
    );

    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);

    // Phase A: `--dry-run` is strictly read-only and never starts the embedder.
    let before = std::fs::read(&brain).unwrap();
    let dry = run_mnemo(
        &repo,
        &home,
        &["import", "--from", "git", "--dry-run", "--json"],
        &[],
    );
    assert!(
        dry.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        before,
        "--dry-run must be strictly read-only"
    );
    let dry_rep: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(
        dry_rep["added"], 3,
        "expected exactly 3 mined commits: {dry_rep}"
    );
    assert_eq!(dry_rep["sources"]["git_reverts"], 1);
    assert_eq!(dry_rep["sources"]["git_decisions"], 2);

    // Phase B: `--max-items 2` prioritizes revert first, then ADR/architecture rationale.
    let capped = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            "--max-items",
            "2",
            "--dry-run",
            "--json",
        ],
        &[],
    );
    assert!(capped.status.success());
    let cap_rep: Value = serde_json::from_slice(&capped.stdout).unwrap();
    let cap_keys: Vec<&str> = cap_rep["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["key"].as_str())
        .collect();
    assert_eq!(cap_keys.len(), 2, "{cap_rep}");
    assert_eq!(cap_keys[0], format!("dead_end.git.{revert_sha}"));

    // Phase C: Real write (single batch embed + single WAL flush).
    let live = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(
        live.status.success(),
        "live git import failed: {}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_rep: Value = serde_json::from_slice(&live.stdout).unwrap();
    assert_eq!(live_rep["added"], 3, "{live_rep}");
    let try_line = live_rep["try_it_now"].as_str().unwrap_or("");
    assert!(
        try_line.contains("Try it now: mnemo why src/auth.rs"),
        "expected most-referenced existing file src/auth.rs in try_it_now: {live_rep}"
    );

    // Inspect stored records directly in the brain.
    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();

        let rev_key = format!("dead_end.git.{revert_sha}");
        let rev_mem = db.history(&rev_key, None).unwrap().pop().unwrap();
        assert_eq!(rev_mem.memory_type, MemoryType::Episodic);
        assert_eq!(
            rev_mem
                .metadata
                .get(MNEMO_META_EPISTEMIC)
                .and_then(Value::as_str),
            Some("hypothesis"),
            "mined git revert must ALWAYS be staged as [Hypothesis]"
        );
        assert!(
            !rev_mem.metadata.contains_key(MNEMO_META_CONFIRMED_AT),
            "mined git revert must NEVER be auto-confirmed"
        );
        let rev_refs: Vec<&str> = rev_mem
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(rev_refs.contains(&format!("git:{revert_sha}").as_str()));
        assert!(rev_refs.contains(&"file:src/auth.rs"));

        let dec_key = format!("decision.git.{rationale_sha}");
        let dec_mem = db.history(&dec_key, None).unwrap().pop().unwrap();
        assert_eq!(dec_mem.memory_type, MemoryType::Semantic);
        assert_eq!(
            dec_mem
                .metadata
                .get(MNEMO_META_EPISTEMIC)
                .and_then(Value::as_str),
            Some("hypothesis")
        );
        let dec_refs: Vec<&str> = dec_mem
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(dec_refs.contains(&"file:src/auth.rs"));

        // Monorepo bulk-churn commit (>20 files): ZERO `file:<path>` refs!
        let bulk_key = format!("decision.git.{bulk_sha}");
        let bulk_mem = db.history(&bulk_key, None).unwrap().pop().unwrap();
        let bulk_refs: Vec<&str> = bulk_mem
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            bulk_refs,
            vec![format!("git:{bulk_sha}").as_str()],
            "bulk >20-file commit must attach ZERO file:<path> refs: {bulk_refs:?}"
        );
    }

    // Phase D: Idempotent re-run -> 0 added, 0 updated, 3 unchanged, byte-identical file!
    let after_first = std::fs::read(&brain).unwrap();
    let rerun = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(rerun.status.success());
    let rerun_rep: Value = serde_json::from_slice(&rerun.stdout).unwrap();
    assert_eq!(rerun_rep["added"], 0);
    assert_eq!(rerun_rep["updated"], 0);
    assert_eq!(rerun_rep["unchanged"], 3);
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        after_first,
        "idempotent re-run must not mutate brain bytes"
    );

    // Phase E: Confirm a hypothesis (`mnemo confirm`), then re-run git import ->
    // MUST preserve `[Fact]` and NEVER demote it back to `[Hypothesis]`!
    let dec_key = format!("decision.git.{rationale_sha}");
    let confirm_out = run_mnemo(&repo, &home, &["confirm", &dec_key], &[]);
    assert!(
        confirm_out.status.success(),
        "confirm failed: {}",
        String::from_utf8_lossy(&confirm_out.stderr)
    );
    let after_confirm = std::fs::read(&brain).unwrap();
    let rerun2 = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(rerun2.status.success());
    let rerun2_rep: Value = serde_json::from_slice(&rerun2.stdout).unwrap();
    assert_eq!(rerun2_rep["added"], 0);
    assert_eq!(rerun2_rep["updated"], 0);
    assert_eq!(rerun2_rep["unchanged"], 3);
    assert_eq!(std::fs::read(&brain).unwrap(), after_confirm);
    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let confirmed = db.history(&dec_key, None).unwrap().pop().unwrap();
    assert!(
        confirmed.metadata.contains_key(MNEMO_META_CONFIRMED_AT),
        "re-import must never demote a user-confirmed [Fact]"
    );
}

#[test]
fn git_miner_enforces_mnemoignore_and_privacy_policy_redaction_and_reject() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("secrets")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();

    // Add `.mnemoignore` excluding `secrets/**`.
    std::fs::write(repo.join(".mnemoignore"), "secrets/**\n").unwrap();

    // Commit touching ONLY ignored files -> MUST be skipped cleanly.
    std::fs::write(repo.join("secrets/creds.env"), "FOO=bar\n").unwrap();
    git(&repo, &["add", "secrets/creds.env"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Rotate local staging secrets\n\nDetailed rationale about rotating staging keys that only touches ignored files under secrets/.",
        ],
    );

    // Commit containing a real-shape GitHub token in the commit body.
    let secret_tok = "ghp_1234567890abcdef1234567890abcdef1234";
    std::fs::write(repo.join("src/client.rs"), "pub fn call() {}\n").unwrap();
    git(&repo, &["add", "src/client.rs"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!(
                "Configure API client retry backoff\n\nTested with token {secret_tok} against staging endpoint; exponential backoff avoids rate-limit storms."
            ),
        ],
    );
    let token_sha = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // 1. Default policy (Redact): secret is redacted, ignored-only commit is skipped.
    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);
    let out = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "redacting import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout_str.contains(secret_tok), "secret leaked to stdout!");
    let rep: Value = serde_json::from_str(&stdout_str).unwrap();
    assert_eq!(rep["added"], 1, "{rep}");
    assert_eq!(rep["skipped"], 1, "{rep}");
    assert!(rep["redacted_secrets"].as_u64().unwrap() >= 1, "{rep}");

    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
        let mem = db
            .history(&format!("decision.git.{token_sha}"), None)
            .unwrap()
            .pop()
            .unwrap();
        assert!(
            !mem.content.contains(secret_tok),
            "raw secret must NEVER be stored in brain"
        );
        assert!(
            mem.content.contains("[redacted:"),
            "expected redaction marker in stored content: {}",
            mem.content
        );
    }

    // 2. Strict Reject policy (`policy.secrets = Reject`): commit with secret is skipped
    //    with class-name-only reason (never echoing secret text!).
    let brain_reject = tmp.path().join("reject.mnemo");
    create_brain(&brain_reject);
    {
        let mut db = Mnemo::open(&brain_reject, PASS).unwrap();
        let pol = PrivacyPolicy {
            secrets: PolicyMode::Reject,
            ..Default::default()
        };
        db.set_policy(pol).unwrap();
        db.flush().unwrap();
    }
    let out_rej = run_mnemo(
        &repo,
        &home,
        &[
            "import",
            "--from",
            "git",
            brain_reject.to_str().unwrap(),
            "--dry-run",
            "--json",
        ],
        &[],
    );
    assert!(
        out_rej.status.success(),
        "reject-mode git import should skip offending commit cleanly: {}",
        String::from_utf8_lossy(&out_rej.stderr)
    );
    let rej_str = String::from_utf8_lossy(&out_rej.stdout);
    assert!(
        !rej_str.contains(secret_tok),
        "secret leaked in reject report!"
    );
    let rej_rep: Value = serde_json::from_str(&rej_str).unwrap();
    assert_eq!(rej_rep["added"], 0, "{rej_rep}");
    assert_eq!(rej_rep["skipped"], 2, "{rej_rep}");
}

#[test]
fn absorb_combines_git_adrs_and_worktree_claude_memory_and_supports_source_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    // Main repo with git rationale commit, ADR dir, and DECISIONS.md.
    let main_repo = tmp.path().join("main_repo");
    init_git_repo(&main_repo);
    std::fs::create_dir_all(main_repo.join("docs/adr")).unwrap();
    std::fs::create_dir_all(main_repo.join("src")).unwrap();

    std::fs::write(
        main_repo.join("docs/adr/001-storage.md"),
        "# ADR 001: Single-file storage\n\nKeep all memory state inside one encrypted `.mnemo` file so backups are atomic.\n",
    )
    .unwrap();
    std::fs::write(
        main_repo.join("DECISIONS.md"),
        "# Decisions\n\n## Locking\nAlways take shared locks for reads and exclusive locks for writes.\n\n## Formatting\nNever break wire compatibility without bumping the format version.\n",
    )
    .unwrap();
    std::fs::write(main_repo.join("src/engine.rs"), "pub fn open() {}\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(
        &main_repo,
        &[
            "commit",
            "-q",
            "-m",
            "Establish single-file encrypted engine layout\n\nStoring vectors, WAL, and metadata in one file guarantees zero sibling-config drift across developer machines.",
        ],
    );

    // Put Claude auto-memory notes under the MAIN repo's encoded path.
    let main_encoded = encode_project_dir(&main_repo);
    let claude_dir = home
        .join(".claude")
        .join("projects")
        .join(main_encoded)
        .join("memory");
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::fs::write(
        claude_dir.join("release_rule.md"),
        "---\nname: Release branch rule\ntype: feedback\n---\nAlways cut a release branch before tagging.\n",
    )
    .unwrap();

    // Create a linked git worktree!
    let wt_dir = tmp.path().join("linked_wt");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt_dir.to_str().unwrap(),
        ],
    );

    // Project brain lives in `<git-common-dir>/mnemo/project.mnemo` (shared with worktree).
    let brain = main_repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);

    // Run `mnemo absorb` from INSIDE the linked worktree!
    let out = run_mnemo(
        &wt_dir,
        &home,
        &[
            "absorb",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "worktree absorb failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["from"], "absorb");
    assert_eq!(rep["sources"]["git_decisions"], 1, "{rep}");
    assert!(
        rep["sources"]["adr_notes"].as_u64().unwrap() >= 3,
        "expected ADR + DECISIONS.md sections: {rep}"
    );
    assert_eq!(
        rep["sources"]["claude_notes"], 1,
        "worktree absorb must discover main repo's Claude auto-memory via <git-common-dir>/..: {rep}"
    );
    assert!(
        rep["try_it_now"]
            .as_str()
            .unwrap_or("")
            .contains("Try it now: mnemo why "),
        "absorb should emit Try it now proof line: {rep}"
    );

    // Verify EVERY absorbed item is staged strictly as `[Hypothesis]`.
    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    for item in rep["items"].as_array().unwrap() {
        let key = item["key"].as_str().unwrap();
        if key.is_empty() {
            continue;
        }
        let mem = db.history(key, None).unwrap().pop().unwrap();
        assert_eq!(
            mem.metadata
                .get(MNEMO_META_EPISTEMIC)
                .and_then(Value::as_str),
            Some("hypothesis"),
            "absorbed item {key} must be staged as [Hypothesis]"
        );
        assert!(!mem.metadata.contains_key(MNEMO_META_CONFIRMED_AT));
    }

    // Selective flags (`--no-git`, `--no-docs`, `--no-claude`) cleanly disable each source.
    let only_claude = run_mnemo(
        &wt_dir,
        &home,
        &["absorb", "--dry-run", "--no-git", "--no-docs", "--json"],
        &[],
    );
    assert!(only_claude.status.success());
    let oc_rep: Value = serde_json::from_slice(&only_claude.stdout).unwrap();
    assert_eq!(oc_rep["sources"]["git_decisions"], 0);
    assert_eq!(oc_rep["sources"]["adr_notes"], 0);
    assert_eq!(oc_rep["sources"]["claude_notes"], 1);
}

#[test]
fn onboard_day1_bootstrap_stages_hypotheses_avoids_deleted_files_and_honors_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let keystore = tmp.path().join("keystore");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&keystore).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    // Build a repo where `src/deleted.rs` is referenced in TWO rationale commits
    // and then deleted, while `src/live.rs` exists at HEAD and is referenced once.
    let make_repo = |name: &str| -> PathBuf {
        let repo = tmp.path().join(name);
        init_git_repo(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();

        std::fs::write(repo.join("src/deleted.rs"), "pub fn old() {}\n").unwrap();
        git(&repo, &["add", "src/deleted.rs"]);
        git(
            &repo,
            &[
                "commit",
                "-q",
                "-m",
                "Prototype legacy parser module\n\nTemporary prototype built to validate streaming frame boundaries before rewriting the parser in zero-copy form.",
            ],
        );

        std::fs::write(repo.join("src/deleted.rs"), "pub fn old_v2() {}\n").unwrap();
        git(&repo, &["add", "src/deleted.rs"]);
        git(
            &repo,
            &[
                "commit",
                "-q",
                "-m",
                "Revert \"Add buffering cache to legacy parser\"\n\nReverting because double-buffering doubled peak RSS during large WAL recovery runs.",
            ],
        );

        // Delete `src/deleted.rs` and create `src/live.rs`.
        std::fs::remove_file(repo.join("src/deleted.rs")).unwrap();
        std::fs::write(repo.join("src/live.rs"), "pub fn current_parser() {}\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "commit",
                "-q",
                "-m",
                "Replace legacy parser with zero-copy streaming parser\n\nRemoved the prototype parser and switched to streaming slices to keep memory overhead strictly bounded.",
            ],
        );
        repo
    };

    // 1. Fresh brain `mnemo onboard --client gemini-cli --yes` (with dev-hooks embedder):
    //    auto-bootstraps, stages [Hypothesis] items, and emits `Try it now: mnemo why src/live.rs`
    //    (NEVER suggesting deleted `src/deleted.rs`!).
    let repo1 = make_repo("repo_fresh");
    let env_with_embed = [
        ("MNEMO_DEV_KEYSTORE", keystore.to_str().unwrap()),
        ("MNEMO_DEV_HOOK_EMBED_CMD", embed_cmd.as_str()),
        ("MNEMO_DEV_HOOK_EMBED_NAME", "fake-384"),
    ];

    // Check `--print` in TTY mode first: shows dry-run preview counts, creates NOTHING.
    let mut env_tty = env_with_embed.to_vec();
    env_tty.push(("MNEMO_DEV_ONBOARD_TTY", "1"));
    let preview = run_mnemo(
        &repo1,
        &home,
        &["onboard", "--client", "gemini-cli", "--print"],
        &env_tty,
    );
    assert!(
        preview.status.success(),
        "onboard --print failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_str = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_str.contains("Bootstrap")
            && preview_str.contains("stage 3 item(s) as [Hypothesis]"),
        "expected TTY bootstrap dry-run preview counts:\n{preview_str}"
    );
    assert!(
        !repo1.join(".git/mnemo/project.mnemo").exists(),
        "--print must not create the brain"
    );

    // Now run actual fresh onboard (`--yes`, non-TTY).
    let out = run_mnemo(
        &repo1,
        &home,
        &["onboard", "--client", "gemini-cli", "--yes"],
        &env_with_embed,
    );
    assert!(
        out.status.success(),
        "fresh onboard with bootstrap failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("bootstrap: staged 3 item(s) as [Hypothesis]"),
        "expected bootstrap staged summary:\n{text}"
    );
    assert!(
        text.contains("Try it now: mnemo why src/live.rs  (staged as [Hypothesis] -- confirm keepers with mnemo confirm "),
        "expected existing-file Day-1 proof output:\n{text}"
    );
    assert!(
        !text.contains("Try it now: mnemo why src/deleted.rs"),
        "MUST NEVER suggest a deleted file in Try it now:\n{text}"
    );

    // Running the suggested `mnemo why src/live.rs` works immediately on Day 1!
    let why = run_mnemo(
        &repo1,
        &home,
        &["why", "src/live.rs"],
        &[("MNEMO_DEV_KEYSTORE", keystore.to_str().unwrap())],
    );
    assert!(
        why.status.success(),
        "mnemo why src/live.rs failed: {}",
        String::from_utf8_lossy(&why.stderr)
    );
    let why_out = String::from_utf8_lossy(&why.stdout);
    assert!(
        why_out.contains("[Hypothesis]") && why_out.contains("zero-copy"),
        "Day-1 `mnemo why src/live.rs` should surface staged [Hypothesis] rationale:\n{why_out}"
    );

    // Bare re-run on existing brain does NOT re-run bootstrap.
    let rerun = run_mnemo(
        &repo1,
        &home,
        &["onboard", "--client", "gemini-cli", "--yes"],
        &env_with_embed,
    );
    assert!(rerun.status.success());
    let rerun_text = String::from_utf8_lossy(&rerun.stdout);
    assert!(
        !rerun_text.contains("Try it now: mnemo why"),
        "bare re-run on existing brain must stay quiet:\n{rerun_text}"
    );

    // 2. `--no-bootstrap` on fresh brain opts out cleanly; explicit `--bootstrap` on
    //    that existing brain runs bootstrap afterward!
    let repo2 = make_repo("repo_optout");
    let optout = run_mnemo(
        &repo2,
        &home,
        &[
            "onboard",
            "--client",
            "gemini-cli",
            "--no-bootstrap",
            "--yes",
        ],
        &env_with_embed,
    );
    assert!(optout.status.success());
    let optout_text = String::from_utf8_lossy(&optout.stdout);
    assert!(
        optout_text.contains("bootstrap: skipped (--no-bootstrap)"),
        "expected --no-bootstrap skip line:\n{optout_text}"
    );
    assert!(!optout_text.contains("Try it now: mnemo why"));

    let forced = run_mnemo(
        &repo2,
        &home,
        &["onboard", "--client", "gemini-cli", "--bootstrap", "--yes"],
        &env_with_embed,
    );
    assert!(forced.status.success());
    let forced_text = String::from_utf8_lossy(&forced.stdout);
    assert!(
        forced_text.contains("bootstrap: staged 3 item(s) as [Hypothesis]")
            && forced_text.contains("Try it now: mnemo why src/live.rs"),
        "explicit --bootstrap on existing brain must stage and print Try it now:\n{forced_text}"
    );

    // 3. `--no-model` on fresh brain skips bootstrap gracefully (1-line note, exit 0).
    let repo3 = make_repo("repo_nomodel");
    let nomodel = run_mnemo(
        &repo3,
        &home,
        &["onboard", "--client", "gemini-cli", "--no-model", "--yes"],
        &env_with_embed,
    );
    assert!(nomodel.status.success());
    let nomodel_text = String::from_utf8_lossy(&nomodel.stdout);
    assert!(
        nomodel_text.contains("bootstrap: skipped (--no-model"),
        "expected graceful 1-line --no-model bootstrap skip:\n{nomodel_text}"
    );
}

#[test]
fn rb030_2_bare_ignored_or_escaping_mnemo_ref_does_not_abort_and_preserves_tier2_in_absorb() {
    // RB-030.2 regression test:
    // (a) Bare ignored/escaping `Mnemo-Ref:` trailers (`.env`, `secrets/creds.env`,
    //     `../outside`, `file:../outside`) MUST be dropped before write so they
    //     never abort `mnemo import --from git` / `mnemo absorb` mid-batch, while
    //     non-ignored valid refs (`src/app.rs`, `RFC-042`) survive.
    // (b) A `Mnemo-Ref:` commit WITHOUT strong keywords stays ranked at Tier 2
    //     in `mnemo absorb` (beating Tier 3 Claude notes and Tier 4 general
    //     rationale commits when `--max-items` is tight).
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("secrets")).unwrap();

    // `.mnemoignore` excludes `.env` and `secrets/**`.
    std::fs::write(repo.join(".mnemoignore"), ".env\nsecrets/**\n").unwrap();
    std::fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(repo.join("secrets/creds.env"), "TOKEN=2\n").unwrap();

    // Commit 1: `Mnemo-Ref:` commit WITHOUT strong keywords, carrying BOTH
    // bare ignored/escaping refs AND valid refs.
    std::fs::write(repo.join("src/app.rs"), "pub fn app() {}\n").unwrap();
    git(&repo, &["add", "src/app.rs"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Tune worker queue batching\n\n\
             Adjusted batch flush count for steadier throughput on laptops.\n\n\
             Mnemo-Ref: .env, secrets/creds.env, ../outside, file:../outside, src/app.rs, RFC-042",
        ],
    );
    let mnemo_ref_sha = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // Commit 2: General multi-line rationale commit (Tier 4, NO strong keywords,
    // NO `Mnemo-Ref:`).
    std::fs::write(repo.join("src/other.rs"), "pub fn other() {}\n").unwrap();
    git(&repo, &["add", "src/other.rs"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "Tidy log formatting in worker output\n\n\
             Updated progress lines to align columns across narrow terminal widths so operators can read build logs more comfortably during long runs.",
        ],
    );

    // Claude auto-memory note (Tier 3) for this repo!
    let canon_repo = std::fs::canonicalize(&repo).unwrap();
    let encoded = canon_repo
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let claude_mem_dir = home.join(".claude/projects").join(encoded).join("memory");
    std::fs::create_dir_all(&claude_mem_dir).unwrap();
    std::fs::write(
        claude_mem_dir.join("notes.md"),
        "# Notes\n\nRemember to run fmt before pushing local branches.\n",
    )
    .unwrap();

    // Run `mnemo absorb --max-items 1` -> Tier 2 (`Mnemo-Ref:` commit) MUST win
    // over Tier 3 (Claude note) and Tier 4 (general rationale commit), AND MUST
    // NOT abort due to bare ignored/escaping `Mnemo-Ref:` trailers!
    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);
    let out = run_mnemo(
        &repo,
        &home,
        &[
            "absorb",
            "--max-items",
            "1",
            "--embed-cmd",
            &embed_cmd,
            "--embed-name",
            "fake-384",
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "absorb must succeed without aborting on bare ignored Mnemo-Ref:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["added"], 1, "expected 1 staged item: {rep}");

    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let expected_key = format!("decision.git.{mnemo_ref_sha}");
    let hist = db.history(&expected_key, None).unwrap();
    assert_eq!(
        hist.len(),
        1,
        "RB-030.2: Mnemo-Ref commit without strong keywords MUST win Tier 2 over Tier 3 Claude note and Tier 4 rationale commit"
    );
    let refs: Vec<String> = hist[0]
        .metadata
        .get(MNEMO_META_REFS)
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    assert!(
        !refs.iter().any(|r| r.contains(".env") || r.contains("..")),
        "RB-030.2: bare ignored and escaping Mnemo-Ref trailers MUST be dropped: {refs:?}"
    );
    assert!(
        refs.iter().any(|r| r == "RFC-042") && refs.iter().any(|r| r.contains("src/app.rs")),
        "RB-030.2: valid Mnemo-Ref trailers must be preserved: {refs:?}"
    );
}
