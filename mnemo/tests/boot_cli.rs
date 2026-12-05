//! v0.21.2 (v0212-5, REV-023.1): CLI integration tests for `mnemo boot`.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use mnemo_engine::{
    delivery, guide, task_status, EssenceScope, EssenceSection, KdfParams, Memory, MemoryType,
    Mnemo, MnemoConfig, TaskSpec, MESSAGE_UNREAD,
};
use serde_json::Value;

const PASS: &str = "boot-cli-test-passphrase";

fn mnemo_cmd(cwd: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        if k.starts_with("MNEMO_") || k.starts_with("CLAUDE") {
            c.env_remove(k);
        }
    }
    c.current_dir(cwd)
        .env("MNEMO_PASSPHRASE", PASS)
        .stdin(Stdio::null());
    c
}

fn run_ok(mut c: Command) -> Output {
    let o = c.output().unwrap();
    assert!(
        o.status.success(),
        "command failed ({:?})\nstdout: {}\nstderr: {}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o
}

fn init_repo_brain() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success());
    let brain_dir = repo.join(".git").join("mnemo");
    std::fs::create_dir_all(&brain_dir).unwrap();
    let brain = brain_dir.join("project.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let db = Mnemo::create(&brain, PASS, cfg).unwrap();
    db.close().unwrap();
    (dir, repo, brain)
}

#[test]
fn cli_boot_pathless_anonymous_and_named_text_and_json_is_strictly_read_only() {
    let (_dir, repo, brain) = init_repo_brain();
    let msg_id;
    {
        let mut db = Mnemo::open(&brain, PASS).unwrap();
        db.remember(Memory::new(
            "durable fact alpha",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        ))
        .unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "PROJECT_ESSENCE_UNIQUE_TAG",
            None,
        )
        .unwrap();

        db.set_author(Some("planner-a".into()));
        let m = db
            .post(
                "worker-a",
                "READ: v0212-5",
                "implement boot",
                &["REV-023.1".into()],
                None,
                None,
                Some("planner"),
            )
            .unwrap();
        msg_id = m.id;
        db.post("all", "BROADCAST_NOTE", "", &[], None, None, None)
            .unwrap();

        let make_task = |slug: &str, title: &str, role: &str, after: &[&str]| {
            let mut s = TaskSpec::default();
            s.slug = Some(slug.into());
            s.title = title.into();
            s.role = Some(role.into());
            s.after = after.iter().map(|a| (*a).into()).collect();
            s
        };
        db.task_add(&make_task("t-active", "Active worker task", "worker", &[]))
            .unwrap();
        db.task_add(&make_task(
            "t-queued",
            "Queued worker task",
            "worker",
            &["t-active"],
        ))
        .unwrap();
        db.task_add(&make_task(
            "t-ready",
            "Ready for planner review",
            "worker",
            &[],
        ))
        .unwrap();
        db.task_add(&make_task("t-other-role", "Reviewer only", "reviewer", &[]))
            .unwrap();

        db.set_author(Some("worker-a".into()));
        db.task_take("t-active", Some("worker")).unwrap();
        let taken_ready = db.task_take("t-ready", Some("worker")).unwrap();
        db.task_update(
            "t-ready",
            Some(task_status::READY),
            Some("report.t-ready"),
            Some(&taken_ready.token),
        )
        .unwrap();
        db.claim("tree:checkout", Some(900)).unwrap();
        db.essence_add(
            EssenceScope::Thread("worker-thread-1".into()),
            EssenceSection::Next,
            "OLDER_THREAD_NOTE",
            None,
        )
        .unwrap();
        db.essence_add(
            EssenceScope::Thread("worker-thread-2".into()),
            EssenceSection::Next,
            "LATEST_THREAD_NOTE",
            None,
        )
        .unwrap();
        db.close().unwrap();
    }

    // 1. Pathless anonymous boot (text).
    let anon_text = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.arg("boot");
        }))
        .stdout,
    )
    .unwrap();
    assert!(anon_text.starts_with(guide::FRAMING), "{anon_text}");
    assert!(
        anon_text.contains("agent: anonymous  role: none"),
        "{anon_text}"
    );
    assert!(
        anon_text.contains("PROJECT_ESSENCE_UNIQUE_TAG"),
        "{anon_text}"
    );
    assert!(anon_text.contains("BROADCAST_NOTE"), "{anon_text}");
    assert!(!anon_text.contains("READ: v0212-5"), "{anon_text}");
    assert!(!anon_text.contains("LATEST_THREAD_NOTE"), "{anon_text}");

    // 2. Named persona boot via --as / --role (text), pathless.
    let worker_text = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.args(["boot", "--as", "worker-a", "--role", "worker"]);
        }))
        .stdout,
    )
    .unwrap();
    assert!(worker_text.starts_with(guide::FRAMING), "{worker_text}");
    assert!(
        worker_text.contains("agent: worker-a  role: worker"),
        "{worker_text}"
    );
    assert!(worker_text.contains("READ: v0212-5"), "{worker_text}");
    assert!(worker_text.contains("REV-023.1"), "{worker_text}");
    assert!(worker_text.contains("t-active [active]"), "{worker_text}");
    assert!(worker_text.contains("t-queued"), "{worker_text}");
    assert!(!worker_text.contains("t-other-role"), "{worker_text}");
    assert!(worker_text.contains("tree:checkout"), "{worker_text}");
    assert!(worker_text.contains("LATEST_THREAD_NOTE"), "{worker_text}");
    assert!(!worker_text.contains("OLDER_THREAD_NOTE"), "{worker_text}");
    assert_eq!(
        worker_text.matches("PROJECT_ESSENCE_UNIQUE_TAG").count(),
        1,
        "project essence must not be duplicated inside thread essence: {worker_text}"
    );

    // 3. Named persona boot via MNEMO_AGENT / MNEMO_ROLE + --format json + explicit --thread.
    let worker_json_raw = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.env("MNEMO_AGENT", "worker-a")
                .env("MNEMO_ROLE", "worker")
                .args(["boot", "--format", "json", "--thread", "worker-thread-1"]);
        }))
        .stdout,
    )
    .unwrap();
    let v: Value = serde_json::from_str(&worker_json_raw).unwrap();
    assert_eq!(v["agent"], "worker-a");
    assert_eq!(v["role"], "worker");
    assert!(v["counts"]["memories"].as_u64().unwrap() >= 1);
    assert_eq!(v["counts"]["facts"], 1);
    assert!(v["project_essence"]
        .as_str()
        .unwrap()
        .contains("PROJECT_ESSENCE_UNIQUE_TAG"));
    assert_eq!(v["inbox"]["unread_count"], 2); // direct + broadcast
    assert!(v["inbox"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == msg_id.to_string() && m["refs"][0] == "REV-023.1"));
    assert!(v["tasks"]["owned"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["slug"] == "t-active"));
    assert!(v["tasks"]["queued"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["slug"] == "t-queued"));
    assert!(v["claims"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["topic"] == "tree:checkout" && c["expires_at"].is_i64()));
    assert_eq!(v["thread_essence"]["thread"], "worker-thread-1");
    assert!(v["thread_essence"]["content"]
        .as_str()
        .unwrap()
        .contains("OLDER_THREAD_NOTE"));
    assert!(!v["thread_essence"]["content"]
        .as_str()
        .unwrap()
        .contains("PROJECT_ESSENCE_UNIQUE_TAG"));
    assert_eq!(v["truncated"], false);

    // 4. Planner boot sees ready task it created awaiting review.
    let planner_json_raw = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.args([
                "boot",
                "--as",
                "planner-a",
                "--role",
                "planner",
                "--format",
                "json",
            ]);
        }))
        .stdout,
    )
    .unwrap();
    let pv: Value = serde_json::from_str(&planner_json_raw).unwrap();
    assert!(pv["tasks"]["awaiting_review"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["slug"] == "t-ready"));

    // 5. Read-only guarantee: unread message is STILL unread with delivery == sent,
    // and boot created NO presence record for planner-a or worker-a.
    {
        let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
        let raw = db.get(&msg_id).unwrap();
        let msg = mnemo_engine::Message::from_memory(&raw).unwrap();
        assert_eq!(msg.status, MESSAGE_UNREAD);
        assert_eq!(msg.delivery, delivery::SENT);
        let who = db.who().unwrap();
        assert!(
            who.is_empty(),
            "boot must not create or mutate presence records: {who:?}"
        );
    }
}

