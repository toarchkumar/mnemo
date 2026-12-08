//! v0.22.1 (`REV-025.1`, `REV-024.5`): `mnemo watch` CLI and shared Terminal UI
//! Design System tests.
//!
//! Covers:
//! - `--once` text & `--format json` (valid JSON, zero ANSI)
//! - `NO_COLOR=1` and non-TTY pipes (zero ANSI)
//! - Narrow phone width (`--width 36` and `COLUMNS=36`: every line `<= 36` cols,
//!   zero outer box-drawing borders, hanging indent never bleeds to col 0,
//!   10-col ASCII `###` percentage bar, compact `<= 28`-col sealed-file M mark)
//! - 80-col `TERM=xterm-256color` output (256-color brand teal/amber, ANSI italic
//!   `emnemo` wordmark, 16-col `###` progress bar, plain English wording)
//! - TrueColor (`COLORTERM=truecolor`) brand hex codes
//! - Strictly read-only execution (brain file bytes unchanged before and after)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use mnemo_engine::{
    sidecar_notes, FindingSpec, KdfParams, Memory, MemoryPatch, MemoryType, Mnemo, MnemoConfig,
    TaskSpec, MNEMO_META_VISIBILITY,
};
use serde_json::{Map, Value};

const PASS: &str = "watch-cli-test-passphrase";

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn has_box_drawing_border(s: &str) -> bool {
    const BOX: &[char] = &[
        '┌', '┐', '└', '┘', '│', '├', '┤', '┬', '┴', '┼', '╔', '╗', '╚', '╝', '║', '╭', '╮', '╰',
        '╯',
    ];
    s.chars().any(|c| BOX.contains(&c))
}

