//! v0.23.0 (`REV-026.4`, `REV-018.3`): integration tests for `mnemo import`
//! (`--from claude-memory`, `--from markdown`, and legacy `--from jsonl`).
//!
//! Covers:
//! - Auto-discovery of `~/.claude/projects/<encoded>/memory` with dot-to-dash
//!   encoding (e.g. `my.project.nosync` -> `-...-my-project-nosync`)
//! - Frontmatter parsing for BOTH nested `metadata.type` and top-level `type`
//!   (`feedback` -> `procedural`, `project` -> `episodic`, `user`/`reference` -> `semantic`),
//!   plus `name`/`description` and `metadata.{imported_from,source_file,claude_type}`
//! - `MEMORY.md` link-index deduplication (pure index skipped alongside sibling
//!   `*.md` files; standalone prose kept with bullet links stripped; sole `MEMORY.md`
//!   imported verbatim)
//! - Idempotent re-runs (`unchanged` with zero file mutation) and supersession on edit
//!   (`updated` with 2-version `history`)
//! - Secret redaction (`redact::secrets`) on every imported entry + `redacted_secrets` count
//! - Strictly read-only `--dry-run` (brain file bytes byte-for-byte identical, no embedder needed)
//! - Custom `--prefix` and `--format json` output
//! - `--from markdown`: single file H2 split (`> 1` H2 outside fences), single H2 unsplit,
//!   and directory walk skipping `.git/`, `node_modules/`, `target/`
//! - Legacy JSONL `mnemo import <brain> <file>` backward compatibility

use std::path::{Path, PathBuf};
use std::process::Command;

use mnemo_engine::{KdfParams, Memory, MemoryType, Mnemo, MnemoConfig};
use serde_json::Value;

const PASS: &str = "import-cli-test-passphrase";

const FAKE_EMBED_PY: &str = r#"
import sys, json
DIMS = 4
for line in sys.stdin:
    s = json.loads(line)
    axis = sum(bytearray(s.encode("utf-8"))) % DIMS
    v = [0.0] * DIMS
    v[axis] = float(len(s)) + 1.0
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
    let script = dir.join("fake_embed.py");
    std::fs::write(&script, FAKE_EMBED_PY).unwrap();
    let script_str = script.to_string_lossy().replace('\\', "/");
    format!("{} \"{script_str}\"", python_cmd())
}

