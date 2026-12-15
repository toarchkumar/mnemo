//! v0.30.0 PR 3 (`v0300-3`, `REV-041.3`, `REV-042.3`): integration tests for
//! Obsidian- and GitHub-compatible Markdown wiki mirror (`mnemo render --wiki <DIR>`
//! and `mnemo_engine::render_wiki`).

use std::path::Path;
use std::process::{Command, Output};

use mnemo_engine::{
    ConfirmOpts, EssenceScope, EssenceSection, FindingSpec, KdfParams, Memory, MemoryType, Mnemo,
    MnemoConfig, PolicyMode, PrivacyPolicy, MNEMO_META_EPISTEMIC, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_VISIBILITY, WIKI_FILENAMES,
};
use serde_json::Value;

const PASS: &str = "v0300-render-wiki-passphrase";

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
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

fn run_mnemo(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(mnemo_bin())
        .args(args)
        .current_dir(cwd)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("MNEMO_ATTACH")
        .output()
        .expect("spawn mnemo")
}

fn vec4(i: usize) -> Vec<f32> {
    let mut v = vec![0.0f32; 4];
    v[i % 4] = 1.0;
    v
}

#[test]
fn render_wiki_end_to_end_partitioning_privacy_stale_clearing_and_non_destructive_rerun() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);

    let brain = repo.join(".git/mnemo/project.mnemo");
    std::fs::create_dir_all(brain.parent().unwrap()).unwrap();

    // Populate a rich brain exercising every wiki section + privacy boundaries.
    let hyp_dec_key = "decision.cache-ttl";
    let hyp_dead_key = "dead_end.async-wal";
    let secret_tok = "ghp_1234567890abcdef1234567890abcdef1234";
    {
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&brain, PASS, cfg).unwrap();
        db.remember(Memory::scaffold_manifest(4)).unwrap();

        // Active privacy policy (Redact PII so pre-policy PII is redacted in wiki).
        db.set_policy(PrivacyPolicy {
            secrets: PolicyMode::Redact,
            pii: PolicyMode::Redact,
            ..Default::default()
        })
        .unwrap();

        // 1. Confirmed decision -> belongs in `decisions.md` (and NOT `hypotheses.md`).
        let mut dec = Memory::new(
            format!("Use Argon2id for KDF; never embed {secret_tok}."),
            MemoryType::Semantic,
            vec4(0),
        );
        dec.metadata.insert(
            MNEMO_META_REFS.into(),
            Value::Array(vec![Value::String("file:src/keys.rs".into())]),
        );
        let (dec_id, _) = db.remember_keyed(dec, "decision.kdf").unwrap();
        db.confirm_memory(&dec_id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        // 2. Confirmed lesson -> belongs in `dead-ends.md` ONLY (NOT duplicated in `decisions.md`!).
        let les = Memory::new(
            "Never use unwrap() in pager read paths.",
            MemoryType::Procedural,
            vec4(1),
        );
        let (les_id, _) = db.remember_keyed(les, "lesson.no-unwrap-pager").unwrap();
        db.confirm_memory(&les_id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        // 3. Unconfirmed dead_end -> belongs in `dead-ends.md` AND review queue `hypotheses.md`!
        let mut dead = Memory::new(
            "Async WAL thread caused torn tail frames on APFS.",
            MemoryType::Episodic,
            vec4(2),
        );
        dead.metadata.insert(
            MNEMO_META_EPISTEMIC.into(),
            Value::String("hypothesis".into()),
        );
        dead.metadata.insert(
            MNEMO_META_REFS.into(),
            Value::Array(vec![Value::String("file:src/wal.rs".into())]),
        );
        db.remember_keyed(dead, hyp_dead_key).unwrap();

        // 4. Open decision hypothesis -> belongs in `hypotheses.md`!
        let mut hyp = Memory::new(
            "Consider 300s default cache TTL for recall.",
            MemoryType::Semantic,
            vec4(3),
        );
        hyp.metadata.insert(
            MNEMO_META_EPISTEMIC.into(),
            Value::String("hypothesis".into()),
        );
        db.remember_keyed(hyp, hyp_dec_key).unwrap();

        // 5. Pinned invariant -> belongs in `invariants.md` grouped by scope `release`.
        let mut pin = Memory::new(
            "Never push a release tag while CI is red.",
            MemoryType::Procedural,
            vec4(0),
        );
        pin.metadata
            .insert(MNEMO_META_PINNED.into(), Value::Bool(true));
        pin.metadata
            .insert(MNEMO_META_PIN_SCOPE.into(), Value::String("release".into()));
        let (pin_id, _) = db.remember_keyed(pin, "rule.release-tags").unwrap();
        db.confirm_memory(&pin_id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        // 6. Private visibility record -> MUST BE OMITTED from every wiki file!
        let mut priv_mem = Memory::new(
            "TOP_SECRET_PRIVATE_NOTE_NEVER_EXPORT",
            MemoryType::Semantic,
            vec4(1),
        );
        priv_mem.metadata.insert(
            MNEMO_META_VISIBILITY.into(),
            Value::String("private".into()),
        );
        let (priv_id, _) = db
            .remember_keyed(priv_mem, "decision.private-only")
            .unwrap();
        db.confirm_memory(&priv_id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        // 7. Unverified SECURITY finding -> MUST BE OMITTED from every wiki file!
        db.set_author(Some("reviewer-b".into()));
        let mut spec = FindingSpec::new(
            "RB-999.1",
            "SECURITY",
            "HIGH",
            "UNVERIFIED_SECURITY_VULN_DETAIL_NEVER_EXPORT",
        );
        spec.body = "UNVERIFIED_SECURITY_VULN_BODY_NEVER_EXPORT".into();
        db.finding_add(&spec).unwrap();

        // 8. Project essence item -> rendered in `index.md`.
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::Intent,
            "Single-file encrypted memory engine",
            None,
        )
        .unwrap();

        db.flush().unwrap();
    }

    // Create sibling human notes and `.obsidian/` inside the wiki directory beforehand.
    let wiki_dir = repo.join("docs/memory");
    std::fs::create_dir_all(wiki_dir.join(".obsidian")).unwrap();
    std::fs::write(
        wiki_dir.join(".obsidian/workspace.json"),
        "{\"open\":true}\n",
    )
    .unwrap();
    std::fs::write(
        wiki_dir.join("README.md"),
        "# Human README\nKeep me untouched.\n",
    )
    .unwrap();
    std::fs::write(
        wiki_dir.join("my-notes.md"),
        "Personal architecture scratchpad.\n",
    )
    .unwrap();

    // Verify strictly read-only: brain file bytes MUST NOT change!
    let brain_before = std::fs::read(&brain).unwrap();

    let out1 = run_mnemo(&repo, &home, &["render", "--wiki", "docs/memory"]);
    assert!(
        out1.status.success(),
        "render --wiki failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        stdout1.contains("5 files (5 written, 0 unchanged"),
        "expected 5 written on first run:\n{stdout1}"
    );
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        brain_before,
        "render --wiki must be strictly read-only with zero WAL mutation"
    );

    // Check all 5 owned files exist, use timestamp-free YAML frontmatter,
    // relative Markdown links ONLY (zero `[[wikilinks]]`), and zero privacy leaks!
    let mut first_pass = std::collections::BTreeMap::new();
    for name in WIKI_FILENAMES {
        let content = std::fs::read_to_string(wiki_dir.join(name)).unwrap();
        assert!(
            content.starts_with("---\ntitle: "),
            "{name} missing YAML frontmatter"
        );
        assert!(content.contains("generated_by: emnemo"), "{name}");
        assert!(
            content.contains(
                "<!-- Generated by emnemo (mnemo render --wiki). Re-runs overwrite this file. -->"
            ),
            "{name} missing generated comment"
        );
        assert!(
            !content.contains("generated_at"),
            "{name} must NEVER contain wall-clock generated_at"
        );
        assert!(
            !content.contains("[["),
            "{name} must NEVER contain bare [[wikilinks]]:\n{content}"
        );
        assert!(
            !content.contains("TOP_SECRET_PRIVATE_NOTE_NEVER_EXPORT"),
            "{name} leaked private record!"
        );
        assert!(
            !content.contains("UNVERIFIED_SECURITY_VULN_DETAIL_NEVER_EXPORT"),
            "{name} leaked unverified SECURITY finding!"
        );
        assert!(
            !content.contains(secret_tok),
            "{name} leaked raw secret token!"
        );
        first_pass.insert(name, content);
    }

    // Verify crisp partitioning across all 5 files:
    let index_md = &first_pass["index.md"];
    assert!(index_md.contains("[Decisions](./decisions.md)"));
    assert!(index_md.contains("[Dead Ends & Lessons](./dead-ends.md)"));
    assert!(index_md.contains("[Pinned Invariants](./invariants.md)"));
    assert!(index_md.contains("[Open Hypotheses](./hypotheses.md)"));
    assert!(index_md.contains("Single-file encrypted memory engine"));

    let decisions_md = &first_pass["decisions.md"];
    assert!(decisions_md.contains("decision.kdf"), "{decisions_md}");
    assert!(
        decisions_md.contains("[redacted: github-token]"),
        "{decisions_md}"
    );
    assert!(
        !decisions_md.contains("lesson.no-unwrap-pager"),
        "confirmed lesson.* must NOT duplicate into decisions.md:\n{decisions_md}"
    );
    assert!(
        !decisions_md.contains(hyp_dec_key),
        "unconfirmed hypothesis must NOT appear in decisions.md"
    );

    let dead_ends_md = &first_pass["dead-ends.md"];
    let fact_pos = dead_ends_md.find("lesson.no-unwrap-pager").unwrap();
    let hyp_pos = dead_ends_md.find(hyp_dead_key).unwrap();
    assert!(
        fact_pos < hyp_pos,
        "dead-ends.md must order [Fact] before [Hypothesis]:\n{dead_ends_md}"
    );

    let invariants_md = &first_pass["invariants.md"];
    assert!(
        invariants_md.contains("## Scope: `release`"),
        "{invariants_md}"
    );
    assert!(
        invariants_md.contains("rule.release-tags"),
        "{invariants_md}"
    );

    let hypotheses_md = &first_pass["hypotheses.md"];
    assert!(hypotheses_md.contains(hyp_dec_key), "{hypotheses_md}");
    assert!(hypotheses_md.contains(hyp_dead_key), "{hypotheses_md}");
    assert!(
        hypotheses_md.contains(&format!("`mnemo confirm {hyp_dec_key}`")),
        "hypotheses.md must include ready-to-run confirm command:\n{hypotheses_md}"
    );
    assert!(
        hypotheses_md.contains("[Dead Ends & Lessons](./dead-ends.md)"),
        "hypotheses.md must cross-link dead_end/lesson items:\n{hypotheses_md}"
    );

    // Sibling human notes and `.obsidian/` MUST stay 100% untouched!
    assert_eq!(
        std::fs::read_to_string(wiki_dir.join("README.md")).unwrap(),
        "# Human README\nKeep me untouched.\n"
    );
    assert_eq!(
        std::fs::read_to_string(wiki_dir.join("my-notes.md")).unwrap(),
        "Personal architecture scratchpad.\n"
    );
    assert_eq!(
        std::fs::read_to_string(wiki_dir.join(".obsidian/workspace.json")).unwrap(),
        "{\"open\":true}\n"
    );

    // Deterministic re-run on unchanged brain: 0 written, 5 unchanged, byte-identical!
    let out2 = run_mnemo(&repo, &home, &["render", "--wiki", "docs/memory"]);
    assert!(out2.status.success());
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        stdout2.contains("5 files (0 written, 5 unchanged"),
        "re-run on unchanged brain must skip all 5 writes:\n{stdout2}"
    );

    // Confirm ALL remaining hypotheses, then re-run `render --wiki`:
    // `hypotheses.md` MUST clear stale entries and render `_No open hypotheses._`!
    for k in [hyp_dec_key, hyp_dead_key] {
        let c = run_mnemo(&repo, &home, &["confirm", k]);
        assert!(
            c.status.success(),
            "confirm {k} failed: {}",
            String::from_utf8_lossy(&c.stderr)
        );
    }
    let out3 = run_mnemo(&repo, &home, &["render", "--wiki", "docs/memory"]);
    assert!(out3.status.success());
    let hyp_after = std::fs::read_to_string(wiki_dir.join("hypotheses.md")).unwrap();
    assert!(
        hyp_after.contains("_No open hypotheses._")
            && !hyp_after.contains(hyp_dec_key)
            && !hyp_after.contains(hyp_dead_key),
        "stale hypotheses must be cleared after confirmation:\n{hyp_after}"
    );
    let dec_after = std::fs::read_to_string(wiki_dir.join("decisions.md")).unwrap();
    assert!(
        dec_after.contains(hyp_dec_key) && !dec_after.contains(hyp_dead_key),
        "confirmed decision moves to decisions.md while dead_end stays in dead-ends.md:\n{dec_after}"
    );
}

