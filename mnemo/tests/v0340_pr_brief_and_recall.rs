//! v0.34.0 (`spec.v0340`, `REV-044.3`, `REV-054.1`) integration tests:
//!
//! Pillar 1 (PR-Native Viral Discovery):
//! - `brief_from_export` on `mnemo export --git` Markdown (zero passphrase, zero
//!   embedder, zero `.mnemo` open), including variable-length code fences and
//!   full privacy/redaction parity (private, system kinds, scaffolds, unverified
//!   SECURITY records excluded; secrets and home paths redacted).
//! - `brief_from_export` on `mnemo render --wiki` directories (`decisions.md`,
//!   `dead-ends.md`, `hypotheses.md`, `invariants.md`), with key deduplication
//!   and redaction parity.
//! - `BriefOptions::{files, diff}`, segment-bounded parent-directory matching,
//!   dedicated `BriefReport::dead_ends` (`## Dead Ends Avoided` right after
//!   `## Confirmed Decisions`), and `[Unknown]` gap cap at 15 lines with
//!   `+N more changed files without confirmed decisions`.
//! - CLI `mnemo brief --from-export` with `--file`, `--changed-files -` (stdin),
//!   `--changed-files <FILE>`, `--diff <RANGE>`, `--pr`, and zero brain/keychain.
//! - `actions/pr-brief/action.yml` and `actions/pr-brief/pr-brief.mjs` security
//!   invariants (zero `${{ github.event.* }}`, `SHA256SUMS` + `timingSafeEqual`,
//!   sticky `<!-- emnemo-pr-brief -->` marker, `https://emnemo.com` attribution).
//!
//! Pillar 2 (`REV-054.1` recall.rs ANN bypass & `ensure_ann` skip):
//! - ANN-indexed brain (`live > top_k`): `confirmed_only` (< top_k and >= top_k)
//!   and keyword-only (< top_k) accurately report `used_exact_scan == true` and
//!   skip `ensure_ann()` on a fresh handle, while normal vector recall loads ANN
//!   and reports `used_exact_scan == false`.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    brief_from_export, ref_matches_file, render_wiki, BriefOptions, ConfirmOpts, FindingSpec,
    IndexConfig, KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, RecallRequest, TaskSpec,
    ThreadTurn, MNEMO_META_EPISTEMIC, MNEMO_META_PINNED, MNEMO_META_REFS, MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};