fn create_brain(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(path, PASS, cfg).unwrap();
    db.remember(Memory::scaffold_manifest(4)).unwrap();
    db.flush().unwrap();
    db.close().unwrap();
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let st = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(st.success(), "git init failed in {}", dir.display());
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

fn run_mnemo(cwd: Option<&Path>, args: &[&str], envs: &[(&str, &str)]) -> (String, String, i32) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    cmd.args(args);
    cmd.env("MNEMO_PASSPHRASE", PASS);
    cmd.env("MNEMO_DEV_NO_KEYCHAIN", "1");
    cmd.env_remove("CLAUDE_PROJECT_DIR");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn mnemo");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn claude_memory_auto_discovery_frontmatter_dedupe_idempotency_and_redaction() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("my.project.nosync");
    init_git_repo(&repo);
    let brain = repo.join(".git").join("mnemo").join("project.mnemo");
    create_brain(&brain);

    let fake_home = tmp.path().join("home");
    let encoded = encode_project_dir(&repo);
    assert!(
        encoded.ends_with("-my-project-nosync"),
        "expected dot-to-dash encoding, got {encoded:?}"
    );
    let mem_dir = fake_home
        .join(".claude")
        .join("projects")
        .join(&encoded)
        .join("memory");
    std::fs::create_dir_all(&mem_dir).unwrap();

    // 1. Pure bullet-link MEMORY.md index -> must be skipped when sibling files exist.
    std::fs::write(
        mem_dir.join("MEMORY.md"),
        "# Project Memory\n\n## Rules\n- [No Mocks](feedback_no_mocks.md) — real DB\n* [Q4 Goal](./project_q4.md)\n",
    )
    .unwrap();

    // 2. Top-level `type: feedback` -> Procedural, includes secrets that must be redacted.
    let gh_tok = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
    let aws_key = "AKIAIOSFODNN7EXAMPLE";
    std::fs::write(
        mem_dir.join("feedback_no_mocks.md"),
        format!(
            "---\nname: No DB mocks\ndescription: Always test against real SQLite\ntype: feedback\n---\nNever mock the database. Bad leaked creds: {gh_tok} and {aws_key}.\n"
        ),
    )
    .unwrap();

    // 3. Nested `metadata.type: project` -> Episodic.
    std::fs::write(
        mem_dir.join("project_q4.md"),
        "---\nname: Q4 Release\nmetadata:\n  type: project\n  description: Ship v0.23.0 cleanly\n---\nCut v0.23.0 from release-0.23.0.\n",
    )
    .unwrap();

    // 4. `type: reference` -> Semantic.
    std::fs::write(
        mem_dir.join("ref_ci.md"),
        "---\nname: CI dashboard\ntype: reference\n---\nCheck GitHub Actions before merging.\n",
    )
    .unwrap();

    let ecmd = write_fake_embedder(tmp.path());
    let home_str = fake_home.to_string_lossy().into_owned();
    let envs: Vec<(&str, &str)> = if cfg!(windows) {
        vec![("USERPROFILE", &home_str), ("HOME", &home_str)]
    } else {
        vec![("HOME", &home_str)]
    };

    // --- Strictly read-only --dry-run (no embedder needed, zero file mutations) ---
    let bytes_before = std::fs::read(&brain).unwrap();
    let (dry_out, dry_err, dry_code) = run_mnemo(
        Some(&repo),
        &[
            "import",
            "--from",
            "claude-memory",
            "--dry-run",
            "--format",
            "json",
        ],
        &envs,
    );
    assert_eq!(dry_code, 0, "stderr: {dry_err}");
    let bytes_after_dry = std::fs::read(&brain).unwrap();
    assert_eq!(
        bytes_before, bytes_after_dry,
        "--dry-run must be strictly read-only (zero byte changes / wal_seq bump)"
    );
    let dry_json: Value = serde_json::from_str(&dry_out).expect("valid dry-run JSON");
    assert_eq!(dry_json["from"], "claude-memory");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["added"], 3);
    assert_eq!(dry_json["updated"], 0);
    assert_eq!(dry_json["unchanged"], 0);
    assert_eq!(dry_json["skipped"], 1);
    assert!(dry_json["redacted_secrets"].as_u64().unwrap() >= 2);

    // --- First real import (auto-discovers brain + claude memory dir) ---
    let (out1, err1, code1) = run_mnemo(
        Some(&repo),
        &[
            "import",
            "--from",
            "claude-memory",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
        ],
        &envs,
    );
    assert_eq!(code1, 0, "stderr: {err1}");
    let j1: Value = serde_json::from_str(&out1).expect("valid import JSON");
    assert_eq!(j1["dry_run"], false);
    assert_eq!(j1["added"], 3);
    assert_eq!(j1["updated"], 0);
    assert_eq!(j1["unchanged"], 0);
    assert_eq!(j1["skipped"], 1);
    assert!(j1["redacted_secrets"].as_u64().unwrap() >= 2);

    // Inspect stored memories in the brain directly.
    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();

        let fb = db.history("import.claude.feedback-no-mocks", None).unwrap();
        assert_eq!(fb.len(), 1);
        assert_eq!(fb[0].memory_type, MemoryType::Procedural);
        assert_eq!(fb[0].metadata["imported_from"], "claude-memory");
        assert_eq!(fb[0].metadata["source_file"], "feedback_no_mocks.md");
        assert_eq!(fb[0].metadata["claude_type"], "feedback");
        assert_eq!(fb[0].metadata["name"], "No DB mocks");
        assert!(
            !fb[0].content.contains(&gh_tok) && !fb[0].content.contains(aws_key),
            "raw secrets must never be stored: {}",
            fb[0].content
        );
        assert!(
            fb[0].content.contains("[redacted: github-token]")
                && fb[0].content.contains("[redacted: aws-key-id]"),
            "redacted placeholders missing: {}",
            fb[0].content
        );

        let proj = db.history("import.claude.project-q4", None).unwrap();
        assert_eq!(proj.len(), 1);
        assert_eq!(proj[0].memory_type, MemoryType::Episodic);
        assert_eq!(proj[0].metadata["claude_type"], "project");
        assert_eq!(proj[0].metadata["description"], "Ship v0.23.0 cleanly");

        let ref_m = db.history("import.claude.ref-ci", None).unwrap();
        assert_eq!(ref_m.len(), 1);
        assert_eq!(ref_m[0].memory_type, MemoryType::Semantic);
        assert_eq!(ref_m[0].metadata["claude_type"], "reference");

        // MEMORY.md was pure link index, so it must NOT be stored.
        let idx = db.history("import.claude.memory", None).unwrap();
        assert!(idx.is_empty(), "pure-index MEMORY.md should be skipped");
    }

    // --- Idempotent re-run: 0 added, 0 updated, 3 unchanged, 1 skipped, zero byte diff ---
    let bytes_before_rerun = std::fs::read(&brain).unwrap();
    let (out2, err2, code2) = run_mnemo(
        Some(&repo),
        &[
            "import",
            "--from",
            "claude-memory",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
        ],
        &envs,
    );
    assert_eq!(code2, 0, "stderr: {err2}");
    let j2: Value = serde_json::from_str(&out2).expect("valid rerun JSON");
    assert_eq!(j2["added"], 0);
    assert_eq!(j2["updated"], 0);
    assert_eq!(j2["unchanged"], 3);
    assert_eq!(j2["skipped"], 1);
    let bytes_after_rerun = std::fs::read(&brain).unwrap();
    assert_eq!(
        bytes_before_rerun, bytes_after_rerun,
        "idempotent re-run with 0 changes must not mutate brain bytes"
    );

    // --- Edit one topic file -> supersedes only that key (2 versions in history) ---
    std::fs::write(
        mem_dir.join("ref_ci.md"),
        "---\nname: CI dashboard\ntype: reference\n---\nCheck GitHub Actions AND Clippy before merging.\n",
    )
    .unwrap();
    let (out3, err3, code3) = run_mnemo(
        Some(&repo),
        &[
            "import",
            "--from",
            "claude-memory",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
        ],
        &envs,
    );
    assert_eq!(code3, 0, "stderr: {err3}");
    let j3: Value = serde_json::from_str(&out3).expect("valid edit JSON");
    assert_eq!(j3["added"], 0);
    assert_eq!(j3["updated"], 1);
    assert_eq!(j3["unchanged"], 2);
    assert_eq!(j3["skipped"], 1);

    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let hist = db.history("import.claude.ref-ci", None).unwrap();
    assert_eq!(hist.len(), 2, "edited memory must supersede prior version");
    assert!(hist[0].content.contains("AND Clippy"));
}

