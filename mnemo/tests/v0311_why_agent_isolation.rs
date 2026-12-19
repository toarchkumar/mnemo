//! v0.31.1 (`spec.v0311` Part B & Part C) regression tests:
//! `WhyOptions::agent_id` strict cross-agent isolation across direct ULID/key/
//! ref/SHA-256 lookup, supersession history walking, `_mnemo.links`, Stage-2
//! hybrid/lexical recall fallback, related tasks, related findings, open
//! essence questions, `SharedMnemo::why`, and federated `BrainSet::why`.

use mnemo_engine::{
    AttachSpec, BrainSet, ConfirmOpts, Embedder, EmbedderIdentity, EssenceScope, EssenceSection,
    FindingSpec, KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, Scope, SharedOptions, TaskSpec,
    WhyOptions, MNEMO_META_LINKS, MNEMO_META_REFS,
};
use serde_json::json;

const PW: &str = "v0311-why-agent-isolation-pw";

fn fast_cfg(dims: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions: dims,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

struct OrthogonalEmb;
impl Embedder for OrthogonalEmb {
    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let lower = t.to_ascii_lowercase();
                if lower.contains("agent a") || lower.contains("postgresql") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else if lower.contains("agent b")
                    || lower.contains("dynamodb")
                    || lower.contains("mongodb")
                    || lower.contains("quantum_zephyr_token")
                {
                    vec![0.0, 1.0, 0.0, 0.0]
                } else if lower.contains("secret.b.only") {
                    vec![0.0, 0.0, 1.0, 0.0]
                } else {
                    vec![0.0, 0.0, 0.0, 1.0]
                }
            })
            .collect())
    }
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "orthogonal-4d".into(),
            dimensions: 4,
            normalize: true,
            query_convention: String::new(),
        }
    }
}

fn assert_no_agent_b_leak(rep: &mnemo_engine::WhyReport, forbidden_tokens: &[&str]) {
    let (rendered, _) = rep.render_text(64 * 1024);
    let json_dump = serde_json::to_string(rep).unwrap();
    for tok in forbidden_tokens {
        assert!(
            !rendered.contains(tok),
            "rendered WhyReport leaked forbidden token '{tok}':\n{rendered}"
        );
        assert!(
            !json_dump.contains(tok),
            "structured WhyReport leaked forbidden token '{tok}':\n{json_dump}"
        );
    }
}