const PW: &str = "v0340-pr-brief-test-pw";

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn fast_cfg(dimensions: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Alice Dev")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice Dev")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn mnemo_cmd_no_brain(
    cwd: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> std::process::Output {
    let mut cmd = Command::new(mnemo_bin());
    cmd.current_dir(cwd)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("NO_COLOR", "1")
        .env_remove("MNEMO_PASSPHRASE")
        .env_remove("MNEMO_KEY")
        .env_remove("MNEMO_KEY_FILE")
        .env_remove("MNEMO_ATTACH")
        .env_remove("MNEMO_PERSONAL_BRAIN")
        .env_remove("CLAUDE_PROJECT_DIR")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn mnemo");
    if let Some(bytes) = stdin_bytes {
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(bytes)
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait mnemo")
}

fn mnemo_cmd_with_pw(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(mnemo_bin())
        .current_dir(cwd)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_PROJECT_DIR")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn mnemo")
}

#[test]
fn ref_matches_file_handles_exact_parent_dir_and_segment_boundaries() {
    assert!(ref_matches_file("file:src/auth.rs@abc1234", "src/auth.rs"));
    assert!(ref_matches_file("src/auth.rs", "file:src/auth.rs"));
    assert!(ref_matches_file("file:src/store", "src/store/recall.rs"));
    assert!(ref_matches_file("src/store/", "./src/store/nested/mod.rs"));

    // Segment boundary: `src/auth` must NOT match `src/auth_v2.rs`.
    assert!(!ref_matches_file("file:src/auth", "src/auth_v2.rs"));
    assert!(!ref_matches_file("src/auth", "src/auth_v2/mod.rs"));
    // Non-file typed refs never match file paths.
    assert!(!ref_matches_file("pr:42", "pr:42/foo"));
    assert!(!ref_matches_file("git:deadbeef", "src/auth.rs"));
}

#[test]
fn brief_from_export_git_markdown_privacy_dead_ends_and_fences() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("project.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();

    // 1. Confirmed decision with triple-backticks in content + secret/home path to test redaction.
    let (d1, _) = db
        .remember_keyed(
            Memory::new(
                "Use Argon2id KDF.\n```rust\nlet x = 1;\n```\nNever commit ghp_1234567890abcdef1234567890abcdef1234 or /Users/alice/secret.",
                MemoryType::Semantic,
                vec![1.0, 0.0, 0.0, 0.0],
            )
            .with_meta(MNEMO_META_REFS, json!(["file:src/crypto/kdf.rs"])),
            "decision.kdf",
        )
        .unwrap();
    db.confirm_memory(&d1.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    // 2. Confirmed dead_end.* anchored to parent directory `src/crypto`.
    let (de1, _) = db
        .remember_keyed(
            Memory::new(
                "Tried PBKDF2-SHA256; rejected because GPU cracking cost is too low.",
                MemoryType::Semantic,
                vec![0.0, 1.0, 0.0, 0.0],
            )
            .with_meta(MNEMO_META_REFS, json!(["file:src/crypto"])),
            "dead_end.pbkdf2",
        )
        .unwrap();
    db.confirm_memory(&de1.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // 3. Unconfirmed lesson.* anchored to `src/crypto/kdf.rs`.
    db.remember_keyed(
        Memory::new(
            "Lesson: zeroize key buffers on drop.",
            MemoryType::Procedural,
            vec![0.0, 0.0, 1.0, 0.0],
        )
        .with_meta(MNEMO_META_REFS, json!(["src/crypto/kdf.rs"])),
        "lesson.zeroize",
    )
    .unwrap();

    // 4. Hypothesis anchored to `src/crypto/kdf.rs`.
    db.remember_keyed(
        Memory::new(
            "Consider caching KDF salt in memory for batch opens.",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.0, 1.0],
        )
        .with_meta(MNEMO_META_EPISTEMIC, json!("hypothesis"))
        .with_meta(MNEMO_META_REFS, json!(["file:src/crypto/kdf.rs"])),
        "hypothesis.salt-cache",
    )
    .unwrap();

    // 5. Private record (must NEVER appear even in a raw non-git export!).
    db.remember_keyed(
        Memory::new(
            "TOP_SECRET_PRIVATE_NOTE_DO_NOT_LEAK",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .with_meta(MNEMO_META_VISIBILITY, json!("private"))
        .with_meta(MNEMO_META_REFS, json!(["file:src/crypto/kdf.rs"])),
        "decision.private-note",
    )
    .unwrap();

    // 6. Unrelated decision anchored to `src/other.rs` (must be filtered out by `--files`).
    let (other, _) = db
        .remember_keyed(
            Memory::new(
                "Unrelated UI color decision.",
                MemoryType::Semantic,
                vec![0.5, 0.5, 0.0, 0.0],
            )
            .with_meta(MNEMO_META_REFS, json!(["file:src/other.rs"])),
            "decision.ui",
        )
        .unwrap();
    db.confirm_memory(&other.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // 7. System records: turn, task, unverified SECURITY finding.
    db.set_author(Some("reviewer".into()));
    db.ingest_thread_with_vectors(
        "sess-1",
        &[ThreadTurn {
            turn_id: "t1".into(),
            role: "user".into(),
            content: "RAW_USER_PROMPT_SECRET".into(),
            timestamp: Some(1_798_588_800),
        }],
        &[vec![0.25; 4]],
    )
    .unwrap();
    let mut tspec = TaskSpec::new("Investigate crypto");
    tspec.slug = Some("t-sec".into());
    tspec.body = "TASK_BODY_SHOULD_NOT_APPEAR".into();
    tspec.role = Some("worker".into());
    tspec.refs = vec!["file:src/crypto/kdf.rs".into()];
    db.task_add(&tspec).unwrap();
    let mut fspec = FindingSpec::new(
        "RB-099.1",
        "SECURITY",
        "HIGH",
        "UNVERIFIED_SECURITY_VULN_DO_NOT_LEAK",
    );
    fspec.body = "Sensitive exploit details".into();
    fspec.refs = vec!["file:src/crypto/kdf.rs".into()];
    db.finding_add(&fspec).unwrap();
    db.flush().unwrap();
    drop(db);

    // Export BOTH `--git` and raw plaintext (containing private + turn + finding) to test defense-in-depth.
    let git_export = dir.path().join("docs-brain.md");
    let raw_export = dir.path().join("raw-brain.md");

    let o1 = mnemo_cmd_with_pw(
        dir.path(),
        &[
            "export",
            brain.to_str().unwrap(),
            "--git",
            "-o",
            git_export.to_str().unwrap(),
        ],
    );
    assert!(
        o1.status.success(),
        "export --git failed: {}",
        String::from_utf8_lossy(&o1.stderr)
    );

    let o2 = mnemo_cmd_with_pw(
        dir.path(),
        &[
            "export",
            brain.to_str().unwrap(),
            "-o",
            raw_export.to_str().unwrap(),
        ],
    );
    assert!(
        o2.status.success(),
        "raw export failed: {}",
        String::from_utf8_lossy(&o2.stderr)
    );

    // Test both exports via `brief_from_export` scoped to `src/crypto/kdf.rs` + `src/crypto/new.rs`.
    for export_path in [&git_export, &raw_export] {
        let opts = BriefOptions::default()
            .files(["src/crypto/kdf.rs", "src/crypto/new.rs"])
            .pr(true);
        let report = brief_from_export(export_path, &opts).unwrap();

        assert_eq!(report.facts.len(), 1, "only decision.kdf in facts");
        assert_eq!(report.facts[0].key.as_deref(), Some("decision.kdf"));
        assert!(
            report.facts[0].content.contains("let x = 1;"),
            "variable-length fence body preserved: {}",
            report.facts[0].content
        );
        assert_eq!(
            report.dead_ends.len(),
            2,
            "dead_end.pbkdf2 (parent dir match) + lesson.zeroize in dead_ends: {:?}",
            report.dead_ends
        );
        assert_eq!(report.hypotheses.len(), 1);
        assert_eq!(
            report.hypotheses[0].key.as_deref(),
            Some("hypothesis.salt-cache")
        );
        assert!(
            report.unconfirmed.is_empty(),
            "lesson.zeroize stays in dead_ends, not unconfirmed"
        );
        // `src/crypto/new.rs` has no confirmed `[Fact]` (`dead_end.pbkdf2` is in `dead_ends`,
        // not `facts`), while `src/crypto/kdf.rs` IS covered by `decision.kdf`.
        assert_eq!(report.unknowns.len(), 1, "{:?}", report.unknowns);
        assert!(report.unknowns[0].contains("src/crypto/new.rs"));

        let (md, _) = report.render_markdown(8192);
        let idx_confirmed = md
            .find("## Confirmed Decisions")
            .expect("Confirmed Decisions");
        let idx_dead = md.find("## Dead Ends Avoided").expect("Dead Ends Avoided");
        let idx_unconf = md
            .find("## Unconfirmed & Hypotheses")
            .expect("Unconfirmed & Hypotheses");
        assert!(
            idx_confirmed < idx_dead && idx_dead < idx_unconf,
            "Dead Ends Avoided must render right after Confirmed Decisions:\n{md}"
        );

        // Privacy & redaction checks.
        assert!(!md.contains("TOP_SECRET_PRIVATE_NOTE_DO_NOT_LEAK"));
        assert!(!md.contains("RAW_USER_PROMPT_SECRET"));
        assert!(!md.contains("TASK_BODY_SHOULD_NOT_APPEAR"));
        assert!(!md.contains("UNVERIFIED_SECURITY_VULN_DO_NOT_LEAK"));
        assert!(!md.contains("ghp_1234567890abcdef1234567890abcdef1234"));
        assert!(!md.contains("/Users/alice/secret"));
        assert!(!md.contains("decision.ui"));
    }
}

#[test]
fn brief_from_export_wiki_directory_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("wiki.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();

    let (d1, _) = db
        .remember_keyed(
            Memory::new(
                "Keep single-file format v9; redact /Users/bob/proj.",
                MemoryType::Semantic,
                vec![1.0, 0.0, 0.0, 0.0],
            )
            .with_meta(MNEMO_META_REFS, json!(["file:mnemo/src/format.rs"]))
            .with_meta(MNEMO_META_PINNED, json!(true)),
            "decision.format",
        )
        .unwrap();
    db.confirm_memory(&d1.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    let (de, _) = db
        .remember_keyed(
            Memory::new(
                "Avoid SQLite WAL sidecar files.",
                MemoryType::Semantic,
                vec![0.0, 1.0, 0.0, 0.0],
            )
            .with_meta(MNEMO_META_REFS, json!(["file:mnemo/src"])),
            "dead_end.sqlite",
        )
        .unwrap();
    db.confirm_memory(&de.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    db.remember_keyed(
        Memory::new(
            "Hypothesis: zstd level 3 is optimal.",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        )
        .with_meta(MNEMO_META_EPISTEMIC, json!("hypothesis"))
        .with_meta(MNEMO_META_REFS, json!(["file:mnemo/src/format.rs"])),
        "hypothesis.zstd",
    )
    .unwrap();
    db.flush().unwrap();

    let wiki = render_wiki(&mut db).unwrap();
    let wiki_dir = dir.path().join("docs/memory");
    std::fs::create_dir_all(&wiki_dir).unwrap();
    for (name, body) in &wiki.files {
        std::fs::write(wiki_dir.join(name), body).unwrap();
    }
    drop(db);

    let report = brief_from_export(
        &wiki_dir,
        &BriefOptions::default()
            .files(["mnemo/src/format.rs"])
            .pr(true),
    )
    .unwrap();

    // `decision.format` appeared in both `decisions.md` and `invariants.md`,
    // and must be deduplicated to 1 entry.
    assert_eq!(report.facts.len(), 1);
    assert_eq!(report.facts[0].key.as_deref(), Some("decision.format"));
    assert!(!report.facts[0].content.contains("/Users/bob/proj"));
    assert_eq!(report.dead_ends.len(), 1);
    assert_eq!(report.dead_ends[0].key.as_deref(), Some("dead_end.sqlite"));
    assert_eq!(report.hypotheses.len(), 1);
    assert_eq!(report.hypotheses[0].key.as_deref(), Some("hypothesis.zstd"));
    assert!(
        !report.hypotheses[0].content.contains("Confirm keeper:"),
        "Confirm keeper helper line must be stripped"
    );

    let (md, _) = report.render_markdown(8192);
    assert!(md.contains("## Confirmed Decisions"));
    assert!(md.contains("## Dead Ends Avoided"));
    assert!(md.contains("## Unconfirmed & Hypotheses"));
}

#[test]
fn brief_caps_unknown_changed_files_at_15_and_supports_cli_without_brain() {
    let dir = tempfile::tempdir().unwrap();
    let export_file = dir.path().join("brain.md");
    std::fs::write(
        &export_file,
        "# mnemo export\n\n\
## 01MA0000000000000000000001\n\n\
- type: semantic\n\
- agent: `default`\n\
- key: `decision.f0`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.8\n\
- metadata: `{\"_mnemo.confirmed_at\":1798588800,\"_mnemo.epistemic\":\"fact\",\"_mnemo.key\":\"decision.f0\",\"_mnemo.refs\":[\"file:src/f00.rs\"]}`\n\n\
```text\nConfirmed rule for f00.\n```\n",
    )
    .unwrap();

    // 18 changed files: f00.rs covered + 17 uncovered -> 15 lines + "+2 more".
    let mut files = Vec::new();
    for i in 0..18 {
        files.push(format!("src/f{i:02}.rs"));
    }
    let stdin_payload = files.join("\n");

    // Run CLI from an isolated empty non-git dir with ZERO .mnemo brain and ZERO passphrase!
    let empty_cwd = dir.path().join("no-brain-cwd");
    std::fs::create_dir_all(&empty_cwd).unwrap();
    let out = mnemo_cmd_no_brain(
        &empty_cwd,
        &[
            "brief",
            "--from-export",
            export_file.to_str().unwrap(),
            "--changed-files",
            "-",
            "--format",
            "json",
        ],
        Some(stdin_payload.as_bytes()),
    );
    assert!(
        out.status.success(),
        "CLI brief --from-export failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(parsed["facts"].as_array().unwrap().len(), 1);
    let unknowns = parsed["unknowns"].as_array().unwrap();
    assert_eq!(
        unknowns.len(),
        16,
        "15 capped file lines + 1 summary line: {unknowns:?}"
    );
    assert_eq!(
        unknowns[15].as_str().unwrap(),
        "[Unknown] +2 more changed files without confirmed decisions"
    );

    // Reject combining positional .mnemo path with --from-export.
    let bad = mnemo_cmd_no_brain(
        &empty_cwd,
        &[
            "brief",
            "some.mnemo",
            "--from-export",
            export_file.to_str().unwrap(),
        ],
        None,
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("cannot be combined"));
}

#[test]
fn brief_from_export_supports_git_diff_range() {
    let dir = tempfile::tempdir().unwrap();
    run_git(dir.path(), &["init", "-q"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.path().join("src/b.rs"), "fn b() {}\n").unwrap();
    run_git(dir.path(), &["add", "src/a.rs", "src/b.rs"]);
    run_git(dir.path(), &["commit", "-q", "-m", "initial"]);
    let base = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Second commit modifies only `src/a.rs`.
    std::fs::write(dir.path().join("src/a.rs"), "fn a() { /* v2 */ }\n").unwrap();
    run_git(dir.path(), &["add", "src/a.rs"]);
    run_git(dir.path(), &["commit", "-q", "-m", "touch a"]);

    let export_file = dir.path().join("docs/brain.md");
    std::fs::create_dir_all(export_file.parent().unwrap()).unwrap();
    std::fs::write(
        &export_file,
        "# mnemo export\n\n\
## 01MA0000000000000000000010\n\n\
- type: semantic\n\
- agent: `default`\n\
- key: `decision.a`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.8\n\
- metadata: `{\"_mnemo.confirmed_at\":1798588800,\"_mnemo.epistemic\":\"fact\",\"_mnemo.key\":\"decision.a\",\"_mnemo.refs\":[\"file:src/a.rs\"]}`\n\n\
```text\nDecision for a.rs.\n```\n\n\
## 01MA0000000000000000000011\n\n\
- type: semantic\n\
- agent: `default`\n\
- key: `decision.b`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.8\n\
- metadata: `{\"_mnemo.confirmed_at\":1798588800,\"_mnemo.epistemic\":\"fact\",\"_mnemo.key\":\"decision.b\",\"_mnemo.refs\":[\"file:src/b.rs\"]}`\n\n\
```text\nDecision for b.rs.\n```\n",
    )
    .unwrap();

    let range = format!("{base}...HEAD");
    let out = mnemo_cmd_no_brain(
        dir.path(),
        &[
            "brief",
            "--from-export",
            "docs/brain.md",
            "--diff",
            &range,
            "--format",
            "json",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "CLI brief --from-export --diff failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    let facts = parsed["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["key"].as_str(), Some("decision.a"));
}

#[test]
fn brief_from_export_diff_preserves_old_path_on_git_rename_rb039_1() {
    let dir = tempfile::tempdir().unwrap();
    run_git(dir.path(), &["init", "-q"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/old_auth.rs"),
        "pub fn verify_token(token: &str) -> bool { !token.is_empty() }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "src/old_auth.rs"]);
    run_git(dir.path(), &["commit", "-q", "-m", "initial"]);
    let base = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Pure `git mv` rename: default `git diff --name-only` only prints `src/new_auth.rs`,
    // dropping `src/old_auth.rs`. `--no-renames` emits both so decisions anchored to
    // `file:src/old_auth.rs` still surface.
    run_git(dir.path(), &["mv", "src/old_auth.rs", "src/new_auth.rs"]);
    run_git(dir.path(), &["commit", "-q", "-m", "rename auth module"]);

    let export_file = dir.path().join("docs/brain.md");
    std::fs::create_dir_all(export_file.parent().unwrap()).unwrap();
    std::fs::write(
        &export_file,
        "# mnemo export\n\n\
## 01MA0000000000000000000021\n\n\
- type: semantic\n\
- agent: `default`\n\
- key: `decision.auth-rename`\n\
- scope: shared\n\
- created: 2026-12-30T00:00:00Z\n\
- importance: 0.9\n\
- metadata: `{\"_mnemo.confirmed_at\":1798588800,\"_mnemo.epistemic\":\"fact\",\"_mnemo.key\":\"decision.auth-rename\",\"_mnemo.refs\":[\"file:src/old_auth.rs\"]}`\n\n\
```text\nAlways verify Ed25519 signature before trusting session claims.\n```\n",
    )
    .unwrap();

    let range = format!("{base}...HEAD");
    let opts = BriefOptions::default().diff(range).workdir(dir.path());
    let report = brief_from_export(&export_file, &opts).unwrap();
    assert_eq!(
        report.facts.len(),
        1,
        "decision anchored to renamed old path must match under --no-renames"
    );
    assert_eq!(report.facts[0].key.as_deref(), Some("decision.auth-rename"));
}

#[test]
fn brief_from_export_rejects_symlinks_and_oversized_files_rb039_2() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Oversized file (> 64 MiB sparse file) is rejected without reading it into memory.
    let huge = dir.path().join("huge.md");
    let f = std::fs::File::create(&huge).unwrap();
    f.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(f);
    let err = brief_from_export(&huge, &BriefOptions::default()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("64 MiB"),
        "expected 64 MiB limit error, got: {msg}"
    );

    // 2. Symlink refusal (both top-level export file and child inside wiki dir).
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside.md");
        std::fs::write(&outside, "# external secret\n").unwrap();

        let sym_export = dir.path().join("link-brain.md");
        std::os::unix::fs::symlink(&outside, &sym_export).unwrap();
        let err = brief_from_export(&sym_export, &BriefOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("symlink"),
            "expected symlink refusal for export file, got: {err}"
        );

        let wiki_dir = dir.path().join("wiki");
        std::fs::create_dir_all(&wiki_dir).unwrap();
        std::os::unix::fs::symlink(&outside, wiki_dir.join("decisions.md")).unwrap();
        let err = brief_from_export(&wiki_dir, &BriefOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("symlink"),
            "expected symlink refusal for wiki child, got: {err}"
        );
    }
}

#[test]
fn brief_from_export_wiki_preserves_inner_subheadings_and_fenced_headings_rb039_2() {
    let dir = tempfile::tempdir().unwrap();
    let wiki_dir = dir.path().join("docs/memory");
    std::fs::create_dir_all(&wiki_dir).unwrap();

    // Multi-paragraph wiki decision containing an inner `## Rationale` subheading
    // and a fenced code block containing `## step 1` (plus even a fake metadata line
    // inside the fence) — must parse as ONE intact `[Fact]`, never split into
    // phantom `[1970-01-01]` entries.
    std::fs::write(
        wiki_dir.join("decisions.md"),
        "---\ntitle: Decisions\nsection: decisions\n---\n\n\
# Decisions\n\n\
## `decision.wiki-headings`\n\n\
**[Fact]** · `2026-12-30` · refs: `file:src/parser.rs`\n\n\
Keep single-entry parsing accurate for Markdown bodies.\n\n\
## Rationale\n\n\
Decisions often embed subheadings and code examples.\n\n\
```python\n\
## step 1\n\
**[Fact]** · `2026-12-30` · refs: `file:src/parser.rs`\n\
print('still inside fence')\n\
```\n\n\
## `decision.second`\n\n\
**[Fact]** · `2026-12-30` · refs: `file:src/other.rs`\n\n\
Unrelated decision.\n",
    )
    .unwrap();

    let report =
        brief_from_export(&wiki_dir, &BriefOptions::default().files(["src/parser.rs"])).unwrap();
    assert_eq!(
        report.facts.len(),
        1,
        "must parse as 1 intact [Fact], got: {:?}",
        report.facts
    );
    assert_eq!(
        report.facts[0].key.as_deref(),
        Some("decision.wiki-headings")
    );
    assert!(
        report.facts[0].content.contains("## Rationale"),
        "inner subheading must stay in parent content: {}",
        report.facts[0].content
    );
    assert!(
        report.facts[0].content.contains("## step 1"),
        "fenced heading must stay in parent content: {}",
        report.facts[0].content
    );
    assert!(
        report.facts[0]
            .content
            .contains("print('still inside fence')"),
        "fenced body must stay intact: {}",
        report.facts[0].content
    );
    assert!(
        report.unconfirmed.is_empty() && report.hypotheses.is_empty(),
        "no phantom entries may be created from inner headings"
    );
}

#[test]
fn actions_pr_brief_yaml_and_script_security_invariants() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let yml = std::fs::read_to_string(root.join("actions/pr-brief/action.yml"))
        .expect("read actions/pr-brief/action.yml");
    let script = std::fs::read_to_string(root.join("actions/pr-brief/pr-brief.mjs"))
        .expect("read actions/pr-brief/pr-brief.mjs");

    // Zero `${{ github.event.* }}` interpolation anywhere in action.yml,
    // and zero `${{` inside the `run:` shell line.
    assert!(!yml.contains("github.event."));
    for line in yml.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("run:") {
            assert!(
                !trimmed.contains("${{"),
                "run line must not interpolate expressions: {trimmed}"
            );
        }
    }
    for required_input in [
        "source:",
        "version:",
        "mnemo-path:",
        "budget:",
        "post-if-empty:",
        "github-token:",
    ] {
        assert!(
            yml.contains(required_input),
            "action.yml missing input {required_input}"
        );
    }

    // Script security & sticky comment invariants.
    assert!(script.contains("<!-- emnemo-pr-brief -->"));
    assert!(script.contains("https://emnemo.com"));
    assert!(script.contains("SHA256SUMS"));
    assert!(script.contains("timingSafeEqual"));
    assert!(script.contains("GITHUB_STEP_SUMMARY"));
    assert!(!script.contains("curl "));
}

fn unit_vec(dim: usize, angle: f32) -> Vec<f32> {
    let mut v = vec![0.0f32; dim];
    v[0] = angle.cos();
    v[1] = angle.sin();
    v[2] = 0.25;
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut v {
        *x /= norm;
    }
    v
}

#[test]
fn rev054_public_recall_ann_indexed_confirmed_only_and_keyword_only() {
    #[cfg(feature = "dev-hooks")]
    std::env::set_var("MNEMO_DEV_ANN_MIN_FACTS", "1");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev054_pub.mnemo");
    let dim = 8;
    let mut db = Mnemo::create(&path, PW, fast_cfg(dim)).unwrap();

    for i in 0..48usize {
        let v = unit_vec(dim, (i as f32) * 0.13);
        let content = if i < 2 {
            format!("confirmed zebra protocol invariant {i}")
        } else {
            format!("general background record number {i}")
        };
        let id = db
            .remember(Memory::new(content, MemoryType::Semantic, v))
            .unwrap();
        if i < 2 {
            db.confirm_memory(&id.to_string(), ConfirmOpts::via("cli"))
                .unwrap();
        }
    }
    let idx_info = db
        .build_index_with(IndexConfig {
            n_partitions: 4,
            pq_subspaces: 2,
            seed: 42,
            ..IndexConfig::default()
        })
        .unwrap();
    db.flush().unwrap();
    drop(db);

    let mut fresh = Mnemo::open_read_only(&path, PW).unwrap();
    let q = unit_vec(dim, 0.0);

    // `confirmed_only` with < top_k results (2 < 5): exact scan, single pass.
    let r1 = fresh
        .recall_budgeted(
            &RecallRequest::new(q.clone())
                .top_k(5)
                .confirmed_only(true)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(r1.hits.len(), 2);
    assert!(r1.used_exact_scan);

    // `confirmed_only` with >= top_k results (2 >= 2): must still report `used_exact_scan == true`.
    let r2 = fresh
        .recall_budgeted(
            &RecallRequest::new(q.clone())
                .top_k(2)
                .confirmed_only(true)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(r2.hits.len(), 2);
    assert!(r2.used_exact_scan);

    // Keyword-only with < top_k results (2 < 5): exact/BM25 single pass.
    let r3 = fresh
        .recall_budgeted(
            &RecallRequest::new(Vec::new())
                .keywords("zebra")
                .top_k(5)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(r3.hits.len(), 2);
    assert!(r3.used_exact_scan);

    // Regular vector recall uses the ANN index when built (`used_exact_scan == false`).
    let r4 = fresh
        .recall_budgeted(&RecallRequest::new(q).top_k(5).track_access(false))
        .unwrap();
    assert_eq!(r4.hits.len(), 5);
    if idx_info.partitions > 0 {
        assert!(
            !r4.used_exact_scan,
            "normal vector recall on ANN-indexed brain must use ANN"
        );
    }
}
