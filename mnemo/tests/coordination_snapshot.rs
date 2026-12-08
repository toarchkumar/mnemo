//! v0.22.1 (`REV-024.4`, `REV-024.5`): integration tests for the shared
//! read-only [`Mnemo::coordination_snapshot`] / [`SharedMnemo::coordination_snapshot`]
//! API — zero mutations, zero `group_key` leakage, unverified `SECURITY` finding
//! exclusion, private message exclusion, live vs dead waiter sidecar PID
//! liveness, and complete JSON serialization.

use mnemo_engine::{
    sidecar_notes, Alive, EssenceScope, EssenceSection, FindingSpec, KdfParams, Memory,
    MemoryPatch, MemoryType, Mnemo, MnemoConfig, SharedOptions, SyncExportOptions, SyncInitOptions,
    TaskSpec, ThreadTurn, MNEMO_META_VISIBILITY, WAKE_COOLDOWN_SECS, WAKE_PER_HOUR,
};
use serde_json::Value;

const PW: &str = "coord-snapshot-pw";

fn vec4(seed: u32) -> Vec<f32> {
    let x = seed as f32;
    vec![1.0 + (x * 0.19).sin(), (x * 0.31).cos(), 0.5, 0.25]
}

fn cfg() -> MnemoConfig {
    MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

#[test]
fn coordination_snapshot_strictly_readonly_zero_mutation_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let brain_path = dir.path().join("coord.mnemo");
    let sync_dir = dir.path().join("sync-out");

    let mut db = Mnemo::create(&brain_path, PW, cfg()).unwrap();
    db.remember(Memory::scaffold_manifest(4)).unwrap();
    db.remember(Memory::new("a stable fact", MemoryType::Semantic, vec4(1)))
        .unwrap();

    // Thread turn & essence item.
    db.ingest_thread_with_vectors(
        "th-snap",
        &[ThreadTurn {
            turn_id: "t1".into(),
            role: "user".into(),
            content: "hello thread".into(),
            timestamp: Some(1_700_000_000),
        }],
        &[vec4(2)],
    )
    .unwrap();
    db.set_author(Some("planner-a".into()));
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::State,
        "building v0.22.1",
        None,
    )
    .unwrap();

    // Initialize sync, export baseline, then add one more pending fact.
    let init = db
        .sync_init(&SyncInitOptions {
            device_label: Some("mac-test".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();
    db.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    db.remember(Memory::new(
        "pending sync fact",
        MemoryType::Semantic,
        vec4(3),
    ))
    .unwrap();

    // Presence records + claims + wake timestamps.
    db.set_author(Some("planner-a".into()));
    db.touch_presence(Some("planner"), Some("mcp")).unwrap();
    db.set_author(Some("worker-a".into()));
    db.touch_presence(Some("worker"), Some("cli")).unwrap();
    db.set_author(Some("reviewer-b".into()));
    db.touch_presence(Some("reviewer"), Some("cli")).unwrap();

    // Tasks across all 5 statuses and 2 milestones (`v0220` completed, `v0221` active).
    db.set_author(Some("planner-a".into()));
    let add_task = |db: &mut Mnemo, slug: &str, title: &str, role: &str| {
        let mut spec = TaskSpec::new(title);
        spec.slug = Some(slug.into());
        spec.role = Some(role.into());
        db.task_add(&spec).unwrap();
    };
    add_task(&mut db, "v0220-1", "Done old milestone", "worker");
    add_task(&mut db, "v0221-1", "Active task", "worker");
    add_task(&mut db, "v0221-2", "Blocked task", "worker");
    add_task(&mut db, "v0221-3", "Ready task", "worker");
    add_task(&mut db, "v0221-4", "Queued task", "worker");

    db.set_author(Some("worker-a".into()));
    db.task_take("v0220-1", Some("worker")).unwrap();
    db.task_update("v0220-1", Some("ready"), Some("done"), None)
        .unwrap();
    db.task_take("v0221-1", Some("worker")).unwrap();
    db.task_take("v0221-2", Some("worker")).unwrap();
    db.task_update("v0221-2", Some("blocked"), Some("waiting"), None)
        .unwrap();
    db.task_take("v0221-3", Some("worker")).unwrap();
    db.task_update("v0221-3", Some("ready"), Some("report.v0221-3"), None)
        .unwrap();

    db.set_author(Some("planner-a".into()));
    db.task_update("v0220-1", Some("done"), Some("verified"), None)
        .unwrap();

    // Messages: 2 unread (1 to planner-a, 1 to worker-a), 1 acked, 1 private (must be excluded).
    db.post(
        "worker-a",
        "READ: v0221-1",
        "",
        &["v0221-1".to_string()],
        None,
        Some("planner-a"),
        None,
    )
    .unwrap();
    let ack_msg = db
        .post(
            "worker-a",
            "old pointer",
            "",
            &[],
            None,
            Some("planner-a"),
            None,
        )
        .unwrap();
    db.set_author(Some("worker-a".into()));
    db.ack(&ack_msg.id, None, Some("worker-a")).unwrap();
    db.post(
        "planner-a",
        "BLOCKED: v0221-2",
        "",
        &["v0221-2".to_string()],
        None,
        Some("worker-a"),
        None,
    )
    .unwrap();
    // Trigger one wake for worker-a so wakes_in_hour == 1 and cooldown_remaining_secs > 0.
    db.wake("worker-a", Some("worker")).unwrap();
    // Write a private message record (must NOT appear in CoordinationSnapshot).
    let priv_msg = db
        .post(
            "planner-a",
            "TOP-SECRET-PRIVATE-MSG",
            "",
            &[],
            None,
            Some("worker-a"),
            None,
        )
        .unwrap();
    let mut meta = serde_json::Map::new();
    meta.insert(
        MNEMO_META_VISIBILITY.into(),
        Value::String("private".into()),
    );
    db.update(
        &priv_msg.id,
        MemoryPatch {
            metadata: Some(meta),
            ..Default::default()
        },
    )
    .unwrap();

    // Findings: 1 open CORRECTNESS, 1 accepted PERF, 1 unverified SECURITY (must be hidden!),
    // 1 verified SECURITY (visible!).
    db.set_author(Some("reviewer-b".into()));
    db.finding_add(&FindingSpec::new(
        "RB-099.1",
        "CORRECTNESS",
        "HIGH",
        "Visible open finding",
    ))
    .unwrap();
    db.finding_add(&FindingSpec::new(
        "RB-099.2",
        "PERF",
        "MEDIUM",
        "Accepted perf finding",
    ))
    .unwrap();
    db.finding_add(&FindingSpec::new(
        "RB-099.3",
        "SECURITY",
        "HIGH",
        "UNVERIFIED-SECRET-SECURITY-FINDING",
    ))
    .unwrap();
    db.finding_add(&FindingSpec::new(
        "RB-099.4",
        "SECURITY",
        "HIGH",
        "Verified security finding",
    ))
    .unwrap();
    db.set_author(Some("planner-a".into()));
    db.finding_triage("RB-099.2", "accepted", "queued").unwrap();
    db.finding_triage("RB-099.4", "accepted", "fixed").unwrap();
    db.set_author(Some("reviewer-b".into()));
    db.finding_verify("RB-099.4", "v0.22.0").unwrap();

    // Pause wake-ups so `wake_paused` is populated.
    db.set_author(Some("planner-a".into()));
    db.set_wake_paused(true).unwrap();

    db.flush().unwrap();
    db.close().unwrap();

    // Write live waiter sidecar for `planner-a` (our own live PID!) and a dead PID for `reviewer-b`.
    let live_pid = std::process::id();
    sidecar_notes::write(
        &brain_path,
        &sidecar_notes::wait_note_name("planner-a"),
        &format!("v1 tok-live {live_pid} held:cooldown 1796673000 the cooldown between wake-ups"),
    )
    .unwrap();
    sidecar_notes::write(
        &brain_path,
        &sidecar_notes::wait_note_name("reviewer-b"),
        "v1 tok-dead 99999999 waiting 1796673000",
    )
    .unwrap();

    // Snapshot raw bytes before strictly read-only calls.
    let bytes_before = std::fs::read(&brain_path).unwrap();

    // 1. Read-only Mnemo::open_read_only call.
    let mut ro = Mnemo::open_read_only(&brain_path, PW).unwrap();
    let snap = ro.coordination_snapshot(None).unwrap();
    ro.close().unwrap();

    // 2. SharedMnemo wrapper returns identical snapshot (modulo nothing changing).
    let mut sh = Mnemo::open_shared(&brain_path, PW, SharedOptions::default()).unwrap();
    let snap_sh = sh.coordination_snapshot(None).unwrap();
    sh.close().unwrap();
    assert_eq!(snap.brain, snap_sh.brain);
    assert_eq!(snap.tasks.counts, snap_sh.tasks.counts);
    assert_eq!(snap.findings, snap_sh.findings);

    // Strictly read-only: brain file is byte-for-byte unchanged!
    let bytes_after = std::fs::read(&brain_path).unwrap();
    assert_eq!(
        bytes_before, bytes_after,
        "coordination_snapshot must never mutate the .mnemo file"
    );

    // Serialize to JSON and verify zero leaks of group_key, private msg, or unverified SECURITY.
    let json_str = serde_json::to_string(&snap).unwrap();
    assert!(!json_str.contains("group_key"), "group_key leaked!");
    assert!(
        !json_str.contains("TOP-SECRET-PRIVATE-MSG"),
        "private message leaked!"
    );
    assert!(
        !json_str.contains("UNVERIFIED-SECRET-SECURITY-FINDING"),
        "unverified SECURITY finding leaked!"
    );

    // Brain stats assertions.
    assert_eq!(snap.brain.file_bytes, bytes_before.len() as u64);
    assert!(snap.brain.total_memories > 0);
    assert!(snap.brain.facts >= 2);
    assert!(snap.brain.turns >= 1);
    assert!(snap.brain.essence >= 1);
    assert!(snap.brain.coordination > 0);
    assert!(snap.brain.snapshots >= 1);
    assert!(snap.brain.sync_enabled);
    let sync = snap.brain.sync.as_ref().expect("sync summary");
    assert_eq!(sync.group_prefix, init.state.group_prefix);
    assert_eq!(sync.replica_id, init.state.replica_id);
    assert_eq!(sync.device_label.as_deref(), Some("mac-test"));
    assert!(sync.pending_changes >= 1);

    // Agents & live/dead waiter assertions.
    assert_eq!(snap.wake_per_hour, WAKE_PER_HOUR);
    assert_eq!(snap.wake_cooldown_secs, WAKE_COOLDOWN_SECS);
    let pa = snap
        .agents
        .iter()
        .find(|a| a.agent == "planner-a")
        .expect("planner-a");
    assert_eq!(pa.alive, Alive::Yes);
    let pw = pa.waiter.as_ref().expect("live planner-a waiter");
    assert_eq!(pw.pid, live_pid);
    assert_eq!(pw.state, "held:cooldown");
    assert_eq!(pw.detail.as_deref(), Some("the cooldown between wake-ups"));
    assert_eq!(pw.updated_at, Some(1_796_673_000));
    assert_eq!(pa.unread_messages, 1);

    let wa = snap
        .agents
        .iter()
        .find(|a| a.agent == "worker-a")
        .expect("worker-a");
    assert_eq!(wa.wakes_in_hour, 1);
    assert!(wa.cooldown_remaining_secs > 0 && wa.cooldown_remaining_secs <= WAKE_COOLDOWN_SECS);
    assert_eq!(wa.wake_per_hour, WAKE_PER_HOUR);
    assert_eq!(wa.active_tasks, vec!["v0221-1"]);
    assert_eq!(wa.unread_messages, 1);

    #[cfg(unix)]
    {
        let rb = snap
            .agents
            .iter()
            .find(|a| a.agent == "reviewer-b")
            .expect("reviewer-b");
        assert!(
            rb.waiter.is_none(),
            "dead waiter PID must be ignored on Unix: {:?}",
            rb.waiter
        );
    }

    // Inbox assertions (private message excluded!).
    assert_eq!(snap.inbox.total_unread, 2);
    assert_eq!(snap.inbox.unread_by_agent.get("planner-a"), Some(&1));
    assert_eq!(snap.inbox.unread_by_agent.get("worker-a"), Some(&1));
    assert_eq!(snap.inbox.recent.len(), 3);

    // Tasks & milestone rollup assertions.
    assert_eq!(snap.tasks.counts.active, 1);
    assert_eq!(snap.tasks.counts.blocked, 1);
    assert_eq!(snap.tasks.counts.ready, 1);
    assert_eq!(snap.tasks.counts.queued, 1);
    assert_eq!(snap.tasks.counts.done, 1);
    assert_eq!(snap.tasks.counts.total, 5);
    assert_eq!(snap.tasks.milestones.len(), 2);
    // Open milestone `v0221` sorts before completed `v0220`.
    assert_eq!(snap.tasks.milestones[0].name, "v0221");
    assert_eq!(snap.tasks.milestones[0].total, 4);
    assert_eq!(snap.tasks.milestones[0].done, 0);
    assert_eq!(snap.tasks.milestones[1].name, "v0220");
    assert_eq!(snap.tasks.milestones[1].done, 1);

    // Findings assertions: unverified SECURITY RB-099.3 excluded!
    assert_eq!(snap.findings.open, 1);
    assert_eq!(snap.findings.accepted, 1);
    assert_eq!(snap.findings.verified, 1);
    assert_eq!(snap.findings.total, 3);

    // Wake pause status.
    let wp = snap.wake_paused.as_ref().expect("wake_paused");
    assert_eq!(wp.by, "planner-a");

    // Explicit `shared_dir: Some(&custom_dir)` reads sidecars from custom_dir cleanly.
    let custom_dir = dir.path().join("custom-shared");
    std::fs::create_dir_all(&custom_dir).unwrap();
    std::fs::write(
        custom_dir.join(sidecar_notes::wait_note_name("worker-a")),
        format!("v1 tok-custom {live_pid} waiting 1796673123\n"),
    )
    .unwrap();
    let mut ro2 = Mnemo::open_read_only(&brain_path, PW).unwrap();
    let snap2 = ro2.coordination_snapshot(Some(&custom_dir)).unwrap();
    let wa2 = snap2.agents.iter().find(|a| a.agent == "worker-a").unwrap();
    assert_eq!(wa2.waiter.as_ref().unwrap().pid, live_pid);
    assert_eq!(wa2.waiter.as_ref().unwrap().state, "waiting");
    let pa2 = snap2
        .agents
        .iter()
        .find(|a| a.agent == "planner-a")
        .unwrap();
    assert!(pa2.waiter.is_none());
}

#[test]
fn coordination_snapshot_prefers_release_milestone_over_review_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let brain_path = dir.path().join("milestones.mnemo");
    let mut db = Mnemo::create(&brain_path, PW, cfg()).unwrap();
    db.set_author(Some("planner-a".into()));

    // Add a release milestone `v0230` first, then newer review tasks `rev-026` and `rb-023`.
    let add = |db: &mut Mnemo, slug: &str, title: &str, role: &str| {
        let mut spec = TaskSpec::new(title);
        spec.slug = Some(slug.into());
        spec.role = Some(role.into());
        db.task_add(&spec).unwrap();
    };
    add(&mut db, "v0230-1", "Antigravity hooks", "worker");
    add(&mut db, "v0230-2", "Codex/VSCode/Devin/Gemini", "worker");
    add(&mut db, "rev-026", "Pre-phase market research", "reviewer");
    add(&mut db, "rb-023", "Pre-tag code audit", "reviewer");
    db.flush().unwrap();
    db.close().unwrap();

    let mut ro = Mnemo::open_read_only(&brain_path, PW).unwrap();
    let snap = ro.coordination_snapshot(None).unwrap();
    ro.close().unwrap();
    assert_eq!(
        snap.tasks.milestones[0].name, "v0230",
        "open release prefix v0230 must sort ahead of open rev/rb: {:?}",
        snap.tasks.milestones
    );

    // RB-023.4: once all `v\d+` milestones are 100% done, an open `rev`/`rb`
    // milestone leads instead of a completed release milestone.
    {
        let mut rw = Mnemo::open(&brain_path, PW).unwrap();
        rw.set_author(Some("worker-a".into()));
        for slug in ["v0230-1", "v0230-2"] {
            rw.task_take(slug, Some("worker")).unwrap();
            rw.task_update(slug, Some("ready"), Some("done"), None)
                .unwrap();
        }
        rw.set_author(Some("planner-a".into()));
        for slug in ["v0230-1", "v0230-2"] {
            rw.task_update(slug, Some("done"), Some("verified"), None)
                .unwrap();
        }
        rw.flush().unwrap();
        rw.close().unwrap();
    }
    let mut ro_done = Mnemo::open_read_only(&brain_path, PW).unwrap();
    let snap_done = ro_done.coordination_snapshot(None).unwrap();
    ro_done.close().unwrap();
    assert!(
        snap_done.tasks.milestones[0].name == "rev" || snap_done.tasks.milestones[0].name == "rb",
        "open review milestone should lead once v0230 is 100% done: {:?}",
        snap_done.tasks.milestones
    );

    // Fallback: when NO `v\d+` tasks exist, fall back cleanly to non-release prefixes.
    let fallback_path = dir.path().join("fallback.mnemo");
    let mut db2 = Mnemo::create(&fallback_path, PW, cfg()).unwrap();
    db2.set_author(Some("planner-a".into()));
    add(&mut db2, "rev-026", "Pre-phase market research", "reviewer");
    db2.flush().unwrap();
    db2.close().unwrap();

    let mut ro2 = Mnemo::open_read_only(&fallback_path, PW).unwrap();
    let snap2 = ro2.coordination_snapshot(None).unwrap();
    ro2.close().unwrap();
    assert_eq!(snap2.tasks.milestones.len(), 1);
    assert_eq!(snap2.tasks.milestones[0].name, "rev");
}