#[test]
fn claude_memory_md_standalone_prose_and_sole_file_and_custom_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("explicit.mnemo");
    create_brain(&brain);
    let ecmd = write_fake_embedder(tmp.path());

    // Case A: MEMORY.md with standalone prose + bullet link alongside sibling topic file.
    let dir_mixed = tmp.path().join("mixed_mem");
    std::fs::create_dir_all(&dir_mixed).unwrap();
    std::fs::write(
        dir_mixed.join("MEMORY.md"),
        "# Notes\n\nAlways deploy on Tuesdays.\n\n- [Topic](topic.md) — see topic\n",
    )
    .unwrap();
    std::fs::write(dir_mixed.join("topic.md"), "Topic body content.\n").unwrap();

    let (out, err, code) = run_mnemo(
        None,
        &[
            "import",
            "--from",
            "claude-memory",
            "--prefix",
            "team.claude",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
            brain.to_str().unwrap(),
            dir_mixed.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["added"], 2);
    assert_eq!(j["skipped"], 0);

    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
        let mem = db.history("team.claude.memory", None).unwrap();
        assert_eq!(mem.len(), 1);
        assert!(mem[0].content.contains("Always deploy on Tuesdays."));
        assert!(!mem[0].content.contains("topic.md"));
    }

    // Case B: MEMORY.md as the SOLE file -> imported verbatim (even link lines kept).
    let dir_sole = tmp.path().join("sole_mem");
    std::fs::create_dir_all(&dir_sole).unwrap();
    std::fs::write(
        dir_sole.join("MEMORY.md"),
        "# Sole Memory\n- [Orphan](missing.md)\nImportant note.\n",
    )
    .unwrap();
    let (out2, err2, code2) = run_mnemo(
        None,
        &[
            "import",
            "--from",
            "claude-memory",
            "--prefix",
            "sole",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
            brain.to_str().unwrap(),
            dir_sole.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code2, 0, "stderr: {err2}");
    let j2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(j2["added"], 1);
    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let sole = db.history("sole.memory", None).unwrap();
    assert_eq!(sole.len(), 1);
    assert!(sole[0].content.contains("Important note."));
}