#[test]
fn cli_boot_truncates_utf8_safely_and_rejects_invalid_args() {
    let (_dir, repo, brain) = init_repo_brain();
    {
        let mut db = Mnemo::open(&brain, PASS).unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::Open,
            &format!("日本語 {}", "é".repeat(120)),
            None,
        )
        .unwrap();
        db.close().unwrap();
    }

    // Tight budget truncates cleanly on UTF-8 char boundaries.
    let tight_text = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.args(["boot", "--budget", "280", brain.to_str().unwrap()]);
        }))
        .stdout,
    )
    .unwrap();
    let trimmed = tight_text.strip_suffix('\n').unwrap_or(&tight_text);
    assert!(trimmed.len() <= 280, "len={}: {trimmed}", trimmed.len());

    let tight_json_raw = String::from_utf8(
        run_ok(mnemo_cmd(&repo).tap(|c| {
            c.args(["boot", "--budget", "280", "--format", "json"]);
        }))
        .stdout,
    )
    .unwrap();
    let tv: Value = serde_json::from_str(&tight_json_raw).unwrap();
    assert_eq!(tv["truncated"], true);

    // Invalid --as, --role, MNEMO_AGENT, MNEMO_ROLE, --budget 0, empty --thread fail.
    for args in [
        vec!["boot", "--as", "bad agent!"],
        vec!["boot", "--role", "bad/role"],
        vec!["boot", "--budget", "0"],
        vec!["boot", "--thread", "   "],
    ] {
        let o = mnemo_cmd(&repo).args(&args).output().unwrap();
        assert!(!o.status.success(), "{args:?} should fail");
    }

    let o_env = mnemo_cmd(&repo)
        .env("MNEMO_AGENT", "bad agent!")
        .arg("boot")
        .output()
        .unwrap();
    assert!(!o_env.status.success(), "invalid MNEMO_AGENT should fail");
}

trait Tap: Sized {
    fn tap(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

impl Tap for Command {}