/// Build a populated brain with agents, live waiters (waiting + cooldown),
/// tasks across all 5 statuses, unread + private messages, and public +
/// unverified SECURITY findings.
fn build_fixture_brain(dir: &Path) -> PathBuf {
    let path = dir.join("project.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(&path, PASS, cfg).unwrap();

    // Ordinary memories so header counts are non-zero.
    for i in 0..4 {
        let m = Memory::new(
            format!("fact {i}: project architecture note"),
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        db.remember(m).unwrap();
    }

    // Presence for 4 agents: working, waiting, paused-cooldown, offline.
    db.set_author(Some("worker-a".into()));
    db.touch_presence(Some("worker"), Some("mcp")).unwrap();
    db.set_author(Some("planner-a".into()));
    db.touch_presence(Some("planner"), Some("mcp")).unwrap();
    db.set_author(Some("reviewer-b".into()));
    db.touch_presence(Some("reviewer"), Some("mcp")).unwrap();
    db.set_author(Some("reviewer-a".into()));
    db.touch_presence(Some("reviewer"), Some("cli")).unwrap();

    // Tasks for milestone `v0221`: 2 done, 1 active (worker-a), 1 blocked -> 2/4 = 50%.
    db.set_author(Some("planner-a".into()));
    let add_task = |db: &mut Mnemo, slug: &str, title: &str| {
        let mut spec = TaskSpec::new(title);
        spec.slug = Some(slug.into());
        spec.role = Some("worker".into());
        db.task_add(&spec).unwrap();
    };
    add_task(&mut db, "v0221-0", "Cut release branch");
    add_task(
        &mut db,
        "v0221-1",
        "Wake guardrails and CoordinationSnapshot",
    );
    add_task(
        &mut db,
        "v0221-2",
        "Shared Terminal UI Design System and live mnemo watch dashboard",
    );
    add_task(
        &mut db,
        "v0221-3",
        "Investigate narrow-screen overflow on very long task descriptions",
    );

    // Transition v0221-0 & v0221-1 -> done, v0221-2 -> active (worker-a), v0221-3 -> blocked.
    db.set_author(Some("worker-a".into()));
    db.task_take("v0221-0", Some("worker")).unwrap();
    db.task_update("v0221-0", Some("ready"), Some("done"), None)
        .unwrap();
    db.task_take("v0221-1", Some("worker")).unwrap();
    db.task_update("v0221-1", Some("ready"), Some("done"), None)
        .unwrap();
    db.task_take("v0221-2", Some("worker")).unwrap();
    db.task_take("v0221-3", Some("worker")).unwrap();
    db.task_update("v0221-3", Some("blocked"), Some("waiting on token"), None)
        .unwrap();

    db.set_author(Some("planner-a".into()));
    db.task_update("v0221-0", Some("done"), Some("verified"), None)
        .unwrap();
    db.task_update("v0221-1", Some("done"), Some("verified"), None)
        .unwrap();

    // Unread public message + private message (must stay excluded).
    db.post(
        "worker-a",
        "READ: v0221-2",
        "",
        &["v0221-2".into()],
        None,
        Some("planner-a"),
        None,
    )
    .unwrap();
    let priv_msg = db
        .post(
            "worker-a",
            "TOP-SECRET-PRIVATE-MSG",
            "hidden",
            &[],
            None,
            Some("planner-a"),
            None,
        )
        .unwrap();
    let mut pmeta = Map::new();
    pmeta.insert(
        MNEMO_META_VISIBILITY.into(),
        Value::String("private".into()),
    );
    db.update(
        &priv_msg.id,
        MemoryPatch {
            metadata: Some(pmeta),
            ..Default::default()
        },
    )
    .unwrap();

    // Trigger a recent wake for reviewer-b so cooldown_remaining_secs > 0.
    db.post(
        "reviewer-b",
        "REVIEW: v0221-1",
        "",
        &[],
        None,
        Some("planner-a"),
        None,
    )
    .unwrap();
    let _ = db.wake_items("reviewer-b", Some("reviewer")).unwrap();

    // Public finding + unverified SECURITY finding (must stay excluded).
    db.set_author(Some("reviewer-a".into()));
    db.finding_add(&FindingSpec::new(
        "REV-025.1",
        "DX/DOCS",
        "MEDIUM",
        "Cohesive Terminal UI Design System",
    ))
    .unwrap();
    db.set_author(Some("reviewer-b".into()));
    db.finding_add(&FindingSpec::new(
        "RB-999.1",
        "SECURITY",
        "HIGH",
        "UNVERIFIED-SECRET-SECURITY-FINDING",
    ))
    .unwrap();

    db.close().unwrap();

    // Write live waiter sidecars using our own live PID so pid_alive is true.
    let pid = std::process::id();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    sidecar_notes::write(
        &path,
        &sidecar_notes::wait_note_name("planner-a"),
        &format!("v1 tok-planner {pid} waiting {now}"),
    )
    .unwrap();
    sidecar_notes::write(
        &path,
        &sidecar_notes::wait_note_name("reviewer-b"),
        &format!("v1 tok-revb {pid} held:cooldown {now} the cooldown between wake-ups"),
    )
    .unwrap();

    path
}

fn run_watch(
    path: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    unset: &[&str],
) -> (String, String, i32) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    cmd.arg("watch").arg(path).args(args);
    cmd.env("MNEMO_PASSPHRASE", PASS);
    cmd.env("MNEMO_DEV_NO_KEYCHAIN", "1");
    // Clean terminal env so host terminal settings don't leak into assertions.
    for k in [
        "NO_COLOR",
        "TERM",
        "COLORTERM",
        "TERM_PROGRAM",
        "COLUMNS",
        "MNEMO_DEV_TTY",
        "LC_ALL",
        "LC_CTYPE",
        "LANG",
    ] {
        cmd.env_remove(k);
    }
    for k in unset {
        cmd.env_remove(k);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn watch_once_json_is_valid_zero_ansi_and_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let path = build_fixture_brain(tmp.path());
    let before = std::fs::read(&path).unwrap();

    // Even when TTY & color env vars are set, --format json emits zero ANSI.
    let (stdout, stderr, code) = run_watch(
        &path,
        &["--once", "--format", "json"],
        &[("MNEMO_DEV_TTY", "1"), ("TERM", "xterm-256color")],
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !stdout.contains('\x1b'),
        "JSON must have zero ANSI: {stdout}"
    );
    assert!(!stdout.contains("TOP-SECRET-PRIVATE-MSG"));
    assert!(!stdout.contains("UNVERIFIED-SECRET-SECURITY-FINDING"));

    let v: Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(v["tasks"]["counts"]["done"], 2);
    assert_eq!(v["tasks"]["counts"]["active"], 1);
    assert_eq!(v["tasks"]["counts"]["blocked"], 1);
    assert_eq!(v["tasks"]["milestones"][0]["name"], "v0221");
    assert_eq!(v["findings"]["open"], 1);
    assert_eq!(v["findings"]["total"], 1);

    // Strictly read-only: brain file bytes are unchanged.
    let after = std::fs::read(&path).unwrap();
    assert_eq!(
        before, after,
        "mnemo watch --once --format json mutated the brain"
    );
}

#[test]
fn watch_once_no_color_and_pipe_emit_zero_ansi_and_stay_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let path = build_fixture_brain(tmp.path());
    let before = std::fs::read(&path).unwrap();

    // Piped stdout (no MNEMO_DEV_TTY) -> zero ANSI even with TERM=xterm-256color.
    let (piped, stderr, code) = run_watch(
        &path,
        &["--once"],
        &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")],
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !piped.contains('\x1b'),
        "piped output must have zero ANSI: {piped}"
    );
    assert!(piped.contains("[########--------] 50%"), "{piped}");

    // NO_COLOR=1 -> zero ANSI even on an interactive TTY.
    let (no_color, stderr, code) = run_watch(
        &path,
        &["--once"],
        &[
            ("MNEMO_DEV_TTY", "1"),
            ("TERM", "xterm-256color"),
            ("NO_COLOR", "1"),
        ],
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !no_color.contains('\x1b'),
        "NO_COLOR=1 must emit zero ANSI: {no_color}"
    );
    assert!(no_color.contains("emnemo watch"), "{no_color}");
    assert!(!no_color.contains("TOP-SECRET-PRIVATE-MSG"));

    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after, "mnemo watch --once text mutated the brain");
}