#[test]
fn why_agent_id_isolates_keys_ulids_refs_links_history_and_stage2() {
    let dir = tempfile::tempdir().unwrap();
    let brain_path = dir.path().join("agents.mnemo");
    let workdir = dir.path().join("repo");
    std::fs::create_dir_all(workdir.join("src")).unwrap();
    std::fs::write(
        workdir.join("src/shared_file.rs"),
        b"pub fn secret_b() {}\n",
    )
    .unwrap();

    let mut db = Mnemo::create(&brain_path, PW, fast_cfg(4)).unwrap();
    db.set_embedder(OrthogonalEmb).unwrap();

    // Agent A keyed supersession chain + confirmed fact.
    let mut a_v1 = Memory::new(
        "Agent A v1 chooses PostgreSQL for billing ledger",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-a")
    .with_scope(Scope::Private);
    a_v1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/shared_file.rs"]));
    let (a_v1_id, _) = db.remember_keyed(a_v1, "decision.db").unwrap();

    let mut a_v2 = Memory::new(
        "Agent A v2 keeps PostgreSQL with read replicas",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-a")
    .with_scope(Scope::Private);
    a_v2.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/shared_file.rs"]));
    let (a_v2_id, _) = db.remember_keyed(a_v2, "decision.db").unwrap();
    db.confirm_memory(&a_v2_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // Agent B keyed supersession chain (same key AND distinct key + Scope::Shared).
    let mut b_v1 = Memory::new(
        "Agent B v1 SECRET_BRAVO_ALPHA_V1 uses MongoDB",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    )
    .with_agent("agent-b")
    .with_scope(Scope::Private);
    b_v1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/shared_file.rs"]));
    let (b_v1_id, _) = db.remember_keyed(b_v1, "decision.db").unwrap();

    let mut b_v2 = Memory::new(
        "Agent B v2 SECRET_BRAVO_ALPHA_V2 switches to DynamoDB",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    )
    .with_agent("agent-b")
    .with_scope(Scope::Private);
    b_v2.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/shared_file.rs"]));
    let (b_v2_id, _) = db.remember_keyed(b_v2, "decision.db").unwrap();
    db.confirm_memory(&b_v2_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // Agent B distinct key + Scope::Shared + link to Agent A's ULID.
    let mut b_shared = Memory::new(
        "Agent B SECRET_BRAVO_SHARED_NOTE quantum_zephyr_token",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    )
    .with_agent("agent-b")
    .with_scope(Scope::Shared);
    b_shared.metadata.insert(
        MNEMO_META_REFS.into(),
        json!(["file:src/only_b.rs", "git:deadbeef"]),
    );
    b_shared
        .metadata
        .insert(MNEMO_META_LINKS.into(), json!([a_v2_id.to_string()]));
    let (b_shared_id, _) = db.remember_keyed(b_shared, "secret.b.only").unwrap();
    db.confirm_memory(&b_shared_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // Agent A record linking explicitly to Agent B's ULID and key (must NOT traverse).
    let mut a_link = Memory::new(
        "Agent A note referencing external id",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-a")
    .with_scope(Scope::Private);
    a_link.metadata.insert(
        MNEMO_META_LINKS.into(),
        json!([b_v2_id.to_string(), "secret.b.only"]),
    );
    let (a_link_id, _) = db.remember_keyed(a_link, "note.a.links").unwrap();
    db.confirm_memory(&a_link_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    let forbidden = [
        "SECRET_BRAVO_ALPHA_V1",
        "SECRET_BRAVO_ALPHA_V2",
        "SECRET_BRAVO_SHARED_NOTE",
        "quantum_zephyr_token",
    ];

    // 1. Same key: agent-a sees ONLY its own v2 fact + v1 superseded history.
    let rep_key = db
        .why(&WhyOptions::new("decision.db").agent_id("agent-a"))
        .unwrap();
    assert_eq!(rep_key.status, "known");
    assert_eq!(rep_key.facts.len(), 1);
    assert_eq!(rep_key.facts[0].id, a_v2_id.to_string());
    assert_eq!(rep_key.history.len(), 1);
    assert_eq!(rep_key.history[0].id, a_v1_id.to_string());
    assert_no_agent_b_leak(&rep_key, &forbidden);

    // 2. Distinct key owned by agent-b (even Scope::Shared): agent-a gets Unknown.
    let rep_b_key = db
        .why(&WhyOptions::new("secret.b.only").agent_id("agent-a"))
        .unwrap();
    assert_eq!(rep_b_key.status, "unknown");
    assert!(rep_b_key.facts.is_empty());
    assert!(rep_b_key.unconfirmed.is_empty());
    assert!(rep_b_key.history.is_empty());
    assert_no_agent_b_leak(&rep_b_key, &forbidden);

    // 3. Direct ULID owned by agent-b: agent-a gets Unknown.
    for ulid in [b_v1_id, b_v2_id, b_shared_id] {
        let rep_id = db
            .why(&WhyOptions::new(ulid.to_string()).agent_id("agent-a"))
            .unwrap();
        assert_eq!(rep_id.status, "unknown");
        assert!(rep_id.facts.is_empty());
        assert!(rep_id.history.is_empty());
        assert_no_agent_b_leak(&rep_id, &forbidden);
    }

    // 4. Shared file ref + workdir SHA-256: agent-a sees ONLY agent-a records.
    let rep_ref = db
        .why(
            &WhyOptions::new("src/shared_file.rs")
                .workdir(&workdir)
                .agent_id("agent-a"),
        )
        .unwrap();
    assert_eq!(rep_ref.facts.len(), 1);
    assert_eq!(rep_ref.facts[0].id, a_v2_id.to_string());
    assert_no_agent_b_leak(&rep_ref, &forbidden);

    // 5. File/git ref owned exclusively by agent-b: agent-a gets Unknown.
    for target in ["file:src/only_b.rs", "git:deadbeef"] {
        let rep_b_ref = db
            .why(&WhyOptions::new(target).agent_id("agent-a"))
            .unwrap();
        assert_eq!(rep_b_ref.status, "unknown");
        assert!(rep_b_ref.facts.is_empty());
        assert_no_agent_b_leak(&rep_b_ref, &forbidden);
    }

    // 6. Outgoing link from agent-a to agent-b ULID/key: never pulls in agent-b.
    let rep_link = db
        .why(&WhyOptions::new("note.a.links").agent_id("agent-a"))
        .unwrap();
    assert_eq!(rep_link.facts.len(), 1);
    assert_eq!(rep_link.facts[0].id, a_link_id.to_string());
    assert_no_agent_b_leak(&rep_link, &forbidden);

    // 7. Stage-2 natural-language query matching agent-b's unique terms: agent-a gets Unknown.
    let rep_nl = db
        .why(&WhyOptions::new("quantum_zephyr_token DynamoDB").agent_id("agent-a"))
        .unwrap();
    assert_eq!(rep_nl.status, "unknown");
    assert!(rep_nl.facts.is_empty());
    assert!(rep_nl.unconfirmed.is_empty());
    assert_no_agent_b_leak(
        &rep_nl,
        &[
            "SECRET_BRAVO_ALPHA_V1",
            "SECRET_BRAVO_ALPHA_V2",
            "SECRET_BRAVO_SHARED_NOTE",
            "secret.b.only",
        ],
    );

    // 8. Agent-b sees its own records when scoped to agent-b.
    let rep_b_self = db
        .why(&WhyOptions::new("decision.db").agent_id("agent-b"))
        .unwrap();
    assert_eq!(rep_b_self.facts.len(), 1);
    assert_eq!(rep_b_self.facts[0].id, b_v2_id.to_string());
    assert_eq!(rep_b_self.history.len(), 1);
    assert_eq!(rep_b_self.history[0].id, b_v1_id.to_string());

    // 9. Unscoped why (agent_id = None) still sees both agents' facts (and links).
    let rep_unscoped = db.why(&WhyOptions::new("decision.db")).unwrap();
    assert!(rep_unscoped
        .facts
        .iter()
        .any(|f| f.id == a_v2_id.to_string()));
    assert!(rep_unscoped
        .facts
        .iter()
        .any(|f| f.id == b_v2_id.to_string()));
    assert!(rep_unscoped.facts.len() >= 2);
}

#[test]
fn why_agent_id_isolates_tasks_findings_and_open_questions() {
    let dir = tempfile::tempdir().unwrap();
    let brain_path = dir.path().join("coord.mnemo");
    let mut db = Mnemo::create(&brain_path, PW, fast_cfg(4)).unwrap();

    // Agent A task (created by agent-a).
    db.set_author(Some("agent-a".into()));
    let mut spec_a = TaskSpec::new("Agent A rollout for src/auth.rs");
    spec_a.slug = Some("task-a".into());
    spec_a.refs = vec!["file:src/auth.rs".into()];
    db.task_add(&spec_a).unwrap();

    // Agent B task (created by agent-b).
    db.set_author(Some("agent-b".into()));
    let mut spec_b = TaskSpec::new("SECRET_TASK_B for src/auth.rs");
    spec_b.slug = Some("task-b".into());
    spec_b.refs = vec!["file:src/auth.rs".into()];
    db.task_add(&spec_b).unwrap();

    // Shared planner task owned by neither agent-a nor agent-b.
    db.set_author(Some("planner-a".into()));
    let mut spec_shared = TaskSpec::new("SECRET_SHARED_PLANNER_TASK");
    spec_shared.slug = Some("task-shared".into());
    spec_shared.refs = vec!["file:src/auth.rs".into()];
    db.task_add(&spec_shared).unwrap();

    // Finding authored by agent-a vs finding authored by agent-b.
    db.set_author(Some("agent-a".into()));
    let mut fa = FindingSpec::new("RA-001.1", "CORRECTNESS", "MEDIUM", "Agent A auth note");
    fa.refs = vec!["file:src/auth.rs".into()];
    db.finding_add(&fa).unwrap();

    db.set_author(Some("agent-b".into()));
    let mut fb = FindingSpec::new(
        "RB-001.1",
        "CORRECTNESS",
        "HIGH",
        "SECRET_FINDING_B auth bug",
    );
    fb.refs = vec!["file:src/auth.rs".into()];
    db.finding_add(&fb).unwrap();

    // Open project essence question owned by agent-b vs agent-a vs unattributed project.
    db.set_author(Some("agent-b".into()));
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Open,
        "SECRET_ESSENCE_B should auth rotate keys weekly?",
        Some(vec!["file:src/auth.rs".into()]),
    )
    .unwrap();

    db.set_author(None);
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Open,
        "SECRET_ESSENCE_UNATTRIBUTED project-wide auth question",
        Some(vec!["file:src/auth.rs".into()]),
    )
    .unwrap();

    db.set_author(Some("agent-a".into()));
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Open,
        "Agent A open question about auth token ttl",
        Some(vec!["file:src/auth.rs".into()]),
    )
    .unwrap();

    let rep_a = db
        .why(&WhyOptions::new("file:src/auth.rs").agent_id("agent-a"))
        .unwrap();

    assert_eq!(rep_a.related_tasks.len(), 1);
    assert_eq!(rep_a.related_tasks[0].slug, "task-a");
    assert_eq!(rep_a.related_findings.len(), 1);
    assert_eq!(rep_a.related_findings[0].id, "RA-001.1");
    assert_eq!(rep_a.open_questions.len(), 1);
    assert!(rep_a.open_questions[0]
        .content
        .contains("Agent A open question"));

    assert_no_agent_b_leak(
        &rep_a,
        &[
            "SECRET_TASK_B",
            "task-b",
            "SECRET_SHARED_PLANNER_TASK",
            "task-shared",
            "SECRET_FINDING_B",
            "RB-001.1",
            "SECRET_ESSENCE_B",
            "SECRET_ESSENCE_UNATTRIBUTED",
        ],
    );
}

#[test]
fn why_agent_id_enforced_through_shared_mnemo_and_brain_set() {
    let dir = tempfile::tempdir().unwrap();
    let primary_path = dir.path().join("primary.mnemo");
    let attached_path = dir.path().join("attached.mnemo");

    {
        let mut p = Mnemo::create(&primary_path, PW, fast_cfg(4)).unwrap();
        let mut a = Memory::new(
            "Primary fact for agent-a",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .with_agent("agent-a");
        a.metadata
            .insert(MNEMO_META_REFS.into(), json!(["file:src/app.rs"]));
        let (aid, _) = p.remember_keyed(a, "k.app").unwrap();
        p.confirm_memory(&aid.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        let mut b = Memory::new(
            "Primary SECRET_PRIMARY_B fact",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        )
        .with_agent("agent-b");
        b.metadata
            .insert(MNEMO_META_REFS.into(), json!(["file:src/app.rs"]));
        let (bid, _) = p.remember_keyed(b, "k.app").unwrap();
        p.confirm_memory(&bid.to_string(), ConfirmOpts::via("cli"))
            .unwrap();
        p.flush().unwrap();
        p.close().unwrap();
    }

    {
        let mut att = Mnemo::create(&attached_path, PW, fast_cfg(4)).unwrap();
        let mut a = Memory::new(
            "Attached fact for agent-a",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .with_agent("agent-a");
        a.metadata
            .insert(MNEMO_META_REFS.into(), json!(["file:src/app.rs"]));
        let (aid, _) = att.remember_keyed(a, "k.app").unwrap();
        att.confirm_memory(&aid.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        let mut b = Memory::new(
            "Attached SECRET_ATTACHED_B fact",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        )
        .with_agent("agent-b");
        b.metadata
            .insert(MNEMO_META_REFS.into(), json!(["file:src/app.rs"]));
        let (bid, _) = att.remember_keyed(b, "k.app").unwrap();
        att.confirm_memory(&bid.to_string(), ConfirmOpts::via("cli"))
            .unwrap();
        att.flush().unwrap();
        att.close().unwrap();
    }

    // SharedMnemo::why enforces agent_id.
    let mut shared = Mnemo::open_shared(&primary_path, PW, SharedOptions::default()).unwrap();
    let shared_rep = shared
        .why(&WhyOptions::new("file:src/app.rs").agent_id("agent-a"))
        .unwrap();
    assert_eq!(shared_rep.facts.len(), 1);
    assert!(shared_rep.facts[0]
        .content
        .contains("Primary fact for agent-a"));
    assert_no_agent_b_leak(&shared_rep, &["SECRET_PRIMARY_B"]);

    // BrainSet::why enforces agent_id across primary + attached :ro brain.
    let mut set = BrainSet::new(Some(shared)).unwrap();
    let pw_sec = mnemo_engine::keys::Secret::Passphrase(PW.to_string().into());
    set.attach_open(
        AttachSpec::parse(&format!("kb:{}:ro", attached_path.display())).unwrap(),
        &pw_sec,
        SharedOptions::default(),
    )
    .unwrap();
    let fed_rep = set
        .why(&WhyOptions::new("file:src/app.rs").agent_id("agent-a"))
        .unwrap();
    assert_eq!(fed_rep.facts.len(), 2);
    assert!(fed_rep
        .facts
        .iter()
        .any(|f| f.content.contains("Primary fact for agent-a")));
    assert!(fed_rep
        .facts
        .iter()
        .any(|f| f.content.contains("Attached fact for agent-a")));
    assert_no_agent_b_leak(&fed_rep, &["SECRET_PRIMARY_B", "SECRET_ATTACHED_B"]);

    // RB-032.2: empty or whitespace agent_id MUST fail closed (never widen to unscoped)
    // across Mnemo::why, SharedMnemo::why, and BrainSet::why (including unbound primary).
    for bad in ["", "   ", "\t\n"] {
        let err = set
            .why(&WhyOptions::new("file:src/app.rs").agent_id(bad))
            .unwrap_err();
        assert!(
            err.to_string().contains("agent_id must not be empty"),
            "BrainSet::why should fail closed on bad='{bad:?}', got: {err}"
        );
    }
    let mut unbound = BrainSet::new(None).unwrap();
    let err_unbound = unbound
        .why(&WhyOptions::new("file:src/app.rs").agent_id("   "))
        .unwrap_err();
    assert!(err_unbound
        .to_string()
        .contains("agent_id must not be empty"));
}

#[test]
fn rb032_2_why_empty_or_whitespace_agent_id_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let brain_path = dir.path().join("fail_closed.mnemo");
    let mut db = Mnemo::create(&brain_path, PW, fast_cfg(4)).unwrap();
    let m = Memory::new(
        "Secret agent-b fact",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-b");
    let (id, _) = db.remember_keyed(m, "decision.secret").unwrap();
    db.confirm_memory(&id.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    for bad in ["", "   ", "\r\n\t"] {
        let via_builder = db.why(&WhyOptions::new("decision.secret").agent_id(bad));
        assert!(
            via_builder.is_err(),
            "WhyOptions::agent_id({bad:?}) must fail closed, got: {via_builder:?}"
        );
        let mut via_field = WhyOptions::new("decision.secret");
        via_field.agent_id = Some(bad.to_string());
        let res_field = db.why(&via_field);
        assert!(
            res_field.is_err(),
            "WhyOptions {{ agent_id: Some({bad:?}) }} must fail closed, got: {res_field:?}"
        );
    }

    // `None` remains the sole unscoped option.
    let unscoped = db.why(&WhyOptions::new("decision.secret")).unwrap();
    assert_eq!(unscoped.facts.len(), 1);
}