#[test]
fn markdown_single_file_h2_split_and_directory_walk_skips_ignored_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("md.mnemo");
    create_brain(&brain);
    let ecmd = write_fake_embedder(tmp.path());

    // Single file with 2 H2 sections + a fenced `##` comment that must NOT split.
    let multi_md = tmp.path().join("architecture.md");
    std::fs::write(
        &multi_md,
        "# Architecture\n\n## Storage Layer\nUses encrypted pages.\n```sh\n## shell comment not H2\n```\n\n## Sync Protocol\nExchanges `.mnsync` envelopes.\n",
    )
    .unwrap();

    let (out1, err1, code1) = run_mnemo(
        None,
        &[
            "import",
            "--from",
            "markdown",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
            brain.to_str().unwrap(),
            multi_md.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code1, 0, "stderr: {err1}");
    let j1: Value = serde_json::from_str(&out1).unwrap();
    assert_eq!(j1["added"], 2);

    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
        let s1 = db
            .history("import.md.architecture.storage-layer", None)
            .unwrap();
        assert_eq!(s1.len(), 1);
        assert!(s1[0].content.contains("## shell comment not H2"));
        assert_eq!(s1[0].metadata["imported_from"], "markdown");
        assert_eq!(s1[0].metadata["source_file"], "architecture.md");

        let s2 = db
            .history("import.md.architecture.sync-protocol", None)
            .unwrap();
        assert_eq!(s2.len(), 1);
        assert!(s2[0].content.contains(".mnsync"));
    }

    // Directory walk with `.git/`, `node_modules/`, `target/` that MUST be skipped.
    let tree = tmp.path().join("docs_tree");
    std::fs::create_dir_all(tree.join(".git")).unwrap();
    std::fs::create_dir_all(tree.join("node_modules").join("pkg")).unwrap();
    std::fs::create_dir_all(tree.join("target").join("doc")).unwrap();
    std::fs::create_dir_all(tree.join("sub")).unwrap();

    std::fs::write(tree.join(".git").join("skip1.md"), "Must skip .git\n").unwrap();
    std::fs::write(
        tree.join("node_modules").join("pkg").join("README.md"),
        "Must skip node_modules\n",
    )
    .unwrap();
    std::fs::write(
        tree.join("target").join("doc").join("skip3.md"),
        "Must skip target\n",
    )
    .unwrap();
    std::fs::write(
        tree.join("overview.md"),
        "# Overview\n\n## Single H2\nKeep whole.\n",
    )
    .unwrap();
    std::fs::write(tree.join("sub").join("guide.md"), "Subdir markdown doc.\n").unwrap();

    let (out2, err2, code2) = run_mnemo(
        None,
        &[
            "import",
            "--from",
            "markdown",
            "--prefix",
            "docs",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
            brain.to_str().unwrap(),
            tree.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code2, 0, "stderr: {err2}");
    let j2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(
        j2["added"], 2,
        "only overview.md and sub/guide.md should import: {out2}"
    );

    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let ov = db.history("docs.overview", None).unwrap();
    assert_eq!(ov.len(), 1, "single-H2 file should not split");
    let sub = db.history("docs.sub.guide", None).unwrap();
    assert_eq!(sub.len(), 1);
    assert_eq!(sub[0].metadata["source_file"], "sub/guide.md");
}

#[test]
fn legacy_jsonl_import_remains_backward_compatible() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("legacy.mnemo");
    create_brain(&brain);

    let jsonl: PathBuf = tmp.path().join("seed.jsonl");
    std::fs::write(
        &jsonl,
        "{\"content\":\"legacy fact 1\",\"vector\":[1.0,0.0,0.0,0.0],\"memory_type\":\"semantic\"}\n\
         {\"content\":\"legacy fact 2\",\"vector\":[0.0,1.0,0.0,0.0],\"memory_type\":\"procedural\"}\n",
    )
    .unwrap();

    let (out, err, code) = run_mnemo(
        None,
        &["import", brain.to_str().unwrap(), jsonl.to_str().unwrap()],
        &[],
    );
    assert_eq!(code, 0, "stderr: {err}");
    assert!(
        out.contains("imported 2 memories into"),
        "unexpected legacy stdout: {out}"
    );

    // Omitting <FILE> with default --from jsonl must fail clearly.
    let (_, err_miss, code_miss) = run_mnemo(None, &["import", brain.to_str().unwrap()], &[]);
    assert_ne!(code_miss, 0);
    assert!(
        err_miss.contains("<FILE>") || err_miss.contains("required"),
        "unexpected error: {err_miss}"
    );
}

#[test]
fn rb023_4_import_redacts_secrets_in_frontmatter_claude_type() {
    let tmp = tempfile::tempdir().unwrap();
    let brain = tmp.path().join("redact_type.mnemo");
    create_brain(&brain);
    let ecmd = write_fake_embedder(tmp.path());

    let leaked = format!("ghp_{}", "Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2");
    let dir = tmp.path().join("mem");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("secret_type.md"),
        format!("---\nname: Note\ntype: {leaked}\n---\nOrdinary body.\n"),
    )
    .unwrap();

    let (out, err, code) = run_mnemo(
        None,
        &[
            "import",
            "--from",
            "claude-memory",
            "--format",
            "json",
            "--embed-cmd",
            &ecmd,
            "--embed-name",
            "fake-4d",
            brain.to_str().unwrap(),
            dir.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["redacted_secrets"], 1);

    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let rec = db.history("import.claude.secret-type", None).unwrap();
    assert_eq!(rec.len(), 1);
    let stored_type = rec[0].metadata["claude_type"].as_str().unwrap();
    assert!(
        !stored_type.contains(&leaked),
        "leaked secret in claude_type: {stored_type}"
    );
    assert!(
        stored_type.contains("[redacted: github-token]"),
        "{stored_type}"
    );
}