#[test]
fn watch_once_narrow_phone_width_36_via_flag_and_columns_env() {
    let tmp = tempfile::tempdir().unwrap();
    let path = build_fixture_brain(tmp.path());

    struct Case<'a> {
        label: &'a str,
        args: &'a [&'a str],
        envs: &'a [(&'a str, &'a str)],
    }
    let cases = [
        Case {
            label: "--width 36",
            args: &["--once", "--width", "36"],
            envs: &[("NO_COLOR", "1")],
        },
        Case {
            label: "COLUMNS=36",
            args: &["--once"],
            envs: &[("COLUMNS", "36"), ("NO_COLOR", "1")],
        },
    ];

    for Case { label, args, envs } in cases {
        let (stdout, stderr, code) = run_watch(&path, args, envs, &[]);
        assert_eq!(code, 0, "{label} stderr: {stderr}");
        assert!(!stdout.contains('\x1b'), "{label}: unexpected ANSI");

        let lines: Vec<&str> = stdout.lines().collect();
        // Symmetric 4-row 7-col padlock mark, right-hand lines starting strictly at col 9.
        assert!(lines.len() >= 5, "{label}:\n{stdout}");
        let expected_marks = ["  ╭─╮  ", "╭─┴─┴─╮", "│  M  │", "╰─────╯"];
        for (i, mark) in expected_marks.iter().enumerate() {
            let got: String = lines[i].chars().take(7).collect();
            assert_eq!(got, *mark, "{label}: row {i} mark mismatch:\n{stdout}");
            let gap: String = lines[i].chars().skip(7).take(2).collect();
            assert_eq!(gap, "  ", "{label}: row {i} col 7..9 gap:\n{stdout}");
            assert!(
                lines[i].chars().nth(9).is_some_and(|c| !c.is_whitespace()),
                "{label}: row {i} right-hand text did not start at col 9:\n{stdout}"
            );
        }
        assert!(lines[2].contains("mem · 0 conf"), "{label}: {lines:?}");
        assert!(lines[3].contains("sync off"), "{label}: {lines:?}");

        // Body below the 4-row padlock mark must have zero outer box-drawing borders.
        let body = lines[4..].join("\n");
        assert!(
            !has_box_drawing_border(&body),
            "{label}: body must not contain outer box-drawing borders:\n{stdout}"
        );
        // 10-cell ASCII ### percentage bar for phone breakpoint (< 52 cols).
        assert!(
            stdout.contains("[#####-----] 50%"),
            "{label}: missing 10-cell phone progress bar:\n{stdout}"
        );

        // Every single line must fit within 36 columns.
        for (i, line) in lines.iter().enumerate() {
            let cols = line.chars().count();
            assert!(
                cols <= 36,
                "{label}: line {i} overflowed 36 cols ({cols}): {line:?}\nfull:\n{stdout}"
            );
        }

        // Every wrapped continuation line inside Agents/Tasks/Inbox sections
        // must keep at least a 2-space indent (never bleeding back to col 0).
        let mut section = "";
        for (i, line) in lines.iter().enumerate() {
            if matches!(*line, "Agents" | "Tasks" | "Inbox & Findings") {
                section = *line;
                continue;
            }
            if line.is_empty() || line.chars().all(|c| c == '─' || c == '-') {
                continue;
            }
            if !section.is_empty() {
                assert!(
                    line.starts_with("  "),
                    "{label}: line {i} in section {section:?} bled to col 0: {line:?}\nfull:\n{stdout}"
                );
            }
        }
    }
}