#[test]
fn render_wiki_enforces_strict_flag_exclusivity_and_hardened_path_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);

    let brain = repo.join(".git/mnemo/project.mnemo");
    std::fs::create_dir_all(brain.parent().unwrap()).unwrap();
    {
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&brain, PASS, cfg).unwrap();
        db.remember(Memory::scaffold_manifest(4)).unwrap();
        db.set_policy(PrivacyPolicy {
            protect_read_only: vec!["protected/**".into()],
            ..Default::default()
        })
        .unwrap();
        db.flush().unwrap();
    }
    std::fs::write(repo.join(".mnemoignore"), "ignored_wiki/**\n").unwrap();

    // 1. Strict CLI flag exclusivity (`REV-042.3`)
    for bad_args in [
        vec!["render", "--wiki", "docs/w", "--prefix", "decision."],
        vec!["render", "--wiki", "docs/w", "--pinned"],
        vec!["render", "--wiki", "docs/w", "--scope", "release"],
        vec!["render", "--wiki", "docs/w", "--columns", "key,content"],
        vec!["render", "--wiki", "docs/w", "--format", "csv"],
        vec!["render", "--wiki", "docs/w", "--out", "out.md"],
    ] {
        let out = run_mnemo(&repo, &home, &bad_args);
        assert!(
            !out.status.success(),
            "expected CLI rejection for incompatible flags: {bad_args:?}"
        );
    }

    // 2. `.mnemoignore` refusal
    let ign = run_mnemo(&repo, &home, &["render", "--wiki", "ignored_wiki"]);
    assert!(!ign.status.success(), "ignored dir must be refused");
    assert!(!repo.join("ignored_wiki").exists());

    // 3. `protect.read_only` refusal
    let prot = run_mnemo(&repo, &home, &["render", "--wiki", "protected/wiki"]);
    assert!(
        !prot.status.success(),
        "protect.read_only dir must be refused"
    );
    assert!(!repo.join("protected/wiki").exists());

    // 4. Workspace root `..` traversal escape refusal
    let esc = run_mnemo(&repo, &home, &["render", "--wiki", "../outside_wiki"]);
    assert!(!esc.status.success(), "workspace escape must be refused");
    assert!(!tmp.path().join("outside_wiki").exists());

    // 5. Symlinked directory & symlinked leaf file refusal (Unix)
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("real_outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, repo.join("link_wiki")).unwrap();
        let sym_dir = run_mnemo(&repo, &home, &["render", "--wiki", "link_wiki"]);
        assert!(
            !sym_dir.status.success(),
            "symlinked --wiki dir must be refused"
        );

        let real_wiki = repo.join("real_wiki");
        std::fs::create_dir_all(&real_wiki).unwrap();
        let outside_file = tmp.path().join("outside_index.md");
        std::fs::write(&outside_file, "do not overwrite\n").unwrap();
        symlink(&outside_file, real_wiki.join("index.md")).unwrap();
        let sym_leaf = run_mnemo(&repo, &home, &["render", "--wiki", "real_wiki"]);
        assert!(
            !sym_leaf.status.success(),
            "symlinked leaf file inside --wiki dir must be refused"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "do not overwrite\n"
        );
    }
}