#[test]
fn watch_once_80_col_256color_and_truecolor_brand_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let path = build_fixture_brain(tmp.path());

    // 80-col TERM=xterm-256color (macOS Terminal.app / standard 256-color tier).
    let (c256, stderr, code) = run_watch(
        &path,
        &["--once", "--width", "80"],
        &[("MNEMO_DEV_TTY", "1"), ("TERM", "xterm-256color")],
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    // ANSI italic emnemo wordmark.
    assert!(
        c256.contains("\x1b[1;3mem\x1b[23mnemo\x1b[0m"),
        "missing ANSI italic emnemo wordmark:\n{c256}"
    );
    // 256-color brand teal (37), mint (79), amber (215), crimson (167).
    assert!(
        c256.contains("\x1b[38;5;37m"),
        "missing 256-color teal:\n{c256}"
    );
    assert!(
        c256.contains("\x1b[38;5;79m"),
        "missing 256-color mint:\n{c256}"
    );
    assert!(
        c256.contains("\x1b[38;5;215m"),
        "missing 256-color amber:\n{c256}"
    );
    assert!(
        c256.contains("\x1b[38;5;167m"),
        "missing 256-color crimson (blocked task):\n{c256}"
    );

    let plain = strip_ansi(&c256);
    let plain_lines: Vec<&str> = plain.lines().collect();
    assert!(plain_lines.len() >= 5, "{plain}");
    // Body below the 4-row padlock mark has zero outer box-drawing borders.
    assert!(!has_box_drawing_border(&plain_lines[4..].join("\n")));
    // Full plain-English header counts on 80-col standard terminal.
    assert!(plain_lines[2].contains("memories · 0 conflicts"), "{plain}");
    assert!(plain_lines[3].contains("sync off"), "{plain}");
    // 16-cell ASCII ### percentage bar on 80-col standard terminal.
    assert!(plain.contains("[########--------] 50%"), "{plain}");
    // Plain English agent states (zero cryptic cd/pid/ok).
    assert!(plain.contains("working"), "{plain}");
    assert!(plain.contains("waiting"), "{plain}");
    assert!(plain.contains("paused cooldown"), "{plain}");
    assert!(plain.contains("offline"), "{plain}");
    assert!(!plain.contains("cd "), "cryptic 'cd ' in output:\n{plain}");
    assert!(!plain.contains("pid"), "cryptic 'pid' in output:\n{plain}");
    assert!(
        !plain.contains("wait(ok)"),
        "cryptic 'wait(ok)' in output:\n{plain}"
    );
    // Aligned Agents column: all status glyphs (●/○/◆) sit in the same column.
    let agent_glyph_cols: Vec<usize> = plain_lines
        .iter()
        .skip_while(|l| **l != "Agents")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|l| {
            l.chars()
                .position(|c| matches!(c, '●' | '○' | '◆' | '✓' | '✗'))
        })
        .collect();
    assert!(
        agent_glyph_cols.len() >= 4,
        "expected 4 agent rows, got {agent_glyph_cols:?}:\n{plain}"
    );
    assert!(
        agent_glyph_cols.windows(2).all(|w| w[0] == w[1]),
        "Agents status glyphs must align in one vertical column: {agent_glyph_cols:?}\n{plain}"
    );

    for (i, line) in plain.lines().enumerate() {
        assert!(
            line.chars().count() <= 80,
            "80-col line {i} overflowed: {line:?}"
        );
    }

    // TrueColor (COLORTERM=truecolor) emits exact brand hex RGB sequences.
    let (tc, stderr, code) = run_watch(
        &path,
        &["--once", "--width", "120"],
        &[
            ("MNEMO_DEV_TTY", "1"),
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
        ],
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        tc.contains("\x1b[38;2;43;179;166m"),
        "missing TrueColor brand teal (#2BB3A6):\n{tc}"
    );
    assert!(
        tc.contains("\x1b[38;2;240;163;90m"),
        "missing TrueColor brand amber (#F0A35A):\n{tc}"
    );
    // >= 100 cols clamps content width to 88 cols.
    let tc_plain = strip_ansi(&tc);
    let mut max_line = 0usize;
    for line in tc_plain.lines() {
        max_line = max_line.max(line.chars().count());
    }
    assert!(
        max_line <= 88,
        "120-col terminal must clamp content to 88 cols, got {max_line}:\n{tc_plain}"
    );
    // Sanity map usage keeps clippy happy if we assert counts.
    let mut sections: BTreeMap<&str, bool> = BTreeMap::new();
    for s in ["Agents", "Tasks", "Inbox & Findings"] {
        sections.insert(s, tc_plain.contains(s));
    }
    assert!(
        sections.values().all(|&v| v),
        "missing sections: {sections:?}"
    );
}

#[test]
fn watch_live_mode_clamps_to_lines_env_and_omits_trailing_newline() {
    use std::io::Read;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let path = build_fixture_brain(dir.path());

    // Spawn live `mnemo watch` with `MNEMO_DEV_TTY=1` and `LINES=12` (smaller
    // than the full ~24-line frame) so inline-redraw clamps to 12 rows.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    cmd.args([
        "watch",
        path.to_str().unwrap(),
        "--interval",
        "60",
        "--width",
        "80",
    ]);
    cmd.env("MNEMO_PASSPHRASE", PASS);
    cmd.env("MNEMO_DEV_NO_KEYCHAIN", "1");
    cmd.env("MNEMO_DEV_TTY", "1");
    cmd.env("TERM", "xterm-256color");
    cmd.env("LINES", "12");
    cmd.env_remove("NO_COLOR");
    cmd.env_remove("COLORTERM");
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn live mnemo watch");
    let mut stdout = child.stdout.take().unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    let marker = b"\x1b[J\x1b[?25h";
    while !buf.windows(marker.len()).any(|w| w == marker) {
        let n = stdout.read(&mut chunk).expect("read live watch stdout");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let _ = child.kill();
    let _ = child.wait();

    let raw = String::from_utf8_lossy(&buf);
    assert!(
        raw.contains("\x1b[J\x1b[?25h"),
        "expected complete atomic live frame, got:\n{raw:?}"
    );
    // Isolate the first atomic frame up through `\x1b[J\x1b[?25h`.
    let end = raw.find("\x1b[J\x1b[?25h").unwrap() + "\x1b[J\x1b[?25h".len();
    let frame = &raw[..end];
    // 12 clamped rows -> exactly 11 `\n` separators (NO trailing `\n` on row 12!).
    assert_eq!(
        frame.matches('\n').count(),
        11,
        "12-row clamped live frame must have 11 newlines (no trailing newline):\n{frame:?}"
    );
    assert!(
        frame.contains("more lines (resize taller or use --once)"),
        "expected truncation notice in 12-row frame:\n{frame:?}"
    );
    assert!(
        frame.contains("\x1b[2m... "),
        "truncation notice must be dim-styled:\n{frame:?}"
    );
}
